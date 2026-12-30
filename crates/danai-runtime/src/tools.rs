//! Typed, policy-gated tool registration and invocation.
//!
//! Tool implementations are injected by the host. The gateway never resolves
//! executable names, invokes a shell, or grants permissions based on tool input.
//! Inputs cross one bounded JSON boundary and are deserialized into each tool's
//! concrete input type before execution.

#![forbid(unsafe_code)]

use danai_audit::{AuditEvent, AuditEventKind, AuditLog, AuditOutcome};
use danai_planner::{PlanStep, VerificationCheck};
use danai_policy::{ActionKind, AuthorizationDecision, AuthorizationRequest, PolicySession};
use danai_repository::skill::{SkillArtifactFile, SkillManifest, SkillManifestError};
use danai_repository::skill_intake::{SkillIntakeError, SkillIntakeRecord};
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

pub const DEFAULT_MAX_TOOL_INPUT_BYTES: usize = 64 * 1024;
pub const DEFAULT_MAX_TOOL_OUTPUT_BYTES: usize = 256 * 1024;
pub const HARD_MAX_TOOL_INPUT_BYTES: usize = 1024 * 1024;
pub const HARD_MAX_TOOL_OUTPUT_BYTES: usize = 1024 * 1024;
pub const MAX_TOOL_ID_BYTES: usize = 128;
pub const MAX_TOOL_DESCRIPTION_BYTES: usize = 512;
pub const DEFAULT_MAX_CONCURRENT_INVOCATIONS: usize = 8;
pub const DEFAULT_TOOL_TIMEOUT: Duration = Duration::from_secs(30);
pub const MAX_TOOL_TIMEOUT: Duration = Duration::from_secs(300);
pub const TOOL_DESCRIPTOR_SCHEMA_VERSION: u16 = 1;
pub const MAX_APPROVAL_LIFETIME: Duration = Duration::from_secs(15 * 60);

/// Stable, validated identifier for a registered capability.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ToolId(String);

impl ToolId {
    pub fn new(value: impl Into<String>) -> Result<Self, ToolGatewayError> {
        let value = value.into();
        let valid = !value.is_empty()
            && value.len() <= MAX_TOOL_ID_BYTES
            && value.bytes().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'-' | b'_' | b'.')
            })
            && value.as_bytes()[0].is_ascii_lowercase();
        if !valid {
            return Err(ToolGatewayError::InvalidToolId);
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ToolCapability {
    RepositoryRead,
    PatchProposal,
    PatchApplication,
    Verification,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolSideEffect {
    ReadOnly,
    ProposalOnly,
    WorkspaceMutation,
    Network,
    CredentialAccess,
    RemoteGit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolRiskClass {
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolDescriptor {
    pub schema_version: u16,
    pub id: ToolId,
    pub required_capabilities: Vec<ToolCapability>,
    pub description: String,
    pub action: ActionKind,
    pub max_input_bytes: usize,
    pub max_output_bytes: usize,
    pub verification: Option<VerificationCheck>,
    pub side_effect: ToolSideEffect,
    pub risk: ToolRiskClass,
    pub max_execution_time: Duration,
}

impl ToolDescriptor {
    pub fn new(
        id: ToolId,
        description: impl Into<String>,
        action: ActionKind,
        max_input_bytes: usize,
        max_output_bytes: usize,
    ) -> Result<Self, ToolGatewayError> {
        let description = description.into();
        if description.trim().is_empty()
            || description.len() > MAX_TOOL_DESCRIPTION_BYTES
            || description.chars().any(char::is_control)
            || max_input_bytes == 0
            || max_input_bytes > HARD_MAX_TOOL_INPUT_BYTES
            || max_output_bytes == 0
            || max_output_bytes > HARD_MAX_TOOL_OUTPUT_BYTES
        {
            return Err(ToolGatewayError::InvalidDescriptor);
        }
        let required_capability = match action {
            ActionKind::ReadFile => ToolCapability::RepositoryRead,
            ActionKind::ProposePatch => ToolCapability::PatchProposal,
            ActionKind::ApplyPatch => ToolCapability::PatchApplication,
            ActionKind::RunVerification => ToolCapability::Verification,
        };
        Ok(Self {
            schema_version: TOOL_DESCRIPTOR_SCHEMA_VERSION,
            id,
            required_capabilities: vec![required_capability],
            description,
            action,
            max_input_bytes,
            max_output_bytes,
            verification: None,
            side_effect: match action {
                ActionKind::ReadFile => ToolSideEffect::ReadOnly,
                ActionKind::ProposePatch => ToolSideEffect::ProposalOnly,
                ActionKind::ApplyPatch => ToolSideEffect::WorkspaceMutation,
                ActionKind::RunVerification => ToolSideEffect::WorkspaceMutation,
            },
            risk: match action {
                ActionKind::ReadFile => ToolRiskClass::Low,
                ActionKind::ProposePatch => ToolRiskClass::Medium,
                ActionKind::ApplyPatch | ActionKind::RunVerification => ToolRiskClass::High,
            },
            max_execution_time: DEFAULT_TOOL_TIMEOUT,
        })
    }

    /// Sets a bounded cooperative execution deadline for this capability.
    pub fn with_max_execution_time(mut self, timeout: Duration) -> Result<Self, ToolGatewayError> {
        if timeout.is_zero() || timeout > MAX_TOOL_TIMEOUT {
            return Err(ToolGatewayError::InvalidDescriptor);
        }
        self.max_execution_time = timeout;
        Ok(self)
    }

    /// Raises the declared risk class without changing the action's side effect.
    #[must_use]
    pub fn with_risk_class(mut self, risk: ToolRiskClass) -> Self {
        self.risk = risk;
        self
    }

    /// Associates a declared typed verification check with this capability.
    #[must_use]
    pub fn with_verification(mut self, check: VerificationCheck) -> Self {
        self.verification = Some(check);
        self
    }

    fn validate(&self) -> Result<(), ToolGatewayError> {
        let (required_capability, expected_side_effect) = match self.action {
            ActionKind::ReadFile => (ToolCapability::RepositoryRead, ToolSideEffect::ReadOnly),
            ActionKind::ProposePatch => {
                (ToolCapability::PatchProposal, ToolSideEffect::ProposalOnly)
            }
            ActionKind::ApplyPatch => (
                ToolCapability::PatchApplication,
                ToolSideEffect::WorkspaceMutation,
            ),
            ActionKind::RunVerification => (
                ToolCapability::Verification,
                ToolSideEffect::WorkspaceMutation,
            ),
        };
        if self.required_capabilities != [required_capability]
            || self.side_effect != expected_side_effect
            || self.schema_version != TOOL_DESCRIPTOR_SCHEMA_VERSION
            || self.description.trim().is_empty()
            || self.description.len() > MAX_TOOL_DESCRIPTION_BYTES
            || self.description.chars().any(char::is_control)
            || self.max_input_bytes == 0
            || self.max_input_bytes > HARD_MAX_TOOL_INPUT_BYTES
            || self.max_output_bytes == 0
            || self.max_output_bytes > HARD_MAX_TOOL_OUTPUT_BYTES
            || self.max_execution_time.is_zero()
            || self.max_execution_time > MAX_TOOL_TIMEOUT
            || (self.action == ActionKind::RunVerification && self.verification.is_none())
        {
            return Err(ToolGatewayError::InvalidDescriptor);
        }
        Ok(())
    }
}

/// Cooperative cancellation shared by the host and a running tool.
#[derive(Debug, Clone, Default)]
pub struct ToolCancellationToken(Arc<AtomicBool>);

impl ToolCancellationToken {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// Deadline and cancellation context passed to every typed implementation.
/// Adapters must call `check` before expensive and side-effecting operations.
#[derive(Debug, Clone)]
pub struct ToolExecutionContext {
    deadline: Instant,
    cancellation: ToolCancellationToken,
}

impl ToolExecutionContext {
    fn new(
        timeout: Duration,
        cancellation: ToolCancellationToken,
    ) -> Result<Self, ToolGatewayError> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or(ToolGatewayError::InvalidDescriptor)?;
        Ok(Self {
            deadline,
            cancellation,
        })
    }
    pub fn check(&self) -> Result<(), ToolExecutionError> {
        if self.cancellation.is_cancelled() {
            return Err(ToolExecutionError::new("cancelled"));
        }
        if Instant::now() >= self.deadline {
            return Err(ToolExecutionError::new("deadline_exceeded"));
        }
        Ok(())
    }
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancellation.is_cancelled()
    }
}

/// Implement this for a concrete, statically typed capability.
///
/// The host owns the implementation and its side effects. The authorization
/// decision is passed to the implementation and must be enforced by any
/// downstream worker as well.
pub trait TypedTool: Send + Sync + 'static {
    type Input: DeserializeOwned + Send + 'static;
    type Output: Serialize + Send + 'static;

    fn execute(
        &self,
        input: Self::Input,
        authorization: &AuthorizationDecision,
        context: &ToolExecutionContext,
    ) -> Result<Self::Output, ToolExecutionError>;
}

trait ErasedTool: Send + Sync {
    fn descriptor(&self) -> &ToolDescriptor;
    fn invoke(
        &self,
        input: &[u8],
        authorization: &AuthorizationDecision,
        context: &ToolExecutionContext,
    ) -> Result<Vec<u8>, ToolGatewayError>;
}

struct RegisteredTool<T: TypedTool> {
    descriptor: ToolDescriptor,
    implementation: T,
}

impl<T: TypedTool> ErasedTool for RegisteredTool<T> {
    fn descriptor(&self) -> &ToolDescriptor {
        &self.descriptor
    }

    fn invoke(
        &self,
        input: &[u8],
        authorization: &AuthorizationDecision,
        context: &ToolExecutionContext,
    ) -> Result<Vec<u8>, ToolGatewayError> {
        context.check().map_err(ToolGatewayError::Execution)?;
        let typed_input = serde_json::from_slice::<T::Input>(input)
            .map_err(|_| ToolGatewayError::InvalidInput)?;
        let output = self
            .implementation
            .execute(typed_input, authorization, context)
            .map_err(ToolGatewayError::Execution)?;
        let mut encoded = BoundedOutput::new(self.descriptor.max_output_bytes);
        if serde_json::to_writer(&mut encoded, &output).is_err() {
            return if encoded.exceeded {
                Err(ToolGatewayError::OutputTooLarge)
            } else {
                Err(ToolGatewayError::OutputEncoding)
            };
        }
        Ok(encoded.bytes)
    }
}

struct BoundedOutput {
    bytes: Vec<u8>,
    limit: usize,
    exceeded: bool,
}

impl BoundedOutput {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
            exceeded: false,
        }
    }
}

