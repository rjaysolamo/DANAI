//! Explicit authorization checks for future DANAI workers.
//!
//! This crate makes policy decisions only. It does not execute tools, access
//! files, canonicalize symlinks, or provide operating-system isolation.

#![forbid(unsafe_code)]

use danai_core::privacy::DataClassification;
use danai_planner::{PlanStep, RiskLevel, VerificationCheck};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::path::{Component, Path};

pub const DEFAULT_MAX_PATCH_BYTES: usize = 256 * 1024;
pub const DEFAULT_MAX_ACTIONS_PER_STEP: usize = 16;
pub const HARD_MAX_PATCH_BYTES: usize = 1024 * 1024;
pub const HARD_MAX_ACTIONS_PER_STEP: usize = 256;
pub const MAX_DENIED_PATHS: usize = 256;
pub const MAX_REPOSITORY_PATH_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    pub allow_repository_reads: bool,
    /// Whether private repository content may be read after explicit caller authorization.
    #[serde(default)]
    pub allow_private_repository_reads: bool,
    pub allow_sensitive_local_processing: bool,
    /// Default-deny gate for cloud/model-provider processing. The caller must
    /// obtain fresh user consent for each outbound request and its data scope.
    pub allow_external_model_processing: bool,
    pub allow_training_data_use: bool,
    pub allow_training_data_export: bool,
    pub allow_patch_proposals: bool,
    pub allow_patch_application: bool,
    /// Whether explicitly approved remote Git writes may be authorized.
    #[serde(default)]
    pub allow_remote_git_writes: bool,
    pub allow_verification: bool,
    pub require_high_risk_approval: bool,
    pub max_patch_bytes: usize,
    pub max_actions_per_step: usize,
    /// Additional repository-relative path prefixes that are always denied.
    pub denied_paths: Vec<String>,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            allow_repository_reads: true,
            allow_private_repository_reads: false,
            allow_sensitive_local_processing: false,
            allow_external_model_processing: false,
            allow_training_data_use: false,
            allow_training_data_export: false,
            allow_patch_proposals: true,
            allow_patch_application: false,
            allow_remote_git_writes: false,
            allow_verification: true,
            require_high_risk_approval: true,
            max_patch_bytes: DEFAULT_MAX_PATCH_BYTES,
            max_actions_per_step: DEFAULT_MAX_ACTIONS_PER_STEP,
            denied_paths: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    ReadFile,
    ProposePatch,
    ApplyPatch,
    RunVerification,
}

/// A remote Git side effect that requires a separate operator approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitWriteAction {
    CreateBranch,
    CreateCommit,
    CreateChangeRequest,
}

/// Exact target claims for one remote Git write authorization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitWriteRequest {
    pub provider_id: String,
    pub account_id: String,
    pub repository_id: String,
    pub task_id: String,
    pub action: GitWriteAction,
    pub base_revision: String,
    pub branch: String,
    pub change_digest: String,
}

impl GitWriteRequest {
    pub fn validate(&self) -> Result<(), PolicyError> {
        for value in [
            &self.provider_id,
            &self.account_id,
            &self.repository_id,
            &self.task_id,
            &self.branch,
        ] {
            validate_authorization_scope(value)?;
        }
        if self.provider_id.len() > 64
            || self.account_id.len() > 256
            || self.repository_id.len() > 256
            || self.task_id.len() > 128
            || self.branch.len() > 255
            || !(self.base_revision.len() == 40 || self.base_revision.len() == 64)
            || !self
                .base_revision
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
            || self.change_digest.len() != 64
            || !self
                .change_digest
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
            || !valid_git_branch(&self.branch)
        {
            return Err(PolicyError::new(
                PolicyErrorKind::InvalidGitWriteScope,
                "remote Git write scope is invalid or unbounded",
            ));
        }
        Ok(())
    }
}

fn valid_git_branch(value: &str) -> bool {
    !value.starts_with('-')
        && !value.ends_with(['.', '/'])
        && !value.contains("..")
        && !value.contains("@{")
        && !value.contains("//")
        && !value
            .split('/')
            .any(|part| part.is_empty() || part.starts_with('.') || part.ends_with(".lock"))
        && !value.chars().any(|character| {
            character.is_control()
                || character.is_whitespace()
                || matches!(character, '~' | '^' | ':' | '?' | '*' | '[' | '\\' | ']')
        })
}

/// Non-cloneable, in-memory authorization for one exact remote Git operation.
/// Passing it by value makes the grant single-use across provider adapter calls.
#[derive(Debug, PartialEq, Eq)]
pub struct GitWriteAuthorization {
    request: GitWriteRequest,
    expires_at_unix_seconds: u64,
}

impl GitWriteAuthorization {
    #[must_use]
    pub fn matches(&self, request: &GitWriteRequest, now_unix_seconds: u64) -> bool {
        self.expires_at_unix_seconds > now_unix_seconds && self.request == *request
    }

