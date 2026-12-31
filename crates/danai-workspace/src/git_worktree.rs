//! Task-scoped Git worktree lifecycle.
//!
//! Worktrees are created beneath a caller-provisioned private directory. Git
//! is invoked with an argument vector (never through a shell), revisions are
//! restricted to full object IDs, and removal is deliberately non-forcing so
//! uncommitted task output cannot be silently discarded.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::error::Error;
use std::ffi::OsStr;
use std::fmt::{Display, Formatter};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use super::{MAX_WORKSPACE_BINDING_BYTES, WorkspaceBinding, WorkspaceCommitApprovalStore};
use danai_audit::{AuditEvent, AuditEventKind, AuditLog, AuditOutcome};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitWorktreeError {
    InvalidBinding,
    InvalidRevision,
    InvalidRepository,
    InvalidWorkspaceParent,
    AlreadyExists,
    EscapedWorkspace,
    IdentityMismatch,
    Audit(String),
    ApprovalStore(String),
    Git(String),
    Io(String),
}

impl Display for GitWorktreeError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidBinding => write!(f, "invalid task/workspace binding"),
            Self::InvalidRevision => write!(f, "base revision must be a full Git object ID"),
            Self::InvalidRepository => write!(f, "repository root is not a Git working tree"),
            Self::InvalidWorkspaceParent => {
                write!(f, "workspace parent must be a private directory")
            }
            Self::AlreadyExists => write!(f, "task workspace already exists"),
            Self::EscapedWorkspace => write!(f, "worktree path escaped its managed parent"),
            Self::IdentityMismatch => write!(
                f,
                "worktree identity or base revision no longer matches its binding"
            ),
            Self::Audit(message) => write!(f, "workspace audit failed: {message}"),
            Self::ApprovalStore(message) => {
                write!(f, "workspace commit approval store failed: {message}")
            }
            Self::Git(message) | Self::Io(message) => f.write_str(message),
        }
    }
}

impl Error for GitWorktreeError {}

/// A detached, task-owned Git worktree. This type never removes data on drop:
/// callers must explicitly request safe, non-forcing Git worktree removal.
#[derive(Debug, Clone)]
pub struct GitWorktree {
    repository: PathBuf,
    managed_parent: PathBuf,
    path: PathBuf,
    binding: WorkspaceBinding,
}

/// Bounded metadata about the current task worktree; no file contents are read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitWorktreeState {
    pub base_revision: String,
    pub head_revision: String,
    pub clean: bool,
    pub dirty_entries: usize,
}

/// In-memory approval for one exact, integrity-checked patch result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceCommitApproval {
    pub(crate) task_id: String,
    pub(crate) base_revision: String,
    pub(crate) workspace_id: String,
    pub(crate) patch_digest: String,
    pub(crate) changed_paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceCommit {
    pub commit_id: String,
    pub tree_id: String,
    pub parent_revision: String,
}

impl GitWorktree {
    /// Create a detached worktree for one task at an immutable commit.
    ///
    /// managed_parent must already exist and be private (mode 0700 on Unix).
    /// The source checkout is never used as the task workspace.
    pub fn create(
        repository: impl AsRef<Path>,
        managed_parent: impl AsRef<Path>,
        binding: WorkspaceBinding,
    ) -> Result<Self, GitWorktreeError> {
        validate_binding(&binding)?;
        validate_revision(&binding.base_revision)?;

        let repository = fs::canonicalize(repository.as_ref())
            .map_err(|error| GitWorktreeError::Io(error.to_string()))?;
        if !repository.is_dir()
            || git_output(&repository, ["rev-parse", "--show-toplevel"]).is_err()
        {
            return Err(GitWorktreeError::InvalidRepository);
        }

        let requested_parent = managed_parent.as_ref();
        let requested_metadata = fs::symlink_metadata(requested_parent)
            .map_err(|error| GitWorktreeError::Io(error.to_string()))?;
        if requested_metadata.file_type().is_symlink() || !requested_metadata.is_dir() {
            return Err(GitWorktreeError::InvalidWorkspaceParent);
        }
        let managed_parent = fs::canonicalize(requested_parent)
            .map_err(|error| GitWorktreeError::Io(error.to_string()))?;
        validate_private_directory(&managed_parent)?;

        let path = managed_parent.join(format!("task-{}", binding.task_id));
        match fs::symlink_metadata(&path) {
            Ok(_) => return Err(GitWorktreeError::AlreadyExists),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(GitWorktreeError::Io(error.to_string())),
        }

        // Resolve only a full hexadecimal object ID. No user-controlled
        // revision syntax, options, refs, or revision expressions are passed.
        let revision = format!("{}^{{commit}}", binding.base_revision);
        git_output(&repository, ["rev-parse", "--verify", revision.as_str()])
            .map_err(GitWorktreeError::Git)?;

        #[cfg(windows)]
        let git_worktree_path = windows_git_path(&path).map_err(GitWorktreeError::Git)?;
        #[cfg(not(windows))]
        let git_worktree_path = path.clone();

        git_output(
            &repository,
            [
                OsStr::new("worktree"),
                OsStr::new("add"),
                OsStr::new("--detach"),
                git_worktree_path.as_os_str(),
                OsStr::new(&binding.base_revision),
            ],
        )
        .map_err(GitWorktreeError::Git)?;

        let canonical_worktree = match fs::canonicalize(&path) {
            Ok(path) => path,
            Err(error) => {
                let cleanup = remove_created_worktree(&repository, &path)
                    .err()
                    .map(|message| format!("; cleanup failed: {message}"))
                    .unwrap_or_default();
                return Err(GitWorktreeError::Io(format!("{error}{cleanup}")));
            }
        };
        if !canonical_worktree.starts_with(&managed_parent) || canonical_worktree == managed_parent
        {
            return Err(GitWorktreeError::EscapedWorkspace);
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Err(error) =
                fs::set_permissions(&canonical_worktree, fs::Permissions::from_mode(0o700))
            {
                let cleanup = remove_created_worktree(&repository, &canonical_worktree)
                    .err()
                    .map(|message| format!("; cleanup failed: {message}"))
                    .unwrap_or_default();
                return Err(GitWorktreeError::Io(format!("{error}{cleanup}")));
            }
        }

        Ok(Self {
            repository,
            managed_parent,
            path: canonical_worktree,
            binding,
        })
    }