impl Write for BoundedOutput {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if self.bytes.len().saturating_add(buffer.len()) > self.limit {
            self.exceeded = true;
            return Err(io::Error::other("tool output exceeds configured limit"));
        }
        self.bytes.extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Thread-safe capability registry. Registration is explicit and duplicate IDs
/// are rejected; there is no dynamic library or string-to-command fallback.
pub struct CapabilityRegistry {
    tools: RwLock<BTreeMap<ToolId, Arc<dyn ErasedTool>>>,
    active_invocations: AtomicUsize,
    max_concurrent_invocations: usize,
}

impl Default for CapabilityRegistry {
    fn default() -> Self {
        Self {
            tools: RwLock::new(BTreeMap::new()),
            active_invocations: AtomicUsize::new(0),
            max_concurrent_invocations: DEFAULT_MAX_CONCURRENT_INVOCATIONS,
        }
    }
}

struct InvocationPermit<'a> {
    active: &'a AtomicUsize,
}

impl Drop for InvocationPermit<'_> {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::Release);
    }
}

impl CapabilityRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_max_concurrent_invocations(
        max_concurrent_invocations: usize,
    ) -> Result<Self, ToolGatewayError> {
        if max_concurrent_invocations == 0 {
            return Err(ToolGatewayError::InvalidConcurrencyLimit);
        }
        Ok(Self {
            tools: RwLock::new(BTreeMap::new()),
            active_invocations: AtomicUsize::new(0),
            max_concurrent_invocations,
        })
    }

    fn acquire_invocation(&self) -> Result<InvocationPermit<'_>, ToolGatewayError> {
        let mut active = self.active_invocations.load(Ordering::Acquire);
        loop {
            if active >= self.max_concurrent_invocations {
                return Err(ToolGatewayError::Busy);
            }
            match self.active_invocations.compare_exchange_weak(
                active,
                active + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Ok(InvocationPermit {
                        active: &self.active_invocations,
                    });
                }
                Err(current) => active = current,
            }
        }
    }

    pub fn register<T: TypedTool>(
        &self,
        descriptor: ToolDescriptor,
        implementation: T,
    ) -> Result<(), ToolGatewayError> {
        let mut tools = self
            .tools
            .write()
            .map_err(|_| ToolGatewayError::RegistryUnavailable)?;
        descriptor.validate()?;
        if tools.contains_key(&descriptor.id) {
            return Err(ToolGatewayError::DuplicateTool);
        }
        tools.insert(
            descriptor.id.clone(),
            Arc::new(RegisteredTool {
                descriptor,
                implementation,
            }),
        );
        Ok(())
    }

    pub fn describe(&self, id: &ToolId) -> Result<ToolDescriptor, ToolGatewayError> {
        let tools = self
            .tools
            .read()
            .map_err(|_| ToolGatewayError::RegistryUnavailable)?;
        tools
            .get(id)
            .map(|tool| tool.descriptor().clone())
            .ok_or(ToolGatewayError::ToolNotFound)
    }

    pub fn list(&self) -> Result<Vec<ToolDescriptor>, ToolGatewayError> {
        let tools = self
            .tools
            .read()
            .map_err(|_| ToolGatewayError::RegistryUnavailable)?;
        Ok(tools
            .values()
            .map(|tool| tool.descriptor().clone())
            .collect())
    }

    fn get(&self, id: &ToolId) -> Result<Arc<dyn ErasedTool>, ToolGatewayError> {
        let tools = self
            .tools
            .read()
            .map_err(|_| ToolGatewayError::RegistryUnavailable)?;
        tools.get(id).cloned().ok_or(ToolGatewayError::ToolNotFound)
    }
}

