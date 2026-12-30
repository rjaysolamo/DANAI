//! Durable task-to-workspace binding registry.
//!
//! The registry stores only validated workspace identity metadata. It never
//! stores repository contents, patches, credentials, or execution state.

#![forbid(unsafe_code)]

use super::{WorkspaceBinding, MAX_WORKSPACE_BINDING_BYTES};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub const MAX_WORKSPACE_REGISTRY_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceRegistryError {
    InvalidPath,
    InvalidRecord,
    AlreadyRegistered,
    NotFound,
    TooLarge,
    Io(String),
    Serialization(String),
    Lock(String),
}

impl Display for WorkspaceRegistryError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidPath => formatter.write_str("workspace registry path is not private"),
            Self::InvalidRecord => {
                formatter.write_str("workspace registry is corrupt or unsupported")
            }
            Self::AlreadyRegistered => {
                formatter.write_str("task already has a workspace binding")
            }
            Self::NotFound => formatter.write_str("task has no registered workspace"),
            Self::TooLarge => formatter.write_str("workspace registry exceeds its size limit"),
            Self::Io(message) | Self::Serialization(message) | Self::Lock(message) => {
                formatter.write_str(message)
            }
        }
    }
}
impl Error for WorkspaceRegistryError {}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistryEnvelope {
    version: u32,
    bindings: BTreeMap<String, WorkspaceBinding>,
    digest: String,
}

/// Process-safe durable registry. The parent directory must already exist and
/// be private (0700 on Unix). Registrations are immutable; changing a binding
/// requires explicit operator intervention rather than silent replacement.
#[derive(Debug)]
pub struct WorkspaceRegistry {
    path: PathBuf,
    lock_path: PathBuf,
}

