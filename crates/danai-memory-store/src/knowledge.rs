//! Durable, hash-chained persistence for the canonical knowledge catalog.
//!
//! This adapter persists catalog snapshots before acknowledging catalog-local
//! deletion. It does not delete embeddings, caches, or external retrieval indexes.

use danai_core::knowledge::KnowledgeCatalog;
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::{MemoryStoreError, MemoryStoreErrorKind};

const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";
const MAX_CATALOG_LEDGER_BYTES: u64 = 512 * 1024 * 1024;
const MAX_CATALOG_RECORD_BYTES: usize = 20 * 1024 * 1024;
const MAX_CATALOG_RECORDS: u64 = 100_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogRecord {
    sequence: u64,
    catalog: KnowledgeCatalog,
    previous_hash: String,
    hash: String,
}

#[derive(Serialize)]
struct HashPayload<'a> {
    sequence: u64,
    catalog: &'a KnowledgeCatalog,
    previous_hash: &'a str,
}

#[derive(Default)]
struct CatalogState {
    catalog: Option<KnowledgeCatalog>,
    record_count: u64,
    head_hash: String,
}

/// Process-safe append-only storage for the latest validated knowledge catalog.
#[derive(Debug)]
pub struct KnowledgeCatalogStore {
    file: Mutex<File>,
    path: PathBuf,
}

