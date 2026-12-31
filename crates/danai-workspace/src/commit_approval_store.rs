//! Durable, single-use storage for explicitly confirmed workspace commit approvals.
//!
//! The private store verifies record integrity and consumes approval before
//! returning it. A crash after consumption requires fresh operator confirmation.

#![forbid(unsafe_code)]

use super::WorkspaceCommitApproval;
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use tempfile::Builder;
use std::path::{Path, PathBuf};

pub const MAX_COMMIT_APPROVAL_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommitApprovalStoreError {
    InvalidPath,
    InvalidRecord,
    AlreadyExists,
    NotFound,
    TooLarge,
    Io(String),
    Serialization(String),
    Lock(String),
}

impl Display for CommitApprovalStoreError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidPath => formatter.write_str("commit approval store path is not private"),
            Self::InvalidRecord => {
                formatter.write_str("commit approval record is invalid or corrupt")
            }
            Self::AlreadyExists => {
                formatter.write_str("an unconsumed commit approval already exists")
            }
            Self::NotFound => formatter.write_str("no durable commit approval exists"),
            Self::TooLarge => formatter.write_str("commit approval record exceeds its size limit"),
            Self::Io(message) | Self::Serialization(message) | Self::Lock(message) => {
                formatter.write_str(message)
            }
        }
    }
}

impl Error for CommitApprovalStoreError {}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovalEnvelope {
    version: u32,
    approval: WorkspaceCommitApproval,
    digest: String,
}

/// Process-safe, single-use storage for one task-scoped commit approval.
/// The parent directory must already exist and be private (0700 on Unix).
#[derive(Debug)]
pub struct WorkspaceCommitApprovalStore {
    path: PathBuf,
    lock_path: PathBuf,
}

impl WorkspaceCommitApprovalStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, CommitApprovalStoreError> {
        let requested = path.as_ref();
        let file_name = requested
            .file_name()
            .ok_or(CommitApprovalStoreError::InvalidPath)?;
        let parent = requested
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let metadata = fs::symlink_metadata(parent)
            .map_err(|error| CommitApprovalStoreError::Io(error.to_string()))?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(CommitApprovalStoreError::InvalidPath);
        }
        let parent = fs::canonicalize(parent)
            .map_err(|error| CommitApprovalStoreError::Io(error.to_string()))?;
        validate_private_directory(&parent)?;
        let path = parent.join(file_name);
        let lock_path = parent.join(format!(".{}.lock", file_name.to_string_lossy()));
        Ok(Self { path, lock_path })
    }

    /// Persist an approval returned by the explicit operator-confirmation API.
    /// Existing approvals are never overwritten.
    pub fn save(&self, approval: &WorkspaceCommitApproval) -> Result<(), CommitApprovalStoreError> {
        validate_approval(approval)?;
        self.with_lock(|| {
            match fs::symlink_metadata(&self.path) {
                Ok(_) => return Err(CommitApprovalStoreError::AlreadyExists),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(CommitApprovalStoreError::Io(error.to_string())),
            }
            let payload = serde_json::to_vec(approval)
                .map_err(|error| CommitApprovalStoreError::Serialization(error.to_string()))?;
            if payload.len() as u64 > MAX_COMMIT_APPROVAL_BYTES {
                return Err(CommitApprovalStoreError::TooLarge);
            }
            let envelope = ApprovalEnvelope {
                version: 1,
                approval: approval.clone(),
                digest: digest(&payload),
            };
            let bytes = serde_json::to_vec(&envelope)
                .map_err(|error| CommitApprovalStoreError::Serialization(error.to_string()))?;
            if bytes.len() as u64 > MAX_COMMIT_APPROVAL_BYTES {
                return Err(CommitApprovalStoreError::TooLarge);
            }
            let parent = self
                .path
                .parent()
                .ok_or(CommitApprovalStoreError::InvalidPath)?;
            let mut temp_file = Builder::new()
                .prefix(".danai-approval-")
                .tempfile_in(parent)
                .map_err(|error| CommitApprovalStoreError::Io(error.to_string()))?;
            temp_file
                .write_all(&bytes)
                .and_then(|_| temp_file.as_file().sync_all())
                .map_err(|error| CommitApprovalStoreError::Io(error.to_string()))?;

            // The store lock and the existence check above preserve single-use
            // semantics; persist provides atomic replacement on Windows and Unix.
            temp_file
                .persist(&self.path)
                .map_err(|error| CommitApprovalStoreError::Io(error.error.to_string()))?;
            sync_parent(&self.path)
        })
    }

    /// Verify and consume the approval. A second call returns NotFound.
    pub fn take(&self) -> Result<WorkspaceCommitApproval, CommitApprovalStoreError> {
        self.with_lock(|| {
            let metadata = fs::symlink_metadata(&self.path).map_err(|error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    CommitApprovalStoreError::NotFound
                } else {
                    CommitApprovalStoreError::Io(error.to_string())
                }
            })?;
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(CommitApprovalStoreError::InvalidPath);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if metadata.nlink() != 1 || metadata.mode() & 0o077 != 0 {
                    return Err(CommitApprovalStoreError::InvalidPath);
                }
            }
            if metadata.len() > MAX_COMMIT_APPROVAL_BYTES {
                return Err(CommitApprovalStoreError::TooLarge);
            }
            let file = File::open(&self.path)
                .map_err(|error| CommitApprovalStoreError::Io(error.to_string()))?;
            let mut bytes = Vec::with_capacity(metadata.len() as usize);
            file.take(MAX_COMMIT_APPROVAL_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(|error| CommitApprovalStoreError::Io(error.to_string()))?;
            if bytes.len() as u64 > MAX_COMMIT_APPROVAL_BYTES {
                return Err(CommitApprovalStoreError::TooLarge);
            }
            let envelope: ApprovalEnvelope = serde_json::from_slice(&bytes)
                .map_err(|_| CommitApprovalStoreError::InvalidRecord)?;
            if envelope.version != 1 {
                return Err(CommitApprovalStoreError::InvalidRecord);
            }
            validate_approval(&envelope.approval)?;
            let payload = serde_json::to_vec(&envelope.approval)
                .map_err(|error| CommitApprovalStoreError::Serialization(error.to_string()))?;
            if digest(&payload) != envelope.digest {
                return Err(CommitApprovalStoreError::InvalidRecord);
            }
            fs::remove_file(&self.path)
                .map_err(|error| CommitApprovalStoreError::Io(error.to_string()))?;
            sync_parent(&self.path)?;
            Ok(envelope.approval)
        })
    }

    fn with_lock<T>(
        &self,
        operation: impl FnOnce() -> Result<T, CommitApprovalStoreError>,
    ) -> Result<T, CommitApprovalStoreError> {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        }
        let lock = options
            .open(&self.lock_path)
            .map_err(|error| CommitApprovalStoreError::Io(error.to_string()))?;
        let metadata = lock
            .metadata()
            .map_err(|error| CommitApprovalStoreError::Io(error.to_string()))?;
        if !metadata.is_file() {
            return Err(CommitApprovalStoreError::InvalidPath);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.nlink() != 1 || metadata.mode() & 0o077 != 0 {
                return Err(CommitApprovalStoreError::InvalidPath);
            }
        }
        FileExt::lock_exclusive(&lock)
            .map_err(|error| CommitApprovalStoreError::Lock(error.to_string()))?;
        let result = operation();
        let unlock = FileExt::unlock(&lock)
            .map_err(|error| CommitApprovalStoreError::Lock(error.to_string()));
        match (result, unlock) {
            (Ok(value), Ok(())) => Ok(value),
            (Err(error), _) => Err(error),
            (Ok(_), Err(error)) => Err(error),
        }
    }
}

fn validate_approval(approval: &WorkspaceCommitApproval) -> Result<(), CommitApprovalStoreError> {
    if approval.task_id.is_empty()
        || approval.task_id.len() > 256
        || !approval
            .task_id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        || (approval.base_revision.len() != 40 && approval.base_revision.len() != 64)
        || !approval
            .base_revision
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
        || approval.workspace_id.is_empty()
        || approval.workspace_id.len() > 256
        || approval.workspace_id.chars().any(char::is_control)
        || approval.patch_digest.is_empty()
        || approval.patch_digest.len() > 256
        || approval.changed_paths.is_empty()
        || approval.changed_paths.len() > 4096
        || approval.changed_paths.iter().any(|path| {
            path.is_empty()
                || path.len() > 4096
                || path.starts_with('/')
                || path.contains('\\')
                || path
                    .split('/')
                    .any(|part| part.is_empty() || part == "." || part == "..")
                || path.chars().any(char::is_control)
        })
    {
        return Err(CommitApprovalStoreError::InvalidRecord);
    }
    Ok(())
}

fn digest(bytes: &[u8]) -> String {
    let hash = Sha256::digest(bytes);
    let mut encoded = String::with_capacity(hash.len() * 2);
    for byte in hash {
        use std::fmt::Write as _;
        let _ = write!(encoded, "{byte:02x}");
    }
    encoded
}