impl WorkspaceRegistry {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, WorkspaceRegistryError> {
        let requested = path.as_ref();
        let name = requested
            .file_name()
            .ok_or(WorkspaceRegistryError::InvalidPath)?;
        let parent = requested
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let metadata =
            fs::symlink_metadata(parent).map_err(|e| WorkspaceRegistryError::Io(e.to_string()))?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(WorkspaceRegistryError::InvalidPath);
        }
        let parent =
            fs::canonicalize(parent).map_err(|e| WorkspaceRegistryError::Io(e.to_string()))?;
        validate_private_directory(&parent)?;
        Ok(Self {
            path: parent.join(name),
            lock_path: parent.join(format!(".{}.lock", name.to_string_lossy())),
        })
    }

    pub fn register(&self, binding: &WorkspaceBinding) -> Result<(), WorkspaceRegistryError> {
        validate_binding(binding)?;
        self.with_lock(|| {
            let mut bindings = self.read_bindings()?;
            if let Some(existing) = bindings.get(&binding.task_id) {
                return if existing == binding {
                    Ok(())
                } else {
                    Err(WorkspaceRegistryError::AlreadyRegistered)
                };
            }
            bindings.insert(binding.task_id.clone(), binding.clone());
            self.write_bindings(&bindings)
        })
    }

    pub fn get(&self, task_id: &str) -> Result<WorkspaceBinding, WorkspaceRegistryError> {
        if task_id.trim().is_empty() || task_id.len() > MAX_WORKSPACE_BINDING_BYTES {
            return Err(WorkspaceRegistryError::InvalidRecord);
        }
        self.with_lock(|| {
            self.read_bindings()?
                .remove(task_id)
                .ok_or(WorkspaceRegistryError::NotFound)
        })
    }

    fn read_bindings(&self) -> Result<BTreeMap<String, WorkspaceBinding>, WorkspaceRegistryError> {
        let metadata = match fs::symlink_metadata(&self.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(BTreeMap::new());
            }
            Err(error) => return Err(WorkspaceRegistryError::Io(error.to_string())),
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(WorkspaceRegistryError::InvalidPath);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.nlink() != 1 || metadata.mode() & 0o077 != 0 {
                return Err(WorkspaceRegistryError::InvalidPath);
            }
        }
        if metadata.len() > MAX_WORKSPACE_REGISTRY_BYTES {
            return Err(WorkspaceRegistryError::TooLarge);
        }
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        File::open(&self.path)
            .map_err(|e| WorkspaceRegistryError::Io(e.to_string()))?
            .take(MAX_WORKSPACE_REGISTRY_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| WorkspaceRegistryError::Io(e.to_string()))?;
        if bytes.len() as u64 > MAX_WORKSPACE_REGISTRY_BYTES {
            return Err(WorkspaceRegistryError::TooLarge);
        }
        let envelope: RegistryEnvelope =
            serde_json::from_slice(&bytes).map_err(|_| WorkspaceRegistryError::InvalidRecord)?;
        if envelope.version != 1 || digest(&envelope.bindings)? != envelope.digest {
            return Err(WorkspaceRegistryError::InvalidRecord);
        }
        for (task_id, binding) in &envelope.bindings {
            validate_binding(binding)?;
            if task_id != &binding.task_id {
                return Err(WorkspaceRegistryError::InvalidRecord);
            }
        }
        Ok(envelope.bindings)
    }

    fn write_bindings(
        &self,
        bindings: &BTreeMap<String, WorkspaceBinding>,
    ) -> Result<(), WorkspaceRegistryError> {
        let envelope = RegistryEnvelope {
            version: 1,
            bindings: bindings.clone(),
            digest: digest(bindings)?,
        };
        let bytes = serde_json::to_vec(&envelope)
            .map_err(|e| WorkspaceRegistryError::Serialization(e.to_string()))?;
        if bytes.len() as u64 > MAX_WORKSPACE_REGISTRY_BYTES {
            return Err(WorkspaceRegistryError::TooLarge);
        }
        let temp = self
            .path
            .with_extension(format!("tmp-{}", std::process::id()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&temp)
            .map_err(|e| WorkspaceRegistryError::Io(e.to_string()))?;
        if let Err(error) = file.write_all(&bytes).and_then(|_| file.sync_all()) {
            let _ = fs::remove_file(&temp);
            return Err(WorkspaceRegistryError::Io(error.to_string()));
        }
        drop(file);
        if let Err(error) = fs::rename(&temp, &self.path) {
            let _ = fs::remove_file(&temp);
            return Err(WorkspaceRegistryError::Io(error.to_string()));
        }
        File::open(
            self.path
                .parent()
                .ok_or(WorkspaceRegistryError::InvalidPath)?,
        )
        .and_then(|directory| directory.sync_all())
        .map_err(|e| WorkspaceRegistryError::Io(e.to_string()))
    }

    fn with_lock<T>(
        &self,
        operation: impl FnOnce() -> Result<T, WorkspaceRegistryError>,
    ) -> Result<T, WorkspaceRegistryError> {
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
            .map_err(|e| WorkspaceRegistryError::Io(e.to_string()))?;
        let metadata = lock
            .metadata()
            .map_err(|e| WorkspaceRegistryError::Io(e.to_string()))?;
        if !metadata.is_file() {
            return Err(WorkspaceRegistryError::InvalidPath);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.nlink() != 1 || metadata.mode() & 0o077 != 0 {
                return Err(WorkspaceRegistryError::InvalidPath);
            }
        }
        FileExt::lock_exclusive(&lock)
            .map_err(|e| WorkspaceRegistryError::Lock(e.to_string()))?;
        let result = operation();
        let unlock =
            FileExt::unlock(&lock).map_err(|e| WorkspaceRegistryError::Lock(e.to_string()));
        match (result, unlock) {
            (Ok(value), Ok(())) => Ok(value),
            (Err(error), _) => Err(error),
            (Ok(_), Err(error)) => Err(error),
        }
    }
}

fn validate_binding(binding: &WorkspaceBinding) -> Result<(), WorkspaceRegistryError> {
    for value in [
        &binding.task_id,
        &binding.base_revision,
        &binding.workspace_id,
    ] {
        if value.trim().is_empty()
            || value.len() > MAX_WORKSPACE_BINDING_BYTES
            || value.chars().any(char::is_control)
        {
            return Err(WorkspaceRegistryError::InvalidRecord);
        }
    }
    Ok(())
}

fn digest(bindings: &BTreeMap<String, WorkspaceBinding>) -> Result<String, WorkspaceRegistryError> {
    let bytes = serde_json::to_vec(bindings)
        .map_err(|e| WorkspaceRegistryError::Serialization(e.to_string()))?;
    let hash = Sha256::digest(bytes);
    Ok(hash.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(unix)]
fn validate_private_directory(path: &Path) -> Result<(), WorkspaceRegistryError> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = fs::metadata(path).map_err(|e| WorkspaceRegistryError::Io(e.to_string()))?;
    if metadata.permissions().mode() & 0o077 != 0 {
        return Err(WorkspaceRegistryError::InvalidPath);
    }
    Ok(())
}
#[cfg(not(unix))]
fn validate_private_directory(path: &Path) -> Result<(), WorkspaceRegistryError> {
    if fs::metadata(path)
        .map_err(|e| WorkspaceRegistryError::Io(e.to_string()))?
        .is_dir()
    {
        Ok(())
    } else {
        Err(WorkspaceRegistryError::InvalidPath)
    }
}
