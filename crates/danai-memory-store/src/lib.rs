//! Durable, task-scoped persistence for verified engineering memory.
//!
//! Stores validated domain snapshots in a private append-only hash chain.
//! Deletion progress is persisted separately; external deletion remains the
//! responsibility of the adapter that owns each derived-data target.

#![forbid(unsafe_code)]

mod correction;
mod deletion;
mod deletion_coordinator;
mod knowledge;
pub use correction::register_correction_propagation;
pub use deletion::{DeletionProgressSnapshot, DeletionStore, DeletionStoreVerification};
pub use deletion_coordinator::{DeletionCoordinator, DeletionExecutionReport};
pub use knowledge::KnowledgeCatalogStore;

use danai_core::TaskId;
use danai_core::memory::{EngineeringMemory, MemoryCorrectionDirective, MemoryError, MemoryScope};
use danai_core::privacy::{DeletionTarget, DeletionTargetStatus, DerivedDataKind};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";
pub const MAX_MEMORY_LEDGER_RECORD_BYTES: usize = 1024 * 1024;
pub const MAX_MEMORY_LEDGER_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_MEMORY_LEDGER_RECORDS: u64 = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryStoreErrorKind {
    Io,
    InvalidPath,
    InvalidRecord,
    NotFound,
    CorruptLedger,
    RecordTooLarge,
    LedgerFull,
    Serialization,
    Lock,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryStoreError {
    pub kind: MemoryStoreErrorKind,
    message: String,
}

impl MemoryStoreError {
    pub(crate) fn new(kind: MemoryStoreErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl Display for MemoryStoreError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{:?}: {}", self.kind, self.message)
    }
}
impl Error for MemoryStoreError {}
impl From<std::io::Error> for MemoryStoreError {
    fn from(error: std::io::Error) -> Self {
        Self::new(MemoryStoreErrorKind::Io, error.to_string())
    }
}
impl From<serde_json::Error> for MemoryStoreError {
    fn from(error: serde_json::Error) -> Self {
        Self::new(MemoryStoreErrorKind::Serialization, error.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryStoreVerification {
    pub record_count: u64,
    pub memory_count: usize,
    pub head_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "memory",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum MemoryLedgerEvent {
    Created(EngineeringMemory),
    Updated(EngineeringMemory),
    Corrected {
        superseded: Box<EngineeringMemory>,
        replacement: Box<EngineeringMemory>,
        directive: MemoryCorrectionDirective,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryLedgerRecord {
    sequence: u64,
    event: MemoryLedgerEvent,
    previous_hash: String,
    hash: String,
}

#[derive(Serialize)]
struct HashPayload<'a> {
    sequence: u64,
    event: &'a MemoryLedgerEvent,
    previous_hash: &'a str,
}

#[derive(Default)]
struct LedgerState {
    memories: BTreeMap<String, EngineeringMemory>,
    record_count: u64,
    head_hash: String,
}

/// Process-safe append-only storage for verified engineering memory.
///
/// Updates preserve immutable identity fields and extend the domain audit
/// chain. Scoped queries cannot return deleted or superseded records.
#[derive(Debug)]
pub struct MemoryStore {
    file: Mutex<File>,
    path: PathBuf,
}

impl MemoryStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, MemoryStoreError> {
        Self::open_with_mode(path.as_ref(), true)
    }

    pub fn open_existing(path: impl AsRef<Path>) -> Result<Self, MemoryStoreError> {
        Self::open_with_mode(path.as_ref(), false)
    }

    fn open_with_mode(path: &Path, create: bool) -> Result<Self, MemoryStoreError> {
        let (path, file) = open_ledger(path, create)?;
        FileExt::lock_exclusive(&file).map_err(|error| {
            MemoryStoreError::new(MemoryStoreErrorKind::Lock, error.to_string())
        })?;
        let mut file = file;
        let verification = load_state(&mut file);
        let unlock = FileExt::unlock(&file)
            .map_err(|error| MemoryStoreError::new(MemoryStoreErrorKind::Lock, error.to_string()));
        verification?;
        unlock?;
        Ok(Self {
            file: Mutex::new(file),
            path,
        })
    }

    pub fn insert(&self, memory: EngineeringMemory) -> Result<(), MemoryStoreError> {
        memory.validate().map_err(map_memory_error)?;
        let id = memory.id.clone();
        self.with_exclusive(|file| {
            let state = load_state(file)?;
            if state.memories.contains_key(&id) {
                return Err(MemoryStoreError::new(
                    MemoryStoreErrorKind::InvalidRecord,
                    "memory ID already exists",
                ));
            }
            append_event(file, &state, MemoryLedgerEvent::Created(memory))?;
            Ok(())
        })
    }

    /// Appends a new snapshot for the same immutable memory identity.
    pub fn put(&self, memory: EngineeringMemory) -> Result<(), MemoryStoreError> {
        memory.validate().map_err(map_memory_error)?;
        let id = memory.id.clone();
        self.with_exclusive(|file| {
            let state = load_state(file)?;
            match state.memories.get(&id) {
                Some(previous) => {
                    if previous.superseded_by.is_none() && memory.superseded_by.is_some() {
                        return Err(MemoryStoreError::new(
                            MemoryStoreErrorKind::InvalidRecord,
                            "memory corrections must use persist_correction",
                        ));
                    }
                    validate_update(previous, &memory)?;
                    append_event(file, &state, MemoryLedgerEvent::Updated(memory))?;
                }
                None => {
                    append_event(file, &state, MemoryLedgerEvent::Created(memory))?;
                }
            };
            Ok(())
        })
    }

    /// Atomically supersedes a memory record and persists its replacement.
    ///
    /// Both snapshots and the derived-data correction directive are written as
    /// one hash-chained ledger event. The actor must be an authenticated human
    /// supplied by the host.
    pub fn persist_correction(
        &self,
        superseded_memory_id: &str,
        replacement: EngineeringMemory,
        actor: danai_core::memory::MemoryActor,
        occurred_at_unix_ms: u64,
        derived_artifact_ids: Vec<String>,
    ) -> Result<MemoryCorrectionDirective, MemoryStoreError> {
        actor.validate().map_err(map_memory_error)?;
        if actor.kind != danai_core::memory::MemoryActorKind::Human {
            return Err(map_memory_error(MemoryError::HumanFeedbackRequired));
        }

        let superseded_id = superseded_memory_id.to_owned();
        self.with_exclusive(|file| {
            let state = load_state(file)?;
            if state.memories.contains_key(&replacement.id) {
                return Err(MemoryStoreError::new(
                    MemoryStoreErrorKind::InvalidRecord,
                    "replacement memory ID already exists",
                ));
            }
            let mut superseded = state.memories.get(&superseded_id).cloned().ok_or_else(|| {
                MemoryStoreError::new(
                    MemoryStoreErrorKind::NotFound,
                    "memory record to correct does not exist",
                )
            })?;
            let directive = superseded
                .mark_superseded(
                    &replacement,
                    actor,
                    occurred_at_unix_ms,
                    derived_artifact_ids,
                )
                .map_err(map_memory_error)?;
            validate_correction_pair(&superseded, &replacement, &directive)?;
            append_event(
                file,
                &state,
                MemoryLedgerEvent::Corrected {
                    superseded: Box::new(superseded),
                    replacement: Box::new(replacement),
                    directive: directive.clone(),
                },
            )?;
            Ok(directive)
        })
    }

    /// Applies the in-ledger deletion target for one engineering memory record.
    ///
    /// The actor must be an authenticated human supplied by the host. This
    /// operation persists a tombstone; external indexes and datasets must be
    /// processed separately through their own adapters.
    pub fn delete_memory_target(
        &self,
        target: &DeletionTarget,
        actor: danai_core::memory::MemoryActor,
        occurred_at_unix_ms: u64,
        derived_artifact_ids: Vec<String>,
    ) -> Result<DeletionTargetStatus, MemoryStoreError> {
        if target.kind != DerivedDataKind::MemoryRecord
            || target.id.trim().is_empty()
            || target.id.len() > 256
            || target.id.chars().any(char::is_control)
        {
            return Err(MemoryStoreError::new(
                MemoryStoreErrorKind::InvalidRecord,
                "target must identify one valid memory record",
            ));
        }
        actor.validate().map_err(map_memory_error)?;
        if actor.kind != danai_core::memory::MemoryActorKind::Human {
            return Err(map_memory_error(MemoryError::HumanFeedbackRequired));
        }

        let mut memory = match self.get(&target.id) {
            Ok(memory) => memory,
            Err(error) if error.kind == MemoryStoreErrorKind::NotFound => {
                return Ok(DeletionTargetStatus::NotFound);
            }
            Err(error) => return Err(error),
        };
        if memory.deleted {
            return Ok(DeletionTargetStatus::Deleted);
        }

        memory
            .deletion_directive(actor, occurred_at_unix_ms, derived_artifact_ids)
            .map_err(map_memory_error)?;
        self.put(memory)?;
        Ok(DeletionTargetStatus::Deleted)
    }

    pub fn get(&self, memory_id: &str) -> Result<EngineeringMemory, MemoryStoreError> {
        self.with_shared(|file| {
            let state = load_state(file)?;
            state.memories.get(memory_id).cloned().ok_or_else(|| {
                MemoryStoreError::new(
                    MemoryStoreErrorKind::NotFound,
                    "memory record does not exist",
                )
            })
        })
    }

    pub fn list_scoped(
        &self,
        scope: &MemoryScope,
        task_id: TaskId,
    ) -> Result<Vec<EngineeringMemory>, MemoryStoreError> {
        scope.validate().map_err(map_memory_error)?;
        self.with_shared(|file| {
            let state = load_state(file)?;
            Ok(state
                .memories
                .values()
                .filter(|memory| {
                    memory.scope == *scope
                        && memory.task_id == task_id
                        && !memory.deleted
                        && memory.superseded_by.is_none()
                })
                .cloned()
                .collect())
        })
    }

    pub fn list_promoted(
        &self,
        scope: &MemoryScope,
        task_id: TaskId,
    ) -> Result<Vec<EngineeringMemory>, MemoryStoreError> {
        scope.validate().map_err(map_memory_error)?;
        self.with_shared(|file| {
            let state = load_state(file)?;
            Ok(state
                .memories
                .values()
                .filter(|memory| {
                    memory.scope == *scope && memory.task_id == task_id && memory.is_promoted()
                })
                .cloned()
                .collect())
        })
    }

    pub fn verify(&self) -> Result<MemoryStoreVerification, MemoryStoreError> {
        self.with_shared(|file| {
            let state = load_state(file)?;
            Ok(MemoryStoreVerification {
                record_count: state.record_count,
                memory_count: state.memories.len(),
                head_hash: state.head_hash,
            })
        })
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn with_exclusive<T>(
        &self,
        operation: impl FnOnce(&mut File) -> Result<T, MemoryStoreError>,
    ) -> Result<T, MemoryStoreError> {
        let mut file = self.file.lock().map_err(|_| {
            MemoryStoreError::new(MemoryStoreErrorKind::Lock, "memory store mutex poisoned")
        })?;
        FileExt::lock_exclusive(&*file).map_err(|error| {
            MemoryStoreError::new(MemoryStoreErrorKind::Lock, error.to_string())
        })?;
        let result = operation(&mut file);
        let unlock = FileExt::unlock(&*file)
            .map_err(|error| MemoryStoreError::new(MemoryStoreErrorKind::Lock, error.to_string()));
        match (result, unlock) {
            (Ok(value), Ok(())) => Ok(value),
            (Err(error), _) => Err(error),
            (Ok(_), Err(error)) => Err(error),
        }
    }

    fn with_shared<T>(
        &self,
        operation: impl FnOnce(&mut File) -> Result<T, MemoryStoreError>,
    ) -> Result<T, MemoryStoreError> {
        let mut file = self.file.lock().map_err(|_| {
            MemoryStoreError::new(MemoryStoreErrorKind::Lock, "memory store mutex poisoned")
        })?;
        FileExt::lock_shared(&*file).map_err(|error| {
            MemoryStoreError::new(MemoryStoreErrorKind::Lock, error.to_string())
        })?;
        let result = operation(&mut file);
        let unlock = FileExt::unlock(&*file)
            .map_err(|error| MemoryStoreError::new(MemoryStoreErrorKind::Lock, error.to_string()));
        match (result, unlock) {
            (Ok(value), Ok(())) => Ok(value),
            (Err(error), _) => Err(error),
            (Ok(_), Err(error)) => Err(error),
        }
    }
}

fn validate_update(
    previous: &EngineeringMemory,
    next: &EngineeringMemory,
) -> Result<(), MemoryStoreError> {
    if next.created_at_unix_ms != previous.created_at_unix_ms
        || next.scope != previous.scope
        || next.task_id != previous.task_id
        || next.summary != previous.summary
        || next.updated_at_unix_ms <= previous.updated_at_unix_ms
        || next.audit.len() <= previous.audit.len()
        || next.audit[..previous.audit.len()] != previous.audit
        || next.feedback.len() < previous.feedback.len()
        || next.feedback[..previous.feedback.len()] != previous.feedback
        || next.supersedes != previous.supersedes
        || (previous.deleted
            && (!next.deleted || next.deletion_targets != previous.deletion_targets))
        || (previous.superseded_by.is_some()
            && (next.superseded_by != previous.superseded_by
                || next.correction_targets != previous.correction_targets))
    {
        return Err(MemoryStoreError::new(
            MemoryStoreErrorKind::InvalidRecord,
            "memory update does not extend immutable history",
        ));
    }
    Ok(())
}

fn validate_correction_pair(
    superseded: &EngineeringMemory,
    replacement: &EngineeringMemory,
    directive: &MemoryCorrectionDirective,
) -> Result<(), MemoryStoreError> {
    replacement.validate().map_err(map_memory_error)?;
    if superseded.deleted
        || superseded.superseded_by.as_deref() != Some(replacement.id.as_str())
        || superseded.correction_targets != directive.derived_artifact_ids
        || replacement.supersedes.as_deref() != Some(superseded.id.as_str())
        || replacement.scope != superseded.scope
        || replacement.task_id != superseded.task_id
        || directive.superseded_memory_id != superseded.id
        || directive.replacement_memory_id != replacement.id
        || directive.repository_uri != superseded.scope.repository_uri
        || directive.revision != superseded.scope.revision
        || directive.task_id != superseded.task_id
        || directive.requested_at_unix_ms != superseded.updated_at_unix_ms
    {
        return Err(MemoryStoreError::new(
            MemoryStoreErrorKind::InvalidRecord,
            "correction snapshots and directive do not describe the same scoped replacement",
        ));
    }
    Ok(())
}

fn map_memory_error(error: MemoryError) -> MemoryStoreError {
    MemoryStoreError::new(MemoryStoreErrorKind::InvalidRecord, error.to_string())
}

fn open_ledger(path: &Path, create: bool) -> Result<(PathBuf, File), MemoryStoreError> {
    let file_name = path.file_name().ok_or_else(|| {
        MemoryStoreError::new(
            MemoryStoreErrorKind::InvalidPath,
            "ledger path has no file name",
        )
    })?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()
        .map_err(|error| {
            MemoryStoreError::new(MemoryStoreErrorKind::InvalidPath, error.to_string())
        })?;
    let path = parent.join(file_name);

    if let Ok(metadata) = fs::symlink_metadata(&path) {
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(MemoryStoreError::new(
                MemoryStoreErrorKind::InvalidPath,
                "ledger must be a regular non-symlink file",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.nlink() > 1 || metadata.mode() & 0o077 != 0 {
                return Err(MemoryStoreError::new(
                    MemoryStoreErrorKind::InvalidPath,
                    "ledger must be private and must not have hard links",
                ));
            }
        }
    }

    let mut options = OpenOptions::new();
    options.read(true).write(true).create(create);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(&path).map_err(|error| {
        MemoryStoreError::new(MemoryStoreErrorKind::InvalidPath, error.to_string())
    })?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_MEMORY_LEDGER_BYTES {
        return Err(MemoryStoreError::new(
            MemoryStoreErrorKind::InvalidPath,
            "ledger is not a regular file or exceeds the size limit",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() > 1 || metadata.mode() & 0o077 != 0 {
            return Err(MemoryStoreError::new(
                MemoryStoreErrorKind::InvalidPath,
                "ledger must be private and must not have hard links",
            ));
        }
    }
    Ok((path, file))
}

fn load_state(file: &mut File) -> Result<LedgerState, MemoryStoreError> {
    let size = file.metadata()?.len();
    if size > MAX_MEMORY_LEDGER_BYTES {
        return Err(MemoryStoreError::new(
            MemoryStoreErrorKind::RecordTooLarge,
            "memory ledger exceeds the configured size limit",
        ));
    }
    file.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::with_capacity(size as usize);
    (&mut *file)
        .take(MAX_MEMORY_LEDGER_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 != size || bytes.len() as u64 > MAX_MEMORY_LEDGER_BYTES {
        return Err(MemoryStoreError::new(
            MemoryStoreErrorKind::CorruptLedger,
            "memory ledger size changed while being read",
        ));
    }
    if bytes.is_empty() {
        file.seek(SeekFrom::End(0))?;
        return Ok(LedgerState {
            head_hash: GENESIS_HASH.to_owned(),
            ..LedgerState::default()
        });
    }
    if !bytes.ends_with(b"\n") {
        return Err(MemoryStoreError::new(
            MemoryStoreErrorKind::CorruptLedger,
            "memory ledger ends with an incomplete record",
        ));
    }

    let mut state = LedgerState {
        head_hash: GENESIS_HASH.to_owned(),
        ..LedgerState::default()
    };
    let lines: Vec<&[u8]> = bytes.split(|byte| *byte == b'\n').collect();
    for (index, line) in lines.iter().enumerate() {
        if index == lines.len() - 1 && line.is_empty() {
            continue;
        }
        if line.is_empty() || line.len() > MAX_MEMORY_LEDGER_RECORD_BYTES {
            return Err(MemoryStoreError::new(
                MemoryStoreErrorKind::RecordTooLarge,
                "memory ledger contains an empty or oversized record",
            ));
        }
        let record: MemoryLedgerRecord = serde_json::from_slice(line)?;
        if serde_json::to_vec(&record)?.as_slice() != *line {
            return Err(MemoryStoreError::new(
                MemoryStoreErrorKind::CorruptLedger,
                "memory ledger record is not canonical",
            ));
        }
        let expected_sequence = state.record_count.checked_add(1).ok_or_else(|| {
            MemoryStoreError::new(MemoryStoreErrorKind::CorruptLedger, "sequence overflow")
        })?;
        if record.sequence != expected_sequence || record.previous_hash != state.head_hash {
            return Err(MemoryStoreError::new(
                MemoryStoreErrorKind::CorruptLedger,
                "memory ledger sequence or previous hash is invalid",
            ));
        }
        let expected_hash = calculate_hash(record.sequence, &record.event, &record.previous_hash)?;
        if record.hash != expected_hash {
            return Err(MemoryStoreError::new(
                MemoryStoreErrorKind::CorruptLedger,
                "memory ledger hash does not match its contents",
            ));
        }
        apply_event(&mut state, record.event)?;
        state.record_count = record.sequence;
        state.head_hash = record.hash;
    }
    file.seek(SeekFrom::End(0))?;
    Ok(state)
}

fn apply_event(state: &mut LedgerState, event: MemoryLedgerEvent) -> Result<(), MemoryStoreError> {
    match event {
        MemoryLedgerEvent::Created(memory) => {
            if state.memories.contains_key(&memory.id) {
                return Err(MemoryStoreError::new(
                    MemoryStoreErrorKind::CorruptLedger,
                    "memory ID was created more than once",
                ));
            }
            memory.validate().map_err(map_memory_error)?;
            state.memories.insert(memory.id.clone(), memory);
            Ok(())
        }
        MemoryLedgerEvent::Updated(memory) => {
            let previous = state.memories.get(&memory.id).ok_or_else(|| {
                MemoryStoreError::new(
                    MemoryStoreErrorKind::CorruptLedger,
                    "updated memory does not exist",
                )
            })?;
            validate_update(previous, &memory).map_err(|_| {
                MemoryStoreError::new(
                    MemoryStoreErrorKind::CorruptLedger,
                    "memory update does not extend immutable history",
                )
            })?;
            memory.validate().map_err(map_memory_error)?;
            state.memories.insert(memory.id.clone(), memory);
            Ok(())
        }
        MemoryLedgerEvent::Corrected {
            superseded,
            replacement,
            directive,
        } => {
            if state.memories.contains_key(&replacement.id) {
                return Err(MemoryStoreError::new(
                    MemoryStoreErrorKind::CorruptLedger,
                    "correction replacement was already created",
                ));
            }
            let previous = state.memories.get(&superseded.id).ok_or_else(|| {
                MemoryStoreError::new(
                    MemoryStoreErrorKind::CorruptLedger,
                    "superseded memory does not exist",
                )
            })?;
            validate_update(previous, &superseded).map_err(|_| {
                MemoryStoreError::new(
                    MemoryStoreErrorKind::CorruptLedger,
                    "superseded memory does not extend its prior history",
                )
            })?;
            superseded.validate().map_err(|_| {
                MemoryStoreError::new(
                    MemoryStoreErrorKind::CorruptLedger,
                    "superseded memory snapshot is invalid",
                )
            })?;
            validate_correction_pair(&superseded, &replacement, &directive).map_err(|_| {
                MemoryStoreError::new(
                    MemoryStoreErrorKind::CorruptLedger,
                    "correction event contains mismatched snapshots or directive",
                )
            })?;
            state.memories.insert(superseded.id.clone(), *superseded);
            state.memories.insert(replacement.id.clone(), *replacement);
            Ok(())
        }
    }
}

fn append_event(
    file: &mut File,
    state: &LedgerState,
    event: MemoryLedgerEvent,
) -> Result<MemoryLedgerRecord, MemoryStoreError> {
    if state.record_count >= MAX_MEMORY_LEDGER_RECORDS {
        return Err(MemoryStoreError::new(
            MemoryStoreErrorKind::LedgerFull,
            "memory ledger reached its record limit",
        ));
    }
    let sequence = state.record_count.checked_add(1).ok_or_else(|| {
        MemoryStoreError::new(MemoryStoreErrorKind::CorruptLedger, "sequence overflow")
    })?;
    let hash = calculate_hash(sequence, &event, &state.head_hash)?;
    let record = MemoryLedgerRecord {
        sequence,
        event,
        previous_hash: state.head_hash.clone(),
        hash,
    };
    let mut serialized = serde_json::to_vec(&record)?;
    serialized.push(b'\n');
    if serialized.len() > MAX_MEMORY_LEDGER_RECORD_BYTES {
        return Err(MemoryStoreError::new(
            MemoryStoreErrorKind::RecordTooLarge,
            "serialized memory record exceeds the byte limit",
        ));
    }
    if file
        .metadata()?
        .len()
        .saturating_add(serialized.len() as u64)
        > MAX_MEMORY_LEDGER_BYTES
    {
        return Err(MemoryStoreError::new(
            MemoryStoreErrorKind::RecordTooLarge,
            "memory ledger would exceed the configured size limit",
        ));
    }
    file.seek(SeekFrom::End(0))?;
    file.write_all(&serialized)?;
    file.sync_data()?;
    Ok(record)
}

fn calculate_hash(
    sequence: u64,
    event: &MemoryLedgerEvent,
    previous_hash: &str,
) -> Result<String, MemoryStoreError> {
    let payload = HashPayload {
        sequence,
        event,
        previous_hash,
    };
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&payload)?)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use danai_core::memory::{
        EvidenceArtifact, EvidenceArtifactKind, FeedbackDecision, MemoryActor, MemoryActorKind,
        MemoryOutcome,
    };
    use std::fs;

    fn temp_path(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "danai-memory-store-{label}-{}-{}.jsonl",
            std::process::id(),
            TaskId::new()
        ))
    }

    fn proposed() -> EngineeringMemory {
        let task_id = TaskId::new();
        let scope = MemoryScope::new("repo://org/project", "revision-a").expect("scope");
        let artifacts = [
            EvidenceArtifactKind::Plan,
            EvidenceArtifactKind::Patch,
            EvidenceArtifactKind::TestResult,
            EvidenceArtifactKind::CiRun,
            EvidenceArtifactKind::Review,
        ]
        .into_iter()
        .enumerate()
        .map(|(index, kind)| EvidenceArtifact {
            kind,
            repository_uri: scope.repository_uri.clone(),
            revision: scope.revision.clone(),
            task_id,
            content_hash: format!("{:064x}", index + 1),
            recorded_at_unix_ms: 100 + index as u64,
        })
        .collect();
        EngineeringMemory::proposed(scope, task_id, "Verified lesson", artifacts, 110)
            .expect("proposed memory")
    }

    fn approve(memory: &mut EngineeringMemory) {
        memory
            .transition(
                MemoryOutcome::Applied,
                MemoryActor::new(MemoryActorKind::Agent, "agent").expect("agent"),
                120,
                "patch applied",
            )
            .expect("applied");
        memory
            .transition(
                MemoryOutcome::TestPassed,
                MemoryActor::new(MemoryActorKind::System, "ci").expect("system"),
                130,
                "tests passed",
            )
            .expect("tested");
        memory
            .record_human_feedback(human(), FeedbackDecision::Approve, "review approved", 140)
            .expect("approved");
    }

    fn human() -> MemoryActor {
        MemoryActor::new(MemoryActorKind::Human, "reviewer").expect("human")
    }

    #[test]
    fn persist_correction_atomically_supersedes_and_reopens_replacement() {
        let path = temp_path("memory-correction");
        let store = MemoryStore::open(&path).expect("open");
        let mut original = proposed();
        approve(&mut original);
        store.insert(original.clone()).expect("insert original");

        let replacement = original
            .corrected(
                "Corrected engineering lesson",
                original.artifacts.clone(),
                human(),
                150,
                "clarified the root cause",
            )
            .expect("replacement");
        let directive = store
            .persist_correction(
                &original.id,
                replacement.clone(),
                human(),
                160,
                vec![
                    "vector-index:old-memory".to_owned(),
                    "dataset:old-memory".to_owned(),
                ],
            )
            .expect("persist correction");

        assert_eq!(directive.superseded_memory_id, original.id);
        assert_eq!(directive.replacement_memory_id, replacement.id);
        assert_eq!(
            directive.derived_artifact_ids,
            vec![
                "vector-index:old-memory".to_owned(),
                "dataset:old-memory".to_owned(),
            ]
        );
        let superseded = store.get(&original.id).expect("superseded record");
        assert_eq!(
            superseded.superseded_by.as_deref(),
            Some(replacement.id.as_str())
        );
        assert_eq!(
            superseded.correction_targets,
            directive.derived_artifact_ids
        );
        assert_eq!(
            store.get(&replacement.id).expect("replacement record"),
            replacement
        );
        let scoped = store
            .list_scoped(&original.scope, original.task_id)
            .expect("scoped memories");
        assert_eq!(scoped.len(), 1);
        assert_eq!(scoped[0].id, replacement.id);
        // One create event plus one atomic correction event.
        assert_eq!(store.verify().expect("verify").record_count, 2);

        drop(store);
        let reopened = MemoryStore::open_existing(&path).expect("reopen");
        assert_eq!(reopened.verify().expect("verify reopened").record_count, 2);
        assert_eq!(
            reopened
                .get(&original.id)
                .expect("reopened superseded record")
                .superseded_by
                .as_deref(),
            Some(replacement.id.as_str())
        );
        assert_eq!(
            reopened.get(&replacement.id).expect("reopened replacement"),
            replacement
        );
        assert_eq!(
            reopened
                .list_scoped(&original.scope, original.task_id)
                .expect("reopened scoped memories")
                .len(),
            1
        );
        drop(reopened);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn persist_correction_rejects_non_human_actor_without_partial_write() {
        let path = temp_path("memory-correction-actor");
        let store = MemoryStore::open(&path).expect("open");
        let mut original = proposed();
        approve(&mut original);
        store.insert(original.clone()).expect("insert original");
        let replacement = original
            .corrected(
                "Corrected lesson",
                original.artifacts.clone(),
                human(),
                150,
                "correction requested",
            )
            .expect("replacement");
        let agent = MemoryActor::new(MemoryActorKind::Agent, "agent").expect("agent");

        assert_eq!(
            store
                .persist_correction(&original.id, replacement.clone(), agent, 160, Vec::new())
                .expect_err("agent cannot persist correction")
                .kind,
            MemoryStoreErrorKind::InvalidRecord
        );
        assert!(
            store
                .get(&original.id)
                .expect("original unchanged")
                .superseded_by
                .is_none()
        );
        assert_eq!(
            store
                .get(&replacement.id)
                .expect_err("replacement not written")
                .kind,
            MemoryStoreErrorKind::NotFound
        );
        assert_eq!(store.verify().expect("verify").record_count, 1);
        drop(store);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn persist_correction_rejects_cross_task_replacement_without_partial_write() {
        let path = temp_path("memory-correction-scope");
        let store = MemoryStore::open(&path).expect("open");
        let original = proposed();
        store.insert(original.clone()).expect("insert original");
        let mut replacement = proposed();
        replacement.supersedes = Some(original.id.clone());

        assert_eq!(
            store
                .persist_correction(
                    &original.id,
                    replacement.clone(),
                    human(),
                    160,
                    vec!["vector-index:old-memory".to_owned()],
                )
                .expect_err("cross-task replacement must be rejected")
                .kind,
            MemoryStoreErrorKind::InvalidRecord
        );
        assert!(
            store
                .get(&original.id)
                .expect("original unchanged")
                .superseded_by
                .is_none()
        );
        assert_eq!(
            store
                .get(&replacement.id)
                .expect_err("replacement not written")
                .kind,
            MemoryStoreErrorKind::NotFound
        );
        assert_eq!(store.verify().expect("verify").record_count, 1);
        drop(store);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn memory_deletion_target_persists_human_audited_tombstone() {
        let path = temp_path("memory-delete");
        let store = MemoryStore::open(&path).expect("open");
        let memory = proposed();
        store.insert(memory.clone()).expect("insert");
        let target = DeletionTarget {
            kind: DerivedDataKind::MemoryRecord,
            id: memory.id.clone(),
        };
        let status = store
            .delete_memory_target(
                &target,
                MemoryActor::new(MemoryActorKind::Human, "reviewer").expect("human"),
                120,
                vec!["index:memory-1".to_owned()],
            )
            .expect("delete memory target");
        assert_eq!(status, DeletionTargetStatus::Deleted);
        let deleted = store.get(&memory.id).expect("get tombstone");
        assert!(deleted.deleted);
        assert_eq!(deleted.deletion_targets, vec!["index:memory-1"]);
        assert!(
            store
                .list_scoped(&memory.scope, memory.task_id)
                .expect("retrieve")
                .is_empty()
        );
        assert_eq!(store.verify().expect("verify").record_count, 2);
        drop(store);

        let reopened = MemoryStore::open_existing(&path).expect("reopen");
        assert!(
            reopened
                .get(&memory.id)
                .expect("persisted tombstone")
                .deleted
        );
        drop(reopened);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn memory_deletion_target_is_idempotent_and_reports_missing_records() {
        let path = temp_path("memory-delete-idempotent");
        let store = MemoryStore::open(&path).expect("open");
        let memory = proposed();
        store.insert(memory.clone()).expect("insert");
        let target = DeletionTarget {
            kind: DerivedDataKind::MemoryRecord,
            id: memory.id.clone(),
        };
        let actor = MemoryActor::new(MemoryActorKind::Human, "reviewer").expect("human");
        assert_eq!(
            store
                .delete_memory_target(&target, actor.clone(), 120, Vec::new())
                .expect("first delete"),
            DeletionTargetStatus::Deleted
        );
        assert_eq!(
            store
                .delete_memory_target(&target, actor.clone(), 130, Vec::new())
                .expect("repeat delete"),
            DeletionTargetStatus::Deleted
        );
        let missing = DeletionTarget {
            kind: DerivedDataKind::MemoryRecord,
            id: "missing-memory-id".to_owned(),
        };
        assert_eq!(
            store
                .delete_memory_target(&missing, actor, 140, Vec::new())
                .expect("missing target"),
            DeletionTargetStatus::NotFound
        );
        assert_eq!(store.verify().expect("verify").record_count, 2);
        drop(store);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn memory_deletion_target_rejects_other_target_kinds_and_non_human_actors() {
        let path = temp_path("memory-delete-reject");
        let store = MemoryStore::open(&path).expect("open");
        let memory = proposed();
        store.insert(memory.clone()).expect("insert");
        let index_target = DeletionTarget {
            kind: DerivedDataKind::RetrievalIndex,
            id: "index-1".to_owned(),
        };
        assert_eq!(
            store
                .delete_memory_target(
                    &index_target,
                    MemoryActor::new(MemoryActorKind::Human, "reviewer").expect("human"),
                    120,
                    Vec::new(),
                )
                .expect_err("reject index target")
                .kind,
            MemoryStoreErrorKind::InvalidRecord
        );
        let memory_target = DeletionTarget {
            kind: DerivedDataKind::MemoryRecord,
            id: memory.id,
        };
        assert_eq!(
            store
                .delete_memory_target(
                    &memory_target,
                    MemoryActor::new(MemoryActorKind::Agent, "agent").expect("agent"),
                    120,
                    Vec::new(),
                )
                .expect_err("reject agent actor")
                .kind,
            MemoryStoreErrorKind::InvalidRecord
        );
        assert_eq!(store.verify().expect("verify").record_count, 1);
        drop(store);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn persists_and_reopens_verified_memory_with_scoped_retrieval() {
        let path = temp_path("reopen");
        let store = MemoryStore::open(&path).expect("open");
        let mut memory = proposed();
        approve(&mut memory);
        store.insert(memory.clone()).expect("insert");
        assert_eq!(
            store
                .list_promoted(&memory.scope, memory.task_id)
                .expect("retrieve"),
            vec![memory.clone()]
        );
        assert_eq!(store.verify().expect("verify").record_count, 1);
        drop(store);
        let reopened = MemoryStore::open_existing(&path).expect("reopen");
        assert_eq!(reopened.get(&memory.id).expect("get"), memory);
        drop(reopened);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn requires_exact_scope_and_task_for_memory_retrieval() {
        let path = temp_path("scope");
        let store = MemoryStore::open(&path).expect("open");
        let memory = proposed();
        store.insert(memory.clone()).expect("insert");
        assert!(
            store
                .list_scoped(&memory.scope, TaskId::new())
                .expect("other task")
                .is_empty()
        );
        let other = MemoryScope::new("repo://other/project", "revision-a").expect("other scope");
        assert!(
            store
                .list_scoped(&other, memory.task_id)
                .expect("other repo")
                .is_empty()
        );
        drop(store);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_mutating_existing_identity_without_appending_history() {
        let path = temp_path("immutability");
        let store = MemoryStore::open(&path).expect("open");
        let memory = proposed();
        store.insert(memory.clone()).expect("insert");
        let mut changed = memory.clone();
        changed.summary.push_str(" changed");
        assert_eq!(
            store.put(changed).expect_err("reject").kind,
            MemoryStoreErrorKind::InvalidRecord
        );
        assert_eq!(store.verify().expect("verify").record_count, 1);
        drop(store);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn memory_updates_must_extend_the_existing_audit_chain() {
        let path = temp_path("updates");
        let store = MemoryStore::open(&path).expect("open");
        let mut memory = proposed();
        store.insert(memory.clone()).expect("insert");
        memory
            .transition(
                MemoryOutcome::Applied,
                MemoryActor::new(MemoryActorKind::Agent, "agent").expect("agent"),
                120,
                "patch applied",
            )
            .expect("applied");
        store.put(memory.clone()).expect("append update");
        assert_eq!(store.get(&memory.id).expect("latest"), memory);
        assert_eq!(store.verify().expect("verify").record_count, 2);
        drop(store);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn deletion_tombstones_persist_and_are_excluded_from_retrieval() {
        let path = temp_path("deleted");
        let store = MemoryStore::open(&path).expect("open");
        let mut memory = proposed();
        store.insert(memory.clone()).expect("insert");
        memory
            .deletion_directive(human(), 120, vec!["vector:memory".to_owned()])
            .expect("request deletion");
        store.put(memory.clone()).expect("append tombstone");
        assert!(
            store
                .list_scoped(&memory.scope, memory.task_id)
                .expect("retrieve")
                .is_empty()
        );
        assert_eq!(
            store.get(&memory.id).expect("tombstone").deletion_targets,
            vec!["vector:memory"]
        );
        drop(store);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_corrupted_or_truncated_ledgers() {
        let path = temp_path("corrupt");
        let store = MemoryStore::open(&path).expect("open");
        store.insert(proposed()).expect("insert");
        drop(store);
        let mut bytes = fs::read(&path).expect("read");
        let position = bytes
            .windows(b"Verified lesson".len())
            .position(|window| window == b"Verified lesson")
            .expect("content");
        bytes[position] = b'X';
        fs::write(&path, bytes).expect("tamper");
        assert_eq!(
            MemoryStore::open(&path).expect_err("tamper").kind,
            MemoryStoreErrorKind::CorruptLedger
        );
        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_incomplete_trailing_records() {
        let path = temp_path("truncated");
        let store = MemoryStore::open(&path).expect("open");
        store.insert(proposed()).expect("insert");
        drop(store);
        let mut bytes = fs::read(&path).expect("read");
        bytes.pop();
        fs::write(&path, bytes).expect("truncate record terminator");
        assert_eq!(
            MemoryStore::open(&path)
                .expect_err("incomplete record")
                .kind,
            MemoryStoreErrorKind::CorruptLedger
        );
        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_replayed_or_non_extending_updates() {
        let path = temp_path("replay");
        let store = MemoryStore::open(&path).expect("open");
        let memory = proposed();
        store.insert(memory.clone()).expect("insert");
        assert_eq!(
            store.put(memory).expect_err("duplicate snapshot").kind,
            MemoryStoreErrorKind::InvalidRecord
        );
        assert_eq!(store.verify().expect("verify").record_count, 1);
        drop(store);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn open_existing_does_not_create_a_missing_ledger() {
        let path = temp_path("missing");
        assert!(MemoryStore::open_existing(&path).is_err());
        assert!(!path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_group_readable_memory_ledgers() {
        use std::os::unix::fs::PermissionsExt;
        let path = temp_path("permissions");
        drop(MemoryStore::open(&path).expect("open"));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("chmod");
        assert_eq!(
            MemoryStore::open(&path)
                .expect_err("permissions are too broad")
                .kind,
            MemoryStoreErrorKind::InvalidPath
        );
        let _ = fs::remove_file(path);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_memory_ledgers() {
        use std::os::unix::fs::symlink;
        let target = temp_path("target");
        let link = temp_path("link");
        drop(MemoryStore::open(&target).expect("target"));
        symlink(&target, &link).expect("symlink");
        assert_eq!(
            MemoryStore::open(&link).expect_err("symlink").kind,
            MemoryStoreErrorKind::InvalidPath
        );
        let _ = fs::remove_file(link);
        let _ = fs::remove_file(target);
    }
}
