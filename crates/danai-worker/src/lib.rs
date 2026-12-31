//! Linux sandboxed execution for typed Cargo verification only.
//!
//! The worker accepts no arbitrary shell commands. It requires an explicit
//! policy decision, mounts the repository read-only, disables networking,
//! uses offline Cargo caches, and never falls back to an unsandboxed process.

#![forbid(unsafe_code)]

use danai_audit::{AuditEvent, AuditEventKind, AuditLog, AuditOutcome};
use danai_core::{
    DiagnosticEvidence, DiagnosticEvidenceKind, DiagnosticFact, DiagnosticReport,
    DiagnosticReportError, TaskId,
};
use danai_planner::VerificationCheck;
use sha2::{Digest, Sha256};
use danai_policy::{ActionKind, AuthorizationDecision};
use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::fmt::{Display, Formatter};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(600);
pub const MAX_TIMEOUT: Duration = Duration::from_secs(900);
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 256 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
const MAX_CPU_SECONDS: u64 = 300;
const MAX_ADDRESS_SPACE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_PROCESSES: u64 = 512;
const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_OPEN_FILES: u64 = 256;
const MAX_TMPFS_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// Trusted host paths required to construct the isolated environment.
/// The toolchain root must contain bin/cargo, bin/rustc, and bin/rustfmt.
/// No host HOME, Cargo config, credentials, or environment is copied.
#[derive(Debug, Clone)]
pub struct SandboxConfig {
    pub bubblewrap_path: PathBuf,
    pub prlimit_path: PathBuf,
    pub toolchain_root: PathBuf,
    pub cargo_registry: Option<PathBuf>,
    pub cargo_git: Option<PathBuf>,
    pub timeout: Duration,
    pub max_output_bytes: usize,
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            bubblewrap_path: PathBuf::from("/usr/bin/bwrap"),
            prlimit_path: PathBuf::from("/usr/bin/prlimit"),
            toolchain_root: PathBuf::from("/opt/rust-toolchain"),
            cargo_registry: None,
            cargo_git: None,
            timeout: DEFAULT_TIMEOUT,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerErrorKind {
    UnsupportedPlatform,
    InvalidConfiguration,
    Unauthorized,
    InvalidRepository,
    SpawnFailed,
    WaitFailed,
    OutputCaptureFailed,
    AuditLog,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerError {
    pub kind: WorkerErrorKind,
    message: String,
}

impl WorkerError {
    fn new(kind: WorkerErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl Display for WorkerError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{:?}: {}", self.kind, self.message)
    }
}

impl Error for WorkerError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationResult {
    pub check: VerificationCheck,
    pub success: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub elapsed: Duration,
    pub stdout: String,
    pub stderr: String,
    pub output_truncated: bool,
}

/// Converts one bounded worker result into a provenance-linked diagnostic report.
///
/// The caller supplies the immutable repository revision and a stable evidence
/// locator. Raw worker output is never copied into the report; only its digest
/// and structured outcome facts are retained.
pub fn diagnostic_report_from_verification(
    task_id: TaskId,
    repository_revision: impl Into<String>,
    created_at_unix_ms: u64,
    evidence_locator: impl Into<String>,
    result: &VerificationResult,
) -> Result<DiagnosticReport, DiagnosticReportError> {
    let mut evidence_bytes = Vec::with_capacity(result.stdout.len() + result.stderr.len() + 1);
    evidence_bytes.extend_from_slice(result.stdout.as_bytes());
    evidence_bytes.push(0);
    evidence_bytes.extend_from_slice(result.stderr.as_bytes());
    let digest = format!("{:x}", Sha256::digest(&evidence_bytes));

    let evidence_kind = match result.check {
        VerificationCheck::CargoTest => DiagnosticEvidenceKind::TestResult,
        VerificationCheck::CargoFmt
        | VerificationCheck::CargoCheck
        | VerificationCheck::CargoClippy => DiagnosticEvidenceKind::BuildDiagnostic,
    };
    let check_name = match result.check {
        VerificationCheck::CargoFmt => "cargo fmt",
        VerificationCheck::CargoCheck => "cargo check",
        VerificationCheck::CargoClippy => "cargo clippy",
        VerificationCheck::CargoTest => "cargo test",
    };
    let outcome = if result.success { "succeeded" } else { "failed" };
    let mut observed_facts = vec![
        DiagnosticFact {
            statement: format!("{check_name} verification {outcome}."),
            evidence_indices: vec![0],
        },
        DiagnosticFact {
            statement: format!(
                "Verification process exit code: {}; timed out: {}.",
                result
                    .exit_code
                    .map_or_else(|| "unavailable".to_owned(), |code| code.to_string()),
                result.timed_out
            ),
            evidence_indices: vec![0],
        },
    ];
    if result.output_truncated {
        observed_facts.push(DiagnosticFact {
            statement: "Captured verification output was truncated by the worker limit.".to_owned(),
            evidence_indices: vec![0],
        });
    }

    let repository_revision = repository_revision.into();
    let report = DiagnosticReport {
        schema_version: danai_core::DIAGNOSTIC_SCHEMA_VERSION,
        task_id,
        repository_revision: repository_revision.clone(),
        created_at_unix_ms,
        evidence: vec![DiagnosticEvidence {
            kind: evidence_kind,
            locator: evidence_locator.into(),
            repository_revision,
            sha256: digest,
        }],
        observed_facts,
        hypotheses: Vec::new(),
        remediation_steps: if result.success {
            Vec::new()
        } else {
            vec![
                "Inspect the referenced bounded verification output before assigning a root cause."
                    .to_owned(),
            ]
        },
        limitations: vec![
            "This report records the typed verification outcome and does not infer a root cause."
                .to_owned(),
        ],
    };
    report.validate()?;
    Ok(report)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxCommandSpec {
    pub program: PathBuf,
    pub arguments: Vec<OsString>,
}

pub struct VerificationWorker {
    config: SandboxConfig,
}

impl VerificationWorker {
    pub fn new(config: SandboxConfig) -> Result<Self, WorkerError> {
        validate_config(&config)?;
        Ok(Self { config })
    }

    /// Executes a policy-authorized check and records its outcome in the audit log.
    pub fn run_verification_audited(
        &self,
        repository_root: impl AsRef<Path>,
        authorization: AuthorizationDecision,
        audit: &AuditLog,
    ) -> Result<VerificationResult, WorkerError> {
        let step_id = authorization.step_id().to_owned();
        let started = Instant::now();
        let result = self.run_verification(repository_root, authorization);
        let (outcome, output_bytes, duration) = match &result {
            Ok(result) => (
                if result.success {
                    AuditOutcome::Succeeded
                } else {
                    AuditOutcome::Failed
                },
                result.stdout.len().saturating_add(result.stderr.len()),
                result.elapsed,
            ),
            Err(_) => (AuditOutcome::Failed, 0, started.elapsed()),
        };
        let event = AuditEvent {
            kind: if result.is_ok() {
                AuditEventKind::VerificationCompleted
            } else {
                AuditEventKind::RuntimeFailed
            },
            outcome,
            step_id: Some(step_id),
            resource_path: None,
            input_bytes: 0,
            output_bytes: u64::try_from(output_bytes).unwrap_or(u64::MAX),
            duration_ms: u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
        };
        audit
            .append(event)
            .map_err(|error| WorkerError::new(WorkerErrorKind::AuditLog, error.to_string()))?;
        result
    }

    /// Executes only the typed check represented by a successful policy decision.
    pub fn run_verification(
        &self,
        repository_root: impl AsRef<Path>,
        authorization: AuthorizationDecision,
    ) -> Result<VerificationResult, WorkerError> {
        if !cfg!(target_os = "linux") {
            return Err(WorkerError::new(
                WorkerErrorKind::UnsupportedPlatform,
                "bubblewrap verification workers are supported on Linux only",
            ));
        }
        let check = authorized_check(&authorization)?;

        let repository_root = repository_root.as_ref().canonicalize().map_err(|error| {
            WorkerError::new(WorkerErrorKind::InvalidRepository, error.to_string())
        })?;
        if !repository_root.is_dir() {
            return Err(WorkerError::new(
                WorkerErrorKind::InvalidRepository,
                "repository root is not a directory",
            ));
        }

        let spec = build_command_spec(&self.config, &repository_root, check)?;
        let started = Instant::now();
        let mut child = Command::new(&spec.program)
            .args(&spec.arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env_clear()
            .spawn()
            .map_err(|error| WorkerError::new(WorkerErrorKind::SpawnFailed, error.to_string()))?;

        let stdout = child.stdout.take().ok_or_else(|| {
            WorkerError::new(
                WorkerErrorKind::OutputCaptureFailed,
                "stdout pipe unavailable",
            )
        })?;
        let stderr = child.stderr.take().ok_or_else(|| {
            WorkerError::new(
                WorkerErrorKind::OutputCaptureFailed,
                "stderr pipe unavailable",
            )
        })?;
        let stdout_reader = capture_output(stdout, self.config.max_output_bytes);
        let stderr_reader = capture_output(stderr, self.config.max_output_bytes);

        let (status, timed_out) = wait_bounded(&mut child, self.config.timeout)?;
        let stdout = join_capture(stdout_reader)?;
        let stderr = join_capture(stderr_reader)?;

        Ok(VerificationResult {
            check,
            success: status.success() && !timed_out,
            exit_code: status.code(),
            timed_out,
            elapsed: started.elapsed(),
            stdout: String::from_utf8_lossy(&stdout.bytes).into_owned(),
            stderr: String::from_utf8_lossy(&stderr.bytes).into_owned(),
            output_truncated: stdout.truncated || stderr.truncated,
        })
    }
}

fn authorized_check(
    authorization: &AuthorizationDecision,
) -> Result<VerificationCheck, WorkerError> {
    if authorization.action() != ActionKind::RunVerification
        || authorization.target_path().is_some()
    {
        return Err(WorkerError::new(
            WorkerErrorKind::Unauthorized,
            "worker requires a path-free RunVerification authorization",
        ));
    }
    authorization.verification().ok_or_else(|| {
        WorkerError::new(
            WorkerErrorKind::Unauthorized,
            "authorization does not contain a typed verification check",
        )
    })
}

fn validate_config(config: &SandboxConfig) -> Result<(), WorkerError> {
    if !cfg!(target_os = "linux") {
        return Err(WorkerError::new(
            WorkerErrorKind::UnsupportedPlatform,
            "bubblewrap verification workers are supported on Linux only",
        ));
    }
    if config.timeout.is_zero()
        || config.timeout > MAX_TIMEOUT
        || config.max_output_bytes == 0
        || config.max_output_bytes > MAX_OUTPUT_BYTES
    {
        return Err(WorkerError::new(
            WorkerErrorKind::InvalidConfiguration,
            "timeout or output capture limit is outside the supported range",
        ));
    }
    for (name, path) in [
        ("bubblewrap", &config.bubblewrap_path),
        ("prlimit", &config.prlimit_path),
    ] {
        if !path.is_absolute() || !path.is_file() {
            return Err(WorkerError::new(
                WorkerErrorKind::InvalidConfiguration,
                format!("{name} must be an existing absolute executable path"),
            ));
        }
    }
    if !config.toolchain_root.is_absolute()
        || !config.toolchain_root.is_dir()
        || !config.toolchain_root.join("bin/cargo").is_file()
        || !config.toolchain_root.join("bin/rustc").is_file()
        || !config.toolchain_root.join("bin/rustfmt").is_file()
        || !config.toolchain_root.join("bin/rustdoc").is_file()
        || !config.toolchain_root.join("bin/cargo-fmt").is_file()
        || !config.toolchain_root.join("bin/cargo-clippy").is_file()
    {
        return Err(WorkerError::new(
            WorkerErrorKind::InvalidConfiguration,
            "toolchain_root must contain cargo, rustc, rustfmt, rustdoc, cargo-fmt, and cargo-clippy",
        ));
    }
    for (name, path) in [
        ("Cargo registry cache", config.cargo_registry.as_ref()),
        ("Cargo git cache", config.cargo_git.as_ref()),
    ] {
        if let Some(path) = path {
            if !path.is_absolute() || !path.is_dir() {
                return Err(WorkerError::new(
                    WorkerErrorKind::InvalidConfiguration,
                    format!("{name} must be an existing absolute directory"),
                ));
            }
        }
    }
    Ok(())
}

fn build_command_spec(
    config: &SandboxConfig,
    repository_root: &Path,
    check: VerificationCheck,
) -> Result<SandboxCommandSpec, WorkerError> {
    let mut bwrap = vec![
        arg("--die-with-parent"),
        arg("--new-session"),
        arg("--unshare-all"),
        arg("--clearenv"),
        arg("--ro-bind"),
        arg("/usr"),
        arg("/usr"),
        arg("--symlink"),
        arg("usr/bin"),
        arg("/bin"),
        arg("--ro-bind"),
        arg("/lib"),
        arg("/lib"),
    ];
    if Path::new("/lib64").exists() {
        bwrap.extend([arg("--ro-bind"), arg("/lib64"), arg("/lib64")]);
    }
    bwrap.extend([arg("--dir"), arg("/etc")]);
    if Path::new("/etc/ld.so.cache").is_file() {
        bwrap.extend([
            arg("--ro-bind"),
            arg("/etc/ld.so.cache"),
            arg("/etc/ld.so.cache"),
        ]);
    }
    if Path::new("/etc/alternatives").is_dir() {
        bwrap.extend([
            arg("--ro-bind"),
            arg("/etc/alternatives"),
            arg("/etc/alternatives"),
        ]);
    }

    bwrap.extend([
        arg("--ro-bind"),
        config.toolchain_root.as_os_str().to_owned(),
        arg("/toolchain"),
        arg("--ro-bind"),
        repository_root.as_os_str().to_owned(),
        arg("/workspace"),
        arg("--size"),
        arg(MAX_TMPFS_BYTES.to_string()),
        arg("--tmpfs"),
        arg("/tmp"),
        arg("--dir"),
        arg("/tmp/home"),
        arg("--dir"),
        arg("/tmp/cargo-home"),
        arg("--dir"),
        arg("/tmp/target"),
    ]);
    if let Some(registry) = &config.cargo_registry {
        bwrap.extend([
            arg("--dir"),
            arg("/tmp/cargo-home/registry"),
            arg("--ro-bind"),
            registry.as_os_str().to_owned(),
            arg("/tmp/cargo-home/registry"),
        ]);
    }
    if let Some(git) = &config.cargo_git {
        bwrap.extend([
            arg("--dir"),
            arg("/tmp/cargo-home/git"),
            arg("--ro-bind"),
            git.as_os_str().to_owned(),
            arg("/tmp/cargo-home/git"),
        ]);
    }
    bwrap.extend([
        arg("--proc"),
        arg("/proc"),
        arg("--dev"),
        arg("/dev"),
        arg("--chdir"),
        arg("/workspace"),
        arg("--setenv"),
        arg("HOME"),
        arg("/tmp/home"),
        arg("--setenv"),
        arg("CARGO_HOME"),
        arg("/tmp/cargo-home"),
        arg("--setenv"),
        arg("CARGO_TARGET_DIR"),
        arg("/tmp/target"),
        arg("--setenv"),
        arg("CARGO_NET_OFFLINE"),
        arg("true"),
        arg("--setenv"),
        arg("PATH"),
        arg("/toolchain/bin:/usr/bin:/bin"),
        arg("--"),
        arg("/toolchain/bin/cargo"),
    ]);
    bwrap.extend(cargo_arguments(check));

    let mut arguments = vec![
        arg(format!("--cpu={MAX_CPU_SECONDS}")),
        arg(format!("--as={MAX_ADDRESS_SPACE_BYTES}")),
        arg(format!("--nproc={MAX_PROCESSES}")),
        arg(format!("--fsize={MAX_FILE_BYTES}")),
        arg(format!("--nofile={MAX_OPEN_FILES}")),
        arg("--"),
        config.bubblewrap_path.as_os_str().to_owned(),
    ];
    arguments.extend(bwrap);
    Ok(SandboxCommandSpec {
        program: config.prlimit_path.clone(),
        arguments,
    })
}

fn cargo_arguments(check: VerificationCheck) -> Vec<OsString> {
    match check {
        VerificationCheck::CargoFmt => vec![arg("fmt"), arg("--all"), arg("--"), arg("--check")],
        VerificationCheck::CargoCheck => vec![
            arg("check"),
            arg("--jobs=2"),
            arg("--workspace"),
            arg("--all-targets"),
            arg("--offline"),
            arg("--locked"),
        ],
        VerificationCheck::CargoClippy => vec![
            arg("clippy"),
            arg("--jobs=2"),
            arg("--workspace"),
            arg("--all-targets"),
            arg("--offline"),
            arg("--locked"),
            arg("--"),
            arg("-D"),
            arg("warnings"),
        ],
        VerificationCheck::CargoTest => vec![
            arg("test"),
            arg("--jobs=2"),
            arg("--workspace"),
            arg("--all-targets"),
            arg("--offline"),
            arg("--locked"),
        ],
    }
}

fn arg(value: impl AsRef<OsStr>) -> OsString {
    value.as_ref().to_owned()
}

struct CapturedOutput {
    bytes: Vec<u8>,
    truncated: bool,
}

fn capture_output<R>(mut reader: R, limit: usize) -> JoinHandle<CapturedOutput>
where
    R: Read + Send + 'static,
{
    thread::spawn(move || {
        let mut bytes = Vec::with_capacity(limit.min(16 * 1024));
        let mut truncated = false;
        let mut buffer = [0_u8; 8 * 1024];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    let retained = read.min(limit.saturating_sub(bytes.len()));
                    bytes.extend_from_slice(&buffer[..retained]);
                    truncated |= retained < read;
                }
            }
        }
        CapturedOutput { bytes, truncated }
    })
}

fn join_capture(handle: JoinHandle<CapturedOutput>) -> Result<CapturedOutput, WorkerError> {
    handle.join().map_err(|_| {
        WorkerError::new(
            WorkerErrorKind::OutputCaptureFailed,
            "output capture thread panicked",
        )
    })
}

const CHILD_REAP_TIMEOUT: Duration = Duration::from_secs(5);

fn wait_for_child_exit<F>(
    mut try_wait: F,
    child_id: u32,
    timeout: Duration,
    context: &str,
) -> Result<ExitStatus, WorkerError>
where
    F: FnMut() -> std::io::Result<Option<ExitStatus>>,
{
    let started = Instant::now();
    loop {
        match try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if started.elapsed() < timeout => {
                thread::sleep(Duration::from_millis(10));
            }
            Ok(None) => {
                return Err(WorkerError::new(
                    WorkerErrorKind::WaitFailed,
                    format!(
                        "{context} (pid {child_id}) did not exit within {timeout:?} after termination",
                    ),
                ));
            }
            Err(error) => {
                return Err(WorkerError::new(
                    WorkerErrorKind::WaitFailed,
                    format!("{context} (pid {child_id}) could not be reaped: {error}"),
                ));
            }
        }
    }
}