fn sync_parent(path: &Path) -> Result<(), CommitApprovalStoreError> {
    #[cfg(unix)]
    {
        let parent = path.parent().ok_or(CommitApprovalStoreError::InvalidPath)?;
        File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| CommitApprovalStoreError::Io(error.to_string()))
    }
    #[cfg(not(unix))]
    {
        // Rust's portable file API cannot open directories for syncing on Windows.
        // The approval file itself is synced before it is atomically persisted.
        let _ = path;
        Ok(())
    }
}

fn validate_private_directory(path: &Path) -> Result<(), CommitApprovalStoreError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| CommitApprovalStoreError::Io(error.to_string()))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(CommitApprovalStoreError::InvalidPath);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(CommitApprovalStoreError::InvalidPath);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("danai-approval-store-{}-{id}", std::process::id()));
            fs::create_dir(&path).expect("create temporary directory");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
                    .expect("restrict directory");
            }
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn approval() -> WorkspaceCommitApproval {
        WorkspaceCommitApproval {
            task_id: "task-1".to_owned(),
            base_revision: "a".repeat(40),
            workspace_id: "workspace-1".to_owned(),
            patch_digest: "b".repeat(64),
            changed_paths: vec!["src/lib.rs".to_owned()],
        }
    }

    #[test]
    fn saves_and_consumes_approval_once() {
        let temp = TempDir::new();
        let store =
            WorkspaceCommitApprovalStore::open(temp.0.join("approval.json")).expect("open store");
        let expected = approval();

        store.save(&expected).expect("save approval");
        assert_eq!(store.take().expect("take approval"), expected);
        assert_eq!(
            store.take().expect_err("approval is single use"),
            CommitApprovalStoreError::NotFound
        );
    }

    #[test]
    fn concurrent_consumers_can_take_an_approval_only_once() {
        let temp = TempDir::new();
        let store =
            WorkspaceCommitApprovalStore::open(temp.0.join("approval.json")).expect("open store");
        let expected = approval();
        store.save(&expected).expect("save approval");

        let store = std::sync::Arc::new(store);
        let first_store = std::sync::Arc::clone(&store);
        let second_store = std::sync::Arc::clone(&store);
        let first = std::thread::spawn(move || first_store.take());
        let second = std::thread::spawn(move || second_store.take());

        let results = [
            first.join().expect("join first consumer"),
            second.join().expect("join second consumer"),
        ];
        let successes = results.iter().filter(|result| result.is_ok()).count();
        let missing = results
            .iter()
            .filter(|result| matches!(result, Err(CommitApprovalStoreError::NotFound)))
            .count();

        assert_eq!(successes, 1, "exactly one consumer receives approval");
        assert_eq!(missing, 1, "the competing consumer observes consumption");
        assert!(
            results
                .iter()
                .any(|result| result.as_ref().is_ok_and(|value| value == &expected)),
            "the consumed approval must be the originally saved approval"
        );
    }

    #[test]
    fn refuses_to_overwrite_unconsumed_approval() {
        let temp = TempDir::new();
        let store =
            WorkspaceCommitApprovalStore::open(temp.0.join("approval.json")).expect("open store");
        store.save(&approval()).expect("save approval");

        assert_eq!(
            store.save(&approval()).expect_err("do not overwrite"),
            CommitApprovalStoreError::AlreadyExists
        );
    }

    #[test]
    fn rejects_corrupt_approval_without_consuming_it() {
        let temp = TempDir::new();
        let path = temp.0.join("approval.json");
        let store = WorkspaceCommitApprovalStore::open(&path).expect("open store");
        store.save(&approval()).expect("save approval");
        let mut bytes = fs::read(&path).expect("read approval");
        let last = bytes.len() - 3;
        bytes[last] = if bytes[last] == b'0' { b'1' } else { b'0' };
        fs::write(&path, bytes).expect("corrupt approval");

        assert_eq!(
            store.take().expect_err("reject corruption"),
            CommitApprovalStoreError::InvalidRecord
        );
        assert!(
            path.exists(),
            "corrupt approval remains for operator investigation"
        );
    }

    #[test]
    fn rejects_unsafe_approval_paths() {
        let temp = TempDir::new();
        let mut invalid = approval();
        invalid.changed_paths = vec!["../outside".to_owned()];
        let store =
            WorkspaceCommitApprovalStore::open(temp.0.join("approval.json")).expect("open store");

        assert_eq!(
            store.save(&invalid).expect_err("reject traversal"),
            CommitApprovalStoreError::InvalidRecord
        );
    }
}
