//! Capability-rooted, no-symlink workspace reads.
//!
//! This first slice deliberately exposes read-only operations. Filesystem
//! mutation remains disabled until staged replacement and failure semantics
//! are implemented and tested separately.

#![forbid(unsafe_code)]

use danai_audit::AuditLog;
use danai_patch::{MAX_PATCH_FILES, PatchApplicationBinding, PatchApplicationResult};
use danai_scope::TaskScope;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::error::Error;
use std::fmt::{Display, Formatter};

pub const MAX_WORKSPACE_BINDING_BYTES: usize = 256;
pub const MAX_WORKSPACE_PATH_BYTES: usize = 4 * 1024;
pub const MAX_WORKSPACE_FILE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_WORKSPACE_SNAPSHOT_FILES: usize = 4_096;
pub const MAX_WORKSPACE_SNAPSHOT_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceBinding {
    pub task_id: String,
    pub base_revision: String,
    pub workspace_id: String,
}

impl WorkspaceBinding {
    fn validate(&self) -> Result<(), WorkspaceError> {
        for value in [&self.task_id, &self.base_revision, &self.workspace_id] {
            if value.trim().is_empty()
                || value.len() > MAX_WORKSPACE_BINDING_BYTES
                || value.chars().any(char::is_control)
            {
                return Err(WorkspaceError::new(
                    WorkspaceErrorKind::InvalidBinding,
                    "task, base revision, and workspace identifiers must be bounded non-empty text",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceErrorKind {
    UnsupportedPlatform,
    InvalidBinding,
    ScopeDenied,
    InvalidRoot,
    InvalidPath,
    Io,
    NotRegularFile,
    HardLinkedFile,
    FileTooLarge,
    InvalidPatchSnapshot,
    WorkspaceInvalid,
    WorkspaceConflict,
    TransactionFailed,
    Audit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceError {
    pub kind: WorkspaceErrorKind,
    message: String,
}

impl WorkspaceError {
    fn new(kind: WorkspaceErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl Display for WorkspaceError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{:?}: {}", self.kind, self.message)
    }
}

impl Error for WorkspaceError {}

/// Verifies that an M024 patch result is being considered for the exact
/// task, base revision, and workspace that received its approval.
pub fn validate_patch_application_binding(
    result: &PatchApplicationResult,
    patch_binding: &PatchApplicationBinding,
    workspace_binding: &WorkspaceBinding,
) -> Result<(), WorkspaceError> {
    workspace_binding.validate()?;
    if result.binding() != patch_binding
        || patch_binding.task_id != workspace_binding.task_id
        || patch_binding.base_revision != workspace_binding.base_revision
        || patch_binding.workspace_id != workspace_binding.workspace_id
    {
        return Err(WorkspaceError::new(
            WorkspaceErrorKind::InvalidPatchSnapshot,
            "patch approval binding does not match the retained workspace binding",
        ));
    }
    validate_patch_application_result(result)
}

/// Verifies that an M024 result is a complete, bounded replacement of the
/// supplied source snapshot and that its changed-path list is exact.
pub fn validate_patch_snapshot_transition(
    source_files: &std::collections::BTreeMap<String, String>,
    result: &PatchApplicationResult,
) -> Result<(), WorkspaceError> {
    validate_patch_application_result(result)?;
    if source_files.len() > MAX_WORKSPACE_SNAPSHOT_FILES
        || source_files.len() != result.files().len()
        || source_files.keys().ne(result.files().keys())
    {
        return Err(WorkspaceError::new(
            WorkspaceErrorKind::InvalidPatchSnapshot,
            "patch result must preserve the complete source file set",
        ));
    }

    let mut expected_changed = BTreeSet::new();
    for (path, original) in source_files {
        validate_relative_path(path)?;
        if original != &result.files()[path] {
            expected_changed.insert(path.as_str());
        }
    }
    let reported_changed: BTreeSet<&str> =
        result.changed_paths().iter().map(String::as_str).collect();
    if expected_changed != reported_changed {
        return Err(WorkspaceError::new(
            WorkspaceErrorKind::InvalidPatchSnapshot,
            "changed paths do not exactly match the snapshot content differences",
        ));
    }
    Ok(())
}

/// Validates an M024 in-memory patch result before a workspace adapter uses it.
///
/// This is validation only: it does not write, stage, or materialize files.
/// Filesystem mutation remains a separate capability that must be explicitly
/// approved and implemented by the caller.
pub fn validate_patch_application_result(
    result: &PatchApplicationResult,
) -> Result<(), WorkspaceError> {
    if !result.verify_integrity()
        || result.files().is_empty()
        || result.files().len() > MAX_WORKSPACE_SNAPSHOT_FILES
        || result.changed_paths().is_empty()
        || result.changed_paths().len() > MAX_PATCH_FILES
        || result.patch_digest().len() != 64
        || !result
            .patch_digest()
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(WorkspaceError::new(
            WorkspaceErrorKind::InvalidPatchSnapshot,
            "patch result metadata or collection bounds are invalid",
        ));
    }

    let mut total_bytes = 0usize;
    for (path, contents) in result.files() {
        validate_relative_path(path)?;
        if contents.len() > MAX_WORKSPACE_FILE_BYTES {
            return Err(WorkspaceError::new(
                WorkspaceErrorKind::FileTooLarge,
                "patch snapshot contains a file above the workspace file limit",
            ));
        }
        total_bytes = total_bytes.checked_add(contents.len()).ok_or_else(|| {
            WorkspaceError::new(
                WorkspaceErrorKind::InvalidPatchSnapshot,
                "patch snapshot byte count overflowed",
            )
        })?;
        if total_bytes > MAX_WORKSPACE_SNAPSHOT_BYTES {
            return Err(WorkspaceError::new(
                WorkspaceErrorKind::InvalidPatchSnapshot,
                "patch snapshot exceeds the aggregate workspace limit",
            ));
        }
    }

    let mut changed = BTreeSet::new();
    for path in result.changed_paths() {
        validate_relative_path(path)?;
        if !result.files().contains_key(path) || !changed.insert(path) {
            return Err(WorkspaceError::new(
                WorkspaceErrorKind::InvalidPatchSnapshot,
                "changed paths must be unique and present in the resulting snapshot",
            ));
        }
    }
    Ok(())
}

/// Validates a strictly relative, UTF-8 repository path without normalization.
pub fn validate_relative_path(path: &str) -> Result<(), WorkspaceError> {
    if path.is_empty()
        || path.len() > MAX_WORKSPACE_PATH_BYTES
        || path.starts_with('/')
        || path.contains('\\')
        || path.chars().any(char::is_control)
        || path
            .split('/')
            .next()
            .is_some_and(|component| component.contains(':'))
        || path
            .split('/')
            .any(|component| component.is_empty() || component == "." || component == "..")
    {
        return Err(WorkspaceError::new(
            WorkspaceErrorKind::InvalidPath,
            "path must contain only non-empty normal relative components",
        ));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use danai_audit::{AuditEvent, AuditEventKind, AuditOutcome};
    use danai_scope::Capability;
    use sha2::{Digest, Sha256};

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

    fn total_bytes<'a>(values: impl Iterator<Item = &'a [u8]>) -> u64 {
        values.fold(0_u64, |total, bytes| {
            total.saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX))
        })
    }
    use rustix::fd::OwnedFd;
    use rustix::fs::{
        AtFlags, FileType, Mode, OFlags, ResolveFlags, fchmod, fstat, fsync, open, openat2,
        renameat, unlinkat,
    };
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    fn root_resolve() -> ResolveFlags {
        ResolveFlags::BENEATH | ResolveFlags::NO_MAGICLINKS | ResolveFlags::NO_SYMLINKS
    }

    fn workspace_resolve() -> ResolveFlags {
        root_resolve() | ResolveFlags::NO_XDEV
    }

    static NEXT_STAGE: AtomicU64 = AtomicU64::new(0);

    struct PreparedFile {
        path: String,
        parent: OwnedFd,
        target: String,
        replacement: String,
        backup: String,
        original: Vec<u8>,
        device: u64,
        inode: u64,
    }

    fn read_target(
        parent: &OwnedFd,
        name: &str,
        max_bytes: usize,
    ) -> Result<(Vec<u8>, u64, u64, u32), WorkspaceError> {
        let fd = openat2(
            parent,
            name,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::empty(),
            workspace_resolve(),
        )
        .map_err(|error| WorkspaceError::new(WorkspaceErrorKind::Io, error.to_string()))?;
        let mut file = File::from(fd);
        let metadata = file
            .metadata()
            .map_err(|error| WorkspaceError::new(WorkspaceErrorKind::Io, error.to_string()))?;
        if !metadata.is_file() {
            return Err(WorkspaceError::new(
                WorkspaceErrorKind::NotRegularFile,
                "patch target is not a regular file",
            ));
        }
        if metadata.nlink() != 1 {
            return Err(WorkspaceError::new(
                WorkspaceErrorKind::HardLinkedFile,
                "patch target has unexpected hard links",
            ));
        }
        if metadata.len() > max_bytes as u64 {
            return Err(WorkspaceError::new(
                WorkspaceErrorKind::FileTooLarge,
                "patch target exceeds the workspace file limit",
            ));
        }
        let (device, inode, mode) = (metadata.dev(), metadata.ino(), metadata.mode() & 0o777);
        let mut contents = Vec::with_capacity(metadata.len() as usize);
        Read::by_ref(&mut file)
            .take(max_bytes as u64 + 1)
            .read_to_end(&mut contents)
            .map_err(|error| WorkspaceError::new(WorkspaceErrorKind::Io, error.to_string()))?;
        if contents.len() > max_bytes {
            return Err(WorkspaceError::new(
                WorkspaceErrorKind::FileTooLarge,
                "patch target grew beyond the workspace file limit",
            ));
        }
        Ok((contents, device, inode, mode))
    }

    fn stage_file(
        parent: &OwnedFd,
        name: &str,
        contents: &[u8],
        mode: u32,
    ) -> Result<(), WorkspaceError> {
        let fd = openat2(
            parent,
            name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::RUSR | Mode::WUSR,
            workspace_resolve(),
        )
        .map_err(|error| WorkspaceError::new(WorkspaceErrorKind::Io, error.to_string()))?;
        let result = (|| {
            fchmod(&fd, Mode::from_raw_mode(mode))
                .map_err(|error| WorkspaceError::new(WorkspaceErrorKind::Io, error.to_string()))?;
            let mut file = File::from(fd);
            file.write_all(contents)
                .and_then(|()| file.sync_all())
                .map_err(|error| WorkspaceError::new(WorkspaceErrorKind::Io, error.to_string()))
        })();
        if result.is_err() {
            let _ = unlinkat(parent, name, AtFlags::empty());
        }
        result
    }

    fn cleanup_staged(files: &[PreparedFile]) -> bool {
        let mut clean = true;
        for item in files {
            for name in [&item.replacement, &item.backup] {
                if unlinkat(&item.parent, name.as_str(), AtFlags::empty()).is_err() {
                    clean = false;
                }
            }
        }
        clean
    }

    fn rollback_staged(files: &[PreparedFile], applied: usize) -> bool {
        let mut restored = true;
        for item in files[..applied].iter().rev() {
            if renameat(
                &item.parent,
                item.backup.as_str(),
                &item.parent,
                item.target.as_str(),
            )
            .is_err()
            {
                restored = false;
                continue;
            }
            if fsync(&item.parent).is_err() {
                restored = false;
            }
        }
        restored
    }

    /// Retains an open directory handle; all workspace reads are relative to it.
    #[derive(Debug)]
    pub struct WorkspaceRoot {
        root: OwnedFd,
        binding: WorkspaceBinding,
        display_path: PathBuf,
        root_digest: String,
        invalid: bool,
    }

    impl WorkspaceRoot {
        /// Opens an absolute workspace root without traversing symlinks.
        ///
        /// The kernel must support openat2; there is intentionally no
        /// check-then-open fallback when the required resolution flags fail.
        pub fn open(
            path: impl AsRef<Path>,
            binding: WorkspaceBinding,
        ) -> Result<Self, WorkspaceError> {
            binding.validate()?;
            let path = path.as_ref();
            let raw = path.to_str().ok_or_else(|| {
                WorkspaceError::new(
                    WorkspaceErrorKind::InvalidRoot,
                    "workspace root path must be UTF-8",
                )
            })?;
            let relative = raw.strip_prefix('/').ok_or_else(|| {
                WorkspaceError::new(
                    WorkspaceErrorKind::InvalidRoot,
                    "workspace root must be absolute",
                )
            })?;
            validate_relative_path(relative)?;

            let filesystem_root = open(
                "/",
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(|error| WorkspaceError::new(WorkspaceErrorKind::Io, error.to_string()))?;
            let root = openat2(
                &filesystem_root,
                relative,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
                root_resolve(),
            )
            .map_err(|error| {
                WorkspaceError::new(
                    WorkspaceErrorKind::Io,
                    format!(
                        "workspace root could not be opened with no-symlink resolution: {error}"
                    ),
                )
            })?;
            let metadata = fstat(&root)
                .map_err(|error| WorkspaceError::new(WorkspaceErrorKind::Io, error.to_string()))?;
            if FileType::from_raw_mode(metadata.st_mode) != FileType::Directory {
                return Err(WorkspaceError::new(
                    WorkspaceErrorKind::InvalidRoot,
                    "workspace root is not a directory",
                ));
            }
            if metadata.st_mode & 0o077 != 0 {
                return Err(WorkspaceError::new(
                    WorkspaceErrorKind::InvalidRoot,
                    "workspace root must not be accessible to group or other users",
                ));
            }

            let root_identity = format!("{}:{}", metadata.st_dev, metadata.st_ino);
            let root_digest = format!("{:x}", Sha256::digest(root_identity.as_bytes()));
            Ok(Self {
                root,
                binding,
                display_path: path.to_path_buf(),
                root_digest,
                invalid: false,
            })
        }

        pub fn binding(&self) -> &WorkspaceBinding {
            &self.binding
        }

        /// SHA-256 identity of the retained directory inode (device and inode).
        /// Scope creation must bind this value, not the display path.
        pub fn root_digest(&self) -> &str {
            &self.root_digest
        }

        /// A display-only path. Operations never resolve paths through it.
        pub fn display_path(&self) -> &Path {
            &self.display_path
        }

        /// Applies an already-approved M024 result only after every target is
        /// checked and all replacement and rollback files are staged.
        pub fn apply_patch_result(
            &mut self,
            source_files: &std::collections::BTreeMap<String, String>,
            result: &PatchApplicationResult,
            patch_binding: &PatchApplicationBinding,
        ) -> Result<(), WorkspaceError> {
            self.apply_patch_result_with_hook(source_files, result, patch_binding, |_| Ok(()))
        }

        pub(super) fn apply_patch_result_with_hook(
            &mut self,
            source_files: &std::collections::BTreeMap<String, String>,
            result: &PatchApplicationResult,
            patch_binding: &PatchApplicationBinding,
            mut before_apply: impl FnMut(usize) -> Result<(), WorkspaceError>,
        ) -> Result<(), WorkspaceError> {
            if self.invalid {
                return Err(WorkspaceError::new(
                    WorkspaceErrorKind::WorkspaceInvalid,
                    "workspace must be discarded after a failed transaction",
                ));
            }
            validate_patch_application_binding(result, patch_binding, &self.binding)?;
            validate_patch_snapshot_transition(source_files, result)?;

            let mut prepared = Vec::new();
            for path in result.changed_paths() {
                let (parent_path, target) = path.rsplit_once('/').unwrap_or((".", path));
                let parent = match openat2(
                    &self.root,
                    parent_path,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
                    Mode::empty(),
                    workspace_resolve(),
                ) {
                    Ok(parent) => parent,
                    Err(error) => {
                        cleanup_staged(&prepared);
                        return Err(WorkspaceError::new(
                            WorkspaceErrorKind::Io,
                            error.to_string(),
                        ));
                    }
                };
                let (original, device, inode, mode) =
                    match read_target(&parent, target, MAX_WORKSPACE_FILE_BYTES) {
                        Ok(target) => target,
                        Err(error) => {
                            cleanup_staged(&prepared);
                            return Err(error);
                        }
                    };
                if source_files
                    .get(path)
                    .is_none_or(|source| source.as_bytes() != original.as_slice())
                {
                    cleanup_staged(&prepared);
                    return Err(WorkspaceError::new(
                        WorkspaceErrorKind::WorkspaceConflict,
                        "workspace file changed since the approved snapshot was created",
                    ));
                }

                let id = NEXT_STAGE.fetch_add(1, Ordering::Relaxed);
                let prefix = format!(".danai-stage-{}-{id}", std::process::id());
                let replacement = format!("{prefix}.new");
                let backup = format!("{prefix}.old");
                let contents = match result.files().get(path) {
                    Some(contents) => contents,
                    None => {
                        let _ = unlinkat(&parent, replacement.as_str(), AtFlags::empty());
                        let _ = unlinkat(&parent, backup.as_str(), AtFlags::empty());
                        cleanup_staged(&prepared);
                        return Err(WorkspaceError::new(
                            WorkspaceErrorKind::InvalidPatchSnapshot,
                            "changed file is missing from the approved result",
                        ));
                    }
                };

                if let Err(error) = stage_file(&parent, &replacement, contents.as_bytes(), mode) {
                    cleanup_staged(&prepared);
                    return Err(error);
                }
                if let Err(error) = stage_file(&parent, &backup, &original, mode) {
                    let _ = unlinkat(&parent, replacement.as_str(), AtFlags::empty());
                    cleanup_staged(&prepared);
                    return Err(error);
                }

                prepared.push(PreparedFile {
                    path: path.clone(),
                    parent,
                    target: target.to_owned(),
                    replacement,
                    backup,
                    original,
                    device,
                    inode,
                });
            }

            for index in 0..prepared.len() {
                if let Err(error) = before_apply(index) {
                    if !cleanup_staged(&prepared) {
                        self.invalid = true;
                    }
                    return Err(error);
                }
                let item = &prepared[index];
                let current = read_target(&item.parent, &item.target, MAX_WORKSPACE_FILE_BYTES);
                let unchanged = current.is_ok_and(|(bytes, device, inode, _)| {
                    bytes == item.original && device == item.device && inode == item.inode
                });
                if !unchanged {
                    self.invalid = true;
                    if index > 0 && !rollback_staged(&prepared, index) {
                        self.invalid = true;
                    }
                    if !cleanup_staged(&prepared) {
                        self.invalid = true;
                    }
                    return Err(WorkspaceError::new(
                        WorkspaceErrorKind::WorkspaceConflict,
                        "workspace changed during patch application; discard before reuse",
                    ));
                }
                if renameat(
                    &item.parent,
                    item.replacement.as_str(),
                    &item.parent,
                    item.target.as_str(),
                )
                .is_err()
                {
                    if index > 0 {
                        self.invalid = true;
                        rollback_staged(&prepared, index);
                    }
                    if !cleanup_staged(&prepared) {
                        self.invalid = true;
                    }
                    return Err(WorkspaceError::new(
                        WorkspaceErrorKind::TransactionFailed,
                        "patch transaction stopped; discard this workspace before reuse",
                    ));
                }
                if fsync(&item.parent).is_err() {
                    self.invalid = true;
                    let _ = rollback_staged(&prepared, index + 1);
                    let _ = cleanup_staged(&prepared);
                    return Err(WorkspaceError::new(
                        WorkspaceErrorKind::TransactionFailed,
                        "patch transaction could not sync; discard this workspace before reuse",
                    ));
                }
            }

            for item in &prepared {
                let verified = result.files().get(&item.path).is_some_and(|contents| {
                    read_target(&item.parent, &item.target, MAX_WORKSPACE_FILE_BYTES)
                        .is_ok_and(|(bytes, _, _, _)| bytes == contents.as_bytes())
                });
                if !verified {
                    self.invalid = true;
                    let _ = rollback_staged(&prepared, prepared.len());
                    let _ = cleanup_staged(&prepared);
                    return Err(WorkspaceError::new(
                        WorkspaceErrorKind::TransactionFailed,
                        "written files did not match the approved patch result",
                    ));
                }
            }

            for item in &prepared {
                if unlinkat(&item.parent, item.backup.as_str(), AtFlags::empty()).is_err()
                    || fsync(&item.parent).is_err()
                {
                    self.invalid = true;
                    return Err(WorkspaceError::new(
                        WorkspaceErrorKind::TransactionFailed,
                        "patch applied but transaction cleanup failed; discard this workspace",
                    ));
                }
            }
            Ok(())
        }

        /// Applies an approved patch only when the lifecycle audit can record
        /// both the start and final outcome. If the final record fails after
        /// mutation, the workspace is invalidated and must be discarded.
        pub fn apply_patch_result_audited(
            &mut self,
            source_files: &std::collections::BTreeMap<String, String>,
            result: &PatchApplicationResult,
            patch_binding: &PatchApplicationBinding,
            audit: &AuditLog,
        ) -> Result<(), WorkspaceError> {
            let input_bytes = total_bytes(source_files.values().map(String::as_bytes));
            let output_bytes = total_bytes(result.files().values().map(String::as_bytes));
            let step_id = audit_step_id(&self.binding.task_id);
            audit
                .append(AuditEvent {
                    kind: AuditEventKind::PatchApplicationStarted,
                    outcome: AuditOutcome::Allowed,
                    step_id: step_id.clone(),
                    resource_path: None,
                    input_bytes,
                    output_bytes: 0,
                    duration_ms: 0,
                })
                .map_err(|error| {
                    WorkspaceError::new(
                        WorkspaceErrorKind::Audit,
                        format!(
                            "patch was not applied because its start could not be audited: {error}"
                        ),
                    )
                })?;

            let started = std::time::Instant::now();
            let applied = self.apply_patch_result(source_files, result, patch_binding);
            let event = AuditEvent {
                kind: if applied.is_ok() {
                    AuditEventKind::PatchApplied
                } else {
                    AuditEventKind::PatchApplicationFailed
                },
                outcome: if applied.is_ok() {
                    AuditOutcome::Succeeded
                } else {
                    AuditOutcome::Failed
                },
                step_id,
                resource_path: None,
                input_bytes,
                output_bytes: if applied.is_ok() { output_bytes } else { 0 },
                duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            };
            if let Err(error) = audit.append(event) {
                self.invalid = true;
                return Err(WorkspaceError::new(
                    WorkspaceErrorKind::Audit,
                    format!(
                        "patch outcome could not be durably audited; discard this workspace: {error}"
                    ),
                ));
            }
            applied
        }

        /// Reads a file only when the task scope authorizes repository access
        /// and the exact path. The retained root capability still performs the
        /// race-resistant, no-follow filesystem resolution.
        pub fn read_file_scoped(
            &self,
            scope: &TaskScope,
            path: &str,
            max_bytes: usize,
        ) -> Result<Vec<u8>, WorkspaceError> {
            scope.validate().map_err(|error| {
                WorkspaceError::new(WorkspaceErrorKind::ScopeDenied, error.to_string())
            })?;
            if scope.task_id != self.binding.task_id
                || scope.repository_revision != self.binding.base_revision
                || scope.repository_root_digest != self.root_digest
                || !scope.allows(Capability::ReadRepository)
                || !scope.allows_path(path).unwrap_or(false)
            {
                return Err(WorkspaceError::new(
                    WorkspaceErrorKind::ScopeDenied,
                    "task scope does not authorize this workspace read",
                ));
            }
            self.read_file(path, max_bytes)
        }

        /// Applies a patch only when the task scope grants patch application
        /// and every changed path is within the scope. Existing patch approval,
        /// workspace binding, and filesystem transaction checks still apply.
        pub fn apply_patch_result_scoped(
            &mut self,
            scope: &TaskScope,
            source_files: &std::collections::BTreeMap<String, String>,
            result: &PatchApplicationResult,
            patch_binding: &PatchApplicationBinding,
        ) -> Result<(), WorkspaceError> {
            scope.validate().map_err(|error| {
                WorkspaceError::new(WorkspaceErrorKind::ScopeDenied, error.to_string())
            })?;
            if scope.task_id != self.binding.task_id
                || scope.repository_revision != self.binding.base_revision
                || scope.repository_root_digest != self.root_digest
                || !scope.allows(Capability::ApplyPatch)
                || result
                    .changed_paths()
                    .iter()
                    .any(|path| !scope.allows_path(path).unwrap_or(false))
            {
                return Err(WorkspaceError::new(
                    WorkspaceErrorKind::ScopeDenied,
                    "task scope does not authorize this patch application",
                ));
            }
            self.apply_patch_result(source_files, result, patch_binding)
        }

        /// Reads one bounded regular file beneath the retained root capability.
        /// Symlinks, hard-linked files, and special files are rejected.
        pub fn read_file(&self, path: &str, max_bytes: usize) -> Result<Vec<u8>, WorkspaceError> {
            validate_relative_path(path)?;
            if max_bytes == 0 || max_bytes > MAX_WORKSPACE_FILE_BYTES {
                return Err(WorkspaceError::new(
                    WorkspaceErrorKind::FileTooLarge,
                    "requested read limit is outside the supported range",
                ));
            }

            let file = openat2(
                &self.root,
                path,
                OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
                Mode::empty(),
                workspace_resolve(),
            )
            .map_err(|error| {
                WorkspaceError::new(
                    WorkspaceErrorKind::Io,
                    format!("workspace file could not be opened safely: {error}"),
                )
            })?;
            let metadata = fstat(&file)
                .map_err(|error| WorkspaceError::new(WorkspaceErrorKind::Io, error.to_string()))?;
            if FileType::from_raw_mode(metadata.st_mode) != FileType::RegularFile {
                return Err(WorkspaceError::new(
                    WorkspaceErrorKind::NotRegularFile,
                    "workspace target is not a regular file",
                ));
            }
            if metadata.st_nlink != 1 {
                return Err(WorkspaceError::new(
                    WorkspaceErrorKind::HardLinkedFile,
                    "workspace target has unexpected hard links",
                ));
            }
            if metadata.st_size < 0 || metadata.st_size as u64 > max_bytes as u64 {
                return Err(WorkspaceError::new(
                    WorkspaceErrorKind::FileTooLarge,
                    "workspace file exceeds the configured read limit",
                ));
            }

            let mut file = File::from(file);
            let mut contents = Vec::with_capacity(metadata.st_size as usize);
            Read::by_ref(&mut file)
                .take(max_bytes as u64 + 1)
                .read_to_end(&mut contents)
                .map_err(|error| WorkspaceError::new(WorkspaceErrorKind::Io, error.to_string()))?;
            if contents.len() > max_bytes {
                return Err(WorkspaceError::new(
                    WorkspaceErrorKind::FileTooLarge,
                    "workspace file grew beyond the configured read limit",
                ));
            }
            Ok(contents)
        }
    }
}

#[cfg(target_os = "linux")]
pub use linux::WorkspaceRoot;

#[cfg(not(target_os = "linux"))]
#[derive(Debug)]
pub struct WorkspaceRoot;

#[cfg(not(target_os = "linux"))]
impl WorkspaceRoot {
    pub fn open(
        _path: impl AsRef<std::path::Path>,
        _binding: WorkspaceBinding,
    ) -> Result<Self, WorkspaceError> {
        Err(WorkspaceError::new(
            WorkspaceErrorKind::UnsupportedPlatform,
            "capability-safe workspaces currently require Linux openat2 support",
        ))
    }

    pub fn read_file(&self, _path: &str, _max_bytes: usize) -> Result<Vec<u8>, WorkspaceError> {
        Err(WorkspaceError::new(
            WorkspaceErrorKind::UnsupportedPlatform,
            "capability-safe workspaces currently require Linux openat2 support",
        ))
    }

    pub fn read_file_scoped(
        &self,
        _scope: &TaskScope,
        _path: &str,
        _max_bytes: usize,
    ) -> Result<Vec<u8>, WorkspaceError> {
        Err(WorkspaceError::new(
            WorkspaceErrorKind::UnsupportedPlatform,
            "scoped reads require Linux openat2 support",
        ))
    }

    pub fn apply_patch_result_scoped(
        &mut self,
        _scope: &TaskScope,
        _source_files: &std::collections::BTreeMap<String, String>,
        _result: &PatchApplicationResult,
        _patch_binding: &PatchApplicationBinding,
    ) -> Result<(), WorkspaceError> {
        Err(WorkspaceError::new(
            WorkspaceErrorKind::UnsupportedPlatform,
            "scoped patch materialization requires Linux openat2 support",
        ))
    }

    pub fn apply_patch_result_audited(
        &mut self,
        _source_files: &std::collections::BTreeMap<String, String>,
        _result: &PatchApplicationResult,
        _patch_binding: &PatchApplicationBinding,
        _audit: &AuditLog,
    ) -> Result<(), WorkspaceError> {
        Err(WorkspaceError::new(
            WorkspaceErrorKind::UnsupportedPlatform,
            "audited patch materialization currently requires Linux openat2 support",
        ))
    }

    pub fn apply_patch_result(
        &mut self,
        _source_files: &std::collections::BTreeMap<String, String>,
        _result: &PatchApplicationResult,
        _patch_binding: &PatchApplicationBinding,
    ) -> Result<(), WorkspaceError> {
        Err(WorkspaceError::new(
            WorkspaceErrorKind::UnsupportedPlatform,
            "patch materialization currently requires Linux openat2 support",
        ))
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use danai_scope::{Capability, PathRule, ResourceLimits};
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("danai-workspace-{}-{id}", std::process::id()));
            fs::create_dir(&path).expect("create temp directory");
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
                .expect("restrict temp directory permissions");
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn binding() -> WorkspaceBinding {
        WorkspaceBinding {
            task_id: "task-1".to_owned(),
            base_revision: "base-1".to_owned(),
            workspace_id: "workspace-1".to_owned(),
        }
    }

    fn task_scope(capabilities: &[Capability], root_digest: &str) -> TaskScope {
        TaskScope {
            schema_version: danai_scope::SCOPE_SCHEMA_VERSION,
            task_id: "task-1".to_owned(),
            plan_digest: "a".repeat(64),
            repository_revision: "base-1".to_owned(),
            repository_root_digest: root_digest.to_owned(),
            objective: "Read a scoped workspace file".to_owned(),
            allowed_paths: vec![PathRule {
                path: "src".to_owned(),
                include_descendants: true,
            }],
            denied_paths: vec![PathRule {
                path: "src/secrets".to_owned(),
                include_descendants: true,
            }],
            capabilities: capabilities.iter().copied().collect(),
            limits: ResourceLimits {
                wall_time_seconds: 60,
                tool_calls: 10,
                model_calls: 0,
                model_tokens: 0,
                files: 10,
                context_bytes: 4096,
                patch_bytes: 4096,
                workers: 1,
                output_bytes: 4096,
                disk_bytes: 4096,
                memory_bytes: 1024 * 1024,
                processes: 4,
            },
        }
    }

    #[test]
    fn scoped_read_enforces_capability_path_and_task_binding() {
        let temp = TempDir::new();
        fs::create_dir(temp.0.join("src")).expect("create src");
        fs::create_dir(temp.0.join("src/secrets")).expect("create secrets");
        fs::write(temp.0.join("src/lib.rs"), b"safe").expect("write source");
        fs::write(temp.0.join("src/secrets/key.pem"), b"secret").expect("write secret");
        let root = WorkspaceRoot::open(&temp.0, binding()).expect("open root");
        let scope = task_scope(&[Capability::ReadRepository], root.root_digest());
        assert_eq!(
            root.read_file_scoped(&scope, "src/lib.rs", 128)
                .expect("scoped read"),
            b"safe"
        );
        assert_eq!(
            root.read_file_scoped(&scope, "src/secrets/key.pem", 128)
                .expect_err("denied secret")
                .kind,
            WorkspaceErrorKind::ScopeDenied
        );
        assert_eq!(
            root.read_file_scoped(&scope, "outside.txt", 128)
                .expect_err("outside scope")
                .kind,
            WorkspaceErrorKind::ScopeDenied
        );
        let no_read = task_scope(&[Capability::ProposePatch], root.root_digest());
        assert_eq!(
            root.read_file_scoped(&no_read, "src/lib.rs", 128)
                .expect_err("missing capability")
                .kind,
            WorkspaceErrorKind::ScopeDenied
        );
        let mut mismatched = task_scope(&[Capability::ReadRepository], root.root_digest());
        mismatched.task_id = "other-task".to_owned();
        assert_eq!(
            root.read_file_scoped(&mismatched, "src/lib.rs", 128)
                .expect_err("wrong task")
                .kind,
            WorkspaceErrorKind::ScopeDenied
        );
        let mut wrong_root = task_scope(&[Capability::ReadRepository], root.root_digest());
        wrong_root.repository_root_digest = "c".repeat(64);
        assert_eq!(
            root.read_file_scoped(&wrong_root, "src/lib.rs", 128)
                .expect_err("wrong root")
                .kind,
            WorkspaceErrorKind::ScopeDenied
        );
    }

    #[test]
    fn validates_relative_paths_without_normalizing_them() {
        for path in [
            "",
            "/etc/passwd",
            "../secret",
            "src/../secret",
            "./src/lib.rs",
            "src//lib.rs",
            "src/",
            r"C:\Windows\system.ini",
            "C:/Windows/system.ini",
            "src/\0lib.rs",
            "src/line\nfeed.rs",
            &"a".repeat(MAX_WORKSPACE_PATH_BYTES + 1),
        ] {
            assert_eq!(
                validate_relative_path(path).expect_err("unsafe path").kind,
                WorkspaceErrorKind::InvalidPath
            );
        }
        assert!(validate_relative_path("crates/danai-core/src/lib.rs").is_ok());
    }

    #[test]
    fn rejects_invalid_workspace_bindings_and_root_paths() {
        let temp = TempDir::new();
        let mut invalid = binding();
        invalid.task_id = "  ".to_owned();
        assert_eq!(
            WorkspaceRoot::open(&temp.0, invalid)
                .expect_err("empty task id")
                .kind,
            WorkspaceErrorKind::InvalidBinding
        );

        let relative = PathBuf::from("relative/workspace");
        assert_eq!(
            WorkspaceRoot::open(relative, binding())
                .expect_err("relative root")
                .kind,
            WorkspaceErrorKind::InvalidRoot
        );
    }

    #[test]
    fn rejects_directory_targets_as_non_regular_files() {
        let temp = TempDir::new();
        fs::create_dir(temp.0.join("directory")).expect("create directory");
        let root = WorkspaceRoot::open(&temp.0, binding()).expect("open root");
        assert_eq!(
            root.read_file("directory", 128)
                .expect_err("directory target")
                .kind,
            WorkspaceErrorKind::NotRegularFile
        );
    }

    #[test]
    fn rejects_group_or_world_accessible_workspace_roots() {
        let temp = TempDir::new();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&temp.0, fs::Permissions::from_mode(0o755))
            .expect("make directory shared");
        assert_eq!(
            WorkspaceRoot::open(&temp.0, binding())
                .expect_err("shared root")
                .kind,
            WorkspaceErrorKind::InvalidRoot
        );
    }

    #[test]
    fn reads_regular_file_beneath_retained_root() {
        let temp = TempDir::new();
        fs::create_dir(temp.0.join("src")).expect("create src");
        fs::write(temp.0.join("src/lib.rs"), b"pub fn safe() {}").expect("write source");
        let root = WorkspaceRoot::open(&temp.0, binding()).expect("open root");
        assert_eq!(
            root.read_file("src/lib.rs", 128).expect("read source"),
            b"pub fn safe() {}"
        );
        assert_eq!(root.binding(), &binding());
    }

    #[test]
    fn retained_root_handle_is_not_redirected_by_path_replacement() {
        let temp = TempDir::new();
        let active = temp.0.join("active");
        fs::create_dir(&active).expect("create active workspace");
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&active, fs::Permissions::from_mode(0o700))
            .expect("restrict active workspace");
        fs::write(active.join("original.txt"), b"original").expect("write original");

        let root = WorkspaceRoot::open(&active, binding()).expect("open workspace capability");
        let detached = temp.0.join("detached");
        fs::rename(&active, &detached).expect("move opened workspace");
        fs::create_dir(&active).expect("replace original path");
        fs::set_permissions(&active, fs::Permissions::from_mode(0o700))
            .expect("restrict replacement workspace");
        fs::write(active.join("original.txt"), b"replacement").expect("write replacement");

        assert_eq!(
            root.read_file("original.txt", 128)
                .expect("read retained workspace"),
            b"original"
        );
    }

    #[test]
    fn rejects_symlinked_root_and_file_components() {
        let temp = TempDir::new();
        let real = temp.0.join("real");
        fs::create_dir(&real).expect("create real");
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&real, fs::Permissions::from_mode(0o700))
            .expect("restrict real directory permissions");
        fs::write(real.join("secret.txt"), b"secret").expect("write secret");
        let link = temp.0.join("link");
        symlink(&real, &link).expect("create root symlink");

        assert_eq!(
            WorkspaceRoot::open(&link, binding())
                .expect_err("root symlink")
                .kind,
            WorkspaceErrorKind::Io
        );

        let root = WorkspaceRoot::open(&real, binding()).expect("open real root");
        symlink(real.join("secret.txt"), real.join("linked.txt")).expect("create file symlink");
        assert_eq!(
            root.read_file("linked.txt", 128)
                .expect_err("file symlink")
                .kind,
            WorkspaceErrorKind::Io
        );
    }

    #[test]
    fn rejects_symlinked_parent_and_hard_link_targets() {
        let temp = TempDir::new();
        let real = temp.0.join("real");
        fs::create_dir(&real).expect("create real");
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&real, fs::Permissions::from_mode(0o700))
            .expect("restrict real directory permissions");
        fs::create_dir(real.join("inside")).expect("create inside");
        fs::write(real.join("inside/data.txt"), b"data").expect("write data");
        symlink(real.join("inside"), real.join("linked-dir")).expect("create directory symlink");
        fs::hard_link(real.join("inside/data.txt"), real.join("hard-linked.txt"))
            .expect("create hard link");
        let root = WorkspaceRoot::open(&real, binding()).expect("open root");

        assert_eq!(
            root.read_file("linked-dir/data.txt", 128)
                .expect_err("parent symlink")
                .kind,
            WorkspaceErrorKind::Io
        );
        assert_eq!(
            root.read_file("hard-linked.txt", 128)
                .expect_err("hard link")
                .kind,
            WorkspaceErrorKind::HardLinkedFile
        );
    }

    #[test]
    fn enforces_read_limits() {
        let temp = TempDir::new();
        fs::write(temp.0.join("large.txt"), b"12345").expect("write file");
        let root = WorkspaceRoot::open(&temp.0, binding()).expect("open root");
        assert_eq!(
            root.read_file("large.txt", 4).expect_err("size limit").kind,
            WorkspaceErrorKind::FileTooLarge
        );
        assert_eq!(
            root.read_file("large.txt", MAX_WORKSPACE_FILE_BYTES + 1)
                .expect_err("invalid limit")
                .kind,
            WorkspaceErrorKind::FileTooLarge
        );
    }
    fn approved_patch(
        source: &std::collections::BTreeMap<String, String>,
    ) -> (PatchApplicationBinding, PatchApplicationResult) {
        use danai_patch::{
            PatchApplicationRequest, apply_reviewed_patch_to_snapshot, confirm_patch_application,
        };
        use danai_planner::{PathScope, PlanStep, RiskLevel};
        use danai_policy::{Policy, PolicySession};

        let binding = PatchApplicationBinding {
            task_id: "task-1".to_owned(),
            base_revision: "base-1".to_owned(),
            workspace_id: "workspace-1".to_owned(),
        };
        let step = PlanStep {
            id: "edit-source".to_owned(),
            title: "Edit source".to_owned(),
            description: "Apply a reviewed source change.".to_owned(),
            dependencies: Vec::new(),
            path_scopes: vec![PathScope {
                path: "src".to_owned(),
                include_descendants: true,
            }],
            verification: Vec::new(),
            risk: RiskLevel::Low,
        };
        let patch = "diff --git a/src/lib.rs b/src/lib.rs\nindex 1234567..abcdef0 100644\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,3 @@\n pub fn old() {}\n+// approved\n pub fn tail() {}\n";
        let approval =
            confirm_patch_application(patch, &binding, &step, source).expect("confirm patch");
        let mut review_policy = PolicySession::new(Policy::default()).expect("review policy");
        let mut application_policy = PolicySession::new(Policy {
            allow_patch_application: true,
            ..Policy::default()
        })
        .expect("application policy");
        let result = apply_reviewed_patch_to_snapshot(
            PatchApplicationRequest {
                patch,
                step: &step,
                high_risk_approved: false,
                binding: &binding,
                approval: &approval,
                source_files: source,
            },
            &mut review_policy,
            &mut application_policy,
        )
        .expect("approved snapshot");
        (binding, result)
    }

    #[test]
    fn applies_approved_snapshot_only_inside_task_workspace() {
        let temp = TempDir::new();
        let source_text = "pub fn old() {}\npub fn tail() {}\n";
        let mut source = std::collections::BTreeMap::new();
        source.insert("src/lib.rs".to_owned(), source_text.to_owned());
        fs::create_dir(temp.0.join("src")).expect("create src");
        fs::write(temp.0.join("src/lib.rs"), source_text).expect("write source");
        let (patch_binding, result) = approved_patch(&source);
        let mut root = WorkspaceRoot::open(&temp.0, binding()).expect("open workspace");

        root.apply_patch_result(&source, &result, &patch_binding)
            .expect("apply approved patch");

        assert_eq!(
            root.read_file("src/lib.rs", 1024).expect("read result"),
            result.files()["src/lib.rs"].as_bytes()
        );
        assert_eq!(source["src/lib.rs"], source_text);
    }

    #[test]
    fn audited_patch_application_records_start_and_success() {
        let temp = TempDir::new();
        let source_text = "pub fn old() {}\npub fn tail() {}\n";
        let mut source = std::collections::BTreeMap::new();
        source.insert("src/lib.rs".to_owned(), source_text.to_owned());
        fs::create_dir(temp.0.join("src")).expect("create src");
        fs::write(temp.0.join("src/lib.rs"), source_text).expect("write source");
        let (patch_binding, result) = approved_patch(&source);
        let mut root = WorkspaceRoot::open(&temp.0, binding()).expect("open workspace");
        let audit_path = temp.0.join("audit.jsonl");
        let audit = AuditLog::open(&audit_path).expect("open audit log");

        root.apply_patch_result_audited(&source, &result, &patch_binding, &audit)
            .expect("apply and audit patch");

        let verification = AuditLog::verify(&audit_path).expect("verify audit chain");
        assert_eq!(verification.record_count, 2);
        assert_eq!(
            root.read_file("src/lib.rs", 1024).expect("read result"),
            result.files()["src/lib.rs"].as_bytes()
        );
    }

    #[test]
    fn refuses_audited_patch_when_start_record_cannot_be_written() {
        let temp = TempDir::new();
        let source_text = "pub fn old() {}\npub fn tail() {}\n";
        let mut source = std::collections::BTreeMap::new();
        source.insert("src/lib.rs".to_owned(), source_text.to_owned());
        fs::create_dir(temp.0.join("src")).expect("create src");
        fs::write(temp.0.join("src/lib.rs"), source_text).expect("write source");
        let (patch_binding, result) = approved_patch(&source);
        let mut root = WorkspaceRoot::open(&temp.0, binding()).expect("open workspace");
        let audit_path = temp.0.join("audit.jsonl");
        let audit = AuditLog::open(&audit_path).expect("open audit log");
        fs::write(&audit_path, b"corrupt\\n").expect("corrupt audit log");

        assert_eq!(
            root.apply_patch_result_audited(&source, &result, &patch_binding, &audit)
                .expect_err("audit failure must stop mutation")
                .kind,
            WorkspaceErrorKind::Audit
        );
        assert_eq!(
            fs::read_to_string(temp.0.join("src/lib.rs")).expect("read unchanged source"),
            source_text
        );
    }

    #[test]
    fn preflights_every_changed_target_before_mutating_any_file() {
        use danai_patch::{
            PatchApplicationRequest, apply_reviewed_patch_to_snapshot, confirm_patch_application,
        };
        use danai_planner::{PathScope, PlanStep, RiskLevel};
        use danai_policy::{Policy, PolicySession};

        let temp = TempDir::new();
        let original_a = "pub fn first() {}\n";
        let original_b = "pub fn second() {}\n";
        let outside = temp.0.join("outside.txt");
        fs::write(&outside, original_b).expect("write outside target");
        fs::create_dir(temp.0.join("src")).expect("create source directory");
        fs::write(temp.0.join("src/a.rs"), original_a).expect("write first target");
        symlink(&outside, temp.0.join("src/b.rs")).expect("create second target symlink");

        let mut source = std::collections::BTreeMap::new();
        source.insert("src/a.rs".to_owned(), original_a.to_owned());
        source.insert("src/b.rs".to_owned(), original_b.to_owned());
        let patch_binding = PatchApplicationBinding {
            task_id: "task-1".to_owned(),
            base_revision: "base-1".to_owned(),
            workspace_id: "workspace-1".to_owned(),
        };
        let step = PlanStep {
            id: "edit-source".to_owned(),
            title: "Edit source".to_owned(),
            description: "Apply a reviewed multi-file source change.".to_owned(),
            dependencies: Vec::new(),
            path_scopes: vec![PathScope {
                path: "src".to_owned(),
                include_descendants: true,
            }],
            verification: Vec::new(),
            risk: RiskLevel::Low,
        };
        let patch = concat!(
            "diff --git a/src/a.rs b/src/a.rs\n",
            "index 1234567..abcdef0 100644\n",
            "--- a/src/a.rs\n",
            "+++ b/src/a.rs\n",
            "@@ -1 +1,2 @@\n",
            " pub fn first() {}\n",
            "+// approved first change\n",
            "diff --git a/src/b.rs b/src/b.rs\n",
            "index 1234567..abcdef0 100644\n",
            "--- a/src/b.rs\n",
            "+++ b/src/b.rs\n",
            "@@ -1 +1,2 @@\n",
            " pub fn second() {}\n",
            "+// approved second change\n",
        );
        let approval = confirm_patch_application(patch, &patch_binding, &step, &source)
            .expect("confirm patch");
        let mut review_policy = PolicySession::new(Policy::default()).expect("review policy");
        let mut application_policy = PolicySession::new(Policy {
            allow_patch_application: true,
            ..Policy::default()
        })
        .expect("application policy");
        let result = apply_reviewed_patch_to_snapshot(
            PatchApplicationRequest {
                patch,
                step: &step,
                high_risk_approved: false,
                binding: &patch_binding,
                approval: &approval,
                source_files: &source,
            },
            &mut review_policy,
            &mut application_policy,
        )
        .expect("approved multi-file snapshot");
        let mut root = WorkspaceRoot::open(&temp.0, binding()).expect("open workspace");

        assert_eq!(
            root.apply_patch_result(&source, &result, &patch_binding)
                .expect_err("reject symlinked second target")
                .kind,
            WorkspaceErrorKind::Io
        );
        assert_eq!(
            fs::read(temp.0.join("src/a.rs")).expect("read first target"),
            original_a.as_bytes()
        );
        assert_eq!(
            fs::read(&outside).expect("read outside target"),
            original_b.as_bytes()
        );
        assert!(
            fs::read_dir(temp.0.join("src"))
                .expect("read source directory")
                .all(|entry| {
                    entry
                        .expect("read directory entry")
                        .file_name()
                        .to_str()
                        .is_some_and(|name| name == "a.rs" || name == "b.rs")
                }),
            "failed preflight must clean every staged artifact"
        );
    }

    #[test]
    fn rolls_back_prior_replacements_when_later_target_changes_during_apply() {
        let temp = TempDir::new();
        let mut source = std::collections::BTreeMap::new();
        let original_a = "pub fn old_a() {}\npub fn tail_a() {}\n";
        let original_b = "pub fn old_b() {}\npub fn tail_b() {}\n";
        source.insert("src/a.rs".to_owned(), original_a.to_owned());
        source.insert("src/b.rs".to_owned(), original_b.to_owned());
        fs::create_dir(temp.0.join("src")).expect("create src");
        fs::write(temp.0.join("src/a.rs"), original_a).expect("write first target");
        fs::write(temp.0.join("src/b.rs"), original_b).expect("write second target");

        use danai_patch::{
            PatchApplicationRequest, apply_reviewed_patch_to_snapshot, confirm_patch_application,
        };
        use danai_planner::{PathScope, PlanStep, RiskLevel};
        use danai_policy::{Policy, PolicySession};

        let patch_binding = PatchApplicationBinding {
            task_id: "task-1".to_owned(),
            base_revision: "base-1".to_owned(),
            workspace_id: "workspace-1".to_owned(),
        };
        let step = PlanStep {
            id: "edit-source".to_owned(),
            title: "Edit source".to_owned(),
            description: "Apply a reviewed multi-file source change.".to_owned(),
            dependencies: Vec::new(),
            path_scopes: vec![PathScope {
                path: "src".to_owned(),
                include_descendants: true,
            }],
            verification: Vec::new(),
            risk: RiskLevel::Low,
        };
        let patch = concat!(
            "diff --git a/src/a.rs b/src/a.rs\n",
            "index 1234567..abcdef0 100644\n",
            "--- a/src/a.rs\n",
            "+++ b/src/a.rs\n",
            "@@ -1,2 +1,3 @@\n",
            " pub fn old_a() {}\n",
            "+// approved\n",
            " pub fn tail_a() {}\n",
            "diff --git a/src/b.rs b/src/b.rs\n",
            "index 1234567..abcdef0 100644\n",
            "--- a/src/b.rs\n",
            "+++ b/src/b.rs\n",
            "@@ -1,2 +1,3 @@\n",
            " pub fn old_b() {}\n",
            "+// approved\n",
            " pub fn tail_b() {}\n"
        );
        let approval = confirm_patch_application(patch, &patch_binding, &step, &source)
            .expect("confirm multi-file patch");
        let mut review_policy = PolicySession::new(Policy::default()).expect("review policy");
        let mut application_policy = PolicySession::new(Policy {
            allow_patch_application: true,
            ..Policy::default()
        })
        .expect("application policy");
        let result = apply_reviewed_patch_to_snapshot(
            PatchApplicationRequest {
                patch,
                step: &step,
                high_risk_approved: false,
                binding: &patch_binding,
                approval: &approval,
                source_files: &source,
            },
            &mut review_policy,
            &mut application_policy,
        )
        .expect("approved multi-file snapshot");
        assert_eq!(result.changed_paths(), vec!["src/a.rs", "src/b.rs"]);

        let mut root = WorkspaceRoot::open(&temp.0, binding()).expect("open workspace");
        let error = root
            .apply_patch_result_with_hook(&source, &result, &patch_binding, |index| {
                if index == 1 {
                    fs::write(temp.0.join("src/b.rs"), "external concurrent change\n").map_err(
                        |error| WorkspaceError::new(WorkspaceErrorKind::Io, error.to_string()),
                    )?;
                }
                Ok(())
            })
            .expect_err("detect second target modification after first replacement");

        assert_eq!(error.kind, WorkspaceErrorKind::WorkspaceConflict);
        assert_eq!(
            fs::read_to_string(temp.0.join("src/a.rs")).expect("read rolled-back first target"),
            original_a,
            "the earlier replacement must be rolled back"
        );
        assert_eq!(
            fs::read_to_string(temp.0.join("src/b.rs"))
                .expect("read concurrently changed second target"),
            "external concurrent change\n",
            "the external writer's content must not be overwritten"
        );
        assert_eq!(
            root.apply_patch_result(&source, &result, &patch_binding)
                .expect_err("invalidated workspace cannot be reused")
                .kind,
            WorkspaceErrorKind::WorkspaceInvalid
        );
    }

    #[test]
    fn refuses_to_apply_when_workspace_changed_after_approval() {
        let temp = TempDir::new();
        let mut source = std::collections::BTreeMap::new();
        source.insert(
            "src/lib.rs".to_owned(),
            "pub fn old() {}\npub fn tail() {}\n".to_owned(),
        );
        fs::create_dir(temp.0.join("src")).expect("create src");
        fs::write(temp.0.join("src/lib.rs"), "changed outside approval\n")
            .expect("write changed file");
        let (patch_binding, result) = approved_patch(&source);
        let mut root = WorkspaceRoot::open(&temp.0, binding()).expect("open workspace");

        assert_eq!(
            root.apply_patch_result(&source, &result, &patch_binding)
                .expect_err("reject stale snapshot")
                .kind,
            WorkspaceErrorKind::WorkspaceConflict
        );
        assert_eq!(
            fs::read_to_string(temp.0.join("src/lib.rs")).expect("read unchanged file"),
            "changed outside approval\n"
        );
    }
}

mod commit_approval_store;
mod registry;
pub use commit_approval_store::{
    CommitApprovalStoreError, MAX_COMMIT_APPROVAL_BYTES, WorkspaceCommitApprovalStore,
};
pub use registry::{MAX_WORKSPACE_REGISTRY_BYTES, WorkspaceRegistry, WorkspaceRegistryError};

mod git_worktree;
pub use git_worktree::{
    GitWorktree, GitWorktreeError, GitWorktreeState, WorkspaceCommit, WorkspaceCommitApproval,
};