    #[must_use]
    pub fn request(&self) -> &GitWriteRequest {
        &self.request
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizationRequest {
    pub action: ActionKind,
    pub target_path: Option<String>,
    pub patch_bytes: usize,
    pub high_risk_approved: bool,
    pub patch_application_approved: bool,
    pub verification: Option<VerificationCheck>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct AuthorizationDecision {
    step_id: String,
    action: ActionKind,
    target_path: Option<String>,
    verification: Option<VerificationCheck>,
}

impl AuthorizationDecision {
    pub fn step_id(&self) -> &str {
        &self.step_id
    }

    pub fn action(&self) -> ActionKind {
        self.action
    }

    pub fn target_path(&self) -> Option<&str> {
        self.target_path.as_deref()
    }

    pub fn verification(&self) -> Option<VerificationCheck> {
        self.verification
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyErrorKind {
    InvalidPolicy,
    InvalidPath,
    DeniedPath,
    MissingPathScope,
    ActionDisabled,
    ApprovalRequired,
    PatchTooLarge,
    ActionLimitReached,
    VerificationNotDeclared,
    InvalidRequest,
    PrivateSourceDenied,
    SensitiveDataDenied,
    ExternalProcessingDenied,
    TrainingDataUseDenied,
    TrainingDataExportDenied,
    InvalidAuthorizationScope,
    InvalidSourceRevision,
    RemoteGitWritesDisabled,
    RemoteWriteApprovalRequired,
    InvalidGitWriteScope,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyError {
    pub kind: PolicyErrorKind,
    message: String,
}

impl PolicyError {
    fn new(kind: PolicyErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl Display for PolicyError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{:?}: {}", self.kind, self.message)
    }
}

impl Error for PolicyError {}

/// Stateful per-plan authorization budget. Instantiate a new session for each
/// plan execution; persist its policy and counters in a future audit store.
#[derive(Debug)]
pub struct PolicySession {
    policy: Policy,
    actions_by_step: BTreeMap<String, usize>,
}

/// Unforgeable capability returned only by an explicitly permissive policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivateSourceAuthorization {
    repository_uri: String,
}

/// Capability scoped to one repository for local sensitive-data processing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SensitiveLocalProcessingAuthorization {
    repository_uri: String,
}

/// Capability scoped to one named provider for external model processing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalModelProcessingAuthorization {
    provider_id: String,
}

/// Capability scoped to one public source revision and provider for external processing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalSourceAuthorization {
    provider_id: String,
    source_uri: String,
    content_hash: String,
    classification: DataClassification,
}

/// Capability scoped to one dataset for training use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrainingDataUseAuthorization {
    dataset_id: String,
}

/// Capability scoped to one dataset for export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrainingDataExportAuthorization {
    dataset_id: String,
}

fn validate_authorization_scope(value: &str) -> Result<(), PolicyError> {
    if value.trim().is_empty() || value.len() > 1_024 || value.chars().any(char::is_control) {
        return Err(PolicyError::new(
            PolicyErrorKind::InvalidAuthorizationScope,
            "authorization scope is empty or invalid",
        ));
    }
    Ok(())
}

impl PrivateSourceAuthorization {
    #[must_use]
    pub fn authorizes_repository(&self, repository_uri: &str) -> bool {
        self.repository_uri == repository_uri
    }

    #[must_use]
    pub fn repository_uri(&self) -> &str {
        &self.repository_uri
    }
}

impl SensitiveLocalProcessingAuthorization {
    #[must_use]
    pub fn authorizes_repository(&self, repository_uri: &str) -> bool {
        self.repository_uri == repository_uri
    }
}

impl ExternalModelProcessingAuthorization {
    #[must_use]
    pub fn authorizes_provider(&self, provider_id: &str) -> bool {
        self.provider_id == provider_id
    }
}

impl ExternalSourceAuthorization {
    #[must_use]
    pub fn authorizes_source(
        &self,
        provider_id: &str,
        source_uri: &str,
        content_hash: &str,
        classification: DataClassification,
    ) -> bool {
        self.provider_id == provider_id
            && self.source_uri == source_uri
            && self.content_hash == content_hash
            && self.classification == classification
    }
}

impl TrainingDataUseAuthorization {
    #[must_use]
    pub fn authorizes_dataset(&self, dataset_id: &str) -> bool {
        self.dataset_id == dataset_id
    }
}

impl TrainingDataExportAuthorization {
    #[must_use]
    pub fn authorizes_dataset(&self, dataset_id: &str) -> bool {
        self.dataset_id == dataset_id
    }
}

impl Policy {
    /// Issues a capability for reading private repository content.
    ///
    /// Private reads are denied by default and require both repository reads
    /// and the dedicated private-source policy flag to be enabled.
    pub fn authorize_private_repository_read(
        &self,
        repository_uri: &str,
    ) -> Result<PrivateSourceAuthorization, PolicyError> {
        validate_authorization_scope(repository_uri)?;
        if !self.allow_repository_reads || !self.allow_private_repository_reads {
            return Err(PolicyError::new(
                PolicyErrorKind::PrivateSourceDenied,
                "private repository reads are disabled by policy",
            ));
        }

        Ok(PrivateSourceAuthorization {
            repository_uri: repository_uri.to_owned(),
        })
    }

    pub fn authorize_sensitive_local_processing(
        &self,
        repository_uri: &str,
    ) -> Result<SensitiveLocalProcessingAuthorization, PolicyError> {
        validate_authorization_scope(repository_uri)?;
        if !self.allow_sensitive_local_processing {
            return Err(PolicyError::new(
                PolicyErrorKind::SensitiveDataDenied,
                "sensitive local processing is disabled by policy",
            ));
        }
        Ok(SensitiveLocalProcessingAuthorization {
            repository_uri: repository_uri.to_owned(),
        })
    }

