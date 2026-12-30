//! Durable, bounded task-scoped orchestration checkpoint snapshots.
//!
//! Checkpoints are stored separately from the append-only lifecycle ledger so
//! the scheduler's larger bounded payloads do not inflate lifecycle records.
//! Each snapshot is checksummed and atomically replaced under an OS file lock.

#![forbid(unsafe_code)]

use danai_core::TaskId;
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_CHECKPOINT_BYTES: usize = 1024 * 1024;
pub const MAX_CHECKPOINT_STORE_BYTES: u64 = 64 * 1024 * 1024;
const CHECKPOINT_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckpointStoreErrorKind {
    Io,
    InvalidPath,
    InvalidCheckpoint,
    CheckpointTooLarge,
    CorruptStore,
    Lock,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointStoreError {
    pub kind: CheckpointStoreErrorKind,
    message: String,
}

impl CheckpointStoreError {
    fn new(kind: CheckpointStoreErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl Display for CheckpointStoreError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{:?}: {}", self.kind, self.message)
    }
}

impl Error for CheckpointStoreError {}

impl From<std::io::Error> for CheckpointStoreError {
    fn from(error: std::io::Error) -> Self {
        Self::new(CheckpointStoreErrorKind::Io, error.to_string())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckpointEntry {
    sha256: String,
    payload: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckpointDocument {
    schema_version: u32,
    entries: BTreeMap<String, CheckpointEntry>,
}

impl Default for CheckpointDocument {
    fn default() -> Self {
        Self {
            schema_version: CHECKPOINT_SCHEMA_VERSION,
            entries: BTreeMap::new(),
        }
    }
}

/// Process-safe store for the latest checkpoint of each existing task ID.
#[derive(Debug)]
pub struct TaskCheckpointStore {
    path: PathBuf,
    lock: Mutex<File>,
}

impl TaskCheckpointStore {
    /// Opens a checkpoint document. Its parent directory must already exist.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, CheckpointStoreError> {
        let path = path.as_ref();
        let file_name = path.file_name().ok_or_else(|| {
            CheckpointStoreError::new(
                CheckpointStoreErrorKind::InvalidPath,
                "checkpoint path has no file name",
            )
        })?;
        let parent = path
            .parent()
            .filter(|value| !value.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let parent = parent.canonicalize().map_err(|error| {
            CheckpointStoreError::new(CheckpointStoreErrorKind::InvalidPath, error.to_string())
        })?;
        let path = parent.join(file_name);
        validate_existing_file(&path)?;

        let lock_path = path.with_extension("lock");
        validate_existing_file(&lock_path)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let lock = options.open(&lock_path)?;
        validate_open_file(&lock)?;
        let store = Self {
            path,
            lock: Mutex::new(lock),
        };
        {
            let guard = store.lock.lock().map_err(|_| {
                CheckpointStoreError::new(
                    CheckpointStoreErrorKind::Lock,
                    "checkpoint lock mutex poisoned",
                )
            })?;
            FileExt::lock_shared(&*guard).map_err(|error| {
                CheckpointStoreError::new(CheckpointStoreErrorKind::Lock, error.to_string())
            })?;
            let result = store.read_document();
            let unlock = FileExt::unlock(&*guard).map_err(|error| {
                CheckpointStoreError::new(CheckpointStoreErrorKind::Lock, error.to_string())
            });
            result?;
            unlock?;
        }
        Ok(store)
    }

    /// Atomically replaces one task's checkpoint after validating its size and UTF-8 encoding.
    pub fn save(&self, task_id: TaskId, checkpoint: &[u8]) -> Result<(), CheckpointStoreError> {
        if checkpoint.len() > MAX_CHECKPOINT_BYTES {
            return Err(CheckpointStoreError::new(
                CheckpointStoreErrorKind::CheckpointTooLarge,
                "orchestration checkpoint exceeds its byte limit",
            ));
        }
        let payload = std::str::from_utf8(checkpoint).map_err(|_| {
            CheckpointStoreError::new(
                CheckpointStoreErrorKind::InvalidCheckpoint,
                "checkpoint must be UTF-8 JSON",
            )
        })?;
        serde_json::from_slice::<serde_json::Value>(checkpoint).map_err(|_| {
            CheckpointStoreError::new(
                CheckpointStoreErrorKind::InvalidCheckpoint,
                "checkpoint must contain valid JSON",
            )
        })?;
        let digest = Sha256::digest(checkpoint);
        let entry = CheckpointEntry {
            sha256: format!("{digest:x}"),
            payload: payload.to_owned(),
        };
        self.with_exclusive(|document| {
            document.entries.insert(task_id.to_string(), entry);
            self.write_document(document)
        })
    }

    /// Loads and verifies one task's latest checkpoint.
    pub fn load(&self, task_id: TaskId) -> Result<Option<Vec<u8>>, CheckpointStoreError> {
        self.with_shared(|document| {
            let Some(entry) = document.entries.get(&task_id.to_string()) else {
                return Ok(None);
            };
            let bytes = entry.payload.as_bytes();
            let digest = Sha256::digest(bytes);
            if entry.sha256 != format!("{digest:x}") || bytes.len() > MAX_CHECKPOINT_BYTES {
                return Err(CheckpointStoreError::new(
                    CheckpointStoreErrorKind::CorruptStore,
                    "checkpoint checksum or size is invalid",
                ));
            }
            Ok(Some(bytes.to_vec()))
        })
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn with_shared<T>(
        &self,
        operation: impl FnOnce(&CheckpointDocument) -> Result<T, CheckpointStoreError>,
    ) -> Result<T, CheckpointStoreError> {
        let guard = self.lock.lock().map_err(|_| {
            CheckpointStoreError::new(
                CheckpointStoreErrorKind::Lock,
                "checkpoint lock mutex poisoned",
            )
        })?;
        FileExt::lock_shared(&*guard).map_err(|error| {
            CheckpointStoreError::new(CheckpointStoreErrorKind::Lock, error.to_string())
        })?;
        let result = self
            .read_document()
            .and_then(|document| operation(&document));
        let unlock = FileExt::unlock(&*guard).map_err(|error| {
            CheckpointStoreError::new(CheckpointStoreErrorKind::Lock, error.to_string())
        });
        match (result, unlock) {
            (Ok(value), Ok(())) => Ok(value),
            (Err(error), _) => Err(error),
            (Ok(_), Err(error)) => Err(error),
        }
    }

    fn with_exclusive<T>(
        &self,
        operation: impl FnOnce(&mut CheckpointDocument) -> Result<T, CheckpointStoreError>,
    ) -> Result<T, CheckpointStoreError> {
        let guard = self.lock.lock().map_err(|_| {
            CheckpointStoreError::new(
                CheckpointStoreErrorKind::Lock,
                "checkpoint lock mutex poisoned",
            )
        })?;
        FileExt::lock_exclusive(&*guard).map_err(|error| {
            CheckpointStoreError::new(CheckpointStoreErrorKind::Lock, error.to_string())
        })?;
        let result = self
            .read_document()
            .and_then(|mut document| operation(&mut document));
        let unlock = FileExt::unlock(&*guard).map_err(|error| {
            CheckpointStoreError::new(CheckpointStoreErrorKind::Lock, error.to_string())
        });
        match (result, unlock) {
            (Ok(value), Ok(())) => Ok(value),
            (Err(error), _) => Err(error),
            (Ok(_), Err(error)) => Err(error),
        }
    }

    fn read_document(&self) -> Result<CheckpointDocument, CheckpointStoreError> {
        validate_existing_file(&self.path)?;
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW);
        }
        let mut file = match options.open(&self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(CheckpointDocument::default());
            }
            Err(error) => return Err(error.into()),
        };
        validate_open_file(&file)?;
        let size = file.metadata()?.len();
        if size > MAX_CHECKPOINT_STORE_BYTES {
            return Err(CheckpointStoreError::new(
                CheckpointStoreErrorKind::CheckpointTooLarge,
                "checkpoint store exceeds its byte limit",
            ));
        }
        let mut bytes = Vec::with_capacity(size as usize);
        (&mut file)
            .take(MAX_CHECKPOINT_STORE_BYTES.saturating_add(1))
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 != size || bytes.len() as u64 > MAX_CHECKPOINT_STORE_BYTES {
            return Err(CheckpointStoreError::new(
                CheckpointStoreErrorKind::CorruptStore,
                "checkpoint store changed or exceeded its limit while being read",
            ));
        }
        if bytes.is_empty() {
            return Ok(CheckpointDocument::default());
        }
        let document: CheckpointDocument = serde_json::from_slice(&bytes).map_err(|_| {
            CheckpointStoreError::new(
                CheckpointStoreErrorKind::CorruptStore,
                "checkpoint store JSON is invalid",
            )
        })?;
        if document.schema_version != CHECKPOINT_SCHEMA_VERSION
            || serde_json::to_vec(&document).map_err(|error| {
                CheckpointStoreError::new(CheckpointStoreErrorKind::CorruptStore, error.to_string())
            })? != bytes
        {
            return Err(CheckpointStoreError::new(
                CheckpointStoreErrorKind::CorruptStore,
                "checkpoint store schema or canonical encoding is invalid",
            ));
        }
        for (id, entry) in &document.entries {
            if id.parse::<TaskId>().is_err()
                || entry.payload.len() > MAX_CHECKPOINT_BYTES
                || entry.sha256.len() != 64
                || entry.sha256.bytes().any(|byte| !byte.is_ascii_hexdigit())
                || entry.sha256 != format!("{:x}", Sha256::digest(entry.payload.as_bytes()))
            {
                return Err(CheckpointStoreError::new(
                    CheckpointStoreErrorKind::CorruptStore,
                    "checkpoint entry identity, size, or checksum is invalid",
                ));
            }
        }
        Ok(document)
    }

    fn write_document(&self, document: &CheckpointDocument) -> Result<(), CheckpointStoreError> {
        let bytes = serde_json::to_vec(document).map_err(|error| {
            CheckpointStoreError::new(
                CheckpointStoreErrorKind::InvalidCheckpoint,
                error.to_string(),
            )
        })?;
        if bytes.len() as u64 > MAX_CHECKPOINT_STORE_BYTES {
            return Err(CheckpointStoreError::new(
                CheckpointStoreErrorKind::CheckpointTooLarge,
                "checkpoint store would exceed its byte limit",
            ));
        }
        validate_existing_file(&self.path)?;
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| {
                CheckpointStoreError::new(
                    CheckpointStoreErrorKind::Io,
                    "system clock is before Unix epoch",
                )
            })?
            .as_nanos();
        let temp_path = self
            .path
            .with_extension(format!("tmp-{}-{timestamp}", std::process::id()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let write_result = (|| -> Result<(), CheckpointStoreError> {
            let mut file = options.open(&temp_path)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            validate_existing_file(&self.path)?;

            #[cfg(windows)]
            {
                // Windows does not replace an existing destination with std::fs::rename.
                // Use the platform replace primitive so checkpoints remain atomic.
                use std::ffi::OsStr;
                use std::os::windows::ffi::OsStrExt;
                use std::ptr;

                #[link(name = "Kernel32")]
                unsafe extern "system" {
                    fn ReplaceFileW(
                        replaced_file_name: *const u16,
                        replacement_file_name: *const u16,
                        backup_file_name: *const u16,
                        replace_flags: u32,
                        exclude: *mut core::ffi::c_void,
                        reserved: *mut core::ffi::c_void,
                    ) -> i32;
                }

                let destination: Vec<u16> = self
                    .path
                    .as_os_str()
                    .encode_wide()
                    .chain(Some(0))
                    .collect();
                let replacement: Vec<u16> = temp_path
                    .as_os_str()
                    .encode_wide()
                    .chain(Some(0))
                    .collect();
                let replaced = unsafe {
                    ReplaceFileW(
                        destination.as_ptr(),
                        replacement.as_ptr(),
                        ptr::null(),
                        0,
                        ptr::null_mut(),
                        ptr::null_mut(),
                    )
                };
                if replaced == 0 {
                    return Err(std::io::Error::last_os_error().into());
                }
            }

            #[cfg(not(windows))]
            {
                fs::rename(&temp_path, &self.path)?;
            }

            #[cfg(unix)]
            if let Some(parent) = self.path.parent() {
                File::open(parent)?.sync_all()?;
            }
            Ok(())
        })();
        if write_result.is_err() {
            let _ = fs::remove_file(&temp_path);
        }
        write_result
    }
}

fn validate_existing_file(path: &Path) -> Result<(), CheckpointStoreError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(CheckpointStoreError::new(
                    CheckpointStoreErrorKind::InvalidPath,
                    "checkpoint store path must be a regular non-symlink file",
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if metadata.nlink() > 1 || metadata.mode() & 0o077 != 0 {
                    return Err(CheckpointStoreError::new(
                        CheckpointStoreErrorKind::InvalidPath,
                        "checkpoint store files must be private and have no hard links",
                    ));
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

fn validate_open_file(file: &File) -> Result<(), CheckpointStoreError> {
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(CheckpointStoreError::new(
            CheckpointStoreErrorKind::InvalidPath,
            "checkpoint lock must be a regular file",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() > 1 || metadata.mode() & 0o077 != 0 {
            return Err(CheckpointStoreError::new(
                CheckpointStoreErrorKind::InvalidPath,
                "checkpoint lock must be private and have no hard links",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn paths(label: &str) -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "danai-checkpoint-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        fs::create_dir_all(&root).expect("create test directory");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700))
                .expect("private directory");
        }
        (root.join("checkpoints.json"), root)
    }

    #[test]
    fn saves_and_restores_task_checkpoint_after_reopen() {
        let (path, root) = paths("roundtrip");
        let task_id = TaskId::new();
        let store = TaskCheckpointStore::open(&path).expect("open checkpoint store");
        let checkpoint = br#"{"schema_version":1,"steps":[]}"#;
        store.save(task_id, checkpoint).expect("save checkpoint");
        assert_eq!(
            store.load(task_id).expect("load checkpoint"),
            Some(checkpoint.to_vec())
        );
        drop(store);
        let reopened = TaskCheckpointStore::open(&path).expect("reopen checkpoint store");
        assert_eq!(
            reopened.load(task_id).expect("restore checkpoint"),
            Some(checkpoint.to_vec())
        );
        drop(reopened);
        fs::remove_dir_all(root).expect("remove test directory");
    }

    #[test]
    fn missing_checkpoint_is_not_created_by_read() {
        let (path, root) = paths("missing");
        let store = TaskCheckpointStore::open(&path).expect("open checkpoint store");
        assert_eq!(store.load(TaskId::new()).expect("missing checkpoint"), None);
        assert!(!path.exists());
        drop(store);
        fs::remove_dir_all(root).expect("remove test directory");
    }

    #[test]
    fn rejects_oversized_checkpoint_before_write() {
        let (path, root) = paths("oversized");
        let store = TaskCheckpointStore::open(&path).expect("open checkpoint store");
        let error = store
            .save(TaskId::new(), &[b'x'; MAX_CHECKPOINT_BYTES + 1])
            .expect_err("oversized");
        assert_eq!(error.kind, CheckpointStoreErrorKind::CheckpointTooLarge);
        drop(store);
        fs::remove_dir_all(root).expect("remove test directory");
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_checkpoint_store() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let (path, root) = paths("symlink");
        let target = root.join("target.json");
        fs::write(&target, b"{}").expect("target");
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).expect("private target");
        symlink(&target, &path).expect("create symlink");
        assert_eq!(
            TaskCheckpointStore::open(&path).expect_err("symlink").kind,
            CheckpointStoreErrorKind::InvalidPath
        );
        fs::remove_dir_all(root).expect("remove test directory");
    }
}
