//! Task-scoped Git worktree lifecycle.
//!
//! Worktrees are created beneath a caller-provisioned private directory. Git
//! is invoked with an argument vector (never through a shell), revisions are
//! restricted to full object IDs, and removal is deliberately non-forcing so
//! uncommitted task output cannot be silently discarded.

#![forbid(unsafe_code)]

use std::error::Error;
use std::ffi::OsStr;
use std::fmt::{Display, Formatter};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use super::{MAX_WORKSPACE_BINDING_BYTES, WorkspaceBinding};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitWorktreeError {
    InvalidBinding,
    InvalidRevision,
    InvalidRepository,
    InvalidWorkspaceParent,
    AlreadyExists,
    EscapedWorkspace,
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

        git_output(
            &repository,
            [
                OsStr::new("worktree"),
                OsStr::new("add"),
                OsStr::new("--detach"),
                path.as_os_str(),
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

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn binding(&self) -> &WorkspaceBinding {
        &self.binding
    }

    /// Opens the task worktree with its recorded task and workspace binding.
    pub fn open_workspace_root(&self) -> Result<super::WorkspaceRoot, super::WorkspaceError> {
        super::WorkspaceRoot::open(&self.path, self.binding.clone())
    }

    /// Remove only this registered worktree. Git refuses removal when it
    /// contains uncommitted changes; force is intentionally never used.
    pub fn remove(self) -> Result<(), GitWorktreeError> {
        let current = fs::canonicalize(&self.path)
            .map_err(|error| GitWorktreeError::Io(error.to_string()))?;
        if current != self.path || !current.starts_with(&self.managed_parent) {
            return Err(GitWorktreeError::EscapedWorkspace);
        }
        git_output(
            &self.repository,
            [
                OsStr::new("worktree"),
                OsStr::new("remove"),
                current.as_os_str(),
            ],
        )
        .map_err(GitWorktreeError::Git)?;
        Ok(())
    }
}

fn remove_created_worktree(repository: &Path, path: &Path) -> Result<(), String> {
    git_output(
        repository,
        [
            OsStr::new("worktree"),
            OsStr::new("remove"),
            path.as_os_str(),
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

fn git_output<I, S>(repository: &Path, args: I) -> Result<String, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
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
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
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
