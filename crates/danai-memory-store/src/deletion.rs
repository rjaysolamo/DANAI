//! Durable, hash-chained persistence for deletion requests and target progress.
//!
//! This store records adapter-reported outcomes. It does not execute deletion
//! in external systems and never treats a pending or blocked target as complete.

use super::{
    MAX_MEMORY_LEDGER_BYTES, MAX_MEMORY_LEDGER_RECORD_BYTES, MAX_MEMORY_LEDGER_RECORDS,
    MemoryStoreError, MemoryStoreErrorKind,
};
use danai_core::privacy::{DeletionRequest, DeletionTargetStatus};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletionProgressSnapshot {
    pub request: DeletionRequest,
    pub updated_at_unix_ms: u64,
    pub last_updated_by: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum DeletionLedgerEvent {
    Created {
        request: DeletionRequest,
    },
    StatusUpdated {
        request: DeletionRequest,
        reported_by: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeletionLedgerRecord {
    sequence: u64,
    occurred_at_unix_ms: u64,
    event: DeletionLedgerEvent,
    previous_hash: String,
    hash: String,
}

#[derive(Serialize)]
struct HashPayload<'a> {
    sequence: u64,
    occurred_at_unix_ms: u64,
    event: &'a DeletionLedgerEvent,
    previous_hash: &'a str,
}

#[derive(Default)]
struct DeletionLedgerState {
    requests: BTreeMap<String, DeletionProgressSnapshot>,
    record_count: u64,
    head_hash: String,
}

/// Process-safe, append-only persistence for deletion requests and progress.
///
/// Every update records a complete validated request snapshot, reporter ID,
/// and timestamp in a separate hash chain. Reporter IDs are claims supplied by
/// the host; authentication remains the host application's responsibility. A
/// blocked target can later be resolved, while deleted/not-found results are
/// terminal and cannot be reverted.
#[derive(Debug)]
pub struct DeletionStore {
    file: Mutex<File>,
    path: PathBuf,
}

impl DeletionStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, MemoryStoreError> {
        Self::open_with_mode(path.as_ref(), true)
    }

    pub fn open_existing(path: impl AsRef<Path>) -> Result<Self, MemoryStoreError> {
        Self::open_with_mode(path.as_ref(), false)
    }

    fn open_with_mode(path: &Path, create: bool) -> Result<Self, MemoryStoreError> {
        let (path, file) = super::open_ledger(path, create)?;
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

    pub fn insert(&self, request: DeletionRequest) -> Result<(), MemoryStoreError> {
        request.validate().map_err(map_privacy_error)?;
        if request
            .statuses
            .iter()
            .any(|status| *status != DeletionTargetStatus::Pending)
        {
            return Err(MemoryStoreError::new(
                MemoryStoreErrorKind::InvalidRecord,
                "new deletion requests must begin with every target pending",
            ));
        }
        let request_id = request.request_id.clone();
        let occurred_at_unix_ms = request.requested_at_unix_ms;
        self.with_exclusive(|file| {
            let state = load_state(file)?;
            if state.requests.contains_key(&request_id) {
                return Err(MemoryStoreError::new(
                    MemoryStoreErrorKind::InvalidRecord,
                    "deletion request ID already exists",
                ));
            }
            append_event(
                file,
                &state,
                occurred_at_unix_ms,
                DeletionLedgerEvent::Created { request },
            )?;
            Ok(())
        })
    }

    /// Appends one adapter-reported target result.
    ///
    /// Pending targets may become deleted, not-found, or blocked. Blocked
    /// targets may later become deleted or not-found after a successful retry.
    /// Deleted and not-found results are terminal.
    pub fn record_status(
        &self,
        request_id: &str,
        target_index: usize,
        status: DeletionTargetStatus,
        reported_by: &str,
        occurred_at_unix_ms: u64,
    ) -> Result<DeletionProgressSnapshot, MemoryStoreError> {
        validate_reporter(reported_by)?;
        self.with_exclusive(|file| {
            let state = load_state(file)?;
            let previous = state.requests.get(request_id).ok_or_else(|| {
                MemoryStoreError::new(
                    MemoryStoreErrorKind::NotFound,
                    "deletion request does not exist",
                )
            })?;
            let current = previous
                .request
                .statuses
                .get(target_index)
                .copied()
                .ok_or_else(|| {
                    MemoryStoreError::new(
                        MemoryStoreErrorKind::InvalidRecord,
                        "deletion target index is out of range",
                    )
                })?;
            if !status_transition_allowed(current, status) {
                return Err(MemoryStoreError::new(
                    MemoryStoreErrorKind::InvalidRecord,
                    "deletion target status transition is not allowed",
                ));
            }

            let mut request = previous.request.clone();
            request
                .record_status(target_index, status)
                .map_err(map_privacy_error)?;
            validate_update(previous, &request, occurred_at_unix_ms)?;

            append_event(
                file,
                &state,
                occurred_at_unix_ms,
                DeletionLedgerEvent::StatusUpdated {
                    request: request.clone(),
                    reported_by: reported_by.to_owned(),
                },
            )?;

            Ok(DeletionProgressSnapshot {
                request,
                updated_at_unix_ms: occurred_at_unix_ms,
                last_updated_by: reported_by.to_owned(),
            })
        })
    }

    pub fn get(&self, request_id: &str) -> Result<DeletionProgressSnapshot, MemoryStoreError> {
        self.with_shared(|file| {
            let state = load_state(file)?;
            state.requests.get(request_id).cloned().ok_or_else(|| {
                MemoryStoreError::new(
                    MemoryStoreErrorKind::NotFound,
                    "deletion request does not exist",
                )
            })
        })
    }

    pub fn list_incomplete(&self) -> Result<Vec<DeletionProgressSnapshot>, MemoryStoreError> {
        self.with_shared(|file| {
            let state = load_state(file)?;
            Ok(state
                .requests
                .values()
                .filter(|snapshot| !snapshot.request.is_complete())
                .cloned()
                .collect())
        })
    }

    pub fn verify(&self) -> Result<DeletionStoreVerification, MemoryStoreError> {
        self.with_shared(|file| {
            let state = load_state(file)?;
            Ok(DeletionStoreVerification {
                record_count: state.record_count,
                request_count: state.requests.len(),
                incomplete_count: state
                    .requests
                    .values()
                    .filter(|snapshot| !snapshot.request.is_complete())
                    .count(),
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
            MemoryStoreError::new(MemoryStoreErrorKind::Lock, "deletion store mutex poisoned")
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
            MemoryStoreError::new(MemoryStoreErrorKind::Lock, "deletion store mutex poisoned")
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletionStoreVerification {
    pub record_count: u64,
    pub request_count: usize,
    pub incomplete_count: usize,
    pub head_hash: String,
}

fn status_transition_allowed(current: DeletionTargetStatus, next: DeletionTargetStatus) -> bool {
    let mut request = DeletionRequest::new(
        "transition-check",
        "transition-check",
        "transition-check",
        0,
        vec![danai_core::privacy::DeletionTarget {
            kind: danai_core::privacy::DerivedDataKind::RawSource,
            id: "transition-check".to_owned(),
        }],
    );
    request.as_mut().is_ok_and(|request| {
        request.statuses[0] = current;
        request.record_status(0, next).is_ok()
    })
}

fn validate_update(
    previous: &DeletionProgressSnapshot,
    next: &DeletionRequest,
    occurred_at_unix_ms: u64,
) -> Result<(), MemoryStoreError> {
    let old = &previous.request;
    if next.schema_version != old.schema_version
        || next.request_id != old.request_id
        || next.source_id != old.source_id
        || next.requested_by != old.requested_by
        || next.requested_at_unix_ms != old.requested_at_unix_ms
        || next.targets != old.targets
        || occurred_at_unix_ms <= previous.updated_at_unix_ms
    {
        return Err(MemoryStoreError::new(
            MemoryStoreErrorKind::InvalidRecord,
            "deletion progress update changed request identity or timestamp",
        ));
    }

    let changed: Vec<usize> = old
        .statuses
        .iter()
        .zip(&next.statuses)
        .enumerate()
        .filter_map(|(index, (before, after))| (before != after).then_some(index))
        .collect();
    if changed.len() != 1 {
        return Err(MemoryStoreError::new(
            MemoryStoreErrorKind::InvalidRecord,
            "deletion progress update must change exactly one target",
        ));
    }
    let index = changed[0];
    if !status_transition_allowed(old.statuses[index], next.statuses[index]) {
        return Err(MemoryStoreError::new(
            MemoryStoreErrorKind::InvalidRecord,
            "deletion target status transition is not allowed",
        ));
    }
    next.validate().map_err(map_privacy_error)
}

fn validate_reporter(reported_by: &str) -> Result<(), MemoryStoreError> {
    if reported_by.trim().is_empty()
        || reported_by.len() > 256
        || reported_by.chars().any(char::is_control)
    {
        return Err(MemoryStoreError::new(
            MemoryStoreErrorKind::InvalidRecord,
            "deletion status reporter ID is invalid",
        ));
    }
    Ok(())
}

fn map_privacy_error(error: danai_core::privacy::PrivacyError) -> MemoryStoreError {
    MemoryStoreError::new(MemoryStoreErrorKind::InvalidRecord, error.to_string())
}

fn load_state(file: &mut File) -> Result<DeletionLedgerState, MemoryStoreError> {
    let size = file.metadata()?.len();
    if size > MAX_MEMORY_LEDGER_BYTES {
        return Err(MemoryStoreError::new(
            MemoryStoreErrorKind::RecordTooLarge,
            "deletion ledger exceeds the configured size limit",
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
            "deletion ledger size changed while being read",
        ));
    }
    if bytes.is_empty() {
        file.seek(SeekFrom::End(0))?;
        return Ok(DeletionLedgerState {
            head_hash: GENESIS_HASH.to_owned(),
            ..DeletionLedgerState::default()
        });
    }
    if !bytes.ends_with(b"\n") {
        return Err(MemoryStoreError::new(
            MemoryStoreErrorKind::CorruptLedger,
            "deletion ledger ends with an incomplete record",
        ));
    }

    let mut state = DeletionLedgerState {
        head_hash: GENESIS_HASH.to_owned(),
        ..DeletionLedgerState::default()
    };
    let lines: Vec<&[u8]> = bytes.split(|byte| *byte == b'\n').collect();
    for (index, line) in lines.iter().enumerate() {
        if index == lines.len() - 1 && line.is_empty() {
            continue;
        }
        if line.is_empty() || line.len() > MAX_MEMORY_LEDGER_RECORD_BYTES {
            return Err(MemoryStoreError::new(
                MemoryStoreErrorKind::RecordTooLarge,
                "deletion ledger contains an empty or oversized record",
            ));
        }
        let record: DeletionLedgerRecord = serde_json::from_slice(line)?;
        if serde_json::to_vec(&record)?.as_slice() != *line {
            return Err(MemoryStoreError::new(
                MemoryStoreErrorKind::CorruptLedger,
                "deletion ledger record is not canonically serialized",
            ));
        }
        let expected_sequence = state.record_count.checked_add(1).ok_or_else(|| {
            MemoryStoreError::new(MemoryStoreErrorKind::CorruptLedger, "sequence overflow")
        })?;
        if record.sequence != expected_sequence || record.previous_hash != state.head_hash {
            return Err(MemoryStoreError::new(
                MemoryStoreErrorKind::CorruptLedger,
                "deletion ledger sequence or previous hash is invalid",
            ));
        }
        let expected_hash = calculate_hash(
            record.sequence,
            record.occurred_at_unix_ms,
            &record.event,
            &record.previous_hash,
        )?;
        if record.hash != expected_hash {
            return Err(MemoryStoreError::new(
                MemoryStoreErrorKind::CorruptLedger,
                "deletion ledger hash does not match its contents",
            ));
        }
        apply_event(&mut state, record.event, record.occurred_at_unix_ms)?;
        state.record_count = record.sequence;
        state.head_hash = record.hash;
    }
    file.seek(SeekFrom::End(0))?;
    Ok(state)
}

fn apply_event(
    state: &mut DeletionLedgerState,
    event: DeletionLedgerEvent,
    occurred_at_unix_ms: u64,
) -> Result<(), MemoryStoreError> {
    let snapshot = match event {
        DeletionLedgerEvent::Created { request } => {
            request.validate().map_err(map_privacy_error)?;
            if request.requested_at_unix_ms != occurred_at_unix_ms
                || request
                    .statuses
                    .iter()
                    .any(|status| *status != DeletionTargetStatus::Pending)
                || state.requests.contains_key(&request.request_id)
            {
                return Err(MemoryStoreError::new(
                    MemoryStoreErrorKind::CorruptLedger,
                    "deletion request creation record is invalid or duplicated",
                ));
            }
            DeletionProgressSnapshot {
                last_updated_by: request.requested_by.clone(),
                request,
                updated_at_unix_ms: occurred_at_unix_ms,
            }
        }
        DeletionLedgerEvent::StatusUpdated {
            request,
            reported_by,
        } => {
            validate_reporter(&reported_by).map_err(|_| {
                MemoryStoreError::new(
                    MemoryStoreErrorKind::CorruptLedger,
                    "deletion status reporter ID is invalid",
                )
            })?;
            let previous = state.requests.get(&request.request_id).ok_or_else(|| {
                MemoryStoreError::new(
                    MemoryStoreErrorKind::CorruptLedger,
                    "updated deletion request does not exist",
                )
            })?;
            validate_update(previous, &request, occurred_at_unix_ms).map_err(|_| {
                MemoryStoreError::new(
                    MemoryStoreErrorKind::CorruptLedger,
                    "deletion progress update is not a valid status transition",
                )
            })?;
            DeletionProgressSnapshot {
                request,
                updated_at_unix_ms: occurred_at_unix_ms,
                last_updated_by: reported_by,
            }
        }
    };
    state
        .requests
        .insert(snapshot.request.request_id.clone(), snapshot);
    Ok(())
}

fn append_event(
    file: &mut File,
    state: &DeletionLedgerState,
    occurred_at_unix_ms: u64,
    event: DeletionLedgerEvent,
) -> Result<(), MemoryStoreError> {
    if state.record_count >= MAX_MEMORY_LEDGER_RECORDS {
        return Err(MemoryStoreError::new(
            MemoryStoreErrorKind::LedgerFull,
            "deletion ledger reached its record limit",
        ));
    }
    let sequence = state.record_count.checked_add(1).ok_or_else(|| {
        MemoryStoreError::new(MemoryStoreErrorKind::CorruptLedger, "sequence overflow")
    })?;
    let hash = calculate_hash(sequence, occurred_at_unix_ms, &event, &state.head_hash)?;
    let record = DeletionLedgerRecord {
        sequence,
        occurred_at_unix_ms,
        event,
        previous_hash: state.head_hash.clone(),
        hash,
    };
    let mut serialized = serde_json::to_vec(&record)?;
    serialized.push(b'\n');
    if serialized.len() > MAX_MEMORY_LEDGER_RECORD_BYTES {
        return Err(MemoryStoreError::new(
            MemoryStoreErrorKind::RecordTooLarge,
            "serialized deletion record exceeds the byte limit",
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
            "deletion ledger would exceed the configured size limit",
        ));
    }
    file.seek(SeekFrom::End(0))?;
    file.write_all(&serialized)?;
    file.sync_data()?;
    Ok(())
}

fn calculate_hash(
    sequence: u64,
    occurred_at_unix_ms: u64,
    event: &DeletionLedgerEvent,
    previous_hash: &str,
) -> Result<String, MemoryStoreError> {
    let payload = HashPayload {
        sequence,
        occurred_at_unix_ms,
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
    use danai_core::privacy::{DeletionTarget, DerivedDataKind};
    use std::fs;

    fn temp_path(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "danai-deletion-store-{label}-{}.jsonl",
            std::process::id()
        ))
    }

    fn request() -> DeletionRequest {
        DeletionRequest::new(
            "delete-1",
            "source-1",
            "reviewer-1",
            100,
            vec![
                DeletionTarget {
                    kind: DerivedDataKind::RawSource,
                    id: "source-file-1".to_owned(),
                },
                DeletionTarget {
                    kind: DerivedDataKind::RetrievalIndex,
                    id: "index-entry-1".to_owned(),
                },
            ],
        )
        .expect("request")
    }

    #[test]
    fn persists_and_reopens_deletion_progress_without_claiming_completion() {
        let path = temp_path("reopen");
        let store = DeletionStore::open(&path).expect("open");
        let request = request();
        store.insert(request.clone()).expect("insert");
        let updated = store
            .record_status(
                &request.request_id,
                0,
                DeletionTargetStatus::Deleted,
                "memory-adapter",
                110,
            )
            .expect("record first target");
        assert!(!updated.request.is_complete());
        assert_eq!(store.list_incomplete().expect("incomplete").len(), 1);
        drop(store);

        let reopened = DeletionStore::open_existing(&path).expect("reopen");
        let persisted = reopened.get(&request.request_id).expect("get");
        assert_eq!(persisted.request.statuses[0], DeletionTargetStatus::Deleted);
        assert_eq!(persisted.request.statuses[1], DeletionTargetStatus::Pending);
        assert_eq!(persisted.updated_at_unix_ms, 110);
        assert_eq!(persisted.last_updated_by, "memory-adapter");
        assert_eq!(reopened.verify().expect("verify").record_count, 2);
        drop(reopened);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn completion_requires_deleted_or_not_found_for_every_target() {
        let path = temp_path("complete");
        let store = DeletionStore::open(&path).expect("open");
        let request = request();
        store.insert(request.clone()).expect("insert");
        store
            .record_status(
                &request.request_id,
                0,
                DeletionTargetStatus::Deleted,
                "memory-adapter",
                110,
            )
            .expect("delete first");
        let blocked = store
            .record_status(
                &request.request_id,
                1,
                DeletionTargetStatus::Blocked,
                "index-adapter",
                120,
            )
            .expect("block second");
        assert!(!blocked.request.is_complete());
        assert_eq!(store.list_incomplete().expect("incomplete").len(), 1);
        let complete = store
            .record_status(
                &request.request_id,
                1,
                DeletionTargetStatus::NotFound,
                "index-adapter",
                130,
            )
            .expect("retry result");
        assert!(complete.request.is_complete());
        assert!(store.list_incomplete().expect("incomplete").is_empty());
        assert_eq!(store.verify().expect("verify").incomplete_count, 0);
        drop(store);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn store_and_domain_enforce_the_same_terminal_status_rules() {
        for status in [DeletionTargetStatus::Deleted, DeletionTargetStatus::NotFound] {
            assert!(!status_transition_allowed(status, status));
            assert!(!status_transition_allowed(status, DeletionTargetStatus::Blocked));
            assert!(!status_transition_allowed(status, DeletionTargetStatus::Pending));
        }
        assert!(status_transition_allowed(
            DeletionTargetStatus::Blocked,
            DeletionTargetStatus::Deleted
        ));
        assert!(status_transition_allowed(
            DeletionTargetStatus::Blocked,
            DeletionTargetStatus::NotFound
        ));
    }

    #[test]
    fn terminal_statuses_cannot_be_reverted_or_overwritten() {
        let path = temp_path("terminal");
        let store = DeletionStore::open(&path).expect("open");
        let request = request();
        store.insert(request.clone()).expect("insert");
        store
            .record_status(
                &request.request_id,
                0,
                DeletionTargetStatus::Deleted,
                "memory-adapter",
                110,
            )
            .expect("delete");
        assert_eq!(
            store
                .record_status(
                    &request.request_id,
                    0,
                    DeletionTargetStatus::Pending,
                    "memory-adapter",
                    120,
                )
                .expect_err("terminal result cannot revert")
                .kind,
            MemoryStoreErrorKind::InvalidRecord
        );
        assert_eq!(store.verify().expect("verify").record_count, 2);
        drop(store);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn blocked_targets_can_be_resolved_after_retry() {
        let path = temp_path("retry");
        let store = DeletionStore::open(&path).expect("open");
        let request = request();
        store.insert(request.clone()).expect("insert");
        store
            .record_status(
                &request.request_id,
                0,
                DeletionTargetStatus::Blocked,
                "memory-adapter",
                110,
            )
            .expect("blocked");
        let resolved = store
            .record_status(
                &request.request_id,
                0,
                DeletionTargetStatus::Deleted,
                "memory-adapter",
                120,
            )
            .expect("retry succeeded");
        assert_eq!(resolved.request.statuses[0], DeletionTargetStatus::Deleted);
        drop(store);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_requests_preloaded_with_completed_statuses() {
        let path = temp_path("preloaded");
        let store = DeletionStore::open(&path).expect("open");
        let mut request = request();
        request.statuses[0] = DeletionTargetStatus::Deleted;
        assert_eq!(
            store
                .insert(request)
                .expect_err("pre-completed request")
                .kind,
            MemoryStoreErrorKind::InvalidRecord
        );
        assert_eq!(store.verify().expect("verify").request_count, 0);
        drop(store);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_invalid_status_reporter_ids() {
        let path = temp_path("reporter");
        let store = DeletionStore::open(&path).expect("open");
        let request = request();
        store.insert(request.clone()).expect("insert");
        assert_eq!(
            store
                .record_status(
                    &request.request_id,
                    0,
                    DeletionTargetStatus::Deleted,
                    "bad\nreporter",
                    110,
                )
                .expect_err("invalid reporter")
                .kind,
            MemoryStoreErrorKind::InvalidRecord
        );
        assert_eq!(store.verify().expect("verify").record_count, 1);
        drop(store);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_duplicate_request_ids_and_invalid_status_updates() {
        let path = temp_path("duplicate");
        let store = DeletionStore::open(&path).expect("open");
        let request = request();
        store.insert(request.clone()).expect("insert");
        assert_eq!(
            store.insert(request).expect_err("duplicate ID").kind,
            MemoryStoreErrorKind::InvalidRecord
        );
        assert_eq!(
            store
                .record_status(
                    "missing-request",
                    0,
                    DeletionTargetStatus::Deleted,
                    "memory-adapter",
                    110,
                )
                .expect_err("missing request")
                .kind,
            MemoryStoreErrorKind::NotFound
        );
        drop(store);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_corrupted_or_truncated_deletion_ledgers() {
        let path = temp_path("corrupt");
        let store = DeletionStore::open(&path).expect("open");
        store.insert(request()).expect("insert");
        drop(store);
        let mut bytes = fs::read(&path).expect("read");
        let position = bytes
            .windows(b"source-file-1".len())
            .position(|window| window == b"source-file-1")
            .expect("content");
        bytes[position] = b'X';
        fs::write(&path, bytes).expect("tamper");
        assert_eq!(
            DeletionStore::open(&path).expect_err("corrupt ledger").kind,
            MemoryStoreErrorKind::CorruptLedger
        );
        let _ = fs::remove_file(path);
    }
}