fn terminate_and_reap(
    child: &mut Child,
    kill_result: std::io::Result<()>,
    context: &str,
) -> Result<ExitStatus, WorkerError> {
    let child_id = child.id();
    if let Err(error) = kill_result {
        if error.kind() != std::io::ErrorKind::InvalidInput {
            return Err(WorkerError::new(
                WorkerErrorKind::WaitFailed,
                format!(
                    "{context} (pid {child_id}) could not be terminated; refusing an unbounded wait: {error}",
                ),
            ));
        }
    }

    wait_for_child_exit(|| child.try_wait(), child_id, CHILD_REAP_TIMEOUT, context)
}

fn wait_bounded(child: &mut Child, timeout: Duration) -> Result<(ExitStatus, bool), WorkerError> {
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok((status, false)),
            Ok(None) if started.elapsed() < timeout => thread::sleep(Duration::from_millis(25)),
            Ok(None) => {
                let kill_result = child.kill();
                let status = terminate_and_reap(child, kill_result, "timed-out child")?;
                return Ok((status, true));
            }
            Err(error) => {
                let message = error.to_string();
                let kill_result = child.kill();
                let cleanup_context = format!("wait failed: {message}; child after wait failure");
                terminate_and_reap(child, kill_result, &cleanup_context)?;
                return Err(WorkerError::new(WorkerErrorKind::WaitFailed, message));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_a_provenance_linked_report_without_retaining_raw_output() {
        let secret = "test-output-secret-value";
        let result = VerificationResult {
            check: VerificationCheck::CargoTest,
            success: false,
            exit_code: Some(101),
            timed_out: false,
            elapsed: Duration::from_millis(250),
            stdout: format!("test failed: {secret}"),
            stderr: "error: one test failed".to_owned(),
            output_truncated: false,
        };

        let report = diagnostic_report_from_verification(
            TaskId::new(),
            "revision-123",
            1_800_000_000_000,
            "worker://task-123/verification/test",
            &result,
        )
        .expect("verification report");

        assert!(report.validate().is_ok());
        assert_eq!(report.repository_revision, "revision-123");
        assert_eq!(
            report.evidence[0].kind,
            DiagnosticEvidenceKind::TestResult
        );
        assert_eq!(
            report.evidence[0].repository_revision,
            report.repository_revision
        );
        assert_eq!(report.observed_facts.len(), 2);
        assert!(report.hypotheses.is_empty());
        assert_eq!(report.remediation_steps.len(), 1);

        let serialized = serde_json::to_string(&report).expect("serialize report");
        assert!(!serialized.contains(secret));
        assert!(!serialized.contains("one test failed"));
        assert_eq!(
            report.evidence[0].sha256,
            format!(
                "{:x}",
                Sha256::digest(
                    [
                        result.stdout.as_bytes(),
                        &[0],
                        result.stderr.as_bytes()
                    ]
                    .concat()
                )
            )
        );
    }

    #[test]
    fn reports_truncated_worker_output_as_an_observed_fact() {
        let result = VerificationResult {
            check: VerificationCheck::CargoCheck,
            success: false,
            exit_code: None,
            timed_out: true,
            elapsed: Duration::from_secs(10),
            stdout: "compiler output".to_owned(),
            stderr: String::new(),
            output_truncated: true,
        };

        let report = diagnostic_report_from_verification(
            TaskId::new(),
            "revision-456",
            1_800_000_000_000,
            "worker://task-456/verification/check",
            &result,
        )
        .expect("verification report");

        assert_eq!(report.observed_facts.len(), 3);
        assert!(
            report.observed_facts[2]
                .statement
                .contains("output was truncated")
        );
        assert!(report.observed_facts[1].statement.contains("timed out: true"));
    }

    fn config() -> SandboxConfig {
        SandboxConfig {
            bubblewrap_path: PathBuf::from("/usr/bin/bwrap"),
            prlimit_path: PathBuf::from("/usr/bin/prlimit"),
            toolchain_root: PathBuf::from("/opt/rust-toolchain"),
            cargo_registry: Some(PathBuf::from("/opt/cargo/registry")),
            cargo_git: Some(PathBuf::from("/opt/cargo/git")),
            timeout: DEFAULT_TIMEOUT,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
        }
    }

    #[test]
    fn requires_policy_authorization_for_a_typed_verification() {
        use danai_planner::{PathScope, PlanStep, RiskLevel};
        use danai_policy::{AuthorizationRequest, Policy, PolicySession};

        let step = PlanStep {
            id: "verify".to_owned(),
            title: "Run verification".to_owned(),
            description: "Run tests.".to_owned(),
            dependencies: Vec::new(),
            path_scopes: vec![PathScope {
                path: "src".to_owned(),
                include_descendants: true,
            }],
            verification: vec![VerificationCheck::CargoTest],
            risk: RiskLevel::Low,
        };
        let mut session = PolicySession::new(Policy::default()).expect("policy");
        let decision = session
            .authorize(
                &step,
                &AuthorizationRequest {
                    action: ActionKind::RunVerification,
                    target_path: None,
                    patch_bytes: 0,
                    high_risk_approved: false,
                    patch_application_approved: false,
                    verification: Some(VerificationCheck::CargoTest),
                },
            )
            .expect("authorized by policy");
        assert_eq!(
            authorized_check(&decision).expect("authorized"),
            VerificationCheck::CargoTest
        );

        let wrong_action = session
            .authorize(
                &step,
                &AuthorizationRequest {
                    action: ActionKind::ReadFile,
                    target_path: Some("src/lib.rs".to_owned()),
                    patch_bytes: 0,
                    high_risk_approved: false,
                    patch_application_approved: false,
                    verification: None,
                },
            )
            .expect("read authorization");
        assert_eq!(
            authorized_check(&wrong_action)
                .expect_err("wrong action")
                .kind,
            WorkerErrorKind::Unauthorized
        );
    }

    #[test]
    fn maps_only_typed_verification_to_fixed_cargo_arguments() {
        assert_eq!(
            cargo_arguments(VerificationCheck::CargoFmt),
            vec![arg("fmt"), arg("--all"), arg("--"), arg("--check")]
        );
        assert_eq!(
            cargo_arguments(VerificationCheck::CargoClippy),
            vec![
                arg("clippy"),
                arg("--jobs=2"),
                arg("--workspace"),
                arg("--all-targets"),
                arg("--offline"),
                arg("--locked"),
                arg("--"),
                arg("-D"),
                arg("warnings")
            ]
        );
        assert_eq!(
            cargo_arguments(VerificationCheck::CargoTest),
            vec![
                arg("test"),
                arg("--jobs=2"),
                arg("--workspace"),
                arg("--all-targets"),
                arg("--offline"),
                arg("--locked")
            ]
        );
    }

    #[test]
    fn builds_read_only_offline_network_isolated_sandbox_spec() {
        let spec = build_command_spec(
            &config(),
            Path::new("/workspace/repository"),
            VerificationCheck::CargoCheck,
        )
        .expect("sandbox spec");
        let arguments: Vec<String> = spec
            .arguments
            .iter()
            .map(|value| value.to_string_lossy().into_owned())
            .collect();
        assert!(
            arguments
                .windows(2)
                .any(|pair| pair == ["--unshare-all", "--clearenv"])
        );
        assert!(
            arguments
                .windows(3)
                .any(|triple| triple == ["--ro-bind", "/workspace/repository", "/workspace"])
        );
        assert!(arguments.windows(2).any(|pair| pair == ["--tmpfs", "/tmp"]));
        assert!(
            arguments
                .windows(2)
                .any(|pair| pair == ["CARGO_NET_OFFLINE", "true"])
        );
        assert!(arguments.iter().any(|value| value == "--as=4294967296"));
        assert!(
            arguments
                .iter()
                .any(|value| value == "/toolchain/bin/cargo")
        );
        assert!(!arguments.iter().any(|value| value == "sh"));
    }

    #[test]
    fn rejects_unbounded_timeout_and_output_limits() {
        let mut invalid = config();
        invalid.timeout = Duration::ZERO;
        assert_eq!(
            validate_config(&invalid).expect_err("zero timeout").kind,
            WorkerErrorKind::InvalidConfiguration
        );
        let mut invalid = config();
        invalid.max_output_bytes = MAX_OUTPUT_BYTES + 1;
        assert_eq!(
            validate_config(&invalid)
                .expect_err("large output cap")
                .kind,
            WorkerErrorKind::InvalidConfiguration
        );
    }

    #[cfg(unix)]
    #[test]
    fn wait_timeout_kills_and_reaps_child() {
        use std::os::unix::process::ExitStatusExt;

        let mut child = Command::new("sleep")
            .arg("5")
            .spawn()
            .expect("sleep command is available");
        let (status, timed_out) =
            wait_bounded(&mut child, Duration::from_millis(10)).expect("timeout cleanup");

        assert!(timed_out);
        assert!(!status.success());
        assert_eq!(
            child.try_wait().expect("child state is readable"),
            Some(status)
        );
        assert!(status.code().is_none() || status.signal().is_some());
    }

    #[cfg(unix)]
    #[test]
    fn reap_timeout_is_bounded_when_child_does_not_exit() {
        let child_id = 42;
        let started = Instant::now();
        let error = wait_for_child_exit(
            || Ok(None),
            child_id,
            Duration::from_millis(20),
            "test child",
        )
        .expect_err("child that never exits must time out");

        assert_eq!(error.kind, WorkerErrorKind::WaitFailed);
        assert!(error.to_string().contains("did not exit"));
        assert!(error.to_string().contains(&child_id.to_string()));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[cfg(unix)]
    #[test]
    fn failed_kill_does_not_enter_an_unbounded_wait() {
        let mut child = Command::new("sleep")
            .arg("5")
            .spawn()
            .expect("sleep command is available");
        let pid = child.id();
        let started = Instant::now();
        let error = terminate_and_reap(
            &mut child,
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
            "test child",
        )
        .expect_err("failed kill must return without waiting");
        assert_eq!(error.kind, WorkerErrorKind::WaitFailed);
        assert!(error.to_string().contains("refusing an unbounded wait"));
        assert!(error.to_string().contains(&pid.to_string()));
        assert!(started.elapsed() < Duration::from_secs(1));

        child.kill().expect("test cleanup kills child");
        child.wait().expect("test cleanup reaps child");
    }

    #[test]
    fn output_capture_is_bounded_and_reports_truncation() {
        let captured = join_capture(capture_output("0123456789".as_bytes(), 4)).expect("capture");
        assert_eq!(captured.bytes, b"0123");
        assert!(captured.truncated);
    }

    #[test]
    fn integration_executes_cargo_check_inside_linux_sandbox() {
        if std::env::var("DANAI_SANDBOX_INTEGRATION").as_deref() != Ok("1") {
            return;
        }

        let sysroot = Command::new("rustc")
            .args(["--print", "sysroot"])
            .output()
            .expect("rustc is available");
        assert!(sysroot.status.success(), "rustc --print sysroot failed");
        let toolchain_root = PathBuf::from(
            String::from_utf8(sysroot.stdout)
                .expect("sysroot is UTF-8")
                .trim(),
        );

        let home = PathBuf::from(std::env::var_os("HOME").expect("HOME is set"));
        let cargo_home = std::env::var_os("CARGO_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".cargo"));
        let registry = cargo_home.join("registry");
        let git = cargo_home.join("git");

        let config = SandboxConfig {
            bubblewrap_path: PathBuf::from("/usr/bin/bwrap"),
            prlimit_path: PathBuf::from("/usr/bin/prlimit"),
            toolchain_root,
            cargo_registry: registry.is_dir().then_some(registry),
            cargo_git: git.is_dir().then_some(git),
            timeout: DEFAULT_TIMEOUT,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
        };
        let worker = VerificationWorker::new(config).expect("valid sandbox configuration");

        let step = danai_planner::PlanStep {
            id: "verify-workspace".to_owned(),
            title: "Verify workspace".to_owned(),
            description: "Run a sandboxed Cargo check.".to_owned(),
            dependencies: Vec::new(),
            path_scopes: Vec::new(),
            verification: vec![VerificationCheck::CargoCheck],
            risk: danai_planner::RiskLevel::Low,
        };
        let mut policy = danai_policy::PolicySession::new(danai_policy::Policy::default())
            .expect("default policy");
        let authorization = policy
            .authorize(
                &step,
                &danai_policy::AuthorizationRequest {
                    action: ActionKind::RunVerification,
                    target_path: None,
                    patch_bytes: 0,
                    high_risk_approved: false,
                    patch_application_approved: false,
                    verification: Some(VerificationCheck::CargoCheck),
                },
            )
            .expect("policy authorizes declared Cargo check");

        let current_dir = std::env::current_dir().expect("test working directory");
        let repository_root = current_dir
            .ancestors()
            .find(|candidate| {
                std::fs::read_to_string(candidate.join("Cargo.toml"))
                    .is_ok_and(|manifest| manifest.contains("[workspace]"))
            })
            .expect("workspace root exists");
        let audit_path =
            std::env::temp_dir().join(format!("danai-worker-audit-{}.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&audit_path);
        let audit = AuditLog::open(&audit_path).expect("audit log");
        let result = worker
            .run_verification_audited(repository_root, authorization, &audit)
            .expect("sandbox worker starts and audit record is persisted");

        assert_eq!(
            AuditLog::verify(&audit_path)
                .expect("audit chain")
                .record_count,
            1
        );
        drop(audit);
        std::fs::remove_file(audit_path).expect("remove audit log");

        assert!(
            result.success,
            "sandboxed Cargo check failed (timed_out={} exit_code={:?})\nstdout:\n{}\nstderr:\n{}",
            result.timed_out, result.exit_code, result.stdout, result.stderr
        );
    }

    #[test]
    fn command_builder_never_accepts_arbitrary_commands() {
        for check in [
            VerificationCheck::CargoFmt,
            VerificationCheck::CargoCheck,
            VerificationCheck::CargoClippy,
            VerificationCheck::CargoTest,
        ] {
            let args = cargo_arguments(check);
            assert!(args.first().is_some_and(|value| {
                ["fmt", "check", "clippy", "test"].contains(&value.to_string_lossy().as_ref())
            }));
        }
    }
}