    /// Reopens an existing task worktree without creating or modifying it.
    ///
    /// The expected task path is derived from the validated task ID beneath the
    /// private managed parent. Git worktree identity and the pinned base revision
    /// are revalidated before the handle is returned.
    pub fn open_existing(
        repository: impl AsRef<Path>,
        managed_parent: impl AsRef<Path>,
        binding: WorkspaceBinding,
    ) -> Result<Self, GitWorktreeError> {
        validate_binding(&binding)?;
        validate_revision(&binding.base_revision)?;

        let repository = fs::canonicalize(repository.as_ref())
            .map_err(|error| GitWorktreeError::Io(error.to_string()))?;
        if !repository.is_dir()
            || git_output(&repository, ["rev-parse", "--show-toplevel"]).is_err()
        {
            return Err(GitWorktreeError::InvalidRepository);
        }

        let requested_parent = managed_parent.as_ref();
        let requested_metadata = fs::symlink_metadata(requested_parent)
            .map_err(|error| GitWorktreeError::Io(error.to_string()))?;
        if requested_metadata.file_type().is_symlink() || !requested_metadata.is_dir() {
            return Err(GitWorktreeError::InvalidWorkspaceParent);
        }
        let managed_parent = fs::canonicalize(requested_parent)
            .map_err(|error| GitWorktreeError::Io(error.to_string()))?;
        validate_private_directory(&managed_parent)?;

        let expected_path = managed_parent.join(format!("task-{}", binding.task_id));
        let path = fs::canonicalize(&expected_path)
            .map_err(|error| GitWorktreeError::Io(error.to_string()))?;
        if path != expected_path || path == managed_parent || !path.starts_with(&managed_parent) {
            return Err(GitWorktreeError::EscapedWorkspace);
        }

        let worktree = Self {
            repository,
            managed_parent,
            path,
            binding,
        };
        worktree.inspect()?;
        Ok(worktree)
    }

    /// Creates a task worktree and durably records its creation before returning it.
    /// If the audit append fails, the new worktree is removed without force.
    pub fn create_audited(
        repository: impl AsRef<Path>,
        managed_parent: impl AsRef<Path>,
        binding: WorkspaceBinding,
        audit: &AuditLog,
    ) -> Result<Self, GitWorktreeError> {
        let worktree = Self::create(repository, managed_parent, binding)?;
        let event = AuditEvent {
            kind: AuditEventKind::WorkspaceCreated,
            outcome: AuditOutcome::Succeeded,
            step_id: audit_step_id(&worktree.binding.task_id),
            resource_path: None,
            input_bytes: 0,
            output_bytes: 0,
            duration_ms: 0,
        };
        if let Err(error) = audit.append(event) {
            let cleanup = worktree
                .remove()
                .err()
                .map(|cleanup| format!("; safe worktree cleanup also failed: {cleanup}"))
                .unwrap_or_default();
            return Err(GitWorktreeError::Audit(format!("{error}{cleanup}")));
        }
        Ok(worktree)
    }

