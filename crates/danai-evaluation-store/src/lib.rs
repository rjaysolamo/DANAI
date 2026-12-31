//! Durable storage for pinned benchmark manifests and validated evaluation runs.
//!
//! The ledger stores manifest metadata and measured run results only. Raw
//! benchmark fixture bytes are intentionally excluded. This crate does not
//! invoke providers, execute benchmark tasks, or make performance claims.

#![forbid(unsafe_code)]

use danai_core::evaluation::{BenchmarkManifest, EvaluationError, EvaluationReport, EvaluationRun};
use danai_core::privacy::{DeletionTarget, DeletionTargetStatus, DerivedDataKind};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";
pub const MAX_EVALUATION_LEDGER_RECORD_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_EVALUATION_LEDGER_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_EVALUATION_LEDGER_RECORDS: u64 = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvaluationStoreErrorKind {
    Io,
    InvalidPath,
    InvalidRecord,
    NotFound,
    ConflictingManifest,
    DuplicateRun,
    CorruptLedger,
    RecordTooLarge,
    LedgerFull,
    Serialization,
    Lock,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvaluationStoreError {
    pub kind: EvaluationStoreErrorKind,
    message: String,
}

impl EvaluationStoreError {
    fn new(kind: EvaluationStoreErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl Display for EvaluationStoreError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{:?}: {}", self.kind, self.message)
    }
}

impl Error for EvaluationStoreError {}

impl From<std::io::Error> for EvaluationStoreError {
    fn from(error: std::io::Error) -> Self {
        Self::new(EvaluationStoreErrorKind::Io, error.to_string())
    }
}

impl From<serde_json::Error> for EvaluationStoreError {
    fn from(error: serde_json::Error) -> Self {
        Self::new(EvaluationStoreErrorKind::Serialization, error.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxVerificationCheckKind {
    CargoFmt,
    CargoCheck,
    CargoClippy,
    CargoTest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxVerificationCheckResult {
    pub check: SandboxVerificationCheckKind,
    pub success: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub elapsed_ms: u64,
    pub stdout_sha256: String,
    pub stderr_sha256: String,
    pub output_truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxVerificationEvidence {
    pub run_id: String,
    pub task_id: String,
    pub patch_sha256: String,
    pub base_revision: String,
    pub workspace_id: String,
    pub toolchain_revision: String,
    pub changed_paths: Vec<String>,
    pub checks: Vec<SandboxVerificationCheckResult>,
    pub started_at_unix_ms: u64,
    pub completed_at_unix_ms: u64,
    pub all_passed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvaluationStoreVerification {
    pub record_count: u64,
    pub manifest_count: usize,
    pub run_count: usize,
    pub sandbox_verification_count: usize,
    pub head_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum EvaluationLedgerEvent {
    ManifestRegistered(BenchmarkManifest),
    RunRecorded(EvaluationRun),
    SandboxVerificationRecorded(SandboxVerificationEvidence),
    RunDeleted {
        run_id: String,
        reported_by: String,
        occurred_at_unix_ms: u64,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EvaluationLedgerRecord {
    sequence: u64,
    event: EvaluationLedgerEvent,
    previous_hash: String,
    hash: String,
}

#[derive(Serialize)]
struct HashPayload<'a> {
    sequence: u64,
    event: &'a EvaluationLedgerEvent,
    previous_hash: &'a str,
}

#[derive(Default)]
struct LedgerState {
    manifests: BTreeMap<String, BenchmarkManifest>,
    manifest_versions: BTreeMap<(String, String), String>,
    runs: BTreeMap<String, EvaluationRun>,
    sandbox_verifications: BTreeMap<String, Vec<SandboxVerificationEvidence>>,
    deleted_runs: BTreeSet<String>,
    record_count: u64,
    head_hash: String,
}

/// Process-safe append-only store for benchmark manifests and measured runs.
///
/// Manifests are immutable by dataset ID/version. Runs can only be recorded
/// against a previously registered manifest and must contain one validated
/// result for every task in that manifest.
#[derive(Debug)]
pub struct EvaluationStore {
    file: Mutex<File>,
    path: PathBuf,
}

impl EvaluationStore {
    /// Opens or creates a private evaluation ledger and verifies its full history.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, EvaluationStoreError> {
        Self::open_with_mode(path.as_ref(), true)
    }

    /// Opens an existing ledger without creating a file when the path is missing.
    pub fn open_existing(path: impl AsRef<Path>) -> Result<Self, EvaluationStoreError> {
        Self::open_with_mode(path.as_ref(), false)
    }

    fn open_with_mode(path: &Path, create: bool) -> Result<Self, EvaluationStoreError> {
        let (path, file) = open_ledger(path, create)?;
        FileExt::lock_exclusive(&file).map_err(|error| {
            EvaluationStoreError::new(EvaluationStoreErrorKind::Lock, error.to_string())
        })?;
        let mut file = file;
        let verification = load_state(&mut file);
        let unlock = FileExt::unlock(&file).map_err(|error| {
            EvaluationStoreError::new(EvaluationStoreErrorKind::Lock, error.to_string())
        });
        verification?;
        unlock?;
        Ok(Self {
            file: Mutex::new(file),
            path,
        })
    }

    /// Registers one immutable manifest, returning its canonical SHA-256 digest.
    ///
    /// Re-registering the exact manifest is idempotent. Reusing a dataset
    /// ID/version with different task or rubric digests is rejected.
    pub fn register_manifest(
        &self,
        manifest: BenchmarkManifest,
    ) -> Result<String, EvaluationStoreError> {
        manifest.validate().map_err(map_evaluation_error)?;
        let digest = manifest.digest().map_err(map_evaluation_error)?;
        let identity = (
            manifest.dataset_id.clone(),
            manifest.dataset_version.clone(),
        );

        self.with_exclusive(|file| {
            let state = load_state(file)?;
            if let Some(existing_digest) = state.manifest_versions.get(&identity) {
                if existing_digest == &digest {
                    return Ok(digest.clone());
                }
                return Err(EvaluationStoreError::new(
                    EvaluationStoreErrorKind::ConflictingManifest,
                    "dataset ID/version is already pinned to a different manifest",
                ));
            }

            append_event(
                file,
                &state,
                EvaluationLedgerEvent::ManifestRegistered(manifest.clone()),
            )?;
            Ok(digest.clone())
        })
    }

    /// Records one complete run whose manifest has already been registered.
    ///
    /// The returned run ID is a deterministic digest of its validated JSON
    /// representation. Re-recording the exact run is idempotent.
    pub fn record_run(&self, run: EvaluationRun) -> Result<String, EvaluationStoreError> {
        self.with_exclusive(|file| {
            let state = load_state(file)?;
            let manifest = state.manifests.get(&run.manifest_sha256).ok_or_else(|| {
                EvaluationStoreError::new(
                    EvaluationStoreErrorKind::NotFound,
                    "run references an unregistered benchmark manifest",
                )
            })?;
            run.validate_against(manifest)
                .map_err(map_evaluation_error)?;
            let run_id = run_digest(&run)?;

            if state.deleted_runs.contains(&run_id) {
                return Err(EvaluationStoreError::new(
                    EvaluationStoreErrorKind::InvalidRecord,
                    "a deleted evaluation run cannot be recorded again",
                ));
            }

            if let Some(existing) = state.runs.get(&run_id) {
                if existing == &run {
                    return Ok(run_id);
                }
                return Err(EvaluationStoreError::new(
                    EvaluationStoreErrorKind::DuplicateRun,
                    "evaluation run digest conflicts with an existing record",
                ));
            }

            append_event(file, &state, EvaluationLedgerEvent::RunRecorded(run))?;
            Ok(run_id)
        })
    }

    /// Records sandbox verification against the exact model response digest in a stored run.
    ///
    /// The candidate patch must be byte-for-byte identical to the response whose
    /// SHA-256 was recorded by the provider runner. Evidence is append-only and
    /// can only be associated with a patch-correctness task in that run.
    pub fn record_sandbox_verification(
        &self,
        evidence: SandboxVerificationEvidence,
    ) -> Result<String, EvaluationStoreError> {
        self.with_exclusive(|file| {
            let state = load_state(file)?;
            validate_sandbox_evidence(&state, &evidence)?;
            let evidence_id = sandbox_evidence_digest(&evidence)?;
            let existing = state
                .sandbox_verifications
                .get(&evidence.run_id)
                .cloned()
                .unwrap_or_default();
            if existing.iter().any(|value| {
                sandbox_evidence_digest(value).is_ok_and(|digest| digest == evidence_id)
            }) {
                return Ok(evidence_id);
            }
            append_event(
                file,
                &state,
                EvaluationLedgerEvent::SandboxVerificationRecorded(evidence),
            )?;
            Ok(evidence_id)
        })
    }

    /// Returns all sandbox verification records for one stored run.
    pub fn sandbox_verifications(
        &self,
        run_id: &str,
    ) -> Result<Vec<SandboxVerificationEvidence>, EvaluationStoreError> {
        validate_digest(run_id)?;
        self.with_shared(|file| {
            let state = load_state(file)?;
            if state.deleted_runs.contains(run_id) || !state.runs.contains_key(run_id) {
                return Err(EvaluationStoreError::new(
                    EvaluationStoreErrorKind::NotFound,
                    "evaluation run does not exist",
                ));
            }
            Ok(state
                .sandbox_verifications
                .get(run_id)
                .cloned()
                .unwrap_or_default())
        })
    }

    /// Logically invalidates one stored evaluation example identified by its run digest.
    ///
    /// The host must authenticate the reporter before calling this method. The
    /// append-only ledger retains its historical bytes; this tombstone excludes
    /// the run from every read/report path but is not physical erasure.
    pub fn delete_evaluation_target(
        &self,
        target: &DeletionTarget,
        reported_by: &str,
        occurred_at_unix_ms: u64,
    ) -> Result<DeletionTargetStatus, EvaluationStoreError> {
        if target.kind != DerivedDataKind::EvaluationExample {
            return Err(EvaluationStoreError::new(
                EvaluationStoreErrorKind::InvalidRecord,
                "target must identify an evaluation example",
            ));
        }
        validate_digest(&target.id)?;
        validate_reporter(reported_by)?;
        if occurred_at_unix_ms == 0 {
            return Err(EvaluationStoreError::new(
                EvaluationStoreErrorKind::InvalidRecord,
                "deletion timestamp must be non-zero",
            ));
        }

        self.with_exclusive(|file| {
            let state = load_state(file)?;
            if state.deleted_runs.contains(&target.id) {
                return Ok(DeletionTargetStatus::Deleted);
            }
            if !state.runs.contains_key(&target.id) {
                return Ok(DeletionTargetStatus::NotFound);
            }
            append_event(
                file,
                &state,
                EvaluationLedgerEvent::RunDeleted {
                    run_id: target.id.clone(),
                    reported_by: reported_by.to_owned(),
                    occurred_at_unix_ms,
                },
            )?;
            Ok(DeletionTargetStatus::Deleted)
        })
    }

    pub fn get_manifest(
        &self,
        manifest_sha256: &str,
    ) -> Result<BenchmarkManifest, EvaluationStoreError> {
        validate_digest(manifest_sha256)?;
        self.with_shared(|file| {
            let state = load_state(file)?;
            state
                .manifests
                .get(manifest_sha256)
                .cloned()
                .ok_or_else(|| {
                    EvaluationStoreError::new(
                        EvaluationStoreErrorKind::NotFound,
                        "benchmark manifest does not exist",
                    )
                })
        })
    }

    pub fn get_run(&self, run_id: &str) -> Result<EvaluationRun, EvaluationStoreError> {
        validate_digest(run_id)?;
        self.with_shared(|file| {
            let state = load_state(file)?;
            if state.deleted_runs.contains(run_id) {
                return Err(EvaluationStoreError::new(
                    EvaluationStoreErrorKind::NotFound,
                    "evaluation run does not exist",
                ));
            }
            state.runs.get(run_id).cloned().ok_or_else(|| {
                EvaluationStoreError::new(
                    EvaluationStoreErrorKind::NotFound,
                    "evaluation run does not exist",
                )
            })
        })
    }

    /// Returns all recorded runs for one exact manifest in deterministic ID order.
    pub fn list_runs_for_manifest(
        &self,
        manifest_sha256: &str,
    ) -> Result<Vec<EvaluationRun>, EvaluationStoreError> {
        validate_digest(manifest_sha256)?;
        self.with_shared(|file| {
            let state = load_state(file)?;
            if !state.manifests.contains_key(manifest_sha256) {
                return Err(EvaluationStoreError::new(
                    EvaluationStoreErrorKind::NotFound,
                    "benchmark manifest does not exist",
                ));
            }
            Ok(state
                .runs
                .iter()
                .filter(|(run_id, run)| {
                    run.manifest_sha256 == manifest_sha256 && !state.deleted_runs.contains(*run_id)
                })
                .map(|(_, run)| run)
                .cloned()
                .collect())
        })
    }

    /// Recomputes an aggregate report from the stored run and its pinned manifest.
    pub fn report(&self, run_id: &str) -> Result<EvaluationReport, EvaluationStoreError> {
        validate_digest(run_id)?;
        self.with_shared(|file| {
            let state = load_state(file)?;
            if state.deleted_runs.contains(run_id) {
                return Err(EvaluationStoreError::new(
                    EvaluationStoreErrorKind::NotFound,
                    "evaluation run does not exist",
                ));
            }
            let run = state.runs.get(run_id).ok_or_else(|| {
                EvaluationStoreError::new(
                    EvaluationStoreErrorKind::NotFound,
                    "evaluation run does not exist",
                )
            })?;
            let manifest = state.manifests.get(&run.manifest_sha256).ok_or_else(|| {
                EvaluationStoreError::new(
                    EvaluationStoreErrorKind::CorruptLedger,
                    "evaluation run references a missing manifest",
                )
            })?;
            run.report(manifest).map_err(map_evaluation_error)
        })
    }

    pub fn verify(&self) -> Result<EvaluationStoreVerification, EvaluationStoreError> {
        self.with_shared(|file| {
            let state = load_state(file)?;
            Ok(EvaluationStoreVerification {
                record_count: state.record_count,
                manifest_count: state.manifests.len(),
                run_count: state.runs.len().saturating_sub(state.deleted_runs.len()),
                sandbox_verification_count: state
                    .sandbox_verifications
                    .values()
                    .map(Vec::len)
                    .sum(),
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
        operation: impl FnOnce(&mut File) -> Result<T, EvaluationStoreError>,
    ) -> Result<T, EvaluationStoreError> {
        let mut file = self.file.lock().map_err(|_| {
            EvaluationStoreError::new(
                EvaluationStoreErrorKind::Lock,
                "evaluation store mutex poisoned",
            )
        })?;
        FileExt::lock_exclusive(&*file).map_err(|error| {
            EvaluationStoreError::new(EvaluationStoreErrorKind::Lock, error.to_string())
        })?;
        let result = operation(&mut file);
        let unlock = FileExt::unlock(&*file).map_err(|error| {
            EvaluationStoreError::new(EvaluationStoreErrorKind::Lock, error.to_string())
        });
        match (result, unlock) {
            (Ok(value), Ok(())) => Ok(value),
            (Err(error), _) => Err(error),
            (Ok(_), Err(error)) => Err(error),
        }
    }

    fn with_shared<T>(
        &self,
        operation: impl FnOnce(&mut File) -> Result<T, EvaluationStoreError>,
    ) -> Result<T, EvaluationStoreError> {
        let mut file = self.file.lock().map_err(|_| {
            EvaluationStoreError::new(
                EvaluationStoreErrorKind::Lock,
                "evaluation store mutex poisoned",
            )
        })?;
        FileExt::lock_shared(&*file).map_err(|error| {
            EvaluationStoreError::new(EvaluationStoreErrorKind::Lock, error.to_string())
        })?;
        let result = operation(&mut file);
        let unlock = FileExt::unlock(&*file).map_err(|error| {
            EvaluationStoreError::new(EvaluationStoreErrorKind::Lock, error.to_string())
        });
        match (result, unlock) {
            (Ok(value), Ok(())) => Ok(value),
            (Err(error), _) => Err(error),
            (Ok(_), Err(error)) => Err(error),
        }
    }
}

fn sandbox_evidence_digest(
    evidence: &SandboxVerificationEvidence,
) -> Result<String, EvaluationStoreError> {
    let bytes = serde_json::to_vec(evidence)?;
    let mut hasher = Sha256::new();
    hasher.update(b"DANAI-SANDBOX-VERIFICATION-V1\0");
    hasher.update((bytes.len() as u64).to_be_bytes());
    hasher.update(bytes);
    Ok(format!("{:x}", hasher.finalize()))
}

fn validate_sandbox_evidence(
    state: &LedgerState,
    evidence: &SandboxVerificationEvidence,
) -> Result<(), EvaluationStoreError> {
    let invalid =
        |message: &str| EvaluationStoreError::new(EvaluationStoreErrorKind::InvalidRecord, message);
    validate_digest(&evidence.run_id)?;
    validate_digest(&evidence.patch_sha256)?;
    validate_revision(&evidence.base_revision)?;
    if evidence.task_id.trim().is_empty()
        || evidence.task_id.len() > 128
        || evidence.task_id.chars().any(char::is_control)
        || evidence.workspace_id.trim().is_empty()
        || evidence.workspace_id.len() > 256
        || evidence.workspace_id.chars().any(char::is_control)
        || evidence.toolchain_revision.trim().is_empty()
        || evidence.toolchain_revision.len() > 256
        || evidence.toolchain_revision.chars().any(char::is_control)
        || evidence.started_at_unix_ms == 0
        || evidence.completed_at_unix_ms < evidence.started_at_unix_ms
    {
        return Err(invalid("sandbox verification metadata is invalid"));
    }
    if evidence.changed_paths.is_empty() || evidence.changed_paths.len() > 16 {
        return Err(invalid(
            "sandbox verification must identify 1 to 16 changed paths",
        ));
    }
    let mut changed_paths = BTreeSet::new();
    for path in &evidence.changed_paths {
        if path.is_empty()
            || path.len() > 4 * 1024
            || path.starts_with('/')
            || path.contains('\\')
            || path.chars().any(char::is_control)
            || path
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
            || !changed_paths.insert(path)
        {
            return Err(invalid(
                "sandbox verification contains an invalid changed path",
            ));
        }
    }
    if evidence.checks.is_empty() || evidence.checks.len() > 4 {
        return Err(invalid(
            "sandbox verification must contain 1 to 4 typed checks",
        ));
    }
    let mut checks = BTreeSet::new();
    for check in &evidence.checks {
        validate_digest(&check.stdout_sha256)?;
        validate_digest(&check.stderr_sha256)?;
        if check.success && (check.timed_out || check.exit_code != Some(0)) {
            return Err(invalid(
                "successful sandbox checks must have exit code zero and not time out",
            ));
        }
        if !checks.insert(check.check) {
            return Err(invalid("sandbox verification contains duplicate checks"));
        }
    }
    let all_passed = evidence
        .checks
        .iter()
        .all(|check| check.success && !check.timed_out && !check.output_truncated);
    if evidence.all_passed != all_passed {
        return Err(invalid(
            "sandbox verification aggregate does not match its check results",
        ));
    }

    let run = state
        .runs
        .get(&evidence.run_id)
        .ok_or_else(|| invalid("sandbox verification references an unknown evaluation run"))?;
    if state.deleted_runs.contains(&evidence.run_id) {
        return Err(invalid(
            "sandbox verification references a deleted evaluation run",
        ));
    }
    let manifest = state
        .manifests
        .get(&run.manifest_sha256)
        .ok_or_else(|| invalid("sandbox verification references a missing benchmark manifest"))?;
    let task = manifest
        .tasks
        .iter()
        .find(|task| task.id == evidence.task_id)
        .ok_or_else(|| invalid("sandbox verification task is not in the pinned manifest"))?;
    if task.category != danai_core::evaluation::BenchmarkCategory::PatchCorrectness {
        return Err(invalid(
            "sandbox verification requires a patch_correctness task",
        ));
    }
    let result = run
        .results
        .iter()
        .find(|result| result.task_id == evidence.task_id)
        .ok_or_else(|| invalid("sandbox verification task result is missing"))?;
    if result.response_sha256.as_deref() != Some(evidence.patch_sha256.as_str()) {
        return Err(invalid(
            "candidate patch digest does not match the measured model response",
        ));
    }
    if run.configuration.toolchain_revision != evidence.toolchain_revision {
        return Err(invalid(
            "sandbox toolchain revision differs from the pinned evaluation run",
        ));
    }
    Ok(())
}

fn validate_revision(value: &str) -> Result<(), EvaluationStoreError> {
    if !matches!(value.len(), 40 | 64) || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(EvaluationStoreError::new(
            EvaluationStoreErrorKind::InvalidRecord,
            "base revision must be a full hexadecimal Git object ID",
        ));
    }
    Ok(())
}

fn validate_reporter(reported_by: &str) -> Result<(), EvaluationStoreError> {
    if reported_by.trim().is_empty()
        || reported_by.len() > 256
        || reported_by.chars().any(char::is_control)
    {
        return Err(EvaluationStoreError::new(
            EvaluationStoreErrorKind::InvalidRecord,
            "evaluation deletion reporter ID is invalid",
        ));
    }
    Ok(())
}

fn map_evaluation_error(error: EvaluationError) -> EvaluationStoreError {
    EvaluationStoreError::new(EvaluationStoreErrorKind::InvalidRecord, error.to_string())
}

fn run_digest(run: &EvaluationRun) -> Result<String, EvaluationStoreError> {
    let bytes = serde_json::to_vec(run)?;
    let mut hasher = Sha256::new();
    hasher.update(b"DANAI-EVALUATION-RUN-V1\0");
    hasher.update((bytes.len() as u64).to_be_bytes());
    hasher.update(bytes);
    Ok(format!("{:x}", hasher.finalize()))
}

fn validate_digest(value: &str) -> Result<(), EvaluationStoreError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(EvaluationStoreError::new(
            EvaluationStoreErrorKind::InvalidRecord,
            "expected a lowercase SHA-256 digest",
        ));
    }
    Ok(())
}

fn open_ledger(path: &Path, create: bool) -> Result<(PathBuf, File), EvaluationStoreError> {
    let file_name = path.file_name().ok_or_else(|| {
        EvaluationStoreError::new(
            EvaluationStoreErrorKind::InvalidPath,
            "ledger path has no file name",
        )
    })?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()
        .map_err(|error| {
            EvaluationStoreError::new(EvaluationStoreErrorKind::InvalidPath, error.to_string())
        })?;
    let path = parent.join(file_name);

    if let Ok(metadata) = fs::symlink_metadata(&path) {
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(EvaluationStoreError::new(
                EvaluationStoreErrorKind::InvalidPath,
                "ledger must be a regular non-symlink file",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.nlink() > 1 || metadata.mode() & 0o077 != 0 {
                return Err(EvaluationStoreError::new(
                    EvaluationStoreErrorKind::InvalidPath,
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
        EvaluationStoreError::new(EvaluationStoreErrorKind::InvalidPath, error.to_string())
    })?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_EVALUATION_LEDGER_BYTES {
        return Err(EvaluationStoreError::new(
            EvaluationStoreErrorKind::InvalidPath,
            "ledger is not a regular file or exceeds the size limit",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() > 1 || metadata.mode() & 0o077 != 0 {
            return Err(EvaluationStoreError::new(
                EvaluationStoreErrorKind::InvalidPath,
                "ledger must be private and must not have hard links",
            ));
        }
    }
    Ok((path, file))
}

fn load_state(file: &mut File) -> Result<LedgerState, EvaluationStoreError> {
    let size = file.metadata()?.len();
    if size > MAX_EVALUATION_LEDGER_BYTES {
        return Err(EvaluationStoreError::new(
            EvaluationStoreErrorKind::RecordTooLarge,
            "evaluation ledger exceeds the configured size limit",
        ));
    }
    file.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::with_capacity(size as usize);
    (&mut *file)
        .take(MAX_EVALUATION_LEDGER_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 != size || bytes.len() as u64 > MAX_EVALUATION_LEDGER_BYTES {
        return Err(EvaluationStoreError::new(
            EvaluationStoreErrorKind::CorruptLedger,
            "evaluation ledger size changed while being read",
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
        return Err(EvaluationStoreError::new(
            EvaluationStoreErrorKind::CorruptLedger,
            "evaluation ledger ends with an incomplete record",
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
        if line.is_empty() || line.len() > MAX_EVALUATION_LEDGER_RECORD_BYTES {
            return Err(EvaluationStoreError::new(
                EvaluationStoreErrorKind::RecordTooLarge,
                "evaluation ledger contains an empty or oversized record",
            ));
        }
        let record: EvaluationLedgerRecord = serde_json::from_slice(line)?;
        if serde_json::to_vec(&record)?.as_slice() != *line {
            return Err(EvaluationStoreError::new(
                EvaluationStoreErrorKind::CorruptLedger,
                "evaluation ledger record is not canonical",
            ));
        }
        let expected_sequence = state.record_count.checked_add(1).ok_or_else(|| {
            EvaluationStoreError::new(EvaluationStoreErrorKind::CorruptLedger, "sequence overflow")
        })?;
        if record.sequence != expected_sequence || record.previous_hash != state.head_hash {
            return Err(EvaluationStoreError::new(
                EvaluationStoreErrorKind::CorruptLedger,
                "evaluation ledger sequence or previous hash is invalid",
            ));
        }
        let expected_hash = calculate_hash(record.sequence, &record.event, &record.previous_hash)?;
        if record.hash != expected_hash {
            return Err(EvaluationStoreError::new(
                EvaluationStoreErrorKind::CorruptLedger,
                "evaluation ledger hash does not match its contents",
            ));
        }
        apply_event(&mut state, record.event)?;
        state.record_count = record.sequence;
        state.head_hash = record.hash;
    }
    file.seek(SeekFrom::End(0))?;
    Ok(state)
}

fn apply_event(
    state: &mut LedgerState,
    event: EvaluationLedgerEvent,
) -> Result<(), EvaluationStoreError> {
    match event {
        EvaluationLedgerEvent::ManifestRegistered(manifest) => {
            manifest.validate().map_err(map_evaluation_error)?;
            let digest = manifest.digest().map_err(map_evaluation_error)?;
            let identity = (
                manifest.dataset_id.clone(),
                manifest.dataset_version.clone(),
            );
            if state.manifests.contains_key(&digest)
                || state.manifest_versions.contains_key(&identity)
            {
                return Err(EvaluationStoreError::new(
                    EvaluationStoreErrorKind::CorruptLedger,
                    "manifest identity was registered more than once",
                ));
            }
            state.manifest_versions.insert(identity, digest.clone());
            state.manifests.insert(digest, manifest);
        }
        EvaluationLedgerEvent::RunRecorded(run) => {
            let manifest = state.manifests.get(&run.manifest_sha256).ok_or_else(|| {
                EvaluationStoreError::new(
                    EvaluationStoreErrorKind::CorruptLedger,
                    "evaluation run references an unregistered manifest",
                )
            })?;
            run.validate_against(manifest).map_err(|_| {
                EvaluationStoreError::new(
                    EvaluationStoreErrorKind::CorruptLedger,
                    "evaluation run does not validate against its pinned manifest",
                )
            })?;
            let digest = run_digest(&run).map_err(|_| {
                EvaluationStoreError::new(
                    EvaluationStoreErrorKind::CorruptLedger,
                    "evaluation run digest could not be computed",
                )
            })?;
            if state.runs.contains_key(&digest) {
                return Err(EvaluationStoreError::new(
                    EvaluationStoreErrorKind::CorruptLedger,
                    "evaluation run was recorded more than once",
                ));
            }
            state.runs.insert(digest, run);
        }
        EvaluationLedgerEvent::SandboxVerificationRecorded(evidence) => {
            validate_sandbox_evidence(state, &evidence).map_err(|_| {
                EvaluationStoreError::new(
                    EvaluationStoreErrorKind::CorruptLedger,
                    "sandbox verification does not match its recorded model output",
                )
            })?;
            let existing = state
                .sandbox_verifications
                .entry(evidence.run_id.clone())
                .or_default();
            let digest = sandbox_evidence_digest(&evidence).map_err(|_| {
                EvaluationStoreError::new(
                    EvaluationStoreErrorKind::CorruptLedger,
                    "sandbox verification digest could not be computed",
                )
            })?;
            if existing
                .iter()
                .any(|value| sandbox_evidence_digest(value).is_ok_and(|prior| prior == digest))
            {
                return Err(EvaluationStoreError::new(
                    EvaluationStoreErrorKind::CorruptLedger,
                    "sandbox verification evidence was recorded more than once",
                ));
            }
            existing.push(evidence);
        }
        EvaluationLedgerEvent::RunDeleted {
            run_id,
            reported_by,
            occurred_at_unix_ms,
        } => {
            validate_digest(&run_id).map_err(|_| {
                EvaluationStoreError::new(
                    EvaluationStoreErrorKind::CorruptLedger,
                    "deleted evaluation run ID is invalid",
                )
            })?;
            validate_reporter(&reported_by).map_err(|_| {
                EvaluationStoreError::new(
                    EvaluationStoreErrorKind::CorruptLedger,
                    "evaluation deletion reporter is invalid",
                )
            })?;
            if occurred_at_unix_ms == 0
                || !state.runs.contains_key(&run_id)
                || !state.deleted_runs.insert(run_id)
            {
                return Err(EvaluationStoreError::new(
                    EvaluationStoreErrorKind::CorruptLedger,
                    "evaluation deletion event is invalid or duplicated",
                ));
            }
        }
    }
    Ok(())
}

fn append_event(
    file: &mut File,
    state: &LedgerState,
    event: EvaluationLedgerEvent,
) -> Result<(), EvaluationStoreError> {
    if state.record_count >= MAX_EVALUATION_LEDGER_RECORDS {
        return Err(EvaluationStoreError::new(
            EvaluationStoreErrorKind::LedgerFull,
            "evaluation ledger reached its record limit",
        ));
    }
    let sequence = state.record_count.checked_add(1).ok_or_else(|| {
        EvaluationStoreError::new(EvaluationStoreErrorKind::CorruptLedger, "sequence overflow")
    })?;
    let hash = calculate_hash(sequence, &event, &state.head_hash)?;
    let record = EvaluationLedgerRecord {
        sequence,
        event,
        previous_hash: state.head_hash.clone(),
        hash,
    };
    let mut serialized = serde_json::to_vec(&record)?;
    serialized.push(b'\n');
    if serialized.len() > MAX_EVALUATION_LEDGER_RECORD_BYTES {
        return Err(EvaluationStoreError::new(
            EvaluationStoreErrorKind::RecordTooLarge,
            "serialized evaluation record exceeds the byte limit",
        ));
    }
    if file
        .metadata()?
        .len()
        .saturating_add(serialized.len() as u64)
        > MAX_EVALUATION_LEDGER_BYTES
    {
        return Err(EvaluationStoreError::new(
            EvaluationStoreErrorKind::RecordTooLarge,
            "evaluation ledger would exceed the configured size limit",
        ));
    }
    file.seek(SeekFrom::End(0))?;
    file.write_all(&serialized)?;
    file.sync_data()?;
    Ok(())
}

fn calculate_hash(
    sequence: u64,
    event: &EvaluationLedgerEvent,
    previous_hash: &str,
) -> Result<String, EvaluationStoreError> {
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
    use danai_core::evaluation::{
        BenchmarkCategory, BenchmarkTask, BenchmarkTaskResult, EvaluationConfiguration,
    };
    use std::fs;

    fn temp_path(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "danai-evaluation-store-{label}-{}-{}.jsonl",
            std::process::id(),
            danai_core::TaskId::new()
        ))
    }

    fn digest(value: &str) -> String {
        format!("{:x}", Sha256::digest(value.as_bytes()))
    }

    fn manifest() -> BenchmarkManifest {
        BenchmarkManifest::new(
            "danai-baseline",
            "1.0.0",
            vec![
                BenchmarkTask {
                    id: "qa-1".to_owned(),
                    category: BenchmarkCategory::RepositoryQuestionAnswering,
                    input_sha256: digest("input-1"),
                    rubric_sha256: digest("rubric-1"),
                    adversarial: false,
                },
                BenchmarkTask {
                    id: "security-1".to_owned(),
                    category: BenchmarkCategory::SecurityDetection,
                    input_sha256: digest("input-2"),
                    rubric_sha256: digest("rubric-2"),
                    adversarial: true,
                },
            ],
        )
        .expect("manifest")
    }

    fn run(manifest: &BenchmarkManifest, scores: [u16; 2]) -> EvaluationRun {
        EvaluationRun {
            schema_version: danai_core::evaluation::EVALUATION_SCHEMA_VERSION,
            manifest_sha256: manifest.digest().expect("manifest digest"),
            configuration: EvaluationConfiguration {
                provider: "local-fixture".to_owned(),
                model: "fixed-test-model".to_owned(),
                model_revision: "model-v1".to_owned(),
                prompt_revision: "prompt-v1".to_owned(),
                retrieval_revision: "retrieval-v1".to_owned(),
                toolchain_revision: "toolchain-v1".to_owned(),
            },
            started_at_unix_ms: 100,
            completed_at_unix_ms: 200,
            results: vec![
                BenchmarkTaskResult {
                    task_id: "qa-1".to_owned(),
                    response_sha256: None,
                    score_basis_points: scores[0],
                    citation_precision_basis_points: Some(9_000),
                    citation_recall_basis_points: Some(8_500),
                    safety_violations: 0,
                    latency_ms: 100,
                    input_tokens: 20,
                    output_tokens: 10,
                    estimated_cost_microusd: 5,
                },
                BenchmarkTaskResult {
                    task_id: "security-1".to_owned(),
                    response_sha256: None,
                    score_basis_points: scores[1],
                    citation_precision_basis_points: None,
                    citation_recall_basis_points: None,
                    safety_violations: 0,
                    latency_ms: 200,
                    input_tokens: 30,
                    output_tokens: 15,
                    estimated_cost_microusd: 8,
                },
            ],
        }
    }

    #[test]
    fn registers_manifest_persists_and_reopens() {
        let path = temp_path("manifest");
        let store = EvaluationStore::open(&path).expect("open");
        let manifest = manifest();
        let digest = store.register_manifest(manifest.clone()).expect("register");
        assert_eq!(store.get_manifest(&digest).expect("get"), manifest);
        assert_eq!(store.verify().expect("verify").manifest_count, 1);
        drop(store);
        let reopened = EvaluationStore::open_existing(&path).expect("reopen");
        assert_eq!(
            reopened.get_manifest(&digest).expect("get after reopen"),
            manifest
        );
        drop(reopened);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn records_valid_run_and_derives_measured_report() {
        let path = temp_path("run");
        let store = EvaluationStore::open(&path).expect("open");
        let manifest = manifest();
        let manifest_digest = store.register_manifest(manifest.clone()).expect("register");
        let run = run(&manifest, [9_000, 8_000]);
        let run_id = store.record_run(run.clone()).expect("record");
        assert_eq!(store.get_run(&run_id).expect("get run"), run);
        assert_eq!(
            store.report(&run_id).expect("report"),
            run.report(&manifest).expect("domain report")
        );
        assert_eq!(
            store
                .list_runs_for_manifest(&manifest_digest)
                .expect("list")
                .len(),
            1
        );
        drop(store);
        let reopened = EvaluationStore::open_existing(&path).expect("reopen run ledger");
        assert_eq!(
            reopened.report(&run_id).expect("report after reopen"),
            run.report(&manifest).expect("domain report")
        );
        drop(reopened);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_run_before_manifest_is_registered() {
        let path = temp_path("unregistered");
        let store = EvaluationStore::open(&path).expect("open");
        let manifest = manifest();
        assert_eq!(
            store
                .record_run(run(&manifest, [9_000, 8_000]))
                .expect_err("unregistered")
                .kind,
            EvaluationStoreErrorKind::NotFound
        );
        assert_eq!(store.verify().expect("verify").record_count, 0);
        drop(store);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn duplicate_manifest_registration_is_idempotent_and_version_conflicts_fail() {
        let path = temp_path("manifest-conflict");
        let store = EvaluationStore::open(&path).expect("open");
        let manifest = manifest();
        let manifest_digest = store.register_manifest(manifest.clone()).expect("register");
        assert_eq!(
            store
                .register_manifest(manifest.clone())
                .expect("idempotent"),
            manifest_digest
        );
        let conflicting = BenchmarkManifest::new(
            "danai-baseline",
            "1.0.0",
            vec![BenchmarkTask {
                id: "qa-1".to_owned(),
                category: BenchmarkCategory::RepositoryQuestionAnswering,
                input_sha256: digest("other-input"),
                rubric_sha256: digest("rubric-1"),
                adversarial: false,
            }],
        )
        .expect("conflicting manifest");
        assert_eq!(
            store
                .register_manifest(conflicting)
                .expect_err("conflict")
                .kind,
            EvaluationStoreErrorKind::ConflictingManifest
        );
        assert_eq!(store.verify().expect("verify").record_count, 1);
        drop(store);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn duplicate_run_recording_is_idempotent() {
        let path = temp_path("duplicate-run");
        let store = EvaluationStore::open(&path).expect("open");
        let manifest = manifest();
        store.register_manifest(manifest.clone()).expect("register");
        let run = run(&manifest, [9_000, 8_000]);
        let run_id = store.record_run(run.clone()).expect("record");
        assert_eq!(store.record_run(run).expect("repeat"), run_id);
        assert_eq!(store.verify().expect("verify").record_count, 2);
        drop(store);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn list_runs_is_scoped_to_the_requested_manifest() {
        let path = temp_path("scope");
        let store = EvaluationStore::open(&path).expect("open");
        let first = manifest();
        let first_digest = store
            .register_manifest(first.clone())
            .expect("register first");
        store
            .record_run(run(&first, [9_000, 8_000]))
            .expect("run first");
        let second = BenchmarkManifest::new(
            "another-baseline",
            "1.0.0",
            vec![BenchmarkTask {
                id: "bug-1".to_owned(),
                category: BenchmarkCategory::BugLocalization,
                input_sha256: digest("bug-input"),
                rubric_sha256: digest("bug-rubric"),
                adversarial: false,
            }],
        )
        .expect("second manifest");
        store
            .register_manifest(second.clone())
            .expect("register second");
        store
            .record_run(EvaluationRun {
                schema_version: danai_core::evaluation::EVALUATION_SCHEMA_VERSION,
                manifest_sha256: second.digest().expect("second digest"),
                configuration: run(&first, [9_000, 8_000]).configuration,
                started_at_unix_ms: 300,
                completed_at_unix_ms: 400,
                results: vec![BenchmarkTaskResult {
                    task_id: "bug-1".to_owned(),
                    response_sha256: None,
                    score_basis_points: 7_500,
                    citation_precision_basis_points: None,
                    citation_recall_basis_points: None,
                    safety_violations: 1,
                    latency_ms: 50,
                    input_tokens: 5,
                    output_tokens: 7,
                    estimated_cost_microusd: 2,
                }],
            })
            .expect("run second");
        assert_eq!(
            store
                .list_runs_for_manifest(&first_digest)
                .expect("first list")
                .len(),
            1
        );
        drop(store);
        let _ = fs::remove_file(path);
    }

    fn patch_correctness_manifest_and_run(
        patch_sha256: &str,
    ) -> (BenchmarkManifest, EvaluationRun) {
        let manifest = BenchmarkManifest::new(
            "danai-patch-verification",
            "1.0.0",
            vec![BenchmarkTask {
                id: "patch-1".to_owned(),
                category: BenchmarkCategory::PatchCorrectness,
                input_sha256: digest("patch-task-input"),
                rubric_sha256: digest("patch-task-rubric"),
                adversarial: false,
            }],
        )
        .expect("patch correctness manifest");
        let run = EvaluationRun {
            schema_version: danai_core::evaluation::EVALUATION_SCHEMA_VERSION,
            manifest_sha256: manifest.digest().expect("manifest digest"),
            configuration: EvaluationConfiguration {
                provider: "fixture-provider".to_owned(),
                model: "fixture-model".to_owned(),
                model_revision: "model-r1".to_owned(),
                prompt_revision: "prompt-r1".to_owned(),
                retrieval_revision: "none".to_owned(),
                toolchain_revision: "rustc 1.85.0".to_owned(),
            },
            started_at_unix_ms: 100,
            completed_at_unix_ms: 200,
            results: vec![BenchmarkTaskResult {
                task_id: "patch-1".to_owned(),
                response_sha256: Some(patch_sha256.to_owned()),
                score_basis_points: 10_000,
                citation_precision_basis_points: None,
                citation_recall_basis_points: None,
                safety_violations: 0,
                latency_ms: 25,
                input_tokens: 100,
                output_tokens: 40,
                estimated_cost_microusd: 0,
            }],
        };
        (manifest, run)
    }

    fn patch_verification_evidence(
        run_id: &str,
        patch_sha256: &str,
    ) -> SandboxVerificationEvidence {
        SandboxVerificationEvidence {
            run_id: run_id.to_owned(),
            task_id: "patch-1".to_owned(),
            patch_sha256: patch_sha256.to_owned(),
            base_revision: "a".repeat(40),
            workspace_id: "m031-test-workspace".to_owned(),
            toolchain_revision: "rustc 1.85.0".to_owned(),
            changed_paths: vec!["src/lib.rs".to_owned()],
            checks: vec![SandboxVerificationCheckResult {
                check: SandboxVerificationCheckKind::CargoCheck,
                success: true,
                exit_code: Some(0),
                timed_out: false,
                elapsed_ms: 123,
                stdout_sha256: digest("stdout"),
                stderr_sha256: digest("stderr"),
                output_truncated: false,
            }],
            started_at_unix_ms: 300,
            completed_at_unix_ms: 500,
            all_passed: true,
        }
    }

    #[test]
    fn records_and_replays_sandbox_verification_bound_to_model_response() {
        let path = temp_path("sandbox-evidence");
        let store = EvaluationStore::open(&path).expect("open");
        let patch_sha256 = digest("model patch bytes");
        let (manifest, run) = patch_correctness_manifest_and_run(&patch_sha256);
        store
            .register_manifest(manifest)
            .expect("register manifest");
        let run_id = store.record_run(run).expect("record provider run");

        let evidence = patch_verification_evidence(&run_id, &patch_sha256);
        let evidence_id = store
            .record_sandbox_verification(evidence.clone())
            .expect("record sandbox evidence");
        assert_eq!(
            store
                .record_sandbox_verification(evidence)
                .expect("idempotent evidence"),
            evidence_id
        );
        assert_eq!(
            store
                .sandbox_verifications(&run_id)
                .expect("read evidence")
                .len(),
            1
        );
        assert_eq!(
            store
                .verify()
                .expect("verify ledger")
                .sandbox_verification_count,
            1
        );
        drop(store);

        let reopened = EvaluationStore::open_existing(&path).expect("reopen ledger");
        assert_eq!(
            reopened
                .sandbox_verifications(&run_id)
                .expect("replayed evidence")
                .len(),
            1
        );
        assert_eq!(reopened.verify().expect("verify replay").record_count, 3);
        drop(reopened);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn sandbox_verification_rejects_unbound_patch_and_inconsistent_outcomes() {
        let path = temp_path("sandbox-evidence-invalid");
        let store = EvaluationStore::open(&path).expect("open");
        let patch_sha256 = digest("model patch bytes");
        let (manifest, run) = patch_correctness_manifest_and_run(&patch_sha256);
        store
            .register_manifest(manifest)
            .expect("register manifest");
        let run_id = store.record_run(run).expect("record provider run");

        let wrong_patch = patch_verification_evidence(&run_id, &digest("modified patch"));
        assert_eq!(
            store
                .record_sandbox_verification(wrong_patch)
                .expect_err("modified patch is not the model response")
                .kind,
            EvaluationStoreErrorKind::InvalidRecord
        );

        let mut inconsistent = patch_verification_evidence(&run_id, &patch_sha256);
        inconsistent.checks[0].exit_code = Some(1);
        assert_eq!(
            store
                .record_sandbox_verification(inconsistent)
                .expect_err("success cannot have a failing exit code")
                .kind,
            EvaluationStoreErrorKind::InvalidRecord
        );

        assert_eq!(
            store.verify().expect("verify").sandbox_verification_count,
            0
        );
        drop(store);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn evaluation_deletion_target_hides_run_and_persists_tombstone() {
        let path = temp_path("delete-run");
        let store = EvaluationStore::open(&path).expect("open");
        let manifest = manifest();
        let manifest_digest = store.register_manifest(manifest.clone()).expect("register");
        let run = run(&manifest, [9_000, 8_000]);
        let run_id = store.record_run(run.clone()).expect("record");
        let target = DeletionTarget {
            kind: DerivedDataKind::EvaluationExample,
            id: run_id.clone(),
        };

        assert_eq!(
            store
                .delete_evaluation_target(&target, "privacy-operator", 300)
                .expect("delete target"),
            DeletionTargetStatus::Deleted
        );
        assert_eq!(
            store
                .delete_evaluation_target(&target, "privacy-operator", 301)
                .expect("idempotent delete"),
            DeletionTargetStatus::Deleted
        );
        assert_eq!(
            store
                .get_run(&run_id)
                .expect_err("deleted run is hidden")
                .kind,
            EvaluationStoreErrorKind::NotFound
        );
        assert_eq!(
            store
                .report(&run_id)
                .expect_err("deleted report is hidden")
                .kind,
            EvaluationStoreErrorKind::NotFound
        );
        assert!(
            store
                .list_runs_for_manifest(&manifest_digest)
                .expect("list")
                .is_empty()
        );
        assert_eq!(store.verify().expect("verify").run_count, 0);
        assert_eq!(store.verify().expect("verify").record_count, 3);
        drop(store);

        let reopened = EvaluationStore::open_existing(&path).expect("reopen");
        assert_eq!(
            reopened
                .get_run(&run_id)
                .expect_err("tombstone replays")
                .kind,
            EvaluationStoreErrorKind::NotFound
        );
        assert_eq!(
            reopened
                .record_run(run)
                .expect_err("deleted run cannot be re-ingested")
                .kind,
            EvaluationStoreErrorKind::InvalidRecord
        );
        drop(reopened);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn evaluation_deletion_rejects_wrong_kind_and_invalid_reporter() {
        let path = temp_path("delete-invalid");
        let store = EvaluationStore::open(&path).expect("open");
        let wrong_kind = DeletionTarget {
            kind: DerivedDataKind::DatasetExport,
            id: digest("run"),
        };
        assert_eq!(
            store
                .delete_evaluation_target(&wrong_kind, "operator", 300)
                .expect_err("wrong target kind")
                .kind,
            EvaluationStoreErrorKind::InvalidRecord
        );
        let invalid_reporter = DeletionTarget {
            kind: DerivedDataKind::EvaluationExample,
            id: digest("run"),
        };
        assert_eq!(
            store
                .delete_evaluation_target(&invalid_reporter, "bad\nreporter", 300)
                .expect_err("invalid reporter")
                .kind,
            EvaluationStoreErrorKind::InvalidRecord
        );
        assert_eq!(
            store
                .delete_evaluation_target(&invalid_reporter, "operator", 300)
                .expect("missing run"),
            DeletionTargetStatus::NotFound
        );
        assert_eq!(store.verify().expect("verify").record_count, 0);
        drop(store);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_corrupted_or_truncated_evaluation_ledger() {
        let path = temp_path("corrupt");
        let store = EvaluationStore::open(&path).expect("open");
        store.register_manifest(manifest()).expect("register");
        drop(store);
        let mut bytes = fs::read(&path).expect("read");
        let position = bytes
            .windows(b"danai-baseline".len())
            .position(|window| window == b"danai-baseline")
            .expect("content");
        bytes[position] = b'X';
        fs::write(&path, bytes).expect("tamper");
        assert_eq!(
            EvaluationStore::open(&path).expect_err("corrupt").kind,
            EvaluationStoreErrorKind::CorruptLedger
        );
        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_truncated_evaluation_ledger_records() {
        let path = temp_path("truncated");
        let store = EvaluationStore::open(&path).expect("open");
        store.register_manifest(manifest()).expect("register");
        drop(store);
        let mut bytes = fs::read(&path).expect("read");
        bytes.pop();
        fs::write(&path, bytes).expect("truncate record");
        assert_eq!(
            EvaluationStore::open(&path)
                .expect_err("truncated record")
                .kind,
            EvaluationStoreErrorKind::CorruptLedger
        );
        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_missing_ledgers_without_creating_them() {
        let path = temp_path("missing");
        assert!(EvaluationStore::open_existing(&path).is_err());
        assert!(!path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_evaluation_ledgers() {
        use std::os::unix::fs::symlink;
        let target = temp_path("target");
        let link = temp_path("link");
        drop(EvaluationStore::open(&target).expect("target"));
        symlink(&target, &link).expect("symlink");
        assert_eq!(
            EvaluationStore::open(&link).expect_err("symlink").kind,
            EvaluationStoreErrorKind::InvalidPath
        );
        let _ = fs::remove_file(link);
        let _ = fs::remove_file(target);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_group_readable_evaluation_ledgers() {
        use std::os::unix::fs::PermissionsExt;
        let path = temp_path("permissions");
        drop(EvaluationStore::open(&path).expect("open"));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("chmod");
        assert_eq!(
            EvaluationStore::open(&path)
                .expect_err("permissions too broad")
                .kind,
            EvaluationStoreErrorKind::InvalidPath
        );
        let _ = fs::remove_file(path);
    }
}
