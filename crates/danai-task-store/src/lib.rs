//! Persistent, hash-chained task lifecycle ledger.
//!
//! The ledger stores bounded task descriptions and transition metadata only.
//! It never stores prompts, repository contents, tool arguments, provider
//! output, or credentials.

#![forbid(unsafe_code)]

use danai_core::{AuditEventId, TaskAuditEvent, TaskEvent, TaskId, TaskStatus, TaskSummary};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";
pub const MAX_TASK_DESCRIPTION_BYTES: usize = 4 * 1024;
pub const MAX_TASK_ACTOR_BYTES: usize = TaskAuditEvent::MAX_ACTOR_BYTES;
pub const MAX_TASK_CORRELATION_ID_BYTES: usize = TaskAuditEvent::MAX_CORRELATION_ID_BYTES;
pub const MAX_TASK_RECORD_BYTES: usize = 64 * 1024;
pub const MAX_TASK_LEDGER_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStoreErrorKind {
    Io,
    InvalidPath,
    InvalidEvent,
    NotFound,
    CorruptLedger,
    RecordTooLarge,
    Serialization,
    Lock,
    Clock,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskStoreError {
    pub kind: TaskStoreErrorKind,
    message: String,
}

impl TaskStoreError {
    fn new(kind: TaskStoreErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl Display for TaskStoreError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{:?}: {}", self.kind, self.message)
    }
}

impl Error for TaskStoreError {}

impl From<std::io::Error> for TaskStoreError {
    fn from(error: std::io::Error) -> Self {
        Self::new(TaskStoreErrorKind::Io, error.to_string())
    }
}

impl From<serde_json::Error> for TaskStoreError {
    fn from(error: serde_json::Error) -> Self {
        Self::new(TaskStoreErrorKind::Serialization, error.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskStoreVerification {
    pub record_count: u64,
    pub task_count: usize,
    pub head_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "event",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum LedgerEvent {
    Created {
        task_id: TaskId,
        description: String,
        actor: String,
        occurred_at_unix_ms: u64,
        correlation_id: Option<String>,
    },
    Transition(TaskAuditEvent),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LedgerRecord {
    sequence: u64,
    event: LedgerEvent,
    previous_hash: String,
    hash: String,
}

#[derive(Serialize)]
struct HashPayload<'a> {
    sequence: u64,
    event: &'a LedgerEvent,
    previous_hash: &'a str,
}

#[derive(Default)]
struct LedgerState {
    tasks: HashMap<TaskId, TaskSummary>,
    last_transitions: HashMap<TaskId, TaskAuditEvent>,
    audit_event_ids: HashSet<AuditEventId>,
    record_count: u64,
    head_hash: String,
}

/// Process-safe append-only task ledger.
#[derive(Debug)]
pub struct TaskStore {
    file: Mutex<File>,
    path: PathBuf,
}

impl TaskStore {
    /// Opens or creates a private ledger and verifies its complete hash chain.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, TaskStoreError> {
        Self::open_with_mode(path.as_ref(), true)
    }

    /// Opens an existing ledger without creating a file when the path is missing.
    pub fn open_existing(path: impl AsRef<Path>) -> Result<Self, TaskStoreError> {
        Self::open_with_mode(path.as_ref(), false)
    }

    fn open_with_mode(path: &Path, create: bool) -> Result<Self, TaskStoreError> {
        let (path, file) = open_ledger(path, create)?;
        FileExt::lock_exclusive(&file)
            .map_err(|error| TaskStoreError::new(TaskStoreErrorKind::Lock, error.to_string()))?;
        let mut file = file;
        let verification = load_state(&mut file);
        let unlock = FileExt::unlock(&file)
            .map_err(|error| TaskStoreError::new(TaskStoreErrorKind::Lock, error.to_string()));
        verification?;
        unlock?;

        Ok(Self {
            file: Mutex::new(file),
            path,
        })
    }

    /// Creates a queued task with bounded metadata.
    pub fn create(
        &self,
        description: impl Into<String>,
        actor: impl Into<String>,
        correlation_id: Option<String>,
    ) -> Result<TaskSummary, TaskStoreError> {
        let description = description.into();
        let actor = actor.into();
        validate_description(&description)?;
        validate_actor(&actor)?;
        validate_correlation_id(correlation_id.as_deref())?;
        let occurred_at_unix_ms = now_unix_ms()?;
        let task_id = TaskId::new();
        let event = LedgerEvent::Created {
            task_id,
            description: description.clone(),
            actor,
            occurred_at_unix_ms,
            correlation_id,
        };

        self.with_exclusive(|file| {
            let state = load_state(file)?;
            if state.tasks.contains_key(&task_id) {
                return Err(TaskStoreError::new(
                    TaskStoreErrorKind::InvalidEvent,
                    "generated task identifier already exists",
                ));
            }
            append_event(file, &state, event)?;
            Ok(TaskSummary {
                id: task_id,
                status: TaskStatus::Queued,
                description,
            })
        })
    }

    /// Applies one legal lifecycle event and appends its audit metadata.
    pub fn transition(
        &self,
        task_id: TaskId,
        event: TaskEvent,
        actor: impl Into<String>,
        correlation_id: Option<String>,
    ) -> Result<TaskSummary, TaskStoreError> {
        let actor = actor.into();
        validate_actor(&actor)?;
        validate_correlation_id(correlation_id.as_deref())?;
        let occurred_at_unix_ms = now_unix_ms()?;

        self.with_exclusive(|file| {
            let state = load_state(file)?;
            let task = state.tasks.get(&task_id).ok_or_else(|| {
                TaskStoreError::new(TaskStoreErrorKind::NotFound, "task does not exist")
            })?;
            let audit_event = TaskAuditEvent::new(
                task_id,
                task.status,
                event,
                actor,
                occurred_at_unix_ms,
                correlation_id,
            )
            .map_err(|error| {
                TaskStoreError::new(TaskStoreErrorKind::InvalidEvent, error.to_string())
            })?;
            let next_status = audit_event.to;
            append_event(file, &state, LedgerEvent::Transition(audit_event))?;

            Ok(TaskSummary {
                id: task_id,
                status: next_status,
                description: task.description.clone(),
            })
        })
    }

    /// Returns one task after verifying the complete ledger.
    pub fn get(&self, task_id: TaskId) -> Result<TaskSummary, TaskStoreError> {
        self.with_shared(|file| {
            let state = load_state(file)?;
            state.tasks.get(&task_id).cloned().ok_or_else(|| {
                TaskStoreError::new(TaskStoreErrorKind::NotFound, "task does not exist")
            })
        })
    }

    /// Returns the latest durable lifecycle event for one task, if any.
    pub fn latest_transition(
        &self,
        task_id: TaskId,
    ) -> Result<Option<TaskAuditEvent>, TaskStoreError> {
        self.with_shared(|file| {
            let state = load_state(file)?;
            if !state.tasks.contains_key(&task_id) {
                return Err(TaskStoreError::new(
                    TaskStoreErrorKind::NotFound,
                    "task does not exist",
                ));
            }
            Ok(state.last_transitions.get(&task_id).cloned())
        })
    }

    /// Returns all tasks in stable identifier order.
    pub fn list(&self) -> Result<Vec<TaskSummary>, TaskStoreError> {
        self.with_shared(|file| {
            let state = load_state(file)?;
            let mut tasks: Vec<_> = state.tasks.into_values().collect();
            tasks.sort_by_key(|task| task.id.to_string());
            Ok(tasks)
        })
    }

    /// Verifies the complete hash chain and task transition history.
    pub fn verify(&self) -> Result<TaskStoreVerification, TaskStoreError> {
        self.with_shared(|file| {
            let state = load_state(file)?;
            Ok(TaskStoreVerification {
                record_count: state.record_count,
                task_count: state.tasks.len(),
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
        operation: impl FnOnce(&mut File) -> Result<T, TaskStoreError>,
    ) -> Result<T, TaskStoreError> {
        let mut file = self.file.lock().map_err(|_| {
            TaskStoreError::new(TaskStoreErrorKind::Lock, "task store mutex poisoned")
        })?;
        FileExt::lock_exclusive(&*file)
            .map_err(|error| TaskStoreError::new(TaskStoreErrorKind::Lock, error.to_string()))?;
        let result = operation(&mut file);
        let unlock = FileExt::unlock(&*file)
            .map_err(|error| TaskStoreError::new(TaskStoreErrorKind::Lock, error.to_string()));
        match (result, unlock) {
            (Ok(value), Ok(())) => Ok(value),
            (Err(error), _) => Err(error),
            (Ok(_), Err(error)) => Err(error),
        }
    }

    fn with_shared<T>(
        &self,
        operation: impl FnOnce(&mut File) -> Result<T, TaskStoreError>,
    ) -> Result<T, TaskStoreError> {
        let mut file = self.file.lock().map_err(|_| {
            TaskStoreError::new(TaskStoreErrorKind::Lock, "task store mutex poisoned")
        })?;
        FileExt::lock_shared(&*file)
            .map_err(|error| TaskStoreError::new(TaskStoreErrorKind::Lock, error.to_string()))?;
        let result = operation(&mut file);
        let unlock = FileExt::unlock(&*file)
            .map_err(|error| TaskStoreError::new(TaskStoreErrorKind::Lock, error.to_string()));
        match (result, unlock) {
            (Ok(value), Ok(())) => Ok(value),
            (Err(error), _) => Err(error),
            (Ok(_), Err(error)) => Err(error),
        }
    }
}

fn open_ledger(path: &Path, create: bool) -> Result<(PathBuf, File), TaskStoreError> {
    let file_name = path.file_name().ok_or_else(|| {
        TaskStoreError::new(
            TaskStoreErrorKind::InvalidPath,
            "ledger path has no file name",
        )
    })?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = parent
        .canonicalize()
        .map_err(|error| TaskStoreError::new(TaskStoreErrorKind::InvalidPath, error.to_string()))?;
    let path = parent.join(file_name);

    if let Ok(metadata) = fs::symlink_metadata(&path) {
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(TaskStoreError::new(
                TaskStoreErrorKind::InvalidPath,
                "ledger must be a regular non-symlink file",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.nlink() > 1 || metadata.mode() & 0o077 != 0 {
                return Err(TaskStoreError::new(
                    TaskStoreErrorKind::InvalidPath,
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
    let file = options
        .open(&path)
        .map_err(|error| TaskStoreError::new(TaskStoreErrorKind::InvalidPath, error.to_string()))?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_TASK_LEDGER_BYTES {
        return Err(TaskStoreError::new(
            TaskStoreErrorKind::InvalidPath,
            "ledger is not a regular file or exceeds the size limit",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() > 1 || metadata.mode() & 0o077 != 0 {
            return Err(TaskStoreError::new(
                TaskStoreErrorKind::InvalidPath,
                "ledger must be private and must not have hard links",
            ));
        }
    }
    Ok((path, file))
}

fn load_state(file: &mut File) -> Result<LedgerState, TaskStoreError> {
    let size = file.metadata()?.len();
    if size > MAX_TASK_LEDGER_BYTES {
        return Err(TaskStoreError::new(
            TaskStoreErrorKind::RecordTooLarge,
            "task ledger exceeds the configured size limit",
        ));
    }
    file.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::with_capacity(size as usize);
    (&mut *file)
        .take(MAX_TASK_LEDGER_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_TASK_LEDGER_BYTES {
        return Err(TaskStoreError::new(
            TaskStoreErrorKind::RecordTooLarge,
            "task ledger grew beyond the configured size limit while being read",
        ));
    }
    if bytes.len() as u64 != size {
        return Err(TaskStoreError::new(
            TaskStoreErrorKind::CorruptLedger,
            "task ledger size changed while being read",
        ));
    }
    if bytes.is_empty() {
        return Ok(LedgerState {
            head_hash: GENESIS_HASH.to_owned(),
            ..LedgerState::default()
        });
    }
    if !bytes.ends_with(b"\n") {
        return Err(TaskStoreError::new(
            TaskStoreErrorKind::CorruptLedger,
            "task ledger ends with an incomplete record",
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
        if line.is_empty() || line.len() > MAX_TASK_RECORD_BYTES {
            return Err(TaskStoreError::new(
                TaskStoreErrorKind::RecordTooLarge,
                "task ledger contains an empty or oversized record",
            ));
        }
        let record: LedgerRecord = serde_json::from_slice(line)?;
        let canonical = serde_json::to_vec(&record)?;
        if canonical.as_slice() != *line {
            return Err(TaskStoreError::new(
                TaskStoreErrorKind::CorruptLedger,
                "task ledger record is not canonically serialized",
            ));
        }
        let expected_sequence = state.record_count.checked_add(1).ok_or_else(|| {
            TaskStoreError::new(
                TaskStoreErrorKind::CorruptLedger,
                "ledger sequence overflow",
            )
        })?;
        if record.sequence != expected_sequence || record.previous_hash != state.head_hash {
            return Err(TaskStoreError::new(
                TaskStoreErrorKind::CorruptLedger,
                "task ledger sequence or previous hash is invalid",
            ));
        }
        let expected_hash = calculate_hash(record.sequence, &record.event, &record.previous_hash)?;
        if record.hash != expected_hash {
            return Err(TaskStoreError::new(
                TaskStoreErrorKind::CorruptLedger,
                "task ledger record hash is invalid",
            ));
        }
        apply_event(&mut state, &record.event)?;
        state.record_count = record.sequence;
        state.head_hash = record.hash;
    }
    file.seek(SeekFrom::End(0))?;
    Ok(state)
}

fn apply_event(state: &mut LedgerState, event: &LedgerEvent) -> Result<(), TaskStoreError> {
    match event {
        LedgerEvent::Created {
            task_id,
            description,
            actor,
            correlation_id,
            ..
        } => {
            validate_description(description)?;
            validate_actor(actor)?;
            validate_correlation_id(correlation_id.as_deref())?;
            if state.tasks.contains_key(task_id) {
                return Err(TaskStoreError::new(
                    TaskStoreErrorKind::CorruptLedger,
                    "task identifier was created more than once",
                ));
            }
            state.tasks.insert(
                *task_id,
                TaskSummary {
                    id: *task_id,
                    status: TaskStatus::Queued,
                    description: description.clone(),
                },
            );
        }
        LedgerEvent::Transition(event) => {
            validate_actor(&event.actor)?;
            validate_correlation_id(event.correlation_id.as_deref())?;
            if !state.audit_event_ids.insert(event.id) {
                return Err(TaskStoreError::new(
                    TaskStoreErrorKind::CorruptLedger,
                    "task audit event identifier is duplicated",
                ));
            }
            let task = state.tasks.get_mut(&event.task_id).ok_or_else(|| {
                TaskStoreError::new(
                    TaskStoreErrorKind::CorruptLedger,
                    "transition references an unknown task",
                )
            })?;
            if task.status != event.from
                || event.from.transition(event.event).ok() != Some(event.to)
            {
                return Err(TaskStoreError::new(
                    TaskStoreErrorKind::CorruptLedger,
                    "task transition history is invalid",
                ));
            }
            task.status = event.to;
            state.last_transitions.insert(event.task_id, event.clone());
        }
    }
    Ok(())
}

fn append_event(
    file: &mut File,
    state: &LedgerState,
    event: LedgerEvent,
) -> Result<LedgerRecord, TaskStoreError> {
    let sequence = state.record_count.checked_add(1).ok_or_else(|| {
        TaskStoreError::new(
            TaskStoreErrorKind::CorruptLedger,
            "ledger sequence overflow",
        )
    })?;
    let hash = calculate_hash(sequence, &event, &state.head_hash)?;
    let record = LedgerRecord {
        sequence,
        event,
        previous_hash: state.head_hash.clone(),
        hash,
    };
    let mut serialized = serde_json::to_vec(&record)?;
    serialized.push(b'\n');
    if serialized.len() > MAX_TASK_RECORD_BYTES {
        return Err(TaskStoreError::new(
            TaskStoreErrorKind::RecordTooLarge,
            "serialized task record exceeds the byte limit",
        ));
    }
    if file
        .metadata()?
        .len()
        .saturating_add(serialized.len() as u64)
        > MAX_TASK_LEDGER_BYTES
    {
        return Err(TaskStoreError::new(
            TaskStoreErrorKind::RecordTooLarge,
            "task ledger would exceed the configured size limit",
        ));
    }
    file.seek(SeekFrom::End(0))?;
    file.write_all(&serialized)?;
    file.sync_data()?;
    Ok(record)
}

fn calculate_hash(
    sequence: u64,
    event: &LedgerEvent,
    previous_hash: &str,
) -> Result<String, TaskStoreError> {
    let payload = HashPayload {
        sequence,
        event,
        previous_hash,
    };
    let serialized = serde_json::to_vec(&payload)?;
    let digest = Sha256::digest(serialized);
    Ok(format!("{digest:x}"))
}

fn validate_description(description: &str) -> Result<(), TaskStoreError> {
    if description.trim().is_empty()
        || description.len() > MAX_TASK_DESCRIPTION_BYTES
        || description.chars().any(char::is_control)
    {
        return Err(TaskStoreError::new(
            TaskStoreErrorKind::InvalidEvent,
            "task description is empty, oversized, or contains control characters",
        ));
    }
    Ok(())
}

fn validate_actor(actor: &str) -> Result<(), TaskStoreError> {
    if actor.trim().is_empty()
        || actor.len() > MAX_TASK_ACTOR_BYTES
        || actor.chars().any(char::is_control)
    {
        return Err(TaskStoreError::new(
            TaskStoreErrorKind::InvalidEvent,
            "task actor is empty, oversized, or invalid",
        ));
    }
    Ok(())
}

fn validate_correlation_id(value: Option<&str>) -> Result<(), TaskStoreError> {
    if value.is_some_and(|value| {
        value.trim().is_empty()
            || value.len() > MAX_TASK_CORRELATION_ID_BYTES
            || value.chars().any(char::is_control)
    }) {
        return Err(TaskStoreError::new(
            TaskStoreErrorKind::InvalidEvent,
            "task correlation ID is empty, oversized, or invalid",
        ));
    }
    Ok(())
}

fn now_unix_ms() -> Result<u64, TaskStoreError> {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| TaskStoreError::new(TaskStoreErrorKind::Clock, error.to_string()))?;
    u64::try_from(duration.as_millis())
        .map_err(|_| TaskStoreError::new(TaskStoreErrorKind::Clock, "timestamp overflow"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_path(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "danai-task-store-{label}-{}-{}.jsonl",
            std::process::id(),
            TaskId::new()
        ))
    }

    #[test]
    fn persists_task_creation_and_lifecycle_transitions() {
        let path = temp_path("lifecycle");
        let store = TaskStore::open(&path).expect("open store");
        let created = store
            .create(
                "Implement a bounded feature",
                "operator",
                Some("trace-1".to_owned()),
            )
            .expect("create task");
        assert_eq!(created.status, TaskStatus::Queued);

        let running = store
            .transition(created.id, TaskEvent::Start, "operator", None)
            .expect("start task");
        assert_eq!(running.status, TaskStatus::Running);

        let awaiting = store
            .transition(created.id, TaskEvent::RequireApproval, "agent", None)
            .expect("request approval");
        assert_eq!(awaiting.status, TaskStatus::AwaitingApproval);

        let resumed = store
            .transition(created.id, TaskEvent::Approve, "reviewer", None)
            .expect("approve task");
        assert_eq!(resumed.status, TaskStatus::Running);

        let completed = store
            .transition(created.id, TaskEvent::Succeed, "agent", None)
            .expect("complete task");
        assert_eq!(completed.status, TaskStatus::Succeeded);

        let verification = store.verify().expect("verify ledger");
        assert_eq!(verification.record_count, 5);
        assert_eq!(verification.task_count, 1);

        drop(store);
        let reopened = TaskStore::open(&path).expect("reopen store");
        assert_eq!(reopened.get(created.id).expect("get task"), completed);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn exposes_only_the_latest_durable_transition_for_a_task() {
        let path = temp_path("latest-transition");
        let store = TaskStore::open(&path).expect("open store");
        let created = store.create("Task", "operator", None).expect("create task");
        assert!(
            store
                .latest_transition(created.id)
                .expect("read initial transition")
                .is_none()
        );

        store
            .transition(created.id, TaskEvent::Start, "operator", None)
            .expect("start task");
        let latest = store
            .latest_transition(created.id)
            .expect("read latest transition")
            .expect("transition exists");
        assert_eq!(latest.event, TaskEvent::Start);
        assert_eq!(latest.from, TaskStatus::Queued);
        assert_eq!(latest.to, TaskStatus::Running);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_invalid_transitions_without_appending_records() {
        let path = temp_path("invalid-transition");
        let store = TaskStore::open(&path).expect("open store");
        let created = store.create("Task", "operator", None).expect("create task");
        let before = store.verify().expect("verify before");
        let error = store
            .transition(created.id, TaskEvent::Succeed, "operator", None)
            .expect_err("queued task cannot succeed");
        assert_eq!(error.kind, TaskStoreErrorKind::InvalidEvent);
        let after = store.verify().expect("verify after");
        assert_eq!(before.record_count, after.record_count);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn records_task_and_transition_events_in_order() {
        let path = temp_path("duplicate-history");
        let store = TaskStore::open(&path).expect("open store");
        let created = store.create("Task", "operator", None).expect("create task");
        store
            .transition(created.id, TaskEvent::Start, "operator", None)
            .expect("start task");
        let verification = store.verify().expect("verify history");
        assert_eq!(verification.record_count, 2);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_corrupted_hash_chain() {
        let path = temp_path("corrupt");
        let store = TaskStore::open(&path).expect("open store");
        store.create("Task", "operator", None).expect("create task");
        drop(store);

        let mut bytes = fs::read(&path).expect("read ledger");
        let position = bytes
            .windows("Task".len())
            .position(|window| window == b"Task")
            .expect("description bytes");
        bytes[position] = b'X';
        fs::write(&path, bytes).expect("corrupt ledger");

        let error = TaskStore::open(&path).expect_err("corrupt ledger must fail");
        assert_eq!(error.kind, TaskStoreErrorKind::CorruptLedger);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_incomplete_trailing_records() {
        let path = temp_path("truncated");
        let store = TaskStore::open(&path).expect("open store");
        store.create("Task", "operator", None).expect("create task");
        drop(store);

        let mut bytes = fs::read(&path).expect("read ledger");
        bytes.pop();
        fs::write(&path, bytes).expect("truncate final newline");

        let error = TaskStore::open(&path).expect_err("incomplete record must fail");
        assert_eq!(error.kind, TaskStoreErrorKind::CorruptLedger);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_non_canonical_ledger_records() {
        let path = temp_path("non-canonical");
        let store = TaskStore::open(&path).expect("open store");
        store.create("Task", "operator", None).expect("create task");
        drop(store);

        let mut bytes = fs::read(&path).expect("read ledger");
        bytes.insert(0, b' ');
        fs::write(&path, bytes).expect("write non-canonical ledger");

        let error = TaskStore::open(&path).expect_err("non-canonical ledger must fail");
        assert_eq!(error.kind, TaskStoreErrorKind::CorruptLedger);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn opening_existing_store_does_not_create_missing_path() {
        let path = temp_path("missing");
        assert!(TaskStore::open_existing(&path).is_err());
        assert!(!path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_ledger_paths() {
        use std::os::unix::fs::symlink;

        let target = temp_path("symlink-target");
        let link = temp_path("symlink");
        let store = TaskStore::open(&target).expect("create target ledger");
        drop(store);
        symlink(&target, &link).expect("create symlink");

        let error = TaskStore::open(&link).expect_err("symlink must be rejected");
        assert_eq!(error.kind, TaskStoreErrorKind::InvalidPath);
        let _ = fs::remove_file(link);
        let _ = fs::remove_file(target);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_hard_link_ledger_paths() {
        let target = temp_path("hardlink-target");
        let link = temp_path("hardlink");
        let store = TaskStore::open(&target).expect("create target ledger");
        drop(store);
        fs::hard_link(&target, &link).expect("create hard link");

        let error = TaskStore::open(&link).expect_err("hard link must be rejected");
        assert_eq!(error.kind, TaskStoreErrorKind::InvalidPath);
        let _ = fs::remove_file(link);
        let _ = fs::remove_file(target);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_group_or_world_accessible_ledger_files() {
        use std::os::unix::fs::PermissionsExt;

        let path = temp_path("permissions");
        let store = TaskStore::open(&path).expect("create private ledger");
        drop(store);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644))
            .expect("change ledger permissions");

        let error = TaskStore::open(&path).expect_err("non-private ledger must be rejected");
        assert_eq!(error.kind, TaskStoreErrorKind::InvalidPath);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn serializes_concurrent_writes_across_independent_store_handles() {
        use std::sync::{Arc, Barrier};
        use std::thread;

        let path = temp_path("concurrent");
        let handles = (0..4)
            .map(|_| TaskStore::open(&path).expect("open independent store handle"))
            .collect::<Vec<_>>();
        let barrier = Arc::new(Barrier::new(handles.len()));
        let workers = handles
            .into_iter()
            .enumerate()
            .map(|(index, store)| {
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    barrier.wait();
                    store
                        .create(format!("Concurrent task {index}"), "worker", None)
                        .expect("append task")
                })
            })
            .collect::<Vec<_>>();
        for worker in workers {
            worker.join().expect("worker thread");
        }

        let reopened = TaskStore::open_existing(&path).expect("reopen concurrent ledger");
        let tasks = reopened.list().expect("list concurrent tasks");
        assert_eq!(tasks.len(), 4);
        assert_eq!(
            reopened
                .verify()
                .expect("verify concurrent ledger")
                .record_count,
            4
        );
        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_oversized_task_descriptions_without_mutating_ledger() {
        let path = temp_path("oversized-description");
        let store = TaskStore::open(&path).expect("open store");
        let before = store.verify().expect("verify before");
        let description = "x".repeat(MAX_TASK_DESCRIPTION_BYTES + 1);
        let error = store
            .create(description, "operator", None)
            .expect_err("oversized description must fail");
        assert_eq!(error.kind, TaskStoreErrorKind::InvalidEvent);
        assert_eq!(
            store.verify().expect("verify after").record_count,
            before.record_count
        );
        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_invalid_metadata() {
        let path = temp_path("invalid-metadata");
        let store = TaskStore::open(&path).expect("open store");
        assert_eq!(
            store
                .create(" ", "operator", None)
                .expect_err("empty description")
                .kind,
            TaskStoreErrorKind::InvalidEvent
        );
        assert_eq!(
            store
                .create("Task", "bad\nactor", None)
                .expect_err("invalid actor")
                .kind,
            TaskStoreErrorKind::InvalidEvent
        );
        assert_eq!(store.verify().expect("verify empty").record_count, 0);
        let _ = fs::remove_file(path);
    }
}
//! Durable, task-scoped persistence for verified engineering memory.
//!
//! The store persists validated domain records in a private, append-only,
//! hash-chained ledger. Deletion directives are requests only; adapters must
//! execute and acknowledge derived-data invalidation separately.

#![forbid(unsafe_code)]

use danai_core::memory::{EngineeringMemory, MemoryError, MemoryScope};
use danai_core::TaskId;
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
    fn new(kind: MemoryStoreErrorKind, message: impl Into<String>) -> Self {
        Self { kind, message: message.into() }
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
#[serde(tag = "kind", content = "memory", rename_all = "snake_case", deny_unknown_fields)]
enum MemoryLedgerEvent {
    Created(EngineeringMemory),
    Updated(EngineeringMemory),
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

/// Process-safe append-only ledger for verified engineering memory.
///
/// `put` only accepts a new snapshot that extends an existing memory's
/// immutable identity and hash-linked audit history.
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
        FileExt::lock_exclusive(&file)
            .map_err(|error| MemoryStoreError::new(MemoryStoreErrorKind::Lock, error.to_string()))?;
        let mut file = file;
        let verification = load_state(&mut file);
        let unlock = FileExt::unlock(&file)
            .map_err(|error| MemoryStoreError::new(MemoryStoreErrorKind::Lock, error.to_string()));
        verification?;
        unlock?;
        Ok(Self { file: Mutex::new(file), path })
    }

    pub fn insert(&self, memory: EngineeringMemory) -> Result<(), MemoryStoreError> {
        memory.validate().map_err(map_memory_error)?;
        let id = memory.id.clone();
        self.with_exclusive(|file| {
            let state = load_state(file)?;
            if state.memories.contains_key(&id) {
                return Err(MemoryStoreError::new(
                    MemoryStoreErrorKind::InvalidRecord,
                    "memory ID already exists; use put for an update",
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
                    validate_update(previous, &memory)?;
                    append_event(file, &state, MemoryLedgerEvent::Updated(memory))?;
                }
                None => {
                    append_event(file, &state, MemoryLedgerEvent::Created(memory))?;
                }
            }
            Ok(())
        })
    }

    pub fn get(&self, memory_id: &str) -> Result<EngineeringMemory, MemoryStoreError> {
        self.with_shared(|file| {
            let state = load_state(file)?;
            state.memories.get(memory_id).cloned().ok_or_else(|| {
                MemoryStoreError::new(MemoryStoreErrorKind::NotFound, "memory record does not exist")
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
            Ok(state.memories.values()
                .filter(|memory| memory.scope == *scope
                    && memory.task_id == task_id
                    && !memory.deleted
                    && memory.superseded_by.is_none())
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
            Ok(state.memories.values()
                .filter(|memory| memory.scope == *scope
                    && memory.task_id == task_id
                    && memory.is_promoted())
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
        FileExt::lock_exclusive(&*file)
            .map_err(|error| MemoryStoreError::new(MemoryStoreErrorKind::Lock, error.to_string()))?;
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
        FileExt::lock_shared(&*file)
            .map_err(|error| MemoryStoreError::new(MemoryStoreErrorKind::Lock, error.to_string()))?;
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
        || next.updated_at_unix_ms < previous.updated_at_unix_ms
        || next.audit.len() < previous.audit.len()
        || next.audit[..previous.audit.len()] != previous.audit
    {
        return Err(MemoryStoreError::new(
            MemoryStoreErrorKind::InvalidRecord,
            "memory update does not extend the existing immutable history",
        ));
    }
    Ok(())
}

fn map_memory_error(error: MemoryError) -> MemoryStoreError {
    MemoryStoreError::new(MemoryStoreErrorKind::InvalidRecord, error.to_string())
}

fn open_ledger(path: &Path, create: bool) -> Result<(PathBuf, File), MemoryStoreError> {
    let file_name = path.file_name().ok_or_else(|| MemoryStoreError::new(
        MemoryStoreErrorKind::InvalidPath, "ledger path has no file name"
    ))?;
    let parent = path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()
        .map_err(|error| MemoryStoreError::new(MemoryStoreErrorKind::InvalidPath, error.to_string()))?;
    let path = parent.join(file_name);

    if let Ok(metadata) = fs::symlink_metadata(&path) {
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(MemoryStoreError::new(MemoryStoreErrorKind::InvalidPath,
                "ledger must be a regular non-symlink file"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.nlink() > 1 || metadata.mode() & 0o077 != 0 {
                return Err(MemoryStoreError::new(MemoryStoreErrorKind::InvalidPath,
                    "ledger must be private and must not have hard links"));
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
    let file = options.open(&path)
        .map_err(|error| MemoryStoreError::new(MemoryStoreErrorKind::InvalidPath, error.to_string()))?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_MEMORY_LEDGER_BYTES {
        return Err(MemoryStoreError::new(MemoryStoreErrorKind::InvalidPath,
            "ledger is not a regular file or exceeds the size limit"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() > 1 || metadata.mode() & 0o077 != 0 {
            return Err(MemoryStoreError::new(MemoryStoreErrorKind::InvalidPath,
                "ledger must be private and must not have hard links"));
        }
    }
    Ok((path, file))
}

fn load_state(file: &mut File) -> Result<LedgerState, MemoryStoreError> {
    let size = file.metadata()?.len();
    if size > MAX_MEMORY_LEDGER_BYTES {
        return Err(MemoryStoreError::new(MemoryStoreErrorKind::RecordTooLarge,
            "memory ledger exceeds the configured size limit"));
    }
    file.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::with_capacity(size as usize);
    (&mut *file).take(MAX_MEMORY_LEDGER_BYTES.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != size || bytes.len() as u64 > MAX_MEMORY_LEDGER_BYTES {
        return Err(MemoryStoreError::new(MemoryStoreErrorKind::CorruptLedger,
            "memory ledger size changed while being read"));
    }
    if bytes.is_empty() {
        return Ok(LedgerState { head_hash: GENESIS_HASH.to_owned(), ..LedgerState::default() });
    }
    if !bytes.ends_with(b"\n") {
        return Err(MemoryStoreError::new(MemoryStoreErrorKind::CorruptLedger,
            "memory ledger ends with an incomplete record"));
    }

    let mut state = LedgerState { head_hash: GENESIS_HASH.to_owned(), ..LedgerState::default() };
    let lines: Vec<&[u8]> = bytes.split(|byte| *byte == b'\n').collect();
    for (index, line) in lines.iter().enumerate() {
        if index == lines.len() - 1 && line.is_empty() { continue; }
        if line.is_empty() || line.len() > MAX_MEMORY_LEDGER_RECORD_BYTES {
            return Err(MemoryStoreError::new(MemoryStoreErrorKind::RecordTooLarge,
                "memory ledger contains an empty or oversized record"));
        }
        let record: MemoryLedgerRecord = serde_json::from_slice(line)?;
        if serde_json::to_vec(&record)?.as_slice() != *line {
            return Err(MemoryStoreError::new(MemoryStoreErrorKind::CorruptLedger,
                "memory ledger record is not canonically serialized"));
        }
        let expected_sequence = state.record_count.checked_add(1)
            .ok_or_else(|| MemoryStoreError::new(MemoryStoreErrorKind::CorruptLedger, "sequence overflow"))?;
        if record.sequence != expected_sequence || record.previous_hash != state.head_hash {
            return Err(MemoryStoreError::new(MemoryStoreErrorKind::CorruptLedger,
                "memory ledger sequence or previous hash is invalid"));
        }
        let expected_hash = calculate_hash(record.sequence, &record.event, &record.previous_hash)?;
        if record.hash != expected_hash {
            return Err(MemoryStoreError::new(MemoryStoreErrorKind::CorruptLedger,
                "memory ledger hash does not match its contents"));
        }
        apply_event(&mut state, record.event)?;
        state.record_count = record.sequence;
        state.head_hash = record.hash;
    }
    file.seek(SeekFrom::End(0))?;
    Ok(state)
}

fn apply_event(state: &mut LedgerState, event: MemoryLedgerEvent) -> Result<(), MemoryStoreError> {
    let memory = match event {
        MemoryLedgerEvent::Created(memory) => {
            if state.memories.contains_key(&memory.id) {
                return Err(MemoryStoreError::new(MemoryStoreErrorKind::CorruptLedger,
                    "memory ID was created more than once"));
            }
            memory
        }
        MemoryLedgerEvent::Updated(memory) => {
            let previous = state.memories.get(&memory.id).ok_or_else(|| MemoryStoreError::new(
                MemoryStoreErrorKind::CorruptLedger, "updated memory does not exist"
            ))?;
            validate_update(previous, &memory).map_err(|_| MemoryStoreError::new(
                MemoryStoreErrorKind::CorruptLedger, "memory update does not extend immutable history"
            ))?;
            memory
        }
    };
    memory.validate().map_err(map_memory_error)?;
    state.memories.insert(memory.id.clone(), memory);
    Ok(())
}

fn append_event(
    file: &mut File,
    state: &LedgerState,
    event: MemoryLedgerEvent,
) -> Result<MemoryLedgerRecord, MemoryStoreError> {
    if state.record_count >= MAX_MEMORY_LEDGER_RECORDS {
        return Err(MemoryStoreError::new(MemoryStoreErrorKind::LedgerFull,
            "memory ledger reached its record limit"));
    }
    let sequence = state.record_count.checked_add(1)
        .ok_or_else(|| MemoryStoreError::new(MemoryStoreErrorKind::CorruptLedger, "sequence overflow"))?;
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
        return Err(MemoryStoreError::new(MemoryStoreErrorKind::RecordTooLarge,
            "serialized memory record exceeds the byte limit"));
    }
    if file.metadata()?.len().saturating_add(serialized.len() as u64) > MAX_MEMORY_LEDGER_BYTES {
        return Err(MemoryStoreError::new(MemoryStoreErrorKind::RecordTooLarge,
            "memory ledger would exceed the configured size limit"));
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
    let payload = HashPayload { sequence, event, previous_hash };
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(&payload)?)))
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
        ].into_iter().enumerate().map(|(index, kind)| EvidenceArtifact {
            kind,
            repository_uri: scope.repository_uri.clone(),
            revision: scope.revision.clone(),
            task_id,
            content_hash: format!("{:064x}", index + 1),
            recorded_at_unix_ms: 100 + index as u64,
        }).collect();
        EngineeringMemory::proposed(scope, task_id, "Verified lesson", artifacts, 110)
            .expect("proposed memory")
    }

    fn human() -> MemoryActor {
        MemoryActor::new(MemoryActorKind::Human, "reviewer").expect("human")
    }

    fn approve(memory: &mut EngineeringMemory) {
        memory.transition(
            MemoryOutcome::Applied,
            MemoryActor::new(MemoryActorKind::Agent, "agent").expect("agent"),
            120,
            "patch applied",
        ).expect("applied");
        memory.transition(
            MemoryOutcome::TestPassed,
            MemoryActor::new(MemoryActorKind::System, "ci").expect("system"),
            130,
            "tests passed",
        ).expect("tested");
        memory.record_human_feedback(human(), FeedbackDecision::Approve, "review approved", 140)
            .expect("approved");
    }

    #[test]
    fn persists_and_reopens_verified_memory_with_scoped_retrieval() {
        let path = temp_path("reopen");
        let store = MemoryStore::open(&path).expect("open");
        let mut memory = proposed();
        approve(&mut memory);
        store.insert(memory.clone()).expect("insert");
        assert_eq!(store.list_promoted(&memory.scope, memory.task_id).expect("retrieve"), vec![memory.clone()]);
        assert_eq!(store.verify().expect("verify").record_count, 1);
        drop(store);
        let reopened = MemoryStore::open_existing(&path).expect("reopen");
        assert_eq!(reopened.get(&memory.id).expect("get"), memory);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn requires_exact_scope_and_task_for_memory_retrieval() {
        let path = temp_path("scope");
        let store = MemoryStore::open(&path).expect("open");
        let memory = proposed();
        store.insert(memory.clone()).expect("insert");
        assert!(store.list_scoped(&memory.scope, TaskId::new()).expect("other task").is_empty());
        let other = MemoryScope::new("repo://other/project", "revision-a").expect("other scope");
        assert!(store.list_scoped(&other, memory.task_id).expect("other repo").is_empty());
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
        assert_eq!(store.put(changed).expect_err("reject").kind, MemoryStoreErrorKind::InvalidRecord);
        assert_eq!(store.verify().expect("verify").record_count, 1);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn memory_updates_must_extend_the_existing_audit_chain() {
        let path = temp_path("updates");
        let store = MemoryStore::open(&path).expect("open");
        let mut memory = proposed();
        store.insert(memory.clone()).expect("insert");
        memory.transition(
            MemoryOutcome::Applied,
            MemoryActor::new(MemoryActorKind::Agent, "agent").expect("agent"),
            120,
            "patch applied",
        ).expect("applied");
        store.put(memory.clone()).expect("append update");
        assert_eq!(store.get(&memory.id).expect("latest"), memory);
        assert_eq!(store.verify().expect("verify").record_count, 2);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn deletion_tombstones_are_persisted_and_excluded_from_retrieval() {
        let path = temp_path("deleted");
        let store = MemoryStore::open(&path).expect("open");
        let mut memory = proposed();
        store.insert(memory.clone()).expect("insert");
        memory.deletion_directive(human(), 120, vec!["vector:memory".to_owned()])
            .expect("request deletion");
        store.put(memory.clone()).expect("append tombstone");
        assert!(store.list_scoped(&memory.scope, memory.task_id).expect("retrieve").is_empty());
        assert_eq!(store.get(&memory.id).expect("tombstone").deletion_targets, vec!["vector:memory"]);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_corrupted_or_truncated_ledgers() {
        let path = temp_path("corrupt");
        let store = MemoryStore::open(&path).expect("open");
        store.insert(proposed()).expect("insert");
        drop(store);
        let mut bytes = fs::read(&path).expect("read");
        let position = bytes.windows(b"Verified lesson".len())
            .position(|window| window == b"Verified lesson").expect("content");
        bytes[position] = b'X';
        fs::write(&path, bytes).expect("tamper");
        assert_eq!(MemoryStore::open(&path).expect_err("tamper").kind, MemoryStoreErrorKind::CorruptLedger);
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
        assert_eq!(MemoryStore::open(&link).expect_err("symlink").kind, MemoryStoreErrorKind::InvalidPath);
        let _ = fs::remove_file(link);
        let _ = fs::remove_file(target);
    }
}
