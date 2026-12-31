//! Disposable, policy-reviewed patch evaluation in an isolated repository snapshot.
//!
//! The runner binds a candidate patch to a provider response digest, creates a
//! detached worktree at an immutable Git commit, copies only tracked regular
//! files into a private scratch workspace, applies the patch through DANAI's
//! approval-bound workspace transaction, and runs only typed Cargo checks in
//! the existing Linux bubblewrap worker. Raw patch text and command output are
//! never written to evaluation evidence.

#![forbid(unsafe_code)]

use danai_audit::AuditLog;
use danai_patch::{
    PatchApplicationBinding, PatchApplicationRequest, apply_reviewed_patch_to_snapshot,
    confirm_patch_application,
};
use danai_planner::{PathScope, PlanStep, RiskLevel, VerificationCheck};
use danai_policy::{ActionKind, AuthorizationRequest, Policy, PolicySession};
use danai_worker::{SandboxConfig, VerificationWorker};
use danai_workspace::{
    GitWorktree, MAX_WORKSPACE_FILE_BYTES, MAX_WORKSPACE_SNAPSHOT_BYTES,
    MAX_WORKSPACE_SNAPSHOT_FILES, WorkspaceBinding, WorkspaceRoot, validate_relative_path,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_PATCH_SCOPE_COUNT: usize = 16;
const MAX_VERIFICATION_CHECKS: usize = 4;
const MAX_GIT_INDEX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
const MAX_TASK_ID_BYTES: usize = 128;

#[derive(Debug, Clone)]
pub struct SandboxedPatchEvaluationOptions {
    pub repository: PathBuf,
    /// Existing private directory (mode 0700 on Unix) for temporary worktrees.
    pub workspace_parent: PathBuf,
    pub binding: WorkspaceBinding,
    pub patch: String,
    pub path_scopes: Vec<PathScope>,
    pub verification_checks: Vec<VerificationCheck>,
    pub high_risk_approved: bool,
    pub patch_application_approved: bool,
    pub sandbox: SandboxConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatchVerificationCheckResult {
    pub check: VerificationCheck,
    pub success: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub elapsed_ms: u64,
    pub stdout_sha256: String,
    pub stderr_sha256: String,
    pub output_truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxedPatchEvaluation {
    pub base_revision: String,
    pub workspace_id: String,
    pub patch_sha256: String,
    pub changed_paths: Vec<String>,
    pub checks: Vec<PatchVerificationCheckResult>,
    pub started_at_unix_ms: u64,
    pub completed_at_unix_ms: u64,
    pub all_passed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxedPatchEvaluationError {
    ApprovalRequired,
    InvalidConfiguration(String),
    InvalidRepositorySnapshot(String),
    Operation(String),
    ClockUnavailable,
    MetricOverflow,
}

impl Display for SandboxedPatchEvaluationError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ApprovalRequired => formatter.write_str(
                "patch evaluation requires separate high-risk and patch-application approvals",
            ),
            Self::InvalidConfiguration(message) => {
                write!(
                    formatter,
                    "invalid sandboxed patch evaluation configuration: {message}"
                )
            }
            Self::InvalidRepositorySnapshot(message) => {
                write!(formatter, "repository snapshot is invalid: {message}")
            }
            Self::Operation(message) => formatter.write_str(message),
            Self::ClockUnavailable => formatter.write_str("system clock is before the Unix epoch"),
            Self::MetricOverflow => formatter.write_str("sandbox evaluation metric overflowed"),
        }
    }
}

impl Error for SandboxedPatchEvaluationError {}

/// Evaluate a model-generated patch without mutating the caller's checkout.
///
/// The patch must be the exact provider response whose SHA-256 is recorded in
/// the source evaluation run. The caller is responsible for checking that
/// digest before calling this function. Both approval gates are mandatory.
/// The worktree is always created from a full Git object ID and removed only
/// after the verification copy has been cleaned up.
pub fn evaluate_patch_in_sandbox(
    options: &SandboxedPatchEvaluationOptions,
    audit: &AuditLog,
) -> Result<SandboxedPatchEvaluation, SandboxedPatchEvaluationError> {
    validate_options(options)?;
    if !options.high_risk_approved || !options.patch_application_approved {
        return Err(SandboxedPatchEvaluationError::ApprovalRequired);
    }

    let started_at_unix_ms = unix_timestamp_ms()?;
    let worktree = GitWorktree::create_audited(
        &options.repository,
        &options.workspace_parent,
        options.binding.clone(),
        audit,
    )
    .map_err(operation_error)?;
    let mut worktree_guard = WorktreeCleanup::new(worktree);

    let source_root = worktree_guard
        .worktree()?
        .open_workspace_root()
        .map_err(operation_error)?;
    let scratch =
        ScratchWorkspace::create(&options.workspace_parent, &options.binding.workspace_id)?;
    let (source_files, copied_bytes) = copy_tracked_snapshot(
        worktree_guard.worktree()?.path(),
        &source_root,
        scratch.path(),
    )?;
    if copied_bytes == 0 || source_files.is_empty() {
        return Err(SandboxedPatchEvaluationError::InvalidRepositorySnapshot(
            "the pinned revision contains no bounded UTF-8 source files".to_owned(),
        ));
    }

    let patch_binding = PatchApplicationBinding {
        task_id: options.binding.task_id.clone(),
        base_revision: options.binding.base_revision.clone(),
        workspace_id: options.binding.workspace_id.clone(),
    };
    // Keep the binding immutable after construction; this local binding is
    // intentionally separate from the workspace identity token.
    let step = PlanStep {
        id: "m031-patch-verification".to_owned(),
        title: "M031 sandboxed patch verification".to_owned(),
        description:
            "Apply one digest-bound candidate patch and execute the declared typed checks."
                .to_owned(),
        dependencies: Vec::new(),
        path_scopes: options.path_scopes.clone(),
        verification: options.verification_checks.clone(),
        risk: RiskLevel::High,
    };

    let mut review_policy = PolicySession::new(Policy {
        allow_patch_proposals: true,
        ..Policy::default()
    })
    .map_err(operation_error)?;
    let mut application_policy = PolicySession::new(Policy {
        allow_patch_application: true,
        ..Policy::default()
    })
    .map_err(operation_error)?;

    let approval = confirm_patch_application(&options.patch, &patch_binding, &step, &source_files)
        .map_err(operation_error)?;
    let applied = apply_reviewed_patch_to_snapshot(
        PatchApplicationRequest {
            patch: &options.patch,
            step: &step,
            high_risk_approved: options.high_risk_approved,
            binding: &patch_binding,
            approval: &approval,
            source_files: &source_files,
        },
        &mut review_policy,
        &mut application_policy,
    )
    .map_err(operation_error)?;

    let mut scratch_root =
        WorkspaceRoot::open(scratch.path(), options.binding.clone()).map_err(operation_error)?;
    scratch_root
        .apply_patch_result_audited(&source_files, &applied, &patch_binding, audit)
        .map_err(operation_error)?;

    let worker = VerificationWorker::new(options.sandbox.clone()).map_err(operation_error)?;
    let mut check_results = Vec::with_capacity(options.verification_checks.len());
    for check in &options.verification_checks {
        let mut verification_policy =
            PolicySession::new(Policy::default()).map_err(operation_error)?;
        let authorization = verification_policy
            .authorize(
                &step,
                &AuthorizationRequest {
                    action: ActionKind::RunVerification,
                    target_path: None,
                    patch_bytes: 0,
                    high_risk_approved: options.high_risk_approved,
                    patch_application_approved: false,
                    verification: Some(*check),
                },
            )
            .map_err(operation_error)?;
        let result = worker
            .run_verification_audited(scratch.path(), authorization, audit)
            .map_err(operation_error)?;
        check_results.push(PatchVerificationCheckResult {
            check: *check,
            success: result.success,
            exit_code: result.exit_code,
            timed_out: result.timed_out,
            elapsed_ms: u64::try_from(result.elapsed.as_millis())
                .map_err(|_| SandboxedPatchEvaluationError::MetricOverflow)?,
            stdout_sha256: sha256_hex(result.stdout.as_bytes()),
            stderr_sha256: sha256_hex(result.stderr.as_bytes()),
            output_truncated: result.output_truncated,
        });
    }

    let completed_at_unix_ms = unix_timestamp_ms()?;
    let all_passed = !check_results.is_empty()
        && check_results
            .iter()
            .all(|result| result.success && !result.timed_out && !result.output_truncated);
    let evaluation = SandboxedPatchEvaluation {
        base_revision: options.binding.base_revision.clone(),
        workspace_id: options.binding.workspace_id.clone(),
        patch_sha256: sha256_hex(options.patch.as_bytes()),
        changed_paths: applied.changed_paths().to_vec(),
        checks: check_results,
        started_at_unix_ms,
        completed_at_unix_ms,
        all_passed,
    };

    // The scratch copy contains the candidate patch and is disposable. The
    // source worktree is still clean because patch writes were confined to the
    // private scratch directory.
    scratch.remove()?;
    worktree_guard.remove()?;
    Ok(evaluation)
}

fn validate_options(
    options: &SandboxedPatchEvaluationOptions,
) -> Result<(), SandboxedPatchEvaluationError> {
    if options.patch.trim().is_empty() || options.patch.len() > danai_patch::MAX_PATCH_BYTES {
        return Err(SandboxedPatchEvaluationError::InvalidConfiguration(
            "patch is empty or exceeds the 256 KiB limit".to_owned(),
        ));
    }
    if options.binding.task_id.trim().is_empty()
        || options.binding.task_id.len() > MAX_TASK_ID_BYTES
        || !options
            .binding
            .task_id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        || options.binding.task_id.starts_with('-')
        || options.binding.task_id.ends_with('-')
        || options.binding.task_id.contains("--")
    {
        return Err(SandboxedPatchEvaluationError::InvalidConfiguration(
            "task ID must be a bounded lower-case kebab-case identifier".to_owned(),
        ));
    }
    if !matches!(options.binding.base_revision.len(), 40 | 64)
        || !options
            .binding
            .base_revision
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(SandboxedPatchEvaluationError::InvalidConfiguration(
            "base revision must be a full hexadecimal Git object ID".to_owned(),
        ));
    }
    if options.binding.workspace_id.trim().is_empty()
        || options.binding.workspace_id.len() > 256
        || options.binding.workspace_id.chars().any(char::is_control)
    {
        return Err(SandboxedPatchEvaluationError::InvalidConfiguration(
            "workspace ID is empty or invalid".to_owned(),
        ));
    }
    if options.path_scopes.is_empty() || options.path_scopes.len() > MAX_PATCH_SCOPE_COUNT {
        return Err(SandboxedPatchEvaluationError::InvalidConfiguration(
            "between 1 and 16 patch path scopes are required".to_owned(),
        ));
    }
    for scope in &options.path_scopes {
        validate_relative_path(&scope.path).map_err(operation_error)?;
    }
    if options.verification_checks.is_empty()
        || options.verification_checks.len() > MAX_VERIFICATION_CHECKS
    {
        return Err(SandboxedPatchEvaluationError::InvalidConfiguration(
            "between 1 and 4 typed Cargo verification checks are required".to_owned(),
        ));
    }
    let mut seen = BTreeSet::new();
    for check in &options.verification_checks {
        if !seen.insert(check_name(*check)) {
            return Err(SandboxedPatchEvaluationError::InvalidConfiguration(
                "verification checks must be unique".to_owned(),
            ));
        }
    }
    Ok(())
}