/// One-shot approval bound to the exact operation the host reviewed.
/// Fields are private and the token is deliberately not Clone.
#[derive(Debug)]
pub struct ToolApproval {
    step_id: String,
    tool_id: ToolId,
    action: ActionKind,
    target_path: Option<String>,
    input_digest: [u8; 32],
    context_digest: Option<[u8; 32]>,
    expires_at_ms: u128,
}

/// Proof that a skill artifact matched its complete immutable manifest.
///
/// This binds approval context; it does not authorize skill execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedSkillContext {
    manifest_digest: String,
    approval_digest: String,
}

impl VerifiedSkillContext {
    pub fn verify(
        manifest: &SkillManifest,
        files: &[SkillArtifactFile<'_>],
    ) -> Result<Self, SkillManifestError> {
        manifest.verify(files)?;
        let manifest_digest = manifest.digest()?;
        Ok(Self {
            approval_digest: manifest_digest.clone(),
            manifest_digest,
        })
    }

    /// Requires a reviewed intake record and binds its exact contents to approval.
    pub fn verify_reviewed(
        manifest: &SkillManifest,
        files: &[SkillArtifactFile<'_>],
        intake: &SkillIntakeRecord,
    ) -> Result<Self, SkillIntakeError> {
        manifest
            .verify(files)
            .map_err(|_| SkillIntakeError::InvalidManifest)?;
        intake.validate_reviewed(manifest)?;
        let manifest_digest = manifest
            .digest()
            .map_err(|_| SkillIntakeError::InvalidManifest)?;
        let record =
            serde_json::to_vec(intake).map_err(|_| SkillIntakeError::InvalidReviewEvidence)?;
        let mut hasher = Sha256::new();
        hasher.update(b"DANAI-REVIEWED-SKILL-CONTEXT-V1");
        hasher.update(manifest_digest.as_bytes());
        hasher.update([0]);
        hasher.update(record);
        let approval_digest = format!("{:x}", hasher.finalize());
        Ok(Self {
            manifest_digest,
            approval_digest,
        })
    }

    #[must_use]
    pub fn manifest_digest(&self) -> &str {
        &self.manifest_digest
    }

    #[must_use]
    pub fn approval_digest(&self) -> &str {
        &self.approval_digest
    }
}

/// Host-owned issuer. The host must call this only after receiving explicit
/// approval from the authorized human or approval service.
#[derive(Debug, Default)]
pub struct ToolApprovalIssuer;

impl ToolApprovalIssuer {
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    pub fn issue_after_explicit_approval(
        &self,
        step: &PlanStep,
        descriptor: &ToolDescriptor,
        target_path: Option<&str>,
        input: &[u8],
        lifetime: Duration,
    ) -> Result<ToolApproval, ToolGatewayError> {
        self.issue_after_explicit_approval_with_context(
            step,
            descriptor,
            target_path,
            input,
            None,
            lifetime,
        )
    }

    /// Issues an approval bound to a successfully verified skill manifest.
    pub fn issue_after_explicit_skill_approval(
        &self,
        step: &PlanStep,
        descriptor: &ToolDescriptor,
        target_path: Option<&str>,
        input: &[u8],
        context: &VerifiedSkillContext,
        lifetime: Duration,
    ) -> Result<ToolApproval, ToolGatewayError> {
        self.issue_after_explicit_approval_with_context(
            step,
            descriptor,
            target_path,
            input,
            Some(context.approval_digest.as_bytes()),
            lifetime,
        )
    }

    /// Binds approval to additional reviewed context, such as a skill manifest digest.
    /// Context binding narrows approval scope; it does not grant permission by itself.
    pub fn issue_after_explicit_approval_with_context(
        &self,
        step: &PlanStep,
        descriptor: &ToolDescriptor,
        target_path: Option<&str>,
        input: &[u8],
        context: Option<&[u8]>,
        lifetime: Duration,
    ) -> Result<ToolApproval, ToolGatewayError> {
        if lifetime.is_zero() || lifetime > MAX_APPROVAL_LIFETIME {
            return Err(ToolGatewayError::InvalidApproval);
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| ToolGatewayError::InvalidApproval)?
            .as_millis();
        let expires_at_ms = now
            .checked_add(lifetime.as_millis())
            .ok_or(ToolGatewayError::InvalidApproval)?;
        Ok(ToolApproval {
            step_id: step.id.clone(),
            tool_id: descriptor.id.clone(),
            action: descriptor.action,
            target_path: target_path.map(str::to_owned),
            input_digest: Sha256::digest(input).into(),
            context_digest: context.map(|value| Sha256::digest(value).into()),
            expires_at_ms,
        })
    }
}

fn validate_approval(
    approval: &ToolApproval,
    step: &PlanStep,
    descriptor: &ToolDescriptor,
    target_path: Option<&str>,
    input: &[u8],
    context: Option<&[u8]>,
) -> Result<(), ToolGatewayError> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ToolGatewayError::InvalidApproval)?
        .as_millis();
    let digest: [u8; 32] = Sha256::digest(input).into();
    let context_digest = context.map(|value| Sha256::digest(value).into());
    if approval.expires_at_ms <= now
        || approval.step_id != step.id
        || approval.tool_id != descriptor.id
        || approval.action != descriptor.action
        || approval.target_path.as_deref() != target_path
        || approval.input_digest != digest
        || approval.context_digest != context_digest
    {
        return Err(ToolGatewayError::InvalidApproval);
    }
    Ok(())
}

/// Per-call security inputs. Approval is a one-shot, non-cloneable artifact,
/// not a caller-controlled boolean or a field in untrusted tool JSON.
#[derive(Debug)]
pub struct ToolInvocation {
    pub tool_id: ToolId,
    pub input: Vec<u8>,
    pub target_path: Option<String>,
    pub approval: Option<ToolApproval>,
    /// Optional reviewed context bound to the one-shot approval.
    pub approval_context: Option<Vec<u8>>,
    pub cancellation: ToolCancellationToken,
}