impl KnowledgeCatalogStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, MemoryStoreError> {
        Self::open_with_mode(path.as_ref(), true)
    }

    pub fn open_existing(path: impl AsRef<Path>) -> Result<Self, MemoryStoreError> {
        Self::open_with_mode(path.as_ref(), false)
    }

    fn open_with_mode(path: &Path, create: bool) -> Result<Self, MemoryStoreError> {
        let file_name = path.file_name().ok_or_else(|| {
            MemoryStoreError::new(
                MemoryStoreErrorKind::InvalidPath,
                "ledger path has no file name",
            )
        })?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .canonicalize()
            .map_err(|e| MemoryStoreError::new(MemoryStoreErrorKind::InvalidPath, e.to_string()))?;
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
                        "ledger must be private and have no hard links",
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
            .map_err(|e| MemoryStoreError::new(MemoryStoreErrorKind::InvalidPath, e.to_string()))?;
        if !file.metadata()?.is_file() || file.metadata()?.len() > MAX_CATALOG_LEDGER_BYTES {
            return Err(MemoryStoreError::new(
                MemoryStoreErrorKind::InvalidPath,
                "ledger is not a regular file or exceeds the size limit",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let metadata = file.metadata()?;
            if metadata.nlink() > 1 || metadata.mode() & 0o077 != 0 {
                return Err(MemoryStoreError::new(
                    MemoryStoreErrorKind::InvalidPath,
                    "ledger must be private and have no hard links",
                ));
            }
        }
        FileExt::lock_exclusive(&file)
            .map_err(|e| MemoryStoreError::new(MemoryStoreErrorKind::Lock, e.to_string()))?;
        let mut locked = file;
        let verified = load_state(&mut locked);
        let unlocked = FileExt::unlock(&locked)
            .map_err(|e| MemoryStoreError::new(MemoryStoreErrorKind::Lock, e.to_string()));
        verified?;
        unlocked?;
        Ok(Self {
            file: Mutex::new(locked),
            path,
        })
    }

    pub fn insert(&self, catalog: KnowledgeCatalog) -> Result<(), MemoryStoreError> {
        catalog.validate().map_err(|e| invalid(e.to_string()))?;
        self.with_exclusive(|file| {
            let state = load_state(file)?;
            if state.catalog.is_some() {
                return Err(invalid("knowledge catalog already exists"));
            }
            append_catalog(file, &state, catalog)
        })
    }

    /// Replaces the canonical snapshot by appending a validated full snapshot.
    pub fn put(&self, catalog: KnowledgeCatalog) -> Result<(), MemoryStoreError> {
        catalog.validate().map_err(|e| invalid(e.to_string()))?;
        self.with_exclusive(|file| {
            let state = load_state(file)?;
            append_catalog(file, &state, catalog)
        })
    }

    pub fn get(&self) -> Result<KnowledgeCatalog, MemoryStoreError> {
        self.with_shared(|file| {
            load_state(file)?.catalog.ok_or_else(|| {
                MemoryStoreError::new(
                    MemoryStoreErrorKind::NotFound,
                    "knowledge catalog does not exist",
                )
            })
        })
    }

    pub fn delete_source(
        &self,
        source_id: &str,
        occurred_at_unix_ms: u64,
    ) -> Result<bool, MemoryStoreError> {
        self.with_exclusive(|file| {
            let state = load_state(file)?;
            let mut catalog = state.catalog.clone().ok_or_else(|| {
                MemoryStoreError::new(
                    MemoryStoreErrorKind::NotFound,
                    "knowledge catalog does not exist",
                )
            })?;
            let changed = catalog
                .delete_source(source_id, occurred_at_unix_ms)
                .map_err(|e| invalid(e.to_string()))?;
            if changed {
                append_catalog(file, &state, catalog)?;
            }
            Ok(changed)
        })
    }

    pub fn delete_chunk(&self, chunk_id: &str) -> Result<bool, MemoryStoreError> {
        self.with_exclusive(|file| {
            let state = load_state(file)?;
            let mut catalog = state.catalog.clone().ok_or_else(|| {
                MemoryStoreError::new(
                    MemoryStoreErrorKind::NotFound,
                    "knowledge catalog does not exist",
                )
            })?;
            let changed = catalog.delete_chunk(chunk_id);
            if changed {
                append_catalog(file, &state, catalog)?;
            }
            Ok(changed)
        })
    }

    pub fn verify(&self) -> Result<(u64, String), MemoryStoreError> {
        self.with_shared(|file| {
            let state = load_state(file)?;
            Ok((state.record_count, state.head_hash))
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
            MemoryStoreError::new(
                MemoryStoreErrorKind::Lock,
                "knowledge catalog mutex poisoned",
            )
        })?;
        FileExt::lock_exclusive(&*file)
            .map_err(|e| MemoryStoreError::new(MemoryStoreErrorKind::Lock, e.to_string()))?;
        let result = operation(&mut file);
        let unlock = FileExt::unlock(&*file)
            .map_err(|e| MemoryStoreError::new(MemoryStoreErrorKind::Lock, e.to_string()));
        match (result, unlock) {
            (Ok(v), Ok(())) => Ok(v),
            (Err(e), _) => Err(e),
            (Ok(_), Err(e)) => Err(e),
        }
    }

    fn with_shared<T>(
        &self,
        operation: impl FnOnce(&mut File) -> Result<T, MemoryStoreError>,
    ) -> Result<T, MemoryStoreError> {
        let mut file = self.file.lock().map_err(|_| {
            MemoryStoreError::new(
                MemoryStoreErrorKind::Lock,
                "knowledge catalog mutex poisoned",
            )
        })?;
        FileExt::lock_shared(&*file)
            .map_err(|e| MemoryStoreError::new(MemoryStoreErrorKind::Lock, e.to_string()))?;
        let result = operation(&mut file);
        let unlock = FileExt::unlock(&*file)
            .map_err(|e| MemoryStoreError::new(MemoryStoreErrorKind::Lock, e.to_string()));
        match (result, unlock) {
            (Ok(v), Ok(())) => Ok(v),
            (Err(e), _) => Err(e),
            (Ok(_), Err(e)) => Err(e),
        }
    }
}

fn invalid(message: impl Into<String>) -> MemoryStoreError {
    MemoryStoreError::new(MemoryStoreErrorKind::InvalidRecord, message)
}

fn append_catalog(
    file: &mut File,
    state: &CatalogState,
    catalog: KnowledgeCatalog,
) -> Result<(), MemoryStoreError> {
    if state.record_count >= MAX_CATALOG_RECORDS {
        return Err(MemoryStoreError::new(
            MemoryStoreErrorKind::LedgerFull,
            "knowledge catalog ledger record limit reached",
        ));
    }
    let sequence = state.record_count + 1;
    let payload = HashPayload {
        sequence,
        catalog: &catalog,
        previous_hash: &state.head_hash,
    };
    let hash = digest(&serde_json::to_vec(&payload)?);
    let record = CatalogRecord {
        sequence,
        catalog,
        previous_hash: state.head_hash.clone(),
        hash,
    };
    let mut bytes = serde_json::to_vec(&record)?;
    if bytes.len() > MAX_CATALOG_RECORD_BYTES {
        return Err(MemoryStoreError::new(
            MemoryStoreErrorKind::RecordTooLarge,
            "knowledge catalog snapshot exceeds record limit",
        ));
    }
    bytes.push(b'\n');
    let size = file.metadata()?.len();
    if size.saturating_add(bytes.len() as u64) > MAX_CATALOG_LEDGER_BYTES {
        return Err(MemoryStoreError::new(
            MemoryStoreErrorKind::LedgerFull,
            "knowledge catalog ledger size limit reached",
        ));
    }
    file.seek(SeekFrom::End(0))?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    Ok(())
}

fn load_state(file: &mut File) -> Result<CatalogState, MemoryStoreError> {
    let size = file.metadata()?.len();
    if size > MAX_CATALOG_LEDGER_BYTES {
        return Err(MemoryStoreError::new(
            MemoryStoreErrorKind::CorruptLedger,
            "knowledge catalog ledger exceeds size limit",
        ));
    }
    file.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::with_capacity(size as usize);
    (&mut *file)
        .take(MAX_CATALOG_LEDGER_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 != size || (!bytes.is_empty() && !bytes.ends_with(b"\n")) {
        return Err(MemoryStoreError::new(
            MemoryStoreErrorKind::CorruptLedger,
            "knowledge catalog ledger is truncated",
        ));
    }
    let mut state = CatalogState {
        head_hash: GENESIS_HASH.to_owned(),
        ..CatalogState::default()
    };
    for line in bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        if line.len() > MAX_CATALOG_RECORD_BYTES {
            return Err(MemoryStoreError::new(
                MemoryStoreErrorKind::CorruptLedger,
                "knowledge catalog record exceeds size limit",
            ));
        }
        let record: CatalogRecord = serde_json::from_slice(line).map_err(|_| {
            MemoryStoreError::new(
                MemoryStoreErrorKind::CorruptLedger,
                "invalid knowledge catalog record",
            )
        })?;
        if record.sequence != state.record_count + 1 || record.previous_hash != state.head_hash {
            return Err(MemoryStoreError::new(
                MemoryStoreErrorKind::CorruptLedger,
                "knowledge catalog sequence or chain link is invalid",
            ));
        }
        record.catalog.validate().map_err(|e| {
            MemoryStoreError::new(MemoryStoreErrorKind::CorruptLedger, e.to_string())
        })?;
        let payload = HashPayload {
            sequence: record.sequence,
            catalog: &record.catalog,
            previous_hash: &record.previous_hash,
        };
        if digest(&serde_json::to_vec(&payload)?) != record.hash {
            return Err(MemoryStoreError::new(
                MemoryStoreErrorKind::CorruptLedger,
                "knowledge catalog hash mismatch",
            ));
        }
        state.catalog = Some(record.catalog);
        state.record_count = record.sequence;
        state.head_hash = record.hash;
        if state.record_count > MAX_CATALOG_RECORDS {
            return Err(MemoryStoreError::new(
                MemoryStoreErrorKind::CorruptLedger,
                "knowledge catalog record count exceeds limit",
            ));
        }
    }
    file.seek(SeekFrom::End(0))?;
    Ok(state)
}

fn digest(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let mut output = String::with_capacity(64);
    for byte in hasher.finalize() {
        output.push_str(&format!("{byte:02x}"));
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use danai_core::knowledge::{
        EvidenceChunk, EvidenceTrust, KnowledgeSource, KnowledgeSourceKind,
    };
    use std::fs;

    fn temp_path(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "danai-knowledge-store-{label}-{}.jsonl",
            std::process::id()
        ))
    }
    fn digest_text(value: &str) -> String {
        digest(value.as_bytes())
    }
    fn catalog() -> KnowledgeCatalog {
        let source = KnowledgeSource::new(
            KnowledgeSourceKind::RepositoryFile,
            "repo://org/project/lib.rs",
            Some("rev-a".to_owned()),
            digest_text("source"),
            10,
            20,
            Some("text/plain".to_owned()),
            Some("rust".to_owned()),
            EvidenceTrust::Untrusted,
        )
        .expect("source");
        let chunk = EvidenceChunk::new(
            source.id.clone(),
            0,
            Some("src/lib.rs".to_owned()),
            None,
            None,
            0,
            8,
            Some(1),
            Some(1),
            "content",
        )
        .expect("chunk");
        KnowledgeCatalog::new(vec![source], vec![chunk]).expect("catalog")
    }

    #[test]
    fn persists_and_reopens_catalog_snapshots() {
        let path = temp_path("reopen");
        let store = KnowledgeCatalogStore::open(&path).expect("open");
        let expected = catalog();
        store.insert(expected.clone()).expect("insert");
        assert_eq!(store.get().expect("get"), expected);
        assert_eq!(store.verify().expect("verify").0, 1);
        drop(store);
        let reopened = KnowledgeCatalogStore::open_existing(&path).expect("reopen");
        assert_eq!(reopened.get().expect("reopened catalog"), expected);
        drop(reopened);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn deletion_is_durable_idempotent_and_exact() {
        let path = temp_path("delete");
        let store = KnowledgeCatalogStore::open(&path).expect("open");
        let initial = catalog();
        let source_id = initial.sources[0].id.clone();
        let chunk_id = initial.chunks[0].id.clone();
        store.insert(initial).expect("insert");
        assert!(store.delete_chunk(&chunk_id).expect("delete chunk"));
        assert!(
            !store
                .delete_chunk(&chunk_id)
                .expect("repeat chunk deletion")
        );
        assert!(store.delete_source(&source_id, 30).expect("delete source"));
        assert!(
            !store
                .delete_source(&source_id, 40)
                .expect("repeat source deletion")
        );
        assert_eq!(store.get().expect("catalog").chunks.len(), 0);
        assert_eq!(store.verify().expect("verify").0, 3);
        drop(store);
        let reopened = KnowledgeCatalogStore::open_existing(&path).expect("reopen");
        assert_eq!(
            reopened.get().expect("reopened").sources[0].lifecycle,
            danai_core::knowledge::SourceLifecycle::Deleted
        );
        drop(reopened);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_stale_source_deletion_without_appending() {
        let path = temp_path("stale");
        let store = KnowledgeCatalogStore::open(&path).expect("open");
        let initial = catalog();
        let source_id = initial.sources[0].id.clone();
        store.insert(initial).expect("insert");
        assert_eq!(
            store.delete_source(&source_id, 19).expect_err("stale").kind,
            MemoryStoreErrorKind::InvalidRecord
        );
        assert_eq!(store.verify().expect("verify").0, 1);
        drop(store);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_tampered_or_truncated_ledger() {
        let path = temp_path("corrupt");
        let store = KnowledgeCatalogStore::open(&path).expect("open");
        store.insert(catalog()).expect("insert");
        drop(store);
        let mut bytes = fs::read(&path).expect("read");
        let position = bytes
            .windows(b"content".len())
            .position(|window| window == b"content")
            .expect("content");
        bytes[position] = b'X';
        fs::write(&path, bytes).expect("tamper");
        assert_eq!(
            KnowledgeCatalogStore::open_existing(&path)
                .expect_err("corrupt")
                .kind,
            MemoryStoreErrorKind::CorruptLedger
        );
        let _ = fs::remove_file(path);
    }

    #[test]
    fn open_existing_does_not_create_missing_ledger() {
        let path = temp_path("missing");
        assert!(KnowledgeCatalogStore::open_existing(&path).is_err());
        assert!(!path.exists());
    }
}