fn check_name(check: VerificationCheck) -> &'static str {
    match check {
        VerificationCheck::CargoFmt => "cargo_fmt",
        VerificationCheck::CargoCheck => "cargo_check",
        VerificationCheck::CargoClippy => "cargo_clippy",
        VerificationCheck::CargoTest => "cargo_test",
    }
}

fn copy_tracked_snapshot(
    repository: &Path,
    source_root: &WorkspaceRoot,
    destination: &Path,
) -> Result<(BTreeMap<String, String>, usize), SandboxedPatchEvaluationError> {
    let output = Command::new("git")
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_TERMINAL_PROMPT", "0")
        .arg("-C")
        .arg(repository)
        .args(["ls-files", "--stage", "-z"])
        .output()
        .map_err(|error| operation_error(error.to_string()))?;
    if !output.status.success() {
        return Err(SandboxedPatchEvaluationError::InvalidRepositorySnapshot(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    if output.stdout.len() > MAX_GIT_INDEX_OUTPUT_BYTES {
        return Err(SandboxedPatchEvaluationError::InvalidRepositorySnapshot(
            "tracked file index exceeds the 4 MiB limit".to_owned(),
        ));
    }

    let mut source_files = BTreeMap::new();
    let mut total_bytes = 0usize;
    let mut copied_files = 0usize;
    for entry in output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
    {
        let entry = std::str::from_utf8(entry).map_err(|_| {
            SandboxedPatchEvaluationError::InvalidRepositorySnapshot(
                "Git index contains a non-UTF-8 path".to_owned(),
            )
        })?;
        let (metadata, path) = entry.split_once('\t').ok_or_else(|| {
            SandboxedPatchEvaluationError::InvalidRepositorySnapshot(
                "Git index entry is malformed".to_owned(),
            )
        })?;
        let mode = metadata.split_whitespace().next().ok_or_else(|| {
            SandboxedPatchEvaluationError::InvalidRepositorySnapshot(
                "Git index entry is missing its file mode".to_owned(),
            )
        })?;
        // Symlinks, gitlinks/submodules, and other non-regular entries are not
        // copied into the candidate workspace.
        if mode != "100644" && mode != "100755" {
            continue;
        }
        validate_relative_path(path).map_err(operation_error)?;
        copied_files = copied_files
            .checked_add(1)
            .ok_or(SandboxedPatchEvaluationError::MetricOverflow)?;
        if copied_files > MAX_WORKSPACE_SNAPSHOT_FILES {
            return Err(SandboxedPatchEvaluationError::InvalidRepositorySnapshot(
                "repository exceeds the 4,096 regular tracked file limit".to_owned(),
            ));
        }

        let bytes = source_root
            .read_file(path, MAX_WORKSPACE_FILE_BYTES)
            .map_err(operation_error)?;
        total_bytes = total_bytes
            .checked_add(bytes.len())
            .ok_or(SandboxedPatchEvaluationError::MetricOverflow)?;
        if total_bytes > MAX_WORKSPACE_SNAPSHOT_BYTES {
            return Err(SandboxedPatchEvaluationError::InvalidRepositorySnapshot(
                "repository exceeds the 64 MiB tracked file snapshot limit".to_owned(),
            ));
        }
        write_private_file(destination, path, &bytes, mode == "100755")?;
        if let Ok(contents) = String::from_utf8(bytes) {
            if !contents.contains('\0') {
                source_files.insert(path.to_owned(), contents);
            }
        }
    }
    Ok((source_files, total_bytes))
}

fn write_private_file(
    root: &Path,
    relative_path: &str,
    contents: &[u8],
    executable: bool,
) -> Result<(), SandboxedPatchEvaluationError> {
    validate_relative_path(relative_path).map_err(operation_error)?;
    let path = root.join(relative_path);
    let parent = path.parent().ok_or_else(|| {
        SandboxedPatchEvaluationError::InvalidRepositorySnapshot(
            "tracked path has no parent directory".to_owned(),
        )
    })?;
    fs::create_dir_all(parent).map_err(|error| operation_error(error.to_string()))?;

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(if executable { 0o700 } else { 0o600 });
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options
        .open(&path)
        .map_err(|error| operation_error(error.to_string()))?;
    file.write_all(contents)
        .map_err(|error| operation_error(error.to_string()))?;
    file.sync_all()
        .map_err(|error| operation_error(error.to_string()))?;
    Ok(())
}

struct ScratchWorkspace {
    path: PathBuf,
    parent: PathBuf,
    removed: bool,
}

impl ScratchWorkspace {
    fn create(
        requested_parent: &Path,
        workspace_id: &str,
    ) -> Result<Self, SandboxedPatchEvaluationError> {
        let metadata = fs::symlink_metadata(requested_parent)
            .map_err(|error| operation_error(error.to_string()))?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(SandboxedPatchEvaluationError::InvalidConfiguration(
                "workspace parent must be an existing private directory".to_owned(),
            ));
        }
        let parent = fs::canonicalize(requested_parent)
            .map_err(|error| operation_error(error.to_string()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&parent)
                .map_err(|error| operation_error(error.to_string()))?
                .permissions()
                .mode();
            if mode & 0o077 != 0 {
                return Err(SandboxedPatchEvaluationError::InvalidConfiguration(
                    "workspace parent must have mode 0700".to_owned(),
                ));
            }
        }

        static NEXT_SCRATCH: AtomicU64 = AtomicU64::new(0);
        let safe_id = sha256_hex(workspace_id.as_bytes());
        let mut attempt = 0usize;
        loop {
            let sequence = NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!(
                "sandbox-{}-{}-{sequence}",
                &safe_id[..12],
                std::process::id()
            ));
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                let mut builder = fs::DirBuilder::new();
                builder.mode(0o700);
                match builder.create(&path) {
                    Ok(()) => {
                        return Ok(Self {
                            path,
                            parent,
                            removed: false,
                        });
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                        attempt += 1;
                        if attempt >= 16 {
                            return Err(operation_error(
                                "could not allocate a unique scratch directory",
                            ));
                        }
                    }
                    Err(error) => return Err(operation_error(error.to_string())),
                }
            }
            #[cfg(not(unix))]
            match fs::create_dir(&path) {
                Ok(()) => {
                    return Ok(Self {
                        path,
                        parent,
                        removed: false,
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    attempt += 1;
                    if attempt >= 16 {
                        return Err(operation_error(
                            "could not allocate a unique scratch directory",
                        ));
                    }
                }
                Err(error) => return Err(operation_error(error.to_string())),
            }
        }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn remove(mut self) -> Result<(), SandboxedPatchEvaluationError> {
        let canonical =
            fs::canonicalize(&self.path).map_err(|error| operation_error(error.to_string()))?;
        if canonical != self.path
            || canonical == self.parent
            || !canonical.starts_with(&self.parent)
        {
            return Err(SandboxedPatchEvaluationError::InvalidRepositorySnapshot(
                "scratch workspace escaped its private parent".to_owned(),
            ));
        }
        fs::remove_dir_all(&canonical).map_err(|error| operation_error(error.to_string()))?;
        self.removed = true;
        Ok(())
    }
}

impl Drop for ScratchWorkspace {
    fn drop(&mut self) {
        if !self.removed {
            if let Ok(canonical) = fs::canonicalize(&self.path)
                && canonical == self.path
                && canonical != self.parent
                && canonical.starts_with(&self.parent)
            {
                let _ = fs::remove_dir_all(canonical);
            }
        }
    }
}

struct WorktreeCleanup {
    worktree: Option<GitWorktree>,
}

impl WorktreeCleanup {
    fn new(worktree: GitWorktree) -> Self {
        Self {
            worktree: Some(worktree),
        }
    }

    fn worktree(&self) -> Result<&GitWorktree, SandboxedPatchEvaluationError> {
        self.worktree
            .as_ref()
            .ok_or_else(|| operation_error("worktree cleanup guard has already been disarmed"))
    }

    fn remove(mut self) -> Result<(), SandboxedPatchEvaluationError> {
        let worktree = self
            .worktree
            .take()
            .ok_or_else(|| operation_error("worktree cleanup guard was already disarmed"))?;
        worktree.remove().map_err(operation_error)
    }
}

impl Drop for WorktreeCleanup {
    fn drop(&mut self) {
        if let Some(worktree) = self.worktree.take() {
            if worktree.inspect().is_ok_and(|state| state.clean) {
                let _ = worktree.remove();
            }
        }
    }
}

fn unix_timestamp_ms() -> Result<u64, SandboxedPatchEvaluationError> {
    let value = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| SandboxedPatchEvaluationError::ClockUnavailable)?
        .as_millis();
    u64::try_from(value).map_err(|_| SandboxedPatchEvaluationError::MetricOverflow)
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn operation_error(error: impl Display) -> SandboxedPatchEvaluationError {
    SandboxedPatchEvaluationError::Operation(error.to_string())
}


#[cfg(test)]
mod tests {
    use super::*;

    fn options() -> SandboxedPatchEvaluationOptions {
        SandboxedPatchEvaluationOptions {
            repository: PathBuf::from("/tmp/repository"),
            workspace_parent: PathBuf::from("/tmp/workspaces"),
            binding: WorkspaceBinding {
                task_id: "eval-task-1".to_owned(),
                base_revision: "a".repeat(40),
                workspace_id: "workspace-1".to_owned(),
            },
            patch: "diff --git a/src/lib.rs b/src/lib.rs".to_owned(),
            path_scopes: vec![PathScope {
                path: "src".to_owned(),
                include_descendants: true,
            }],
            verification_checks: vec![VerificationCheck::CargoCheck],
            high_risk_approved: true,
            patch_application_approved: true,
            sandbox: SandboxConfig::default(),
        }
    }

    #[test]
    fn requires_both_patch_approval_gates() {
        let mut value = options();
        value.patch_application_approved = false;
        assert_eq!(
            evaluate_patch_in_sandbox_options_validation(&value),
            Err(SandboxedPatchEvaluationError::ApprovalRequired)
        );
    }

    #[test]
    fn rejects_duplicate_or_empty_verification_checks() {
        let mut value = options();
        value.verification_checks =
            vec![VerificationCheck::CargoCheck, VerificationCheck::CargoCheck];
        assert!(validate_options(&value).is_err());
        value.verification_checks.clear();
        assert!(validate_options(&value).is_err());
    }

    #[test]
    fn rejects_invalid_or_unscoped_snapshot_paths() {
        let mut value = options();
        value.path_scopes[0].path = "../src".to_owned();
        assert!(validate_options(&value).is_err());
        value.path_scopes[0].path = "src".to_owned();
        value.binding.base_revision = "main".to_owned();
        assert!(validate_options(&value).is_err());
    }

    #[test]
    fn output_hashes_are_stable() {
        assert_eq!(sha256_hex(b"verification"), sha256_hex(b"verification"));
        assert_ne!(sha256_hex(b"stdout"), sha256_hex(b"stderr"));
    }

    fn evaluate_patch_in_sandbox_options_validation(
        value: &SandboxedPatchEvaluationOptions,
    ) -> Result<(), SandboxedPatchEvaluationError> {
        validate_options(value)?;
        if !value.high_risk_approved || !value.patch_application_approved {
            return Err(SandboxedPatchEvaluationError::ApprovalRequired);
        }
        Ok(())
    }
}