    pub fn authorize_external_model_processing(
        &self,
        provider_id: &str,
    ) -> Result<ExternalModelProcessingAuthorization, PolicyError> {
        validate_authorization_scope(provider_id)?;
        if !self.allow_external_model_processing {
            return Err(PolicyError::new(
                PolicyErrorKind::ExternalProcessingDenied,
                "external model processing is disabled by policy",
            ));
        }
        Ok(ExternalModelProcessingAuthorization {
            provider_id: provider_id.to_owned(),
        })
    }

    /// Issues a capability for one exact public source revision and provider.
    ///
    /// The content hash must be the SHA-256 digest of the bytes actually read.
    /// Non-public classifications are denied; separate provider authorization
    /// is still required at the provider adapter boundary.
    pub fn authorize_external_source_processing(
        &self,
        provider_id: &str,
        source_uri: &str,
        content_hash: &str,
        classification: DataClassification,
    ) -> Result<ExternalSourceAuthorization, PolicyError> {
        validate_authorization_scope(provider_id)?;
        validate_authorization_scope(source_uri)?;
        if content_hash.len() != 64 || !content_hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(PolicyError::new(
                PolicyErrorKind::InvalidSourceRevision,
                "source revision must be a 64-character SHA-256 digest",
            ));
        }
        if !self.allow_external_model_processing || classification != DataClassification::Public {
            return Err(PolicyError::new(
                PolicyErrorKind::ExternalProcessingDenied,
                "source revision is not approved for external processing",
            ));
        }
        Ok(ExternalSourceAuthorization {
            provider_id: provider_id.to_owned(),
            source_uri: source_uri.to_owned(),
            content_hash: content_hash.to_ascii_lowercase(),
            classification,
        })
    }

    pub fn authorize_training_data_use(
        &self,
        dataset_id: &str,
    ) -> Result<TrainingDataUseAuthorization, PolicyError> {
        validate_authorization_scope(dataset_id)?;
        if !self.allow_training_data_use {
            return Err(PolicyError::new(
                PolicyErrorKind::TrainingDataUseDenied,
                "training data use is disabled by policy",
            ));
        }
        Ok(TrainingDataUseAuthorization {
            dataset_id: dataset_id.to_owned(),
        })
    }

    pub fn authorize_training_data_export(
        &self,
        dataset_id: &str,
    ) -> Result<TrainingDataExportAuthorization, PolicyError> {
        validate_authorization_scope(dataset_id)?;
        if !self.allow_training_data_export {
            return Err(PolicyError::new(
                PolicyErrorKind::TrainingDataExportDenied,
                "training data export is disabled by policy",
            ));
        }
        Ok(TrainingDataExportAuthorization {
            dataset_id: dataset_id.to_owned(),
        })
    }
}

impl PolicySession {
    /// Issues a short-lived grant for one exact remote Git write.
    ///
    /// This requires a policy opt-in and an explicit operator-approved signal.
    /// The host must derive that signal from authenticated user consent; model
    /// output and provider capabilities cannot set it.
    pub fn authorize_remote_git_write(
        &mut self,
        request: GitWriteRequest,
        operator_approved: bool,
    ) -> Result<GitWriteAuthorization, PolicyError> {
        request.validate()?;
        if !self.policy.allow_remote_git_writes {
            return Err(PolicyError::new(
                PolicyErrorKind::RemoteGitWritesDisabled,
                "remote Git writes are disabled by policy",
            ));
        }
        if !operator_approved {
            return Err(PolicyError::new(
                PolicyErrorKind::RemoteWriteApprovalRequired,
                "remote Git writes require explicit operator approval",
            ));
        }
        let used = self
            .actions_by_step
            .get(&request.task_id)
            .copied()
            .unwrap_or_default();
        if used >= self.policy.max_actions_per_step {
            return Err(PolicyError::new(
                PolicyErrorKind::ActionLimitReached,
                "task remote Git write budget has been exhausted",
            ));
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| {
                PolicyError::new(
                    PolicyErrorKind::InvalidRequest,
                    "system clock is before the Unix epoch",
                )
            })?
            .as_secs();
        let expires_at_unix_seconds = now.checked_add(300).ok_or_else(|| {
            PolicyError::new(
                PolicyErrorKind::InvalidRequest,
                "remote Git authorization expiry overflowed",
            )
        })?;
        self.actions_by_step
            .insert(request.task_id.clone(), used + 1);
        Ok(GitWriteAuthorization {
            request,
            expires_at_unix_seconds,
        })
    }

    /// Issues a provider-scoped external model processing capability.
    pub fn authorize_external_model_processing(
        &self,
        provider_id: &str,
    ) -> Result<ExternalModelProcessingAuthorization, PolicyError> {
        self.policy.authorize_external_model_processing(provider_id)
    }