    /// Verifies that the registered path still names this detached worktree
    /// at the approved base revision, then reports bounded Git status metadata.
    /// Dirty entries are reported, never reset or cleaned.
    pub fn inspect(&self) -> Result<GitWorktreeState, GitWorktreeError> {
        let current = fs::canonicalize(&self.path)
            .map_err(|error| GitWorktreeError::Io(error.to_string()))?;
        if current != self.path
            || current == self.managed_parent
            || !current.starts_with(&self.managed_parent)
        {
            return Err(GitWorktreeError::EscapedWorkspace);
        }

        let top_level = git_output(&current, ["rev-parse", "--show-toplevel"])
            .map_err(GitWorktreeError::Git)?;
        let canonical_top_level =
            fs::canonicalize(top_level).map_err(|error| GitWorktreeError::Io(error.to_string()))?;
        let head_revision = git_output(&current, ["rev-parse", "--verify", "HEAD^{commit}"])
            .map_err(GitWorktreeError::Git)?;
        if canonical_top_level != current
            || !head_revision.eq_ignore_ascii_case(&self.binding.base_revision)
        {
            return Err(GitWorktreeError::IdentityMismatch);
        }

        let status = git_output(
            &current,
            [
                "--no-optional-locks",
                "status",
                "--porcelain=v1",
                "--untracked-files=all",
            ],
        )
        .map_err(GitWorktreeError::Git)?;
        let dirty_entries = status.lines().filter(|line| !line.is_empty()).count();
        Ok(GitWorktreeState {
            base_revision: self.binding.base_revision.clone(),
            head_revision,
            clean: dirty_entries == 0,
            dirty_entries,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn binding(&self) -> &WorkspaceBinding {
        &self.binding
    }

    /// Opens the task worktree with its recorded task and workspace binding.
    pub fn open_workspace_root(&self) -> Result<super::WorkspaceRoot, super::WorkspaceError> {
        self.inspect().map_err(|error| {
            super::WorkspaceError::new(
                super::WorkspaceErrorKind::WorkspaceConflict,
                error.to_string(),
            )
        })?;
        super::WorkspaceRoot::open(&self.path, self.binding.clone())
    }

    /// Creates an approval token only after explicit operator confirmation.
    pub fn confirm_commit(
        &self,
        result: &danai_patch::PatchApplicationResult,
        operator_confirmed: bool,
    ) -> Result<WorkspaceCommitApproval, GitWorktreeError> {
        if !operator_confirmed || !result.verify_integrity() {
            return Err(GitWorktreeError::IdentityMismatch);
        }
        let binding = result.binding();
        if binding.task_id != self.binding.task_id
            || binding.base_revision != self.binding.base_revision
            || binding.workspace_id != self.binding.workspace_id
            || result.changed_paths().is_empty()
        {
            return Err(GitWorktreeError::IdentityMismatch);
        }
        Ok(WorkspaceCommitApproval {
            task_id: binding.task_id.clone(),
            base_revision: binding.base_revision.clone(),
            workspace_id: binding.workspace_id.clone(),
            patch_digest: result.patch_digest().to_owned(),
            changed_paths: result.changed_paths().to_vec(),
        })
    }

    /// Commits only the approved result in this local worktree. No remote Git
    /// operation is performed. Unexpected or pre-existing changes block commit.
    pub fn commit_approved(
        &self,
        result: &danai_patch::PatchApplicationResult,
        approval: &WorkspaceCommitApproval,
        audit: &AuditLog,
    ) -> Result<WorkspaceCommit, GitWorktreeError> {
        if !result.verify_integrity()
            || approval.task_id != self.binding.task_id
            || approval.base_revision != self.binding.base_revision
            || approval.workspace_id != self.binding.workspace_id
            || approval.patch_digest != result.patch_digest()
            || approval.changed_paths != result.changed_paths()
        {
            return Err(GitWorktreeError::IdentityMismatch);
        }
        let state = self.inspect()?;
        if state.head_revision != approval.base_revision {
            return Err(GitWorktreeError::IdentityMismatch);
        }
        let status = git_output(
            &self.path,
            [
                "--no-optional-locks",
                "status",
                "--porcelain=v1",
                "--untracked-files=all",
            ],
        )
        .map_err(GitWorktreeError::Git)?;
        let changed: Vec<&str> = status.lines().filter(|line| !line.is_empty()).collect();
        if changed.len() != approval.changed_paths.len()
            || approval.changed_paths.iter().any(|path| {
                !changed
                    .iter()
                    .any(|line| line.get(3..).is_some_and(|reported| reported == path))
            })
        {
            return Err(GitWorktreeError::IdentityMismatch);
        }
        for path in &approval.changed_paths {
            let expected = result
                .files()
                .get(path)
                .ok_or(GitWorktreeError::IdentityMismatch)?;
            let actual = fs::read(self.path.join(path))
                .map_err(|error| GitWorktreeError::Io(error.to_string()))?;
            if actual != expected.as_bytes() {
                return Err(GitWorktreeError::IdentityMismatch);
            }
        }

        let step_id = audit_step_id(&self.binding.task_id);
        audit
            .append(AuditEvent {
                kind: AuditEventKind::CommitStarted,
                outcome: AuditOutcome::Allowed,
                step_id: step_id.clone(),
                resource_path: None,
                input_bytes: 0,
                output_bytes: 0,
                duration_ms: 0,
            })
            .map_err(|error| {
                GitWorktreeError::Audit(format!(
                    "commit was not started because its audit record failed: {error}"
                ))
            })?;

        let operation = (|| {
            let mut args: Vec<&OsStr> = vec![OsStr::new("add"), OsStr::new("--")];
            let path_args: Vec<&OsStr> = approval.changed_paths.iter().map(OsStr::new).collect();
            args.extend(path_args);
            git_output(&self.path, args).map_err(GitWorktreeError::Git)?;
            let staged = git_output(&self.path, ["diff", "--cached", "--name-only", "-z"])
                .map_err(GitWorktreeError::Git)?;
            let staged_paths: Vec<&str> =
                staged.split('\0').filter(|path| !path.is_empty()).collect();
            if staged_paths.len() != approval.changed_paths.len()
                || approval
                    .changed_paths
                    .iter()
                    .any(|path| !staged_paths.contains(&path.as_str()))
            {
                return Err(GitWorktreeError::IdentityMismatch);
            }
            git_output(
                &self.path,
                [
                    "-c",
                    "user.name=DANAI",
                    "-c",
                    "user.email=danai@localhost",
                    "commit",
                    "--no-gpg-sign",
                    "-m",
                    "Apply approved DANAI workspace patch",
                ],
            )
            .map_err(GitWorktreeError::Git)?;
            let commit_id = git_output(&self.path, ["rev-parse", "--verify", "HEAD^{commit}"])
                .map_err(GitWorktreeError::Git)?;
            let tree_id = git_output(&self.path, ["rev-parse", "--verify", "HEAD^{tree}"])
                .map_err(GitWorktreeError::Git)?;
            let parent_revision = git_output(&self.path, ["rev-parse", "--verify", "HEAD^"])
                .map_err(GitWorktreeError::Git)?;
            Ok(WorkspaceCommit {
                commit_id,
                tree_id,
                parent_revision,
            })
        })();

        match operation {
            Ok(commit) => {
                audit
                    .append(AuditEvent {
                        kind: AuditEventKind::CommitCreated,
                        outcome: AuditOutcome::Succeeded,
                        step_id,
                        resource_path: None,
                        input_bytes: 0,
                        output_bytes: 0,
                        duration_ms: 0,
                    })
                    .map_err(|error| {
                        GitWorktreeError::Audit(format!(
                            "commit {} exists locally but its final audit record failed: {error}",
                            commit.commit_id
                        ))
                    })?;
                Ok(commit)
            }
            Err(error) => {
                let _ = audit.append(AuditEvent {
                    kind: AuditEventKind::CommitFailed,
                    outcome: AuditOutcome::Failed,
                    step_id,
                    resource_path: None,
                    input_bytes: 0,
                    output_bytes: 0,
                    duration_ms: 0,
                });
                Err(error)
            }
        }
    }

    /// Consumes a durable, explicitly confirmed approval before attempting the
    /// local commit. If validation or commit fails, the approval stays consumed
    /// and the operator must confirm again; no restart path restores authority.
    pub fn commit_approved_from_store(
        &self,
        result: &danai_patch::PatchApplicationResult,
        approvals: &WorkspaceCommitApprovalStore,
        audit: &AuditLog,
    ) -> Result<WorkspaceCommit, GitWorktreeError> {
        let approval = approvals
            .take()
            .map_err(|error| GitWorktreeError::ApprovalStore(error.to_string()))?;
        self.commit_approved(result, &approval, audit)
    }

    /// Removes this worktree only after a durable audit start record.
    /// The operation remains non-forcing; failed removal is recorded when possible.
    pub fn remove_audited(self, audit: &AuditLog) -> Result<(), GitWorktreeError> {
        let step_id = audit_step_id(&self.binding.task_id);
        audit
            .append(AuditEvent {
                kind: AuditEventKind::WorkspaceRemovalStarted,
                outcome: AuditOutcome::Allowed,
                step_id: step_id.clone(),
                resource_path: None,
                input_bytes: 0,
                output_bytes: 0,
                duration_ms: 0,
            })
            .map_err(|error| {
                GitWorktreeError::Audit(format!(
                    "worktree was not removed because its removal could not be audited: {error}"
                ))
            })?;

        match self.remove() {
            Ok(()) => audit
                .append(AuditEvent {
                    kind: AuditEventKind::WorkspaceRemoved,
                    outcome: AuditOutcome::Succeeded,
                    step_id,
                    resource_path: None,
                    input_bytes: 0,
                    output_bytes: 0,
                    duration_ms: 0,
                })
                .map(|_| ())
                .map_err(|error| {
                    GitWorktreeError::Audit(format!(
                        "worktree was removed but its final audit record failed: {error}"
                    ))
                }),
            Err(error) => {
                let audit_failure = audit
                    .append(AuditEvent {
                        kind: AuditEventKind::WorkspaceRemovalFailed,
                        outcome: AuditOutcome::Failed,
                        step_id,
                        resource_path: None,
                        input_bytes: 0,
                        output_bytes: 0,
                        duration_ms: 0,
                    })
                    .err()
                    .map(|audit_error| {
                        format!("; removal failure audit also failed: {audit_error}")
                    })
                    .unwrap_or_default();
                Err(match error {
                    GitWorktreeError::Git(message) => {
                        GitWorktreeError::Git(format!("{message}{audit_failure}"))
                    }
                    other => GitWorktreeError::Audit(format!("{other}{audit_failure}")),
                })
            }
        }
    }

    /// Remove only this registered worktree. Git refuses removal when it
    /// contains uncommitted changes; force is intentionally never used.
    pub fn remove(self) -> Result<(), GitWorktreeError> {
        let current = fs::canonicalize(&self.path)
            .map_err(|error| GitWorktreeError::Io(error.to_string()))?;
        if current != self.path || !current.starts_with(&self.managed_parent) {
            return Err(GitWorktreeError::EscapedWorkspace);
        }
        #[cfg(windows)]
        let git_worktree_path = windows_git_path(&current).map_err(GitWorktreeError::Git)?;
        #[cfg(not(windows))]
        let git_worktree_path = current.clone();

        git_output(
            &self.repository,
            [
                OsStr::new("worktree"),
                OsStr::new("remove"),
                git_worktree_path.as_os_str(),
            ],
        )
        .map_err(GitWorktreeError::Git)?;
        Ok(())
    }
}

fn audit_step_id(task_id: &str) -> Option<String> {
    if task_id.len() <= danai_audit::MAX_AUDIT_STEP_ID_BYTES
        && task_id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !task_id.starts_with('-')
        && !task_id.ends_with('-')
        && !task_id.contains("--")
    {
        Some(task_id.to_owned())
    } else {
        None
    }
}

fn remove_created_worktree(repository: &Path, path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    let git_worktree_path = windows_git_path(path)?;
    #[cfg(not(windows))]
    let git_worktree_path = path.to_path_buf();

    git_output(
        repository,
        [
            OsStr::new("worktree"),
            OsStr::new("remove"),
            git_worktree_path.as_os_str(),
        ],
    )
    .map(|_| ())
}

fn validate_binding(binding: &WorkspaceBinding) -> Result<(), GitWorktreeError> {
    for value in [
        &binding.task_id,
        &binding.base_revision,
        &binding.workspace_id,
    ] {
        if value.is_empty()
            || value.len() > MAX_WORKSPACE_BINDING_BYTES
            || value.chars().any(char::is_control)
        {
            return Err(GitWorktreeError::InvalidBinding);
        }
    }
    if !binding
        .task_id
        .bytes()
        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        || binding.task_id.starts_with('-')
    {
        return Err(GitWorktreeError::InvalidBinding);
    }
    Ok(())
}

fn validate_revision(revision: &str) -> Result<(), GitWorktreeError> {
    if !matches!(revision.len(), 40 | 64) || !revision.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(GitWorktreeError::InvalidRevision);
    }
    Ok(())
}

fn validate_private_directory(path: &Path) -> Result<(), GitWorktreeError> {
    let metadata =
        fs::symlink_metadata(path).map_err(|error| GitWorktreeError::Io(error.to_string()))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(GitWorktreeError::InvalidWorkspaceParent);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(GitWorktreeError::InvalidWorkspaceParent);
        }
    }
    Ok(())
}