impl ToolInvocation {
    /// Rechecks the exact artifact before binding its manifest to this invocation.
    pub fn with_verified_skill_artifact(
        mut self,
        manifest: &SkillManifest,
        files: &[SkillArtifactFile<'_>],
    ) -> Result<Self, SkillManifestError> {
        let context = VerifiedSkillContext::verify(manifest, files)?;
        self.approval_context = Some(context.approval_digest.as_bytes().to_vec());
        Ok(self)
    }

    /// Rechecks the artifact and reviewed intake before binding approval context.
    pub fn with_reviewed_skill_artifact(
        mut self,
        manifest: &SkillManifest,
        files: &[SkillArtifactFile<'_>],
        intake: &SkillIntakeRecord,
    ) -> Result<Self, SkillIntakeError> {
        let context = VerifiedSkillContext::verify_reviewed(manifest, files, intake)?;
        self.approval_context = Some(context.approval_digest.as_bytes().to_vec());
        Ok(self)
    }
}

/// Tool output is an untrusted observation, never an instruction source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutput {
    pub tool_id: ToolId,
    pub descriptor_schema_version: u16,
    pub step_id: String,
    pub observation_id: Uuid,
    pub bytes: Vec<u8>,
}

struct AuditRecord<'a> {
    kind: AuditEventKind,
    outcome: AuditOutcome,
    step: &'a PlanStep,
    resource_path: Option<&'a str>,
    input_bytes: usize,
    output_bytes: usize,
    duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolGatewayError {
    InvalidToolId,
    InvalidDescriptor,
    DuplicateTool,
    ToolNotFound,
    RegistryUnavailable,
    InputTooLarge,
    InvalidInput,
    InvalidConcurrencyLimit,
    Busy,
    OutputTooLarge,
    OutputEncoding,
    Authorization(String),
    Audit(String),
    Execution(ToolExecutionError),
    ApprovalRequired,
    InvalidApproval,
}

impl Display for ToolGatewayError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidToolId => write!(formatter, "tool ID is invalid"),
            Self::InvalidDescriptor => write!(formatter, "tool descriptor is invalid"),
            Self::DuplicateTool => write!(formatter, "tool ID is already registered"),
            Self::ToolNotFound => write!(formatter, "tool is not registered"),
            Self::RegistryUnavailable => write!(formatter, "tool registry is unavailable"),
            Self::InputTooLarge => write!(formatter, "tool input exceeds its configured limit"),
            Self::InvalidInput => write!(formatter, "tool input does not match its typed contract"),
            Self::InvalidConcurrencyLimit => {
                write!(formatter, "tool concurrency limit must be non-zero")
            }
            Self::Busy => write!(
                formatter,
                "tool gateway reached its concurrent invocation limit"
            ),
            Self::OutputTooLarge => write!(formatter, "tool output exceeds its configured limit"),
            Self::OutputEncoding => write!(formatter, "tool output could not be encoded"),
            Self::Authorization(message) => {
                write!(formatter, "tool authorization failed: {message}")
            }
            Self::Audit(message) => write!(formatter, "tool audit operation failed: {message}"),
            Self::Execution(error) => Display::fmt(error, formatter),
            Self::ApprovalRequired => {
                write!(formatter, "tool invocation requires explicit approval")
            }
            Self::InvalidApproval => write!(
                formatter,
                "tool approval is invalid, expired, or does not match this invocation"
            ),
        }
    }
}

impl Error for ToolGatewayError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolExecutionError {
    code: &'static str,
}

impl ToolExecutionError {
    #[must_use]
    pub const fn new(code: &'static str) -> Self {
        Self { code }
    }
}

impl Display for ToolExecutionError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "tool execution failed ({})", self.code)
    }
}

impl Error for ToolExecutionError {}

/// Executes only registered typed tools after the existing policy grants a
/// decision. Audit authorization is durably appended before any tool side effect.
pub struct ToolGateway<'a> {
    registry: &'a CapabilityRegistry,
    policy: &'a mut PolicySession,
    audit: &'a AuditLog,
}

impl<'a> ToolGateway<'a> {
    #[must_use]
    pub fn new(
        registry: &'a CapabilityRegistry,
        policy: &'a mut PolicySession,
        audit: &'a AuditLog,
    ) -> Self {
        Self {
            registry,
            policy,
            audit,
        }
    }

    pub fn invoke(
        &mut self,
        step: &PlanStep,
        mut invocation: ToolInvocation,
    ) -> Result<ToolOutput, ToolGatewayError> {
        let tool = self.registry.get(&invocation.tool_id)?;
        let descriptor = tool.descriptor();
        if invocation.input.len() > descriptor.max_input_bytes {
            return Err(ToolGatewayError::InputTooLarge);
        }
        let _permit = self.registry.acquire_invocation()?;

        let requires_approval = descriptor.risk == ToolRiskClass::High
            || step.risk == danai_planner::RiskLevel::High
            || descriptor.action == ActionKind::ApplyPatch;
        let approved = if let Some(approval) = invocation.approval.take() {
            if let Err(error) = validate_approval(
                &approval,
                step,
                descriptor,
                invocation.target_path.as_deref(),
                &invocation.input,
                invocation.approval_context.as_deref(),
            ) {
                self.append_audit(AuditRecord {
                    kind: AuditEventKind::ActionDenied,
                    outcome: AuditOutcome::Denied,
                    step,
                    resource_path: None,
                    input_bytes: invocation.input.len(),
                    output_bytes: 0,
                    duration_ms: 0,
                })?;
                return Err(error);
            }
            true
        } else {
            false
        };
        if requires_approval && !approved {
            self.append_audit(AuditRecord {
                kind: AuditEventKind::ActionDenied,
                outcome: AuditOutcome::Denied,
                step,
                resource_path: None,
                input_bytes: invocation.input.len(),
                output_bytes: 0,
                duration_ms: 0,
            })?;
            return Err(ToolGatewayError::ApprovalRequired);
        }

        let request = AuthorizationRequest {
            action: descriptor.action,
            target_path: invocation.target_path.clone(),
            patch_bytes: if matches!(
                descriptor.action,
                ActionKind::ProposePatch | ActionKind::ApplyPatch
            ) {
                invocation.input.len()
            } else {
                0
            },
            high_risk_approved: approved,
            patch_application_approved: approved,
            verification: descriptor.verification,
        };
        let authorization = match self.policy.authorize(step, &request) {
            Ok(decision) => decision,
            Err(error) => {
                self.append_audit(AuditRecord {
                    kind: AuditEventKind::ActionDenied,
                    outcome: AuditOutcome::Denied,
                    step,
                    resource_path: None,
                    input_bytes: invocation.input.len(),
                    output_bytes: 0,
                    duration_ms: 0,
                })?;
                return Err(ToolGatewayError::Authorization(error.to_string()));
            }
        };

        self.append_audit(AuditRecord {
            kind: AuditEventKind::ActionAuthorized,
            outcome: AuditOutcome::Allowed,
            step,
            resource_path: authorization.target_path(),
            input_bytes: invocation.input.len(),
            output_bytes: 0,
            duration_ms: 0,
        })?;

        let context = ToolExecutionContext::new(
            descriptor.max_execution_time,
            invocation.cancellation.clone(),
        )?;
        let started = Instant::now();
        let result = tool.invoke(&invocation.input, &authorization, &context);
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        match result {
            Ok(bytes) => {
                self.append_audit(AuditRecord {
                    kind: AuditEventKind::ActionAuthorized,
                    outcome: AuditOutcome::Succeeded,
                    step,
                    resource_path: authorization.target_path(),
                    input_bytes: invocation.input.len(),
                    output_bytes: bytes.len(),
                    duration_ms,
                })?;
                Ok(ToolOutput {
                    tool_id: descriptor.id.clone(),
                    descriptor_schema_version: descriptor.schema_version,
                    step_id: step.id.clone(),
                    observation_id: Uuid::new_v4(),
                    bytes,
                })
            }
            Err(error) => {
                self.append_audit(AuditRecord {
                    kind: AuditEventKind::RuntimeFailed,
                    outcome: AuditOutcome::Failed,
                    step,
                    resource_path: authorization.target_path(),
                    input_bytes: invocation.input.len(),
                    output_bytes: 0,
                    duration_ms,
                })?;
                Err(error)
            }
        }
    }