    /// Issues a provider- and source-revision-scoped external processing capability.
    pub fn authorize_external_source_processing(
        &self,
        provider_id: &str,
        source_uri: &str,
        content_hash: &str,
        classification: DataClassification,
    ) -> Result<ExternalSourceAuthorization, PolicyError> {
        self.policy.authorize_external_source_processing(
            provider_id,
            source_uri,
            content_hash,
            classification,
        )
    }

    pub fn new(policy: Policy) -> Result<Self, PolicyError> {
        if policy.max_patch_bytes == 0
            || policy.max_patch_bytes > HARD_MAX_PATCH_BYTES
            || policy.max_actions_per_step == 0
            || policy.max_actions_per_step > HARD_MAX_ACTIONS_PER_STEP
            || policy.denied_paths.len() > MAX_DENIED_PATHS
        {
            return Err(PolicyError::new(
                PolicyErrorKind::InvalidPolicy,
                "patch, action, or denied-path limits are outside the supported range",
            ));
        }
        for denied_path in &policy.denied_paths {
            normalize_repository_path(denied_path)?;
        }

        Ok(Self {
            policy,
            actions_by_step: BTreeMap::new(),
        })
    }

    /// Authorizes one proposed action and consumes one per-step action slot.
    ///
    /// Callers must still enforce the decision in a separate isolated worker.
    pub fn authorize(
        &mut self,
        step: &PlanStep,
        request: &AuthorizationRequest,
    ) -> Result<AuthorizationDecision, PolicyError> {
        let used = self
            .actions_by_step
            .get(&step.id)
            .copied()
            .unwrap_or_default();
        if used >= self.policy.max_actions_per_step {
            return Err(PolicyError::new(
                PolicyErrorKind::ActionLimitReached,
                "step action budget has been exhausted",
            ));
        }

        match request.action {
            ActionKind::ReadFile if !self.policy.allow_repository_reads => {
                return Err(PolicyError::new(
                    PolicyErrorKind::ActionDisabled,
                    "repository reads are disabled by policy",
                ));
            }
            ActionKind::ProposePatch if !self.policy.allow_patch_proposals => {
                return Err(PolicyError::new(
                    PolicyErrorKind::ActionDisabled,
                    "patch proposals are disabled by policy",
                ));
            }
            ActionKind::ApplyPatch if !self.policy.allow_patch_application => {
                return Err(PolicyError::new(
                    PolicyErrorKind::ActionDisabled,
                    "patch application is disabled by policy",
                ));
            }
            ActionKind::RunVerification if !self.policy.allow_verification => {
                return Err(PolicyError::new(
                    PolicyErrorKind::ActionDisabled,
                    "verification is disabled by policy",
                ));
            }
            _ => {}
        }

        if self.policy.require_high_risk_approval
            && step.risk == RiskLevel::High
            && !request.high_risk_approved
        {
            return Err(PolicyError::new(
                PolicyErrorKind::ApprovalRequired,
                "high-risk step requires explicit approval",
            ));
        }

        if request.action == ActionKind::ApplyPatch && !request.patch_application_approved {
            return Err(PolicyError::new(
                PolicyErrorKind::ApprovalRequired,
                "patch application requires a separate explicit approval",
            ));
        }

        let target_path = match request.action {
            ActionKind::ReadFile | ActionKind::ProposePatch | ActionKind::ApplyPatch => {
                let target = request.target_path.as_deref().ok_or_else(|| {
                    PolicyError::new(
                        PolicyErrorKind::InvalidRequest,
                        "file actions require a target path",
                    )
                })?;
                let normalized = normalize_repository_path(target)?;
                self.ensure_not_denied(&normalized)?;
                self.ensure_in_scope(step, &normalized)?;
                Some(normalized)
            }
            ActionKind::RunVerification => {
                if request.target_path.is_some() || request.patch_bytes != 0 {
                    return Err(PolicyError::new(
                        PolicyErrorKind::InvalidRequest,
                        "verification requests cannot include a path or patch payload",
                    ));
                }
                let check = request.verification.ok_or_else(|| {
                    PolicyError::new(
                        PolicyErrorKind::InvalidRequest,
                        "verification requests require a typed check",
                    )
                })?;
                if !step.verification.contains(&check) {
                    return Err(PolicyError::new(
                        PolicyErrorKind::VerificationNotDeclared,
                        "verification check is not declared by the plan step",
                    ));
                }
                None
            }
        };

        match request.action {
            ActionKind::ReadFile if !self.policy.allow_repository_reads => {
                return Err(PolicyError::new(
                    PolicyErrorKind::ActionDisabled,
                    "repository reads are disabled by policy",
                ));
            }
            ActionKind::ProposePatch if !self.policy.allow_patch_proposals => {
                return Err(PolicyError::new(
                    PolicyErrorKind::ActionDisabled,
                    "patch proposals are disabled by policy",
                ));
            }
            ActionKind::ApplyPatch if !self.policy.allow_patch_application => {
                return Err(PolicyError::new(
                    PolicyErrorKind::ActionDisabled,
                    "patch application is disabled by policy",
                ));
            }
            ActionKind::RunVerification if !self.policy.allow_verification => {
                return Err(PolicyError::new(
                    PolicyErrorKind::ActionDisabled,
                    "verification is disabled by policy",
                ));
            }
            _ => {}
        }

        if matches!(
            request.action,
            ActionKind::ProposePatch | ActionKind::ApplyPatch
        ) {
            if request.patch_bytes == 0 || request.patch_bytes > self.policy.max_patch_bytes {
                return Err(PolicyError::new(
                    PolicyErrorKind::PatchTooLarge,
                    "patch size is empty or exceeds the configured limit",
                ));
            }
        } else if request.patch_bytes != 0 {
            return Err(PolicyError::new(
                PolicyErrorKind::InvalidRequest,
                "non-patch actions cannot include patch bytes",
            ));
        }

        *self.actions_by_step.entry(step.id.clone()).or_default() += 1;
        Ok(AuthorizationDecision {
            step_id: step.id.clone(),
            action: request.action,
            target_path,
            verification: request.verification,
        })
    }