#[cfg(windows)]
fn windows_git_path(path: &Path) -> Result<PathBuf, String> {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    const EXTENDED_PREFIX: [u16; 4] = [b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];
    const EXTENDED_UNC_PREFIX: [u16; 8] = [
        b'\\' as u16,
        b'\\' as u16,
        b'?' as u16,
        b'\\' as u16,
        b'U' as u16,
        b'N' as u16,
        b'C' as u16,
        b'\\' as u16,
    ];

    if wide.starts_with(&EXTENDED_UNC_PREFIX) {
        let mut normal = vec![b'\\' as u16, b'\\' as u16];
        normal.extend_from_slice(&wide[EXTENDED_UNC_PREFIX.len()..]);
        return Ok(PathBuf::from(OsString::from_wide(&normal)));
    }
    if wide.starts_with(&EXTENDED_PREFIX) {
        let normal = &wide[EXTENDED_PREFIX.len()..];
        if normal.get(1) != Some(&(b':' as u16)) {
            return Err("unsupported Windows extended path namespace".to_owned());
        }
        return Ok(PathBuf::from(OsString::from_wide(normal)));
    }
    Ok(path.to_path_buf())
}

fn git_output<I, S>(repository: &Path, args: I) -> Result<String, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    #[cfg(windows)]
    let repository = windows_git_path(repository)?;
    let output: Output = Command::new("git")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_CONFIG")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_SSH_COMMAND")
        .env_remove("GIT_ASKPASS")
        .env_remove("SSH_ASKPASS")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "core.hooksPath")
        .env(
            "GIT_CONFIG_VALUE_0",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .arg("-C")
        .arg(repository)
        .args(args)
        .output()
        .map_err(|error| format!("could not start Git: {error}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .trim_end()
        .to_owned())
}

#[cfg(all(test, windows))]
mod windows_path_tests {
    use super::*;

    #[test]
    fn strips_extended_length_prefix_for_git() {
        let path = Path::new(r"\\?\C:\Users\runner\AppData\Local\Temp\repo");
        assert_eq!(
            windows_git_path(path).expect("convert Windows path"),
            PathBuf::from(r"C:\Users\runner\AppData\Local\Temp\repo")
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "danai-worktree-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).expect("create temp root");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
                    .expect("restrict temp root");
            }
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn git(root: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn fixture() -> (TempDir, PathBuf, PathBuf, WorkspaceBinding) {
        let temp = TempDir::new();
        let repository = temp.0.join("repository");
        let parent = temp.0.join("workspaces");
        fs::create_dir(&repository).expect("create repository");
        fs::create_dir(&parent).expect("create managed parent");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&repository, fs::Permissions::from_mode(0o700))
                .expect("restrict repository");
            fs::set_permissions(&parent, fs::Permissions::from_mode(0o700))
                .expect("restrict workspaces");
        }
        git(&repository, &["init", "-q"]);
        git(
            &repository,
            &["config", "user.email", "danai-test@example.invalid"],
        );
        git(&repository, &["config", "user.name", "DANAI test"]);
        fs::write(repository.join("source.txt"), "base\n").expect("write source");
        git(&repository, &["add", "source.txt"]);
        git(&repository, &["commit", "-qm", "base"]);
        let revision = git(&repository, &["rev-parse", "HEAD"]);
        let binding = WorkspaceBinding {
            task_id: "task-123".to_owned(),
            base_revision: revision,
            workspace_id: "workspace-123".to_owned(),
        };
        (temp, repository, parent, binding)
    }

    fn approved_result(
        binding: &WorkspaceBinding,
    ) -> (
        std::collections::BTreeMap<String, String>,
        danai_patch::PatchApplicationBinding,
        danai_patch::PatchApplicationResult,
    ) {
        use danai_patch::{
            PatchApplicationRequest, apply_reviewed_patch_to_snapshot, confirm_patch_application,
        };
        use danai_planner::{PathScope, PlanStep, RiskLevel};
        use danai_policy::{Policy, PolicySession};

        let mut source = std::collections::BTreeMap::new();
        source.insert("source.txt".to_owned(), "base\n".to_owned());
        let patch_binding = danai_patch::PatchApplicationBinding {
            task_id: binding.task_id.clone(),
            base_revision: binding.base_revision.clone(),
            workspace_id: binding.workspace_id.clone(),
        };
        let step = PlanStep {
            id: "edit-source".to_owned(),
            title: "Edit source".to_owned(),
            description: "Apply an approved source change.".to_owned(),
            dependencies: Vec::new(),
            path_scopes: vec![PathScope {
                path: "source.txt".to_owned(),
                include_descendants: false,
            }],
            verification: Vec::new(),
            risk: RiskLevel::Low,
        };
        let patch = "diff --git a/source.txt b/source.txt\nindex 1234567..abcdef0 100644\n--- a/source.txt\n+++ b/source.txt\n@@ -1 +1,2 @@\n base\n+approved\n";
        let approval = confirm_patch_application(patch, &patch_binding, &step, &source)
            .expect("confirm patch");
        let mut review = PolicySession::new(Policy::default()).expect("review policy");
        let mut apply = PolicySession::new(Policy {
            allow_patch_application: true,
            ..Policy::default()
        })
        .expect("apply policy");
        let result = apply_reviewed_patch_to_snapshot(
            PatchApplicationRequest {
                patch,
                step: &step,
                high_risk_approved: false,
                binding: &patch_binding,
                approval: &approval,
                source_files: &source,
            },
            &mut review,
            &mut apply,
        )
        .expect("apply approved patch");
        (source, patch_binding, result)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn commits_only_explicitly_approved_patch_and_records_commit_identity() {
        let (_temp, repository, parent, binding) = fixture();
        let worktree =
            GitWorktree::create(&repository, &parent, binding.clone()).expect("create worktree");
        let (source, patch_binding, result) = approved_result(&binding);
        let mut root = worktree.open_workspace_root().expect("open workspace");
        root.apply_patch_result(&source, &result, &patch_binding)
            .expect("apply patch");
        // End the workspace capability's lifetime before Git inspects the worktree.
        {
            let _root = root;
        }

        assert!(matches!(
            worktree.confirm_commit(&result, false),
            Err(GitWorktreeError::IdentityMismatch)
        ));
        let approval = worktree
            .confirm_commit(&result, true)
            .expect("confirm commit");
        let audit_path = parent.join("commit-audit.jsonl");
        let audit = AuditLog::open(&audit_path).expect("open audit");

        let commit = worktree
            .commit_approved(&result, &approval, &audit)
            .expect("commit approved patch");

        assert_eq!(commit.parent_revision, binding.base_revision);
        assert_eq!(
            git(&repository, &["rev-parse", "HEAD"]),
            binding.base_revision
        );
        assert_eq!(
            git(worktree.path(), &["rev-parse", "HEAD"]),
            commit.commit_id
        );
        assert_eq!(
            fs::read_to_string(worktree.path().join("source.txt")).expect("read committed file"),
            "base\napproved\n"
        );
        assert_eq!(
            AuditLog::verify(&audit_path)
                .expect("verify audit")
                .record_count,
            2
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn commits_from_single_use_durable_approval() {
        let (_temp, repository, parent, binding) = fixture();
        let worktree =
            GitWorktree::create(&repository, &parent, binding.clone()).expect("create worktree");
        let (source, patch_binding, result) = approved_result(&binding);
        let mut root = worktree.open_workspace_root().expect("open workspace");
        root.apply_patch_result(&source, &result, &patch_binding)
            .expect("apply patch");
        // End the workspace capability's lifetime before Git inspects the worktree.
        {
            let _root = root;
        }

        let approval = worktree
            .confirm_commit(&result, true)
            .expect("explicitly confirm commit");
        let approval_path = parent.join("commit-approval.json");
        let approvals =
            WorkspaceCommitApprovalStore::open(&approval_path).expect("open approval store");
        approvals.save(&approval).expect("persist approval");
        let audit_path = parent.join("durable-commit-audit.jsonl");
        let audit = AuditLog::open(&audit_path).expect("open audit");

        let commit = worktree
            .commit_approved_from_store(&result, &approvals, &audit)
            .expect("commit using durable approval");

        assert_eq!(commit.parent_revision, binding.base_revision);
        assert_eq!(
            git(worktree.path(), &["rev-parse", "HEAD"]),
            commit.commit_id
        );
        assert!(
            !approval_path.exists(),
            "approval is consumed before commit"
        );
        assert_eq!(
            approvals.take().expect_err("approval cannot be replayed"),
            super::super::CommitApprovalStoreError::NotFound
        );
        assert_eq!(
            AuditLog::verify(&audit_path)
                .expect("verify audit")
                .record_count,
            2
        );
    }

    #[test]
    fn creates_detached_task_worktree_without_changing_source_checkout() {
        let (_temp, repository, parent, binding) = fixture();
        let worktree =
            GitWorktree::create(&repository, &parent, binding.clone()).expect("create worktree");
        assert_eq!(
            fs::read_to_string(repository.join("source.txt")).expect("source"),
            "base\n"
        );
        assert_eq!(
            fs::read_to_string(worktree.path().join("source.txt")).expect("worktree"),
            "base\n"
        );
        assert_eq!(worktree.binding(), &binding);
        #[cfg(target_os = "linux")]
        {
            let root = worktree
                .open_workspace_root()
                .expect("open bound workspace root");
            assert_eq!(root.binding(), &binding);
        }
        worktree.remove().expect("remove clean worktree");
    }

    #[test]
    fn reopens_existing_task_worktree_after_process_restart() {
        let (_temp, repository, parent, binding) = fixture();
        let created = GitWorktree::create(&repository, &parent, binding.clone())
            .expect("create task worktree");
        let expected_path = created.path().to_path_buf();
        drop(created);

        let reopened = GitWorktree::open_existing(&repository, &parent, binding.clone())
            .expect("reopen existing task worktree");
        assert_eq!(reopened.path(), expected_path);
        assert_eq!(reopened.binding(), &binding);
        let state = reopened.inspect().expect("inspect reopened worktree");
        assert!(state.clean);
        assert_eq!(state.head_revision, binding.base_revision);
        reopened.remove().expect("remove reopened worktree");
    }

    #[test]
    fn refuses_to_reopen_worktree_with_mismatched_base_revision() {
        let (_temp, repository, parent, binding) = fixture();
        let worktree = GitWorktree::create(&repository, &parent, binding.clone())
            .expect("create task worktree");
        drop(worktree);

        fs::write(repository.join("later.txt"), "later\n").expect("write later file");
        git(&repository, &["add", "later.txt"]);
        git(&repository, &["commit", "-qm", "later"]);
        let mut mismatched = binding;
        mismatched.base_revision = git(&repository, &["rev-parse", "HEAD"]);

        assert!(matches!(
            GitWorktree::open_existing(&repository, &parent, mismatched),
            Err(GitWorktreeError::IdentityMismatch)
        ));
    }

    #[test]
    fn audited_creation_records_worktree_before_returning() {
        let (_temp, repository, parent, binding) = fixture();
        let audit_path = parent.join("audit.jsonl");
        let audit = AuditLog::open(&audit_path).expect("open audit log");

        let worktree = GitWorktree::create_audited(&repository, &parent, binding, &audit)
            .expect("create audited worktree");

        assert!(worktree.path().is_dir());
        assert_eq!(
            AuditLog::verify(&audit_path)
                .expect("verify audit chain")
                .record_count,
            1
        );
        worktree.remove().expect("remove clean worktree");
    }

    #[test]
    fn audited_creation_removes_worktree_when_creation_record_fails() {
        let (_temp, repository, parent, binding) = fixture();
        let audit_path = parent.join("audit.jsonl");
        let audit = AuditLog::open(&audit_path).expect("open audit log");
        fs::write(&audit_path, b"corrupt\\n").expect("corrupt audit log");

        assert!(matches!(
            GitWorktree::create_audited(&repository, &parent, binding, &audit),
            Err(GitWorktreeError::Audit(_))
        ));
        assert!(!parent.join("task-task-123").exists());
    }

    #[test]
    fn audited_removal_records_start_and_success() {
        let (_temp, repository, parent, binding) = fixture();
        let audit_path = parent.join("audit.jsonl");
        let audit = AuditLog::open(&audit_path).expect("open audit log");
        let worktree = GitWorktree::create_audited(&repository, &parent, binding, &audit)
            .expect("create audited worktree");
        let path = worktree.path().to_path_buf();

        worktree
            .remove_audited(&audit)
            .expect("remove and audit worktree");

        assert!(!path.exists());
        let verification = AuditLog::verify(&audit_path).expect("verify audit chain");
        assert_eq!(verification.record_count, 3);
    }

    #[test]
    fn audited_removal_does_not_remove_worktree_when_start_audit_fails() {
        let (_temp, repository, parent, binding) = fixture();
        let audit_path = parent.join("audit.jsonl");
        let audit = AuditLog::open(&audit_path).expect("open audit log");
        let worktree = GitWorktree::create(&repository, &parent, binding).expect("create worktree");
        let path = worktree.path().to_path_buf();
        fs::write(&audit_path, b"corrupt\\n").expect("corrupt audit log");

        assert!(matches!(
            worktree.remove_audited(&audit),
            Err(GitWorktreeError::Audit(_))
        ));
        assert!(path.is_dir(), "worktree must remain when start audit fails");
        git(
            &repository,
            &["worktree", "remove", path.to_str().expect("worktree path")],
        );
    }

    #[test]
    fn audited_removal_records_failure_and_preserves_dirty_worktree() {
        let (_temp, repository, parent, binding) = fixture();
        let audit_path = parent.join("audit.jsonl");
        let audit = AuditLog::open(&audit_path).expect("open audit log");
        let worktree = GitWorktree::create_audited(&repository, &parent, binding, &audit)
            .expect("create audited worktree");
        let path = worktree.path().to_path_buf();
        fs::write(path.join("source.txt"), "uncommitted\\n").expect("modify task workspace");

        assert!(matches!(
            worktree.remove_audited(&audit),
            Err(GitWorktreeError::Git(_))
        ));
        assert!(path.is_dir());
        assert_eq!(
            AuditLog::verify(&audit_path)
                .expect("verify audit chain")
                .record_count,
            3
        );
    }

    #[test]
    fn inspect_reports_dirty_state_without_mutating_the_worktree() {
        let (_temp, repository, parent, binding) = fixture();
        let worktree = GitWorktree::create(&repository, &parent, binding).expect("create worktree");
        let clean = worktree.inspect().expect("inspect clean worktree");
        assert!(clean.clean);
        assert_eq!(clean.dirty_entries, 0);
        assert_eq!(clean.head_revision, clean.base_revision);

        fs::write(worktree.path().join("source.txt"), "task change\n").expect("modify task file");
        fs::write(worktree.path().join("untracked.txt"), "keep me\n").expect("add untracked file");
        let dirty = worktree.inspect().expect("inspect dirty worktree");
        assert!(!dirty.clean);
        assert_eq!(dirty.dirty_entries, 2);
        assert_eq!(
            fs::read_to_string(worktree.path().join("source.txt")).expect("read change"),
            "task change\n"
        );
        assert_eq!(
            fs::read_to_string(repository.join("source.txt")).expect("read source"),
            "base\n"
        );
    }

    #[test]
    fn inspect_rejects_worktree_head_that_no_longer_matches_its_binding() {
        let (_temp, repository, parent, binding) = fixture();
        let worktree = GitWorktree::create(&repository, &parent, binding).expect("create worktree");
        git(
            worktree.path(),
            &["config", "user.email", "danai-test@example.invalid"],
        );
        git(worktree.path(), &["config", "user.name", "DANAI test"]);
        fs::write(worktree.path().join("source.txt"), "different base\n").expect("change file");
        git(worktree.path(), &["add", "source.txt"]);
        git(worktree.path(), &["commit", "-qm", "unexpected commit"]);

        assert_eq!(
            worktree.inspect().expect_err("reject changed HEAD"),
            GitWorktreeError::IdentityMismatch
        );
    }

    #[test]
    fn rejects_path_traversal_task_identifiers_and_untrusted_revisions() {
        let (_temp, repository, parent, mut binding) = fixture();
        binding.task_id = "../outside".to_owned();
        assert!(matches!(
            GitWorktree::create(&repository, &parent, binding),
            Err(GitWorktreeError::InvalidBinding)
        ));

        let (_temp, repository, parent, mut binding) = fixture();
        binding.base_revision = "--help".to_owned();
        assert!(matches!(
            GitWorktree::create(&repository, &parent, binding),
            Err(GitWorktreeError::InvalidRevision)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_managed_parent() {
        use std::os::unix::fs::symlink;

        let (_temp, repository, parent, binding) = fixture();
        let link = parent.with_extension("link");
        symlink(&parent, &link).expect("create parent symlink");
        assert!(matches!(
            GitWorktree::create(&repository, &link, binding),
            Err(GitWorktreeError::InvalidWorkspaceParent)
        ));
    }

    #[test]
    fn refuses_shared_workspace_parent_and_existing_task_directory() {
        let (_temp, repository, parent, binding) = fixture();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&parent, fs::Permissions::from_mode(0o755))
                .expect("make parent shared");
            assert!(matches!(
                GitWorktree::create(&repository, &parent, binding.clone()),
                Err(GitWorktreeError::InvalidWorkspaceParent)
            ));
            fs::set_permissions(&parent, fs::Permissions::from_mode(0o700))
                .expect("make parent private");
        }
        fs::create_dir(parent.join("task-task-123")).expect("reserve path");
        assert!(matches!(
            GitWorktree::create(&repository, &parent, binding),
            Err(GitWorktreeError::AlreadyExists)
        ));
    }

    #[test]
    fn refuses_to_force_remove_a_dirty_worktree() {
        let (_temp, repository, parent, binding) = fixture();
        let worktree = GitWorktree::create(&repository, &parent, binding).expect("create worktree");
        fs::write(worktree.path().join("source.txt"), "uncommitted\n").expect("modify worktree");
        assert!(matches!(worktree.remove(), Err(GitWorktreeError::Git(_))));
    }
}