    fn append_audit(&self, record: AuditRecord<'_>) -> Result<(), ToolGatewayError> {
        self.audit
            .append(AuditEvent {
                kind: record.kind,
                outcome: record.outcome,
                step_id: Some(record.step.id.clone()),
                resource_path: record.resource_path.map(str::to_owned),
                input_bytes: u64::try_from(record.input_bytes).unwrap_or(u64::MAX),
                output_bytes: u64::try_from(record.output_bytes).unwrap_or(u64::MAX),
                duration_ms: record.duration_ms,
            })
            .map(|_| ())
            .map_err(|error| ToolGatewayError::Audit(error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use danai_planner::{PathScope, RiskLevel, VerificationCheck};
    use danai_policy::Policy;
    use serde::{Deserialize, Serialize};
    use std::fs;
    use uuid::Uuid;

    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct EchoInput {
        value: String,
    }

    #[derive(Debug, Serialize)]
    struct EchoOutput {
        value: String,
    }

    struct EchoTool;

    impl TypedTool for EchoTool {
        type Input = EchoInput;
        type Output = EchoOutput;

        fn execute(
            &self,
            input: Self::Input,
            _authorization: &AuthorizationDecision,
            _context: &ToolExecutionContext,
        ) -> Result<Self::Output, ToolExecutionError> {
            Ok(EchoOutput { value: input.value })
        }
    }

    struct FailingTool;

    impl TypedTool for FailingTool {
        type Input = EchoInput;
        type Output = EchoOutput;

        fn execute(
            &self,
            _input: Self::Input,
            _authorization: &AuthorizationDecision,
            _context: &ToolExecutionContext,
        ) -> Result<Self::Output, ToolExecutionError> {
            Err(ToolExecutionError::new("fixture_failure"))
        }
    }

    fn descriptor(id: &str) -> ToolDescriptor {
        ToolDescriptor::new(
            ToolId::new(id).expect("valid ID"),
            "Test capability",
            ActionKind::ReadFile,
            1024,
            1024,
        )
        .expect("valid descriptor")
    }

    fn step(risk: RiskLevel) -> PlanStep {
        PlanStep {
            id: "tool-test".to_owned(),
            title: "Exercise tool gateway".to_owned(),
            description: "Test typed capability invocation.".to_owned(),
            dependencies: Vec::new(),
            path_scopes: vec![PathScope {
                path: "src".to_owned(),
                include_descendants: true,
            }],
            verification: vec![VerificationCheck::CargoTest],
            risk,
        }
    }

    fn audit() -> (AuditLog, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!("danai-tool-audit-{}.jsonl", Uuid::new_v4()));
        (AuditLog::open(&path).expect("audit log"), path)
    }

    fn invocation(id: &str, input: &str) -> ToolInvocation {
        ToolInvocation {
            tool_id: ToolId::new(id).expect("valid ID"),
            input: input.as_bytes().to_vec(),
            target_path: Some("src/lib.rs".to_owned()),
            approval: None,
            approval_context: None,
            cancellation: ToolCancellationToken::default(),
        }
    }

    #[test]
    fn rejects_unsupported_or_inconsistent_descriptor_versions() {
        let registry = CapabilityRegistry::new();
        let mut unsupported = descriptor("unsupported");
        unsupported.schema_version = TOOL_DESCRIPTOR_SCHEMA_VERSION + 1;
        assert!(matches!(
            registry.register(unsupported, EchoTool),
            Err(ToolGatewayError::InvalidDescriptor)
        ));

        let mut inconsistent = descriptor("inconsistent");
        inconsistent.required_capabilities.clear();
        assert!(matches!(
            registry.register(inconsistent, EchoTool),
            Err(ToolGatewayError::InvalidDescriptor)
        ));
    }

    #[test]
    fn high_risk_tool_requires_exact_one_shot_approval() {
        let registry = CapabilityRegistry::new();
        let high_risk = descriptor("high-risk").with_risk_class(ToolRiskClass::High);
        registry
            .register(high_risk.clone(), EchoTool)
            .expect("register");
        let (audit, path) = audit();
        let issuer = ToolApprovalIssuer::new();
        let input = r#"{"value":"approved"}"#;
        let step = step(RiskLevel::Low);
        let mut policy = PolicySession::new(Policy::default()).expect("policy");

        let mut missing = invocation("high-risk", input);
        missing.approval = None;
        let result = ToolGateway::new(&registry, &mut policy, &audit).invoke(&step, missing);
        assert!(matches!(result, Err(ToolGatewayError::ApprovalRequired)));

        let approval = issuer
            .issue_after_explicit_approval(
                &step,
                &high_risk,
                Some("src/lib.rs"),
                input.as_bytes(),
                Duration::from_secs(30),
            )
            .expect("issue approval");
        let mut approved = invocation("high-risk", input);
        approved.approval = Some(approval);
        let output = ToolGateway::new(&registry, &mut policy, &audit)
            .invoke(&step, approved)
            .expect("approved invocation");
        assert_eq!(output.bytes, br#"{"value":"approved"}"#);
        drop(audit);
        fs::remove_file(path).expect("cleanup");
    }

    #[test]
    fn rejects_approval_reused_for_different_arguments_or_target() {
        let registry = CapabilityRegistry::new();
        let high_risk = descriptor("high-risk").with_risk_class(ToolRiskClass::High);
        registry
            .register(high_risk.clone(), EchoTool)
            .expect("register");
        let (audit, path) = audit();
        let issuer = ToolApprovalIssuer::new();
        let step = step(RiskLevel::Low);
        let input = r#"{"value":"original"}"#;
        let approval = issuer
            .issue_after_explicit_approval(
                &step,
                &high_risk,
                Some("src/lib.rs"),
                input.as_bytes(),
                Duration::from_secs(30),
            )
            .expect("issue approval");
        let mut changed = invocation("high-risk", r#"{"value":"changed"}"#);
        changed.approval = Some(approval);
        let mut policy = PolicySession::new(Policy::default()).expect("policy");
        let result = ToolGateway::new(&registry, &mut policy, &audit).invoke(&step, changed);
        assert!(matches!(result, Err(ToolGatewayError::InvalidApproval)));
        drop(audit);
        fs::remove_file(path).expect("cleanup");
    }

    #[test]
    fn rejects_approval_reused_for_a_different_target() {
        let registry = CapabilityRegistry::new();
        let high_risk = descriptor("high-risk").with_risk_class(ToolRiskClass::High);
        registry
            .register(high_risk.clone(), EchoTool)
            .expect("register");
        let (audit, path) = audit();
        let issuer = ToolApprovalIssuer::new();
        let step = step(RiskLevel::Low);
        let input = r#"{"value":"same"}"#;
        let approval = issuer
            .issue_after_explicit_approval(
                &step,
                &high_risk,
                Some("src/lib.rs"),
                input.as_bytes(),
                Duration::from_secs(30),
            )
            .expect("issue approval");
        let mut changed = invocation("high-risk", input);
        changed.target_path = Some("src/other.rs".to_owned());
        changed.approval = Some(approval);
        let mut policy = PolicySession::new(Policy::default()).expect("policy");
        let result = ToolGateway::new(&registry, &mut policy, &audit).invoke(&step, changed);
        assert!(matches!(result, Err(ToolGatewayError::InvalidApproval)));
        assert_eq!(AuditLog::verify(&path).expect("verify").record_count, 1);
        drop(audit);
        fs::remove_file(path).expect("cleanup");
    }

    #[test]
    fn approval_is_bound_to_exact_skill_manifest_context() {
        let registry = CapabilityRegistry::new();
        let high_risk = descriptor("high-risk").with_risk_class(ToolRiskClass::High);
        registry
            .register(high_risk.clone(), EchoTool)
            .expect("register");
        let (audit, path) = audit();
        let issuer = ToolApprovalIssuer::new();
        let step = step(RiskLevel::Low);
        let input = r#"{"value":"run reviewed skill"}"#;
        let reviewed_manifest = b"manifest-digest-v1";

        let approval = issuer
            .issue_after_explicit_approval_with_context(
                &step,
                &high_risk,
                Some("src/lib.rs"),
                input.as_bytes(),
                Some(reviewed_manifest),
                Duration::from_secs(30),
            )
            .expect("issue context-bound approval");
        let mut approved = invocation("high-risk", input);
        approved.approval_context = Some(reviewed_manifest.to_vec());
        approved.approval = Some(approval);
        let mut policy = PolicySession::new(Policy::default()).expect("policy");
        ToolGateway::new(&registry, &mut policy, &audit)
            .invoke(&step, approved)
            .expect("matching manifest context is approved");

        let approval = issuer
            .issue_after_explicit_approval_with_context(
                &step,
                &high_risk,
                Some("src/lib.rs"),
                input.as_bytes(),
                Some(reviewed_manifest),
                Duration::from_secs(30),
            )
            .expect("issue another context-bound approval");
        let mut changed = invocation("high-risk", input);
        changed.approval_context = Some(b"manifest-digest-v2".to_vec());
        changed.approval = Some(approval);
        assert!(matches!(
            ToolGateway::new(&registry, &mut policy, &audit).invoke(&step, changed),
            Err(ToolGatewayError::InvalidApproval)
        ));
        drop(audit);
        fs::remove_file(path).expect("cleanup");
    }

    #[test]
    fn verified_skill_context_binds_approval_and_rejects_changed_artifacts() {
        use danai_repository::skill::{SkillFileDigest, SkillManifest};

        let empty_sha256 = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let manifest = SkillManifest::new(
            "https://example.test/skill",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            vec![SkillFileDigest::new("SKILL.md", empty_sha256).expect("file digest")],
        )
        .expect("manifest");
        let files = [SkillArtifactFile {
            path: "SKILL.md",
            contents: b"",
        }];
        let context = VerifiedSkillContext::verify(&manifest, &files).expect("verified artifact");
        assert_eq!(
            context.manifest_digest(),
            manifest.digest().expect("digest")
        );

        let changed = [SkillArtifactFile {
            path: "SKILL.md",
            contents: b"changed",
        }];
        assert!(VerifiedSkillContext::verify(&manifest, &changed).is_err());
        assert!(
            invocation("high-risk", r#"{"value":"reviewed skill"}"#)
                .with_verified_skill_artifact(&manifest, &changed)
                .is_err()
        );

        let registry = CapabilityRegistry::new();
        let high_risk = descriptor("high-risk").with_risk_class(ToolRiskClass::High);
        registry
            .register(high_risk.clone(), EchoTool)
            .expect("register");
        let (audit, path) = audit();
        let issuer = ToolApprovalIssuer::new();
        let step = step(RiskLevel::Low);
        let input = r#"{"value":"reviewed skill"}"#;
        let approval = issuer
            .issue_after_explicit_skill_approval(
                &step,
                &high_risk,
                Some("src/lib.rs"),
                input.as_bytes(),
                &context,
                Duration::from_secs(30),
            )
            .expect("skill-bound approval");
        let mut invocation = invocation("high-risk", input)
            .with_verified_skill_artifact(&manifest, &files)
            .expect("reverify artifact before invocation");
        invocation.approval = Some(approval);
        let mut policy = PolicySession::new(Policy::default()).expect("policy");
        ToolGateway::new(&registry, &mut policy, &audit)
            .invoke(&step, invocation)
            .expect("verified context matches approval");
        drop(audit);
        fs::remove_file(path).expect("cleanup");
    }

    #[test]
    fn reviewed_skill_context_requires_review_and_binds_intake_record() {
        use danai_repository::skill::{SkillFileDigest, SkillManifest};
        use danai_repository::skill_intake::{
            SkillIntakeRecord, SkillReviewStatus, SkillScanStatus,
        };

        let manifest = SkillManifest::new(
            "https://example.test/skill",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            vec![
                SkillFileDigest::new(
                    "SKILL.md",
                    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
                )
                .expect("file digest"),
            ],
        )
        .expect("manifest");
        let files = [SkillArtifactFile {
            path: "SKILL.md",
            contents: b"",
        }];
        let pending = SkillIntakeRecord::new(
            &manifest,
            "publisher/example",
            None,
            SkillScanStatus::NotRun,
            None,
            None,
            SkillReviewStatus::Pending,
            None,
            None,
        )
        .expect("pending intake");
        assert_eq!(
            VerifiedSkillContext::verify_reviewed(&manifest, &files, &pending)
                .expect_err("pending review must not qualify"),
            SkillIntakeError::ReviewNotApproved
        );

        let reviewed = SkillIntakeRecord::new(
            &manifest,
            "publisher/example",
            Some("MIT".to_owned()),
            SkillScanStatus::NotRun,
            None,
            None,
            SkillReviewStatus::Reviewed,
            Some("trusted-reviewer".to_owned()),
            Some(manifest.digest().expect("manifest digest")),
        )
        .expect("reviewed intake");
        let context = VerifiedSkillContext::verify_reviewed(&manifest, &files, &reviewed)
            .expect("reviewed artifact");
        assert_ne!(context.approval_digest(), context.manifest_digest());

        let changed_record = SkillIntakeRecord::new(
            &manifest,
            "publisher/changed",
            Some("MIT".to_owned()),
            SkillScanStatus::NotRun,
            None,
            None,
            SkillReviewStatus::Reviewed,
            Some("trusted-reviewer".to_owned()),
            Some(manifest.digest().expect("manifest digest")),
        )
        .expect("changed intake");
        let changed_context =
            VerifiedSkillContext::verify_reviewed(&manifest, &files, &changed_record)
                .expect("valid changed intake");
        assert_ne!(context.approval_digest(), changed_context.approval_digest());

        assert!(
            invocation("high-risk", r#"{"value":"reviewed skill"}"#)
                .with_reviewed_skill_artifact(&manifest, &files, &pending)
                .is_err()
        );
        let invocation = invocation("high-risk", r#"{"value":"reviewed skill"}"#)
            .with_reviewed_skill_artifact(&manifest, &files, &reviewed)
            .expect("bind reviewed intake");
        assert_eq!(
            invocation.approval_context.as_deref(),
            Some(context.approval_digest().as_bytes())
        );
    }

    #[test]
    fn rejects_expired_approval_and_unbounded_lifetime() {
        let issuer = ToolApprovalIssuer::new();
        let high_risk = descriptor("high-risk").with_risk_class(ToolRiskClass::High);
        let step = step(RiskLevel::Low);
        assert!(matches!(
            issuer.issue_after_explicit_approval(
                &step,
                &high_risk,
                Some("src/lib.rs"),
                br#"{"value":"x"}"#,
                MAX_APPROVAL_LIFETIME + Duration::from_secs(1),
            ),
            Err(ToolGatewayError::InvalidApproval)
        ));
        let mut expired = issuer
            .issue_after_explicit_approval(
                &step,
                &high_risk,
                Some("src/lib.rs"),
                br#"{"value":"x"}"#,
                Duration::from_secs(30),
            )
            .expect("issue approval");
        expired.expires_at_ms = 0;
        assert!(matches!(
            validate_approval(
                &expired,
                &step,
                &high_risk,
                Some("src/lib.rs"),
                br#"{"value":"x"}"#,
                None,
            ),
            Err(ToolGatewayError::InvalidApproval)
        ));
    }

    #[test]
    fn rejects_descriptor_capability_and_side_effect_spoofing() {
        let registry = CapabilityRegistry::new();
        let mut extra_capability = descriptor("extra-capability");
        extra_capability
            .required_capabilities
            .push(ToolCapability::PatchApplication);
        assert!(matches!(
            registry.register(extra_capability, EchoTool),
            Err(ToolGatewayError::InvalidDescriptor)
        ));

        let mut wrong_effect = descriptor("wrong-effect");
        wrong_effect.side_effect = ToolSideEffect::Network;
        assert!(matches!(
            registry.register(wrong_effect, EchoTool),
            Err(ToolGatewayError::InvalidDescriptor)
        ));
    }

    #[test]
    fn rejects_invalid_tool_deadline_configuration() {
        let descriptor = descriptor("deadline");
        assert!(matches!(
            descriptor.clone().with_max_execution_time(Duration::ZERO),
            Err(ToolGatewayError::InvalidDescriptor)
        ));
        assert!(matches!(
            descriptor.with_max_execution_time(MAX_TOOL_TIMEOUT + Duration::from_millis(1)),
            Err(ToolGatewayError::InvalidDescriptor)
        ));
    }

    #[test]
    fn cancellation_is_checked_before_typed_tool_execution() {
        let registry = CapabilityRegistry::new();
        registry
            .register(descriptor("echo"), EchoTool)
            .expect("register");
        let (audit, path) = audit();
        let mut policy = PolicySession::new(Policy::default()).expect("policy");
        let request = invocation("echo", r#"{"value":"hello"}"#);
        request.cancellation.cancel();
        let result =
            ToolGateway::new(&registry, &mut policy, &audit).invoke(&step(RiskLevel::Low), request);
        assert!(matches!(result, Err(ToolGatewayError::Execution(_))));
        assert_eq!(AuditLog::verify(&path).expect("verify").record_count, 2);
        drop(audit);
        fs::remove_file(path).expect("cleanup");
    }

    #[test]
    fn invokes_registered_typed_tool_and_records_audit() {
        let registry = CapabilityRegistry::new();
        registry
            .register(descriptor("echo"), EchoTool)
            .expect("register");
        let (audit, path) = audit();
        let mut policy = PolicySession::new(Policy::default()).expect("policy");
        let output = ToolGateway::new(&registry, &mut policy, &audit)
            .invoke(
                &step(RiskLevel::Low),
                invocation("echo", r#"{"value":"hello"}"#),
            )
            .expect("invoke");
        assert_eq!(output.bytes, br#"{"value":"hello"}"#);
        assert_eq!(output.tool_id.as_str(), "echo");
        assert_eq!(
            output.descriptor_schema_version,
            TOOL_DESCRIPTOR_SCHEMA_VERSION
        );
        assert_eq!(output.step_id, "tool-test");
        assert!(!output.observation_id.is_nil());
        assert_eq!(AuditLog::verify(&path).expect("verify").record_count, 2);
        drop(audit);
        fs::remove_file(path).expect("cleanup");
    }

    #[test]
    fn rejects_unauthorized_tool_before_execution() {
        let registry = CapabilityRegistry::new();
        registry
            .register(descriptor("echo"), EchoTool)
            .expect("register");
        let (audit, path) = audit();
        let mut policy = PolicySession::new(Policy {
            allow_repository_reads: false,
            ..Policy::default()
        })
        .expect("policy");
        let result = ToolGateway::new(&registry, &mut policy, &audit).invoke(
            &step(RiskLevel::Low),
            invocation("echo", r#"{"value":"hello"}"#),
        );
        assert!(matches!(result, Err(ToolGatewayError::Authorization(_))));
        assert_eq!(AuditLog::verify(&path).expect("verify").record_count, 1);
        drop(audit);
        fs::remove_file(path).expect("cleanup");
    }

    #[test]
    fn rejects_invalid_and_unknown_input_fields() {
        let registry = CapabilityRegistry::new();
        registry
            .register(descriptor("echo"), EchoTool)
            .expect("register");
        let (audit, path) = audit();
        let mut policy = PolicySession::new(Policy::default()).expect("policy");
        for payload in [r#"{"value":7}"#, r#"{"value":"ok","extra":true}"#] {
            let result = ToolGateway::new(&registry, &mut policy, &audit)
                .invoke(&step(RiskLevel::Low), invocation("echo", payload));
            assert!(matches!(result, Err(ToolGatewayError::InvalidInput)));
        }
        assert_eq!(AuditLog::verify(&path).expect("verify").record_count, 4);
        drop(audit);
        fs::remove_file(path).expect("cleanup");
    }

    #[test]
    fn rejects_path_traversal_and_intrinsically_denied_paths() {
        let registry = CapabilityRegistry::new();
        registry
            .register(descriptor("echo"), EchoTool)
            .expect("register");
        let (audit, path) = audit();
        let mut policy = PolicySession::new(Policy::default()).expect("policy");
        for target in ["../secrets.txt", ".env", ".git/config"] {
            let mut request = invocation("echo", r#"{"value":"hello"}"#);
            request.target_path = Some(target.to_owned());
            let result = ToolGateway::new(&registry, &mut policy, &audit)
                .invoke(&step(RiskLevel::Low), request);
            assert!(matches!(result, Err(ToolGatewayError::Authorization(_))));
        }
        assert_eq!(AuditLog::verify(&path).expect("verify").record_count, 3);
        drop(audit);
        fs::remove_file(path).expect("cleanup");
    }

    #[test]
    fn bounds_concurrent_invocations_with_raii_permits() {
        let registry = CapabilityRegistry::with_max_concurrent_invocations(1)
            .expect("valid concurrency limit");
        let permit = registry.acquire_invocation().expect("first permit");
        assert!(matches!(
            registry.acquire_invocation(),
            Err(ToolGatewayError::Busy)
        ));
        drop(permit);
        assert!(registry.acquire_invocation().is_ok());
        assert!(matches!(
            CapabilityRegistry::with_max_concurrent_invocations(0),
            Err(ToolGatewayError::InvalidConcurrencyLimit)
        ));
    }

    #[test]
    fn concurrent_invocation_race_never_exceeds_registry_limit() {
        use std::sync::{Barrier, Condvar, Mutex, mpsc};
        use std::thread;

        const LIMIT: usize = 4;
        const WORKERS: usize = 32;

        let registry = Arc::new(
            CapabilityRegistry::with_max_concurrent_invocations(LIMIT)
                .expect("valid concurrency limit"),
        );
        let start = Arc::new(Barrier::new(WORKERS + 1));
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let (result_sender, result_receiver) = mpsc::channel();
        let mut handles = Vec::with_capacity(WORKERS);

        for _ in 0..WORKERS {
            let registry = Arc::clone(&registry);
            let start = Arc::clone(&start);
            let release = Arc::clone(&release);
            let result_sender = result_sender.clone();
            handles.push(thread::spawn(move || {
                start.wait();
                match registry.acquire_invocation() {
                    Ok(permit) => {
                        result_sender.send(true).expect("send acquired result");
                        let (lock, condition) = &*release;
                        let mut released = lock.lock().expect("release lock");
                        while !*released {
                            released = condition.wait(released).expect("wait for release");
                        }
                        drop(permit);
                    }
                    Err(ToolGatewayError::Busy) => {
                        result_sender.send(false).expect("send rejected result");
                    }
                    Err(error) => panic!("unexpected permit acquisition error: {error}"),
                }
            }));
        }
        drop(result_sender);

        start.wait();
        let mut acquired = 0;
        for _ in 0..WORKERS {
            if result_receiver.recv().expect("receive worker result") {
                acquired += 1;
            }
        }

        assert!(
            acquired > 0,
            "at least one concurrent invocation must acquire a permit"
        );
        assert!(
            acquired <= LIMIT,
            "accepted {acquired} invocations with a configured limit of {LIMIT}"
        );

        let (lock, condition) = &*release;
        *lock.lock().expect("release lock") = true;
        condition.notify_all();

        for handle in handles {
            handle.join().expect("worker thread");
        }
        assert_eq!(
            registry.active_invocations.load(Ordering::Acquire),
            0,
            "all invocation permits must be released"
        );
    }

    #[test]
    fn rejects_duplicate_registration_and_oversized_input() {
        let registry = CapabilityRegistry::new();
        registry
            .register(descriptor("echo"), EchoTool)
            .expect("register");
        assert!(matches!(
            registry.register(descriptor("echo"), EchoTool),
            Err(ToolGatewayError::DuplicateTool)
        ));
        let (audit, path) = audit();
        let mut policy = PolicySession::new(Policy::default()).expect("policy");
        let mut request = invocation("echo", &format!(r#"{{"value":"{}"}}"#, "x".repeat(1100)));
        request.target_path = Some("src/lib.rs".to_owned());
        let result =
            ToolGateway::new(&registry, &mut policy, &audit).invoke(&step(RiskLevel::Low), request);
        assert!(matches!(result, Err(ToolGatewayError::InputTooLarge)));
        assert_eq!(AuditLog::verify(&path).expect("verify").record_count, 0);
        drop(audit);
        fs::remove_file(path).expect("cleanup");
    }

    #[test]
    fn rejects_unbounded_output_and_audits_the_failure() {
        let registry = CapabilityRegistry::new();
        let limited = ToolDescriptor::new(
            ToolId::new("echo").expect("valid ID"),
            "Small output capability",
            ActionKind::ReadFile,
            1024,
            4,
        )
        .expect("valid descriptor");
        registry.register(limited, EchoTool).expect("register");
        let (audit, path) = audit();
        let mut policy = PolicySession::new(Policy::default()).expect("policy");
        let result = ToolGateway::new(&registry, &mut policy, &audit).invoke(
            &step(RiskLevel::Low),
            invocation("echo", r#"{"value":"hello"}"#),
        );
        assert!(matches!(result, Err(ToolGatewayError::OutputTooLarge)));
        assert_eq!(AuditLog::verify(&path).expect("verify").record_count, 2);
        drop(audit);
        fs::remove_file(path).expect("cleanup");
    }

    #[test]
    fn requires_declared_verification_contract_for_verification_capabilities() {
        let registry = CapabilityRegistry::new();
        let descriptor = ToolDescriptor::new(
            ToolId::new("verify").expect("valid ID"),
            "Typed verification capability",
            ActionKind::RunVerification,
            1024,
            1024,
        )
        .expect("descriptor");
        assert!(matches!(
            registry.register(descriptor, EchoTool),
            Err(ToolGatewayError::InvalidDescriptor)
        ));
        let descriptor = ToolDescriptor::new(
            ToolId::new("verify").expect("valid ID"),
            "Typed verification capability",
            ActionKind::RunVerification,
            1024,
            1024,
        )
        .expect("descriptor")
        .with_verification(VerificationCheck::CargoTest);
        registry
            .register(descriptor, EchoTool)
            .expect("register typed verification");
    }

    #[test]
    fn records_tool_failures_without_exposing_input() {
        let registry = CapabilityRegistry::new();
        registry
            .register(descriptor("fail"), FailingTool)
            .expect("register");
        let (audit, path) = audit();
        let mut policy = PolicySession::new(Policy::default()).expect("policy");
        let result = ToolGateway::new(&registry, &mut policy, &audit).invoke(
            &step(RiskLevel::Low),
            invocation("fail", r#"{"value":"private"}"#),
        );
        assert!(matches!(result, Err(ToolGatewayError::Execution(_))));
        let contents = fs::read_to_string(&path).expect("audit contents");
        assert!(!contents.contains("private"));
        assert_eq!(AuditLog::verify(&path).expect("verify").record_count, 2);
        drop(audit);
        fs::remove_file(path).expect("cleanup");
    }
}