    pub fn actions_used(&self, step_id: &str) -> usize {
        self.actions_by_step
            .get(step_id)
            .copied()
            .unwrap_or_default()
    }

    fn ensure_not_denied(&self, target: &str) -> Result<(), PolicyError> {
        if is_intrinsically_denied(target)
            || self.policy.denied_paths.iter().any(|denied| {
                normalize_repository_path(denied)
                    .is_ok_and(|prefix| path_matches(&prefix, target, true))
            })
        {
            return Err(PolicyError::new(
                PolicyErrorKind::DeniedPath,
                "target path is denied by policy",
            ));
        }
        Ok(())
    }

    fn ensure_in_scope(&self, step: &PlanStep, target: &str) -> Result<(), PolicyError> {
        if step.path_scopes.iter().any(|scope| {
            normalize_repository_path(&scope.path)
                .is_ok_and(|prefix| path_matches(&prefix, target, scope.include_descendants))
        }) {
            return Ok(());
        }

        Err(PolicyError::new(
            PolicyErrorKind::MissingPathScope,
            "target path is outside the step's declared path scopes",
        ))
    }
}

fn normalize_repository_path(value: &str) -> Result<String, PolicyError> {
    let path = Path::new(value);
    if value.trim().is_empty()
        || value.len() > MAX_REPOSITORY_PATH_BYTES
        || value
            .chars()
            .any(|character| matches!(character, '*' | '?' | '[' | ']'))
        || value.contains('\\')
        || value.contains(':')
        || value.contains('\0')
        || path.is_absolute()
    {
        return Err(PolicyError::new(
            PolicyErrorKind::InvalidPath,
            "path must be a non-empty repository-relative path",
        ));
    }

    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            _ => {
                return Err(PolicyError::new(
                    PolicyErrorKind::InvalidPath,
                    "path cannot contain current, parent, root, or prefix components",
                ));
            }
        }
    }
    if parts.is_empty() {
        return Err(PolicyError::new(
            PolicyErrorKind::InvalidPath,
            "repository root is not a valid file target",
        ));
    }
    Ok(parts.join("/"))
}

