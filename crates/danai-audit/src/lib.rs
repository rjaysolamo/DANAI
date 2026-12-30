//! Append-only, hash-chained audit records.
//!
//! Records contain typed metadata only; raw prompts, patches, source contents,
//! credentials, and arbitrary free-form strings are intentionally excluded.

#![forbid(unsafe_code)]

use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_AUDIT_RECORD_BYTES: usize = 64 * 1024;
pub const MAX_AUDIT_PATH_BYTES: usize = 4 * 1024;
pub const MAX_AUDIT_STEP_ID_BYTES: usize = 64;
pub const MAX_AUDIT_FILE_BYTES: u64 = 1024 * 1024 * 1024;
const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditEventKind {
    PlanValidated,
    StepApproved,
    ActionAuthorized,
    ActionDenied,
    PatchProposed,
    PatchReviewed,
    ExternalProcessingAuthorizedPublic,
    ExternalProcessingDeniedUnknown,
    ExternalProcessingDeniedPublic,
    ExternalProcessingDeniedPrivate,
    ExternalProcessingDeniedSensitive,
    ExternalProcessingDeniedRestricted,
    PatchApplied,
    PatchApplicationStarted,
    PatchApplicationFailed,
    WorkspaceCreated,
    WorkspaceRemovalStarted,
    WorkspaceRemovalFailed,
    WorkspaceRemoved,
    CommitStarted,
    CommitCreated,
    CommitFailed,
    VerificationCompleted,
    RuntimeFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditOutcome {
    NotApplicable,
    Allowed,
    Denied,
    Succeeded,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditEvent {
    pub kind: AuditEventKind,
    pub outcome: AuditOutcome,
    pub step_id: Option<String>,
    pub resource_path: Option<String>,
    pub input_bytes: u64,
    pub output_bytes: u64,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditRecord {
    pub sequence: u64,
    pub timestamp_unix_ms: u128,
    pub event: AuditEvent,
    pub previous_hash: String,
    pub hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditVerification {
    pub record_count: u64,
    pub head_hash: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditErrorKind {
    Io,
    InvalidPath,
    InvalidEvent,
    CorruptChain,
    RecordTooLarge,
    Serialization,
    Lock,
    Clock,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditError {
    pub kind: AuditErrorKind,
    message: String,
}

impl AuditError {
    fn new(kind: AuditErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl Display for AuditError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{:?}: {}", self.kind, self.message)
    }
}

impl Error for AuditError {}

impl From<std::io::Error> for AuditError {
    fn from(error: std::io::Error) -> Self {
        Self::new(AuditErrorKind::Io, error.to_string())
    }
}

impl From<serde_json::Error> for AuditError {
    fn from(error: serde_json::Error) -> Self {
        Self::new(AuditErrorKind::Serialization, error.to_string())
    }
}

/// A process-safe append-only log. Every append re-verifies the current chain
/// while holding an OS file lock, then appends and syncs one record.
pub struct AuditLog {
    file: Mutex<File>,
    path: PathBuf,
}

impl AuditLog {
    /// Opens or creates an audit file, rejecting symlinks and invalid chains.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, AuditError> {
        let path = path.as_ref().to_path_buf();
        let file = open_file(&path, true, true)?;
        FileExt::lock_exclusive(&file)
            .map_err(|error| AuditError::new(AuditErrorKind::Lock, error.to_string()))?;

        let mut file = file;
        let verification = verify_file(&mut file);
        let unlock = FileExt::unlock(&file)
            .map_err(|error| AuditError::new(AuditErrorKind::Lock, error.to_string()));
        verification?;
        unlock?;

        Ok(Self {
            file: Mutex::new(file),
            path,
        })
    }

    /// Appends a validated event, syncs it to disk, and returns its hash record.
    pub fn append(&self, event: AuditEvent) -> Result<AuditRecord, AuditError> {
        validate_event(&event)?;
        let mut file = self
            .file
            .lock()
            .map_err(|_| AuditError::new(AuditErrorKind::Lock, "audit mutex was poisoned"))?;
        FileExt::lock_exclusive(&*file)
            .map_err(|error| AuditError::new(AuditErrorKind::Lock, error.to_string()))?;

        let result = append_locked(&mut file, event);
        let unlock = FileExt::unlock(&*file)
            .map_err(|error| AuditError::new(AuditErrorKind::Lock, error.to_string()));
        match (result, unlock) {
            (Ok(record), Ok(())) => Ok(record),
            (Err(error), _) => Err(error),
            (Ok(_), Err(error)) => Err(error),
        }
    }

    /// Re-verifies the complete chain from disk.
    pub fn verify(path: impl AsRef<Path>) -> Result<AuditVerification, AuditError> {
        let mut file = open_file(path.as_ref(), true, false)?;
        FileExt::lock_shared(&file)
            .map_err(|error| AuditError::new(AuditErrorKind::Lock, error.to_string()))?;
        let result = verify_file(&mut file);
        let unlock = FileExt::unlock(&file)
            .map_err(|error| AuditError::new(AuditErrorKind::Lock, error.to_string()));
        let verification = result?;
        unlock?;
        Ok(verification)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[derive(Serialize)]
struct HashPayload<'a> {
    sequence: u64,
    timestamp_unix_ms: u128,
    event: &'a AuditEvent,
    previous_hash: &'a str,
}

fn append_locked(file: &mut File, event: AuditEvent) -> Result<AuditRecord, AuditError> {
    let state = verify_file(file)?;
    let sequence = state
        .record_count
        .checked_add(1)
        .ok_or_else(|| AuditError::new(AuditErrorKind::CorruptChain, "audit sequence overflow"))?;
    let timestamp_unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| AuditError::new(AuditErrorKind::Clock, error.to_string()))?
        .as_millis();
    let previous_hash = state.head_hash;
    let hash = calculate_hash(sequence, timestamp_unix_ms, &event, &previous_hash)?;
    let record = AuditRecord {
        sequence,
        timestamp_unix_ms,
        event,
        previous_hash,
        hash,
    };

    let mut serialized = serde_json::to_vec(&record)?;
    serialized.push(b'\n');
    if serialized.len() > MAX_AUDIT_RECORD_BYTES {
        return Err(AuditError::new(
            AuditErrorKind::RecordTooLarge,
            "serialized audit record exceeds the byte limit",
        ));
    }

    let current_size = file.metadata()?.len();
    if current_size.saturating_add(serialized.len() as u64) > MAX_AUDIT_FILE_BYTES {
        return Err(AuditError::new(
            AuditErrorKind::RecordTooLarge,
            "audit file would exceed the configured size limit",
        ));
    }
    file.seek(SeekFrom::End(0))?;
    file.write_all(&serialized)?;
    file.sync_data()?;
    Ok(record)
}

fn verify_file(file: &mut File) -> Result<AuditVerification, AuditError> {
    if file.metadata()?.len() > MAX_AUDIT_FILE_BYTES {
        return Err(AuditError::new(
            AuditErrorKind::RecordTooLarge,
            "audit file exceeds the configured size limit",
        ));
    }
    file.seek(SeekFrom::Start(0))?;
    let mut reader = BufReader::new(&mut *file);
    let mut sequence = 0_u64;
    let mut previous_hash = GENESIS_HASH.to_owned();

    loop {
        let mut line = Vec::new();
        let mut terminated = false;
        loop {
            let available = reader.fill_buf()?;
            if available.is_empty() {
                break;
            }
            let count = available
                .iter()
                .position(|byte| *byte == b'\n')
                .map_or(available.len(), |position| position + 1);
            if line.len().saturating_add(count) > MAX_AUDIT_RECORD_BYTES {
                return Err(AuditError::new(
                    AuditErrorKind::RecordTooLarge,
                    "audit record exceeds the byte limit",
                ));
            }
            line.extend_from_slice(&available[..count]);
            terminated = available[count - 1] == b'\n';
            reader.consume(count);
            if terminated {
                break;
            }
        }

        if line.is_empty() {
            break;
        }
        if !terminated {
            return Err(AuditError::new(
                AuditErrorKind::CorruptChain,
                "audit file ends with an incomplete record",
            ));
        }
        line.pop();

        let record: AuditRecord = serde_json::from_slice(&line)?;
        let expected_sequence = sequence.checked_add(1).ok_or_else(|| {
            AuditError::new(AuditErrorKind::CorruptChain, "audit sequence overflow")
        })?;
        if record.sequence != expected_sequence || record.previous_hash != previous_hash {
            return Err(AuditError::new(
                AuditErrorKind::CorruptChain,
                "audit sequence or previous hash does not match",
            ));
        }
        validate_event(&record.event)?;
        let expected_hash = calculate_hash(
            record.sequence,
            record.timestamp_unix_ms,
            &record.event,
            &record.previous_hash,
        )?;
        if record.hash != expected_hash {
            return Err(AuditError::new(
                AuditErrorKind::CorruptChain,
                "audit record hash does not match its contents",
            ));
        }

        sequence = record.sequence;
        previous_hash = record.hash;
    }

    drop(reader);
    file.seek(SeekFrom::End(0))?;
    Ok(AuditVerification {
        record_count: sequence,
        head_hash: previous_hash,
    })
}

fn calculate_hash(
    sequence: u64,
    timestamp_unix_ms: u128,
    event: &AuditEvent,
    previous_hash: &str,
) -> Result<String, AuditError> {
    let payload = HashPayload {
        sequence,
        timestamp_unix_ms,
        event,
        previous_hash,
    };
    let serialized = serde_json::to_vec(&payload)?;
    let digest = Sha256::digest(serialized);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(digest.len() * 2);
    for byte in digest {
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 0x0f) as usize] as char);
    }
    Ok(encoded)
}

fn validate_event(event: &AuditEvent) -> Result<(), AuditError> {
    if let Some(step_id) = &event.step_id {
        let mut previous_hyphen = true;
        let valid = !step_id.is_empty()
            && step_id.len() <= MAX_AUDIT_STEP_ID_BYTES
            && step_id.chars().all(|character| match character {
                'a'..='z' | '0'..='9' => {
                    previous_hyphen = false;
                    true
                }
                '-' if !previous_hyphen => {
                    previous_hyphen = true;
                    true
                }
                _ => false,
            })
            && !previous_hyphen;
        if !valid {
            return Err(AuditError::new(
                AuditErrorKind::InvalidEvent,
                "step ID is empty, too long, or not kebab-case",
            ));
        }
    }

    if let Some(resource_path) = &event.resource_path {
        let path = Path::new(resource_path);
        if resource_path.is_empty()
            || resource_path.len() > MAX_AUDIT_PATH_BYTES
            || resource_path.contains('\\')
            || resource_path.contains(':')
            || resource_path.contains('\0')
            || resource_path
                .chars()
                .any(|character| matches!(character, '*' | '?' | '[' | ']'))
            || path.is_absolute()
            || path
                .components()
                .any(|component| !matches!(component, Component::Normal(_)))
        {
            return Err(AuditError::new(
                AuditErrorKind::InvalidEvent,
                "resource path must be repository-relative and cannot traverse parents",
            ));
        }
    }

    Ok(())
}

fn open_file(path: &Path, read: bool, create: bool) -> Result<File, AuditError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            return Err(AuditError::new(
                AuditErrorKind::InvalidPath,
                "audit log path must be a regular file, not a symlink",
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && create => {}
        Err(error) => return Err(AuditError::from(error)),
    }

    let mut options = OpenOptions::new();
    options
        .read(read)
        .write(create)
        .append(create)
        .create(create);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW).mode(0o600);
    }
    let file = options.open(path).map_err(AuditError::from)?;
    if !file.metadata()?.is_file() {
        return Err(AuditError::new(
            AuditErrorKind::InvalidPath,
            "audit log path must resolve to a regular file",
        ));
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use uuid::Uuid;

    fn path() -> PathBuf {
        std::env::temp_dir().join(format!("danai-audit-{}.jsonl", Uuid::new_v4()))
    }

    fn event(kind: AuditEventKind, outcome: AuditOutcome) -> AuditEvent {
        AuditEvent {
            kind,
            outcome,
            step_id: Some("implement-core".to_owned()),
            resource_path: Some("crates/danai-core/src/lib.rs".to_owned()),
            input_bytes: 128,
            output_bytes: 256,
            duration_ms: 42,
        }
    }

    #[test]
    fn appends_and_verifies_hash_chained_records() {
        let path = path();
        let log = AuditLog::open(&path).expect("open audit log");
        let first = log
            .append(event(
                AuditEventKind::PlanValidated,
                AuditOutcome::Succeeded,
            ))
            .expect("first record");
        let second = log
            .append(event(AuditEventKind::PatchReviewed, AuditOutcome::Allowed))
            .expect("second record");

        assert_eq!(first.sequence, 1);
        assert_eq!(second.sequence, 2);
        assert_eq!(second.previous_hash, first.hash);
        let verified = AuditLog::verify(&path).expect("valid chain");
        assert_eq!(verified.record_count, 2);
        assert_eq!(verified.head_hash, second.hash);

        drop(log);
        fs::remove_file(path).expect("remove test log");
    }

    #[test]
    fn detects_modified_record_contents() {
        let path = path();
        let log = AuditLog::open(&path).expect("open audit log");
        log.append(event(
            AuditEventKind::VerificationCompleted,
            AuditOutcome::Succeeded,
        ))
        .expect("append record");
        drop(log);

        let contents = fs::read_to_string(&path).expect("read test log");
        let tampered = contents.replace("\"outcome\":\"succeeded\"", "\"outcome\":\"failed\"");
        assert_ne!(contents, tampered);
        fs::write(&path, tampered).expect("tamper test log");
        assert_eq!(
            AuditLog::verify(&path).expect_err("tampered chain").kind,
            AuditErrorKind::CorruptChain
        );

        fs::remove_file(path).expect("remove test log");
    }

    #[test]
    fn releases_file_lock_after_append_validation_failure() {
        let path = path();
        let log = AuditLog::open(&path).expect("open audit log");
        log.append(event(
            AuditEventKind::PlanValidated,
            AuditOutcome::Succeeded,
        ))
        .expect("append initial record");

        let original = fs::read(&path).expect("read original audit log");
        let mut tampered = original.clone();
        tampered[0] ^= 1;
        fs::write(&path, tampered).expect("tamper audit log");
        assert_eq!(
            log.append(event(
                AuditEventKind::PatchReviewed,
                AuditOutcome::Succeeded,
            ))
            .expect_err("corrupt chain must reject append")
            .kind,
            AuditErrorKind::Serialization
        );

        fs::write(&path, original).expect("restore audit log");
        log.append(event(
            AuditEventKind::PatchReviewed,
            AuditOutcome::Succeeded,
        ))
        .expect("append succeeds after restoring chain and releasing lock");

        assert_eq!(
            AuditLog::verify(&path)
                .expect("valid restored chain")
                .record_count,
            2
        );
        drop(log);
        fs::remove_file(path).expect("remove test log");
    }

    #[test]
    fn rejects_incomplete_final_records() {
        let path = path();
        let log = AuditLog::open(&path).expect("open audit log");
        log.append(event(
            AuditEventKind::PlanValidated,
            AuditOutcome::Succeeded,
        ))
        .expect("append record");
        drop(log);

        let mut contents = fs::read(&path).expect("read test log");
        contents.pop();
        fs::write(&path, contents).expect("truncate test log");
        assert_eq!(
            AuditLog::verify(&path).expect_err("incomplete chain").kind,
            AuditErrorKind::CorruptChain
        );

        fs::remove_file(path).expect("remove test log");
    }

    #[test]
    fn rejects_traversal_paths_and_invalid_step_ids() {
        let path = path();
        let log = AuditLog::open(&path).expect("open audit log");
        let invalid_path = AuditEvent {
            resource_path: Some("../secrets".to_owned()),
            ..event(AuditEventKind::ActionDenied, AuditOutcome::Denied)
        };
        assert_eq!(
            log.append(invalid_path).expect_err("traversal").kind,
            AuditErrorKind::InvalidEvent
        );

        let invalid_id = AuditEvent {
            step_id: Some("Run arbitrary command".to_owned()),
            ..event(AuditEventKind::ActionDenied, AuditOutcome::Denied)
        };
        assert_eq!(
            log.append(invalid_id).expect_err("invalid ID").kind,
            AuditErrorKind::InvalidEvent
        );

        drop(log);
        fs::remove_file(path).expect("remove test log");
    }

    #[test]
    fn serializes_concurrent_writers_across_log_instances() {
        let path = path();
        let first = std::sync::Arc::new(AuditLog::open(&path).expect("first log"));
        let second = std::sync::Arc::new(AuditLog::open(&path).expect("second log"));

        let left = {
            let log = first.clone();
            thread::spawn(move || {
                for _ in 0..5 {
                    log.append(event(
                        AuditEventKind::ActionAuthorized,
                        AuditOutcome::Allowed,
                    ))
                    .expect("left append");
                }
            })
        };
        let right = {
            let log = second.clone();
            thread::spawn(move || {
                for _ in 0..5 {
                    log.append(event(AuditEventKind::ActionDenied, AuditOutcome::Denied))
                        .expect("right append");
                }
            })
        };
        left.join().expect("left writer");
        right.join().expect("right writer");

        let verified = AuditLog::verify(&path).expect("valid concurrent chain");
        assert_eq!(verified.record_count, 10);

        drop(first);
        drop(second);
        fs::remove_file(path).expect("remove test log");
    }
}