fn path_matches(scope: &str, target: &str, descendants: bool) -> bool {
    if scope == target {
        return true;
    }
    descendants
        && target
            .strip_prefix(scope)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

fn is_intrinsically_denied(path: &str) -> bool {
    path.split('/').any(|component| {
        let component = component.to_ascii_lowercase();
        component == ".git"
            || component == ".danai"
            || component == "target"
            || component.starts_with(".env")
            || component == ".ssh"
            || component == ".aws"
            || component == ".kube"
            || component == "id_rsa"
            || component == "id_ed25519"
            || component.ends_with(".pem")
            || component.ends_with(".key")
            || component.contains("credential")
            || component.contains("secret")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use danai_planner::{PathScope, PlanStep};

    fn step(risk: RiskLevel) -> PlanStep {
        PlanStep {
            id: "edit-core".to_owned(),
            title: "Edit core".to_owned(),
            description: "Make a scoped change.".to_owned(),
            dependencies: Vec::new(),
            path_scopes: vec![PathScope {
                path: "crates/danai-core".to_owned(),
                include_descendants: true,
            }],
            verification: vec![VerificationCheck::CargoFmt, VerificationCheck::CargoTest],
            risk,
        }
    }

    fn request(action: ActionKind, path: Option<&str>) -> AuthorizationRequest {
        AuthorizationRequest {
            action,
            target_path: path.map(str::to_owned),
            patch_bytes: if matches!(action, ActionKind::ProposePatch | ActionKind::ApplyPatch) {
                128
            } else {
                0
            },
            high_risk_approved: false,
            patch_application_approved: false,
            verification: None,
        }
    }

    #[test]
    fn private_repository_authorization_is_disabled_by_default() {
        assert_eq!(
            Policy::default()
                .authorize_private_repository_read("repo://owner/project")
                .expect_err("private reads are disabled")
                .kind,
            PolicyErrorKind::PrivateSourceDenied
        );

        let policy = Policy {
            allow_private_repository_reads: true,
            ..Policy::default()
        };
        let authorization = policy
            .authorize_private_repository_read("repo://owner/project")
            .expect("private read is authorized");
        assert!(authorization.authorizes_repository("repo://owner/project"));
        assert!(!authorization.authorizes_repository("repo://other/project"));

        let reads_disabled = Policy {
            allow_repository_reads: false,
            allow_private_repository_reads: true,
            ..Policy::default()
        };
        assert_eq!(
            reads_disabled
                .authorize_private_repository_read("repo://owner/project")
                .expect_err("repository reads are disabled")
                .kind,
            PolicyErrorKind::PrivateSourceDenied
        );
    }

    #[test]
    fn policy_session_source_authorization_is_default_denied_and_scope_bound() {
        let denied = PolicySession::new(Policy::default()).expect("policy");
        assert_eq!(
            denied
                .authorize_external_source_processing(
                    "openai",
                    "repo://local/project/src/lib.rs",
                    &"a".repeat(64),
                    DataClassification::Public,
                )
                .expect_err("external source authorization is disabled")
                .kind,
            PolicyErrorKind::ExternalProcessingDenied
        );

        let allowed = PolicySession::new(Policy {
            allow_external_model_processing: true,
            ..Policy::default()
        })
        .expect("permissive policy");
        let authorization = allowed
            .authorize_external_source_processing(
                "openai",
                "repo://local/project/src/lib.rs",
                &"a".repeat(64),
                DataClassification::Public,
            )
            .expect("source authorization");
        assert!(authorization.authorizes_source(
            "openai",
            "repo://local/project/src/lib.rs",
            &"a".repeat(64),
            DataClassification::Public,
        ));
    }

    #[test]
    fn privacy_capabilities_are_default_denied_and_scope_bound() {
        let defaults = Policy::default();
        assert_eq!(
            defaults
                .authorize_sensitive_local_processing("repo://owner/project")
                .expect_err("sensitive processing is disabled")
                .kind,
            PolicyErrorKind::SensitiveDataDenied
        );
        assert_eq!(
            defaults
                .authorize_external_model_processing("openai")
                .expect_err("external processing is disabled")
                .kind,
            PolicyErrorKind::ExternalProcessingDenied
        );
        assert_eq!(
            defaults
                .authorize_training_data_use("dataset-1")
                .expect_err("training use is disabled")
                .kind,
            PolicyErrorKind::TrainingDataUseDenied
        );
        assert_eq!(
            defaults
                .authorize_training_data_export("dataset-1")
                .expect_err("training export is disabled")
                .kind,
            PolicyErrorKind::TrainingDataExportDenied
        );

        let policy = Policy {
            allow_sensitive_local_processing: true,
            allow_external_model_processing: true,
            allow_training_data_use: true,
            allow_training_data_export: true,
            ..Policy::default()
        };
        let sensitive = policy
            .authorize_sensitive_local_processing("repo://owner/project")
            .expect("sensitive local processing");
        assert!(sensitive.authorizes_repository("repo://owner/project"));
        assert!(!sensitive.authorizes_repository("repo://other/project"));

        let external = policy
            .authorize_external_model_processing("openai")
            .expect("external model processing");
        assert!(external.authorizes_provider("openai"));
        assert!(!external.authorizes_provider("other-provider"));

        let training = policy
            .authorize_training_data_use("dataset-1")
            .expect("training data use");
        assert!(training.authorizes_dataset("dataset-1"));
        assert!(!training.authorizes_dataset("dataset-2"));

        let export = policy
            .authorize_training_data_export("dataset-1")
            .expect("training data export");
        assert!(export.authorizes_dataset("dataset-1"));
        assert!(!export.authorizes_dataset("dataset-2"));
    }

    #[test]
    fn external_source_authorization_is_public_provider_and_revision_bound() {
        let policy = Policy {
            allow_external_model_processing: true,
            ..Policy::default()
        };
        let hash = "a".repeat(64);
        let authorization = policy
            .authorize_external_source_processing(
                "openai",
                "repo://owner/project/src/lib.rs",
                &hash,
                DataClassification::Public,
            )
            .expect("public source revision is authorized");

        assert!(authorization.authorizes_source(
            "openai",
            "repo://owner/project/src/lib.rs",
            &hash,
            DataClassification::Public,
        ));
        assert!(!authorization.authorizes_source(
            "openai",
            "repo://owner/project/src/lib.rs",
            &"b".repeat(64),
            DataClassification::Public,
        ));
        assert!(!authorization.authorizes_source(
            "other-provider",
            "repo://owner/project/src/lib.rs",
            &hash,
            DataClassification::Public,
        ));
        assert!(!authorization.authorizes_source(
            "openai",
            "repo://owner/project/src/other.rs",
            &hash,
            DataClassification::Public,
        ));
        assert!(!authorization.authorizes_source(
            "openai",
            "repo://owner/project/src/lib.rs",
            &hash,
            DataClassification::Private,
        ));
    }

    #[test]
    fn external_source_authorization_denies_unknown_and_invalid_hashes() {
        let policy = Policy {
            allow_external_model_processing: true,
            ..Policy::default()
        };
        assert_eq!(
            policy
                .authorize_external_source_processing(
                    "openai",
                    "repo://owner/project/src/lib.rs",
                    &"a".repeat(64),
                    DataClassification::Unknown,
                )
                .expect_err("unknown classification is denied")
                .kind,
            PolicyErrorKind::ExternalProcessingDenied
        );
        assert_eq!(
            policy
                .authorize_external_source_processing(
                    "openai",
                    "repo://owner/project/src/lib.rs",
                    "not-a-hash",
                    DataClassification::Public,
                )
                .expect_err("invalid source revision")
                .kind,
            PolicyErrorKind::InvalidSourceRevision
        );
        assert_eq!(
            Policy::default()
                .authorize_external_source_processing(
                    "openai",
                    "repo://owner/project/src/lib.rs",
                    &"a".repeat(64),
                    DataClassification::Public,
                )
                .expect_err("external processing is disabled")
                .kind,
            PolicyErrorKind::ExternalProcessingDenied
        );
    }

    #[test]
    fn privacy_capabilities_reject_invalid_scopes() {
        let policy = Policy {
            allow_private_repository_reads: true,
            allow_external_model_processing: true,
            ..Policy::default()
        };
        assert_eq!(
            policy
                .authorize_private_repository_read("repo://owner/\nproject")
                .expect_err("invalid repository scope")
                .kind,
            PolicyErrorKind::InvalidAuthorizationScope
        );
        assert_eq!(
            policy
                .authorize_external_model_processing(" ")
                .expect_err("empty provider scope")
                .kind,
            PolicyErrorKind::InvalidAuthorizationScope
        );
    }

    #[test]
    fn allows_scoped_read_and_patch_proposal_but_not_application_by_default() {
        let mut session = PolicySession::new(Policy::default()).expect("valid policy");
        let read = request(ActionKind::ReadFile, Some("crates/danai-core/src/lib.rs"));
        assert_eq!(
            session
                .authorize(&step(RiskLevel::Low), &read)
                .expect("read")
                .target_path
                .as_deref(),
            Some("crates/danai-core/src/lib.rs")
        );

        let proposal = request(
            ActionKind::ProposePatch,
            Some("crates/danai-core/src/lib.rs"),
        );
        assert!(session.authorize(&step(RiskLevel::Low), &proposal).is_ok());

        let apply = request(ActionKind::ApplyPatch, Some("crates/danai-core/src/lib.rs"));
        assert_eq!(
            session
                .authorize(&step(RiskLevel::Low), &apply)
                .expect_err("apply disabled")
                .kind,
            PolicyErrorKind::ActionDisabled
        );
    }

    #[test]
    fn rejects_paths_outside_scope_and_prefix_confusion() {
        let mut session = PolicySession::new(Policy::default()).expect("valid policy");
        for path in [
            "crates/danai-core2/src/lib.rs",
            "../danai-core/src/lib.rs",
            "/etc/passwd",
        ] {
            let req = request(ActionKind::ReadFile, Some(path));
            assert!(session.authorize(&step(RiskLevel::Low), &req).is_err());
        }
    }

    #[test]
    fn denies_secrets_and_repository_metadata() {
        let mut session = PolicySession::new(Policy::default()).expect("valid policy");
        for path in [
            "crates/danai-core/.env",
            "crates/danai-core/.env.production",
            "crates/danai-core/private.pem",
            "crates/danai-core/.git/config",
            "crates/danai-core/api_secret.rs",
        ] {
            let req = request(ActionKind::ReadFile, Some(path));
            assert_eq!(
                session
                    .authorize(&step(RiskLevel::Low), &req)
                    .expect_err("denied path")
                    .kind,
                PolicyErrorKind::DeniedPath
            );
        }
    }

    #[test]
    fn patch_application_requires_separate_explicit_approval() {
        let policy = Policy {
            allow_patch_application: true,
            ..Policy::default()
        };
        let mut session = PolicySession::new(policy).expect("valid policy");
        let req = request(ActionKind::ApplyPatch, Some("crates/danai-core/src/lib.rs"));
        assert_eq!(
            session
                .authorize(&step(RiskLevel::Low), &req)
                .expect_err("approval required")
                .kind,
            PolicyErrorKind::ApprovalRequired
        );

        let approved = AuthorizationRequest {
            patch_application_approved: true,
            ..req
        };
        assert!(session.authorize(&step(RiskLevel::Low), &approved).is_ok());
    }

    #[test]
    fn requires_approval_for_high_risk_actions() {
        let mut session = PolicySession::new(Policy::default()).expect("valid policy");
        let req = request(
            ActionKind::ProposePatch,
            Some("crates/danai-core/src/lib.rs"),
        );
        assert_eq!(
            session
                .authorize(&step(RiskLevel::High), &req)
                .expect_err("approval required")
                .kind,
            PolicyErrorKind::ApprovalRequired
        );

        let approved = AuthorizationRequest {
            high_risk_approved: true,
            ..req
        };
        assert!(session.authorize(&step(RiskLevel::High), &approved).is_ok());
    }

    #[test]
    fn enforces_patch_size_and_per_step_action_budget() {
        let policy = Policy {
            max_patch_bytes: 64,
            max_actions_per_step: 1,
            ..Policy::default()
        };
        let mut session = PolicySession::new(policy).expect("valid policy");
        let oversized = request(
            ActionKind::ProposePatch,
            Some("crates/danai-core/src/lib.rs"),
        );
        assert_eq!(
            session
                .authorize(&step(RiskLevel::Low), &oversized)
                .expect_err("patch too large")
                .kind,
            PolicyErrorKind::PatchTooLarge
        );
        assert_eq!(session.actions_used("edit-core"), 0);

        let read = request(ActionKind::ReadFile, Some("crates/danai-core/src/lib.rs"));
        session
            .authorize(&step(RiskLevel::Low), &read)
            .expect("first action");
        assert_eq!(
            session
                .authorize(&step(RiskLevel::Low), &read)
                .expect_err("budget exhausted")
                .kind,
            PolicyErrorKind::ActionLimitReached
        );
    }

    #[test]
    fn verification_must_be_declared_and_typed() {
        let mut session = PolicySession::new(Policy::default()).expect("valid policy");
        let req = AuthorizationRequest {
            action: ActionKind::RunVerification,
            target_path: None,
            patch_bytes: 0,
            high_risk_approved: false,
            patch_application_approved: false,
            verification: Some(VerificationCheck::CargoClippy),
        };
        assert_eq!(
            session
                .authorize(&step(RiskLevel::Low), &req)
                .expect_err("not declared")
                .kind,
            PolicyErrorKind::VerificationNotDeclared
        );
        let allowed = AuthorizationRequest {
            verification: Some(VerificationCheck::CargoTest),
            ..req
        };
        assert!(session.authorize(&step(RiskLevel::Low), &allowed).is_ok());
    }

    #[test]
    fn rejects_invalid_policy_and_denied_path_configuration() {
        let invalid = Policy {
            max_actions_per_step: 0,
            ..Policy::default()
        };
        assert_eq!(
            PolicySession::new(invalid).expect_err("invalid").kind,
            PolicyErrorKind::InvalidPolicy
        );

        let invalid = Policy {
            denied_paths: vec!["../outside".to_owned()],
            ..Policy::default()
        };
        assert_eq!(
            PolicySession::new(invalid).expect_err("invalid path").kind,
            PolicyErrorKind::InvalidPath
        );

        let invalid = Policy {
            max_patch_bytes: HARD_MAX_PATCH_BYTES + 1,
            ..Policy::default()
        };
        assert_eq!(
            PolicySession::new(invalid)
                .expect_err("unbounded patch limit")
                .kind,
            PolicyErrorKind::InvalidPolicy
        );
    }

    #[test]
    fn remote_git_writes_require_policy_opt_in_and_operator_approval() {
        let request = GitWriteRequest {
            provider_id: "github".to_owned(),
            account_id: "account-1".to_owned(),
            repository_id: "repo-1".to_owned(),
            task_id: "task-1".to_owned(),
            action: GitWriteAction::CreateBranch,
            base_revision: "a".repeat(40),
            branch: "feature/integration".to_owned(),
            change_digest: "b".repeat(64),
        };

        let mut default_session =
            PolicySession::new(Policy::default()).expect("valid default policy");
        assert_eq!(
            default_session
                .authorize_remote_git_write(request.clone(), true)
                .expect_err("default policy denies remote writes")
                .kind,
            PolicyErrorKind::RemoteGitWritesDisabled
        );

        let mut enabled_session = PolicySession::new(Policy {
            allow_remote_git_writes: true,
            ..Policy::default()
        })
        .expect("valid enabled policy");
        assert_eq!(
            enabled_session
                .authorize_remote_git_write(request.clone(), false)
                .expect_err("operator approval is required")
                .kind,
            PolicyErrorKind::RemoteWriteApprovalRequired
        );

        let grant = enabled_session
            .authorize_remote_git_write(request.clone(), true)
            .expect("approved exact-scope grant");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time")
            .as_secs();
        assert!(grant.matches(&request, now));

        let wrong_repository = GitWriteRequest {
            repository_id: "other-repository".to_owned(),
            ..request.clone()
        };
        assert!(!grant.matches(&wrong_repository, now));
        assert!(!grant.matches(&request, now + 301));
    }

    #[test]
    fn remote_git_write_grants_reject_invalid_scope_and_consume_budget() {
        let policy = Policy {
            allow_remote_git_writes: true,
            max_actions_per_step: 1,
            ..Policy::default()
        };
        let mut session = PolicySession::new(policy).expect("valid policy");
        let invalid = GitWriteRequest {
            provider_id: "github".to_owned(),
            account_id: "account-1".to_owned(),
            repository_id: "repo-1".to_owned(),
            task_id: "task-1".to_owned(),
            action: GitWriteAction::CreateCommit,
            base_revision: "not-a-revision".to_owned(),
            branch: "feature/integration".to_owned(),
            change_digest: "b".repeat(64),
        };
        assert_eq!(
            session
                .authorize_remote_git_write(invalid, true)
                .expect_err("invalid revision")
                .kind,
            PolicyErrorKind::InvalidGitWriteScope
        );

        let valid = GitWriteRequest {
            provider_id: "github".to_owned(),
            account_id: "account-1".to_owned(),
            repository_id: "repo-1".to_owned(),
            task_id: "task-1".to_owned(),
            action: GitWriteAction::CreateBranch,
            base_revision: "a".repeat(40),
            branch: "feature/integration".to_owned(),
            change_digest: "b".repeat(64),
        };
        session
            .authorize_remote_git_write(valid.clone(), true)
            .expect("first write grant");
        assert_eq!(
            session
                .authorize_remote_git_write(valid, true)
                .expect_err("action budget exhausted")
                .kind,
            PolicyErrorKind::ActionLimitReached
        );
    }
}
