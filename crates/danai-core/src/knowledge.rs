//! Versioned, provider-neutral engineering knowledge and evidence contracts.
//!
//! These types describe provenance and indexing state only. They do not access
//! repositories, persist data, call providers, or authorize model/tool actions.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::error::Error;
use std::fmt::{Display, Formatter};

pub const KNOWLEDGE_SCHEMA_VERSION: u16 = 1;
pub const MAX_SOURCE_URI_BYTES: usize = 2 * 1024;
pub const MAX_SOURCE_REVISION_BYTES: usize = 256;
pub const MAX_CONTENT_HASH_BYTES: usize = 64;
pub const MAX_EVIDENCE_PATH_BYTES: usize = 4 * 1024;
pub const MAX_EVIDENCE_LABEL_BYTES: usize = 512;
pub const MAX_EVIDENCE_CONTENT_BYTES: usize = 256 * 1024;
pub const MAX_KNOWLEDGE_SOURCES: usize = 10_000;
pub const MAX_EVIDENCE_CHUNKS: usize = 100_000;
pub const MAX_KNOWLEDGE_CATALOG_CONTENT_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_KNOWLEDGE_CATALOG_JSON_BYTES: usize = 16 * 1024 * 1024;

/// Stable source identity category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeSourceKind {
    RepositoryFile,
    Documentation,
    Issue,
    PullRequest,
    Commit,
    CiArtifact,
}

/// Evidence trust is descriptive metadata, never an authorization decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceTrust {
    Untrusted,
    Reviewed,
    Verified,
}

/// Current indexing state for one source revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IndexingState {
    Pending,
    Indexed,
    PartialFailure,
    Failed,
    Stale,
    Deleted,
}

/// Lifecycle of a source in the knowledge corpus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceLifecycle {
    Active,
    Stale,
    Deleted,
}

/// Provenance-bearing identity and metadata for one source revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeSource {
    pub id: String,
    pub kind: KnowledgeSourceKind,
    pub uri: String,
    pub revision: Option<String>,
    pub content_hash: String,
    pub created_at_unix_ms: u64,
    pub updated_at_unix_ms: u64,
    pub media_type: Option<String>,
    pub language: Option<String>,
    pub trust: EvidenceTrust,
    pub indexing_state: IndexingState,
    pub lifecycle: SourceLifecycle,
}

impl KnowledgeSource {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        kind: KnowledgeSourceKind,
        uri: impl Into<String>,
        revision: Option<String>,
        content_hash: impl Into<String>,
        created_at_unix_ms: u64,
        updated_at_unix_ms: u64,
        media_type: Option<String>,
        language: Option<String>,
        trust: EvidenceTrust,
    ) -> Result<Self, KnowledgeError> {
        let uri = uri.into();
        let content_hash = content_hash.into();
        validate_bounded_text(&uri, MAX_SOURCE_URI_BYTES, false)?;
        validate_optional_text(revision.as_deref(), MAX_SOURCE_REVISION_BYTES)?;
        validate_hash(&content_hash)?;
        validate_optional_text(media_type.as_deref(), MAX_EVIDENCE_LABEL_BYTES)?;
        validate_optional_text(language.as_deref(), MAX_EVIDENCE_LABEL_BYTES)?;
        if updated_at_unix_ms < created_at_unix_ms {
            return Err(KnowledgeError::InvalidTimestampRange);
        }

        let id = source_identity(kind, &uri, revision.as_deref());
        Ok(Self {
            id,
            kind,
            uri,
            revision,
            content_hash,
            created_at_unix_ms,
            updated_at_unix_ms,
            media_type,
            language,
            trust,
            indexing_state: IndexingState::Pending,
            lifecycle: SourceLifecycle::Active,
        })
    }

    pub fn validate(&self) -> Result<(), KnowledgeError> {
        validate_bounded_text(&self.uri, MAX_SOURCE_URI_BYTES, false)?;
        validate_optional_text(self.revision.as_deref(), MAX_SOURCE_REVISION_BYTES)?;
        validate_hash(&self.content_hash)?;
        validate_optional_text(self.media_type.as_deref(), MAX_EVIDENCE_LABEL_BYTES)?;
        validate_optional_text(self.language.as_deref(), MAX_EVIDENCE_LABEL_BYTES)?;
        if self.updated_at_unix_ms < self.created_at_unix_ms {
            return Err(KnowledgeError::InvalidTimestampRange);
        }
        if self.id != source_identity(self.kind, &self.uri, self.revision.as_deref()) {
            return Err(KnowledgeError::SourceIdentityMismatch);
        }
        if (self.lifecycle == SourceLifecycle::Deleted)
            != (self.indexing_state == IndexingState::Deleted)
            || (self.lifecycle == SourceLifecycle::Stale)
                != (self.indexing_state == IndexingState::Stale)
        {
            return Err(KnowledgeError::InconsistentLifecycle);
        }
        Ok(())
    }
}

/// One bounded evidence chunk with exact source offsets and a provenance link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceChunk {
    pub id: String,
    pub source_id: String,
    pub ordinal: u32,
    pub path: Option<String>,
    pub symbol: Option<String>,
    pub section: Option<String>,
    pub byte_start: u64,
    pub byte_end: u64,
    pub line_start: Option<u32>,
    pub line_end: Option<u32>,
    pub content: String,
    pub content_hash: String,
}

impl EvidenceChunk {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        source_id: impl Into<String>,
        ordinal: u32,
        path: Option<String>,
        symbol: Option<String>,
        section: Option<String>,
        byte_start: u64,
        byte_end: u64,
        line_start: Option<u32>,
        line_end: Option<u32>,
        content: impl Into<String>,
    ) -> Result<Self, KnowledgeError> {
        let source_id = source_id.into();
        let content = content.into();
        validate_hash(&source_id)?;
        validate_evidence_path(path.as_deref())?;
        validate_optional_text(symbol.as_deref(), MAX_EVIDENCE_LABEL_BYTES)?;
        validate_optional_text(section.as_deref(), MAX_EVIDENCE_LABEL_BYTES)?;
        validate_content(&content)?;
        validate_offsets(byte_start, byte_end, line_start, line_end)?;
        let content_hash = digest_hex(content.as_bytes());
        let id = chunk_identity(&source_id, ordinal, byte_start, byte_end, &content_hash);

        Ok(Self {
            id,
            source_id,
            ordinal,
            path,
            symbol,
            section,
            byte_start,
            byte_end,
            line_start,
            line_end,
            content,
            content_hash,
        })
    }

    pub fn validate(&self) -> Result<(), KnowledgeError> {
        validate_hash(&self.source_id)?;
        validate_evidence_path(self.path.as_deref())?;
        validate_optional_text(self.symbol.as_deref(), MAX_EVIDENCE_LABEL_BYTES)?;
        validate_optional_text(self.section.as_deref(), MAX_EVIDENCE_LABEL_BYTES)?;
        validate_content(&self.content)?;
        validate_offsets(
            self.byte_start,
            self.byte_end,
            self.line_start,
            self.line_end,
        )?;
        let expected_hash = digest_hex(self.content.as_bytes());
        if self.content_hash != expected_hash {
            return Err(KnowledgeError::ContentHashMismatch);
        }
        let expected_id = chunk_identity(
            &self.source_id,
            self.ordinal,
            self.byte_start,
            self.byte_end,
            &self.content_hash,
        );
        if self.id != expected_id {
            return Err(KnowledgeError::ChunkIdentityMismatch);
        }
        Ok(())
    }
}

/// Versioned, deterministic collection of source metadata and evidence chunks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeCatalog {
    pub schema_version: u16,
    pub sources: Vec<KnowledgeSource>,
    pub chunks: Vec<EvidenceChunk>,
}

impl KnowledgeCatalog {
    pub fn new(
        mut sources: Vec<KnowledgeSource>,
        mut chunks: Vec<EvidenceChunk>,
    ) -> Result<Self, KnowledgeError> {
        sources.sort_by(|left, right| left.id.cmp(&right.id));
        chunks.sort_by(|left, right| {
            left.source_id
                .cmp(&right.source_id)
                .then(left.ordinal.cmp(&right.ordinal))
                .then(left.id.cmp(&right.id))
        });
        let catalog = Self {
            schema_version: KNOWLEDGE_SCHEMA_VERSION,
            sources,
            chunks,
        };
        catalog.validate()?;
        Ok(catalog)
    }

    pub fn validate(&self) -> Result<(), KnowledgeError> {
        if self.schema_version != KNOWLEDGE_SCHEMA_VERSION {
            return Err(KnowledgeError::UnsupportedSchemaVersion);
        }
        if self.sources.len() > MAX_KNOWLEDGE_SOURCES || self.chunks.len() > MAX_EVIDENCE_CHUNKS {
            return Err(KnowledgeError::CatalogTooLarge);
        }

        let mut payload_bytes = 0usize;
        let mut previous_source: Option<&str> = None;
        for source in &self.sources {
            source.validate()?;
            if previous_source == Some(source.id.as_str()) {
                return Err(KnowledgeError::DuplicateSourceId);
            }
            if previous_source.is_some_and(|previous| previous > source.id.as_str()) {
                return Err(KnowledgeError::NonCanonicalOrder);
            }
            previous_source = Some(&source.id);
            payload_bytes = payload_bytes
                .checked_add(source.uri.len())
                .and_then(|total| {
                    total.checked_add(source.revision.as_ref().map_or(0, String::len))
                })
                .and_then(|total| total.checked_add(source.content_hash.len()))
                .ok_or(KnowledgeError::CatalogTooLarge)?;
        }

        let mut previous_chunk: Option<(&str, u32, &str)> = None;
        for chunk in &self.chunks {
            chunk.validate()?;
            let key = (chunk.source_id.as_str(), chunk.ordinal, chunk.id.as_str());
            if previous_chunk == Some(key) {
                return Err(KnowledgeError::DuplicateChunkId);
            }
            if previous_chunk.is_some_and(|previous| previous > key) {
                return Err(KnowledgeError::NonCanonicalOrder);
            }
            if self
                .sources
                .binary_search_by(|source| source.id.as_str().cmp(chunk.source_id.as_str()))
                .is_err()
            {
                return Err(KnowledgeError::UnknownSource);
            }
            previous_chunk = Some(key);
            payload_bytes = payload_bytes
                .checked_add(chunk.content.len())
                .and_then(|total| total.checked_add(chunk.path.as_ref().map_or(0, String::len)))
                .and_then(|total| total.checked_add(chunk.symbol.as_ref().map_or(0, String::len)))
                .and_then(|total| total.checked_add(chunk.section.as_ref().map_or(0, String::len)))
                .ok_or(KnowledgeError::CatalogTooLarge)?;
            if payload_bytes > MAX_KNOWLEDGE_CATALOG_CONTENT_BYTES {
                return Err(KnowledgeError::CatalogTooLarge);
            }
        }
        if payload_bytes > MAX_KNOWLEDGE_CATALOG_CONTENT_BYTES {
            return Err(KnowledgeError::CatalogTooLarge);
        }
        Ok(())
    }

    /// Marks a source revision deleted and removes all of its evidence chunks.
    ///
    /// This is an in-memory domain operation only. A persistent catalog owner must
    /// durably store the returned catalog before reporting deletion as complete.
    /// Repeated deletion is idempotent and does not rewrite the timestamp.
    pub fn delete_source(
        &mut self,
        source_id: &str,
        occurred_at_unix_ms: u64,
    ) -> Result<bool, KnowledgeError> {
        let Some(source) = self
            .sources
            .iter_mut()
            .find(|source| source.id == source_id)
        else {
            return Ok(false);
        };
        if source.lifecycle == SourceLifecycle::Deleted {
            return Ok(false);
        }
        if occurred_at_unix_ms < source.updated_at_unix_ms {
            return Err(KnowledgeError::StaleDeletionTimestamp);
        }

        source.lifecycle = SourceLifecycle::Deleted;
        source.indexing_state = IndexingState::Deleted;
        source.updated_at_unix_ms = occurred_at_unix_ms;
        self.chunks.retain(|chunk| chunk.source_id != source_id);
        self.validate()?;
        Ok(true)
    }

    /// Removes one evidence chunk by its stable identity.
    ///
    /// The caller must persist the updated catalog before acknowledging the
    /// corresponding EvidenceChunk deletion target.
    pub fn delete_chunk(&mut self, chunk_id: &str) -> bool {
        let original_len = self.chunks.len();
        self.chunks.retain(|chunk| chunk.id != chunk_id);
        self.chunks.len() != original_len
    }

    pub fn to_json(&self) -> Result<String, KnowledgeError> {
        self.validate()?;
        let json =
            serde_json::to_string(self).map_err(|_| KnowledgeError::InvalidSerializedData)?;
        if json.len() > MAX_KNOWLEDGE_CATALOG_JSON_BYTES {
            return Err(KnowledgeError::SerializedDataTooLarge);
        }
        Ok(json)
    }

    pub fn from_json(json: &str) -> Result<Self, KnowledgeError> {
        if json.len() > MAX_KNOWLEDGE_CATALOG_JSON_BYTES {
            return Err(KnowledgeError::SerializedDataTooLarge);
        }
        let catalog: Self =
            serde_json::from_str(json).map_err(|_| KnowledgeError::InvalidSerializedData)?;
        catalog.validate()?;
        Ok(catalog)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KnowledgeError {
    InvalidText,
    TextTooLarge,
    InvalidHash,
    InvalidTimestampRange,
    InvalidOffsets,
    SourceIdentityMismatch,
    ChunkIdentityMismatch,
    ContentHashMismatch,
    InconsistentLifecycle,
    DuplicateSourceId,
    DuplicateChunkId,
    UnknownSource,
    NonCanonicalOrder,
    CatalogTooLarge,
    UnsupportedSchemaVersion,
    SerializedDataTooLarge,
    InvalidSerializedData,
    StaleDeletionTimestamp,
}

impl Display for KnowledgeError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "knowledge contract validation failed: {self:?}")
    }
}

impl Error for KnowledgeError {}

fn validate_bounded_text(
    value: &str,
    maximum: usize,
    allow_empty: bool,
) -> Result<(), KnowledgeError> {
    if (!allow_empty && value.trim().is_empty()) || value.len() > maximum {
        return Err(if value.len() > maximum {
            KnowledgeError::TextTooLarge
        } else {
            KnowledgeError::InvalidText
        });
    }
    if value.chars().any(char::is_control) {
        return Err(KnowledgeError::InvalidText);
    }
    Ok(())
}

fn validate_optional_text(value: Option<&str>, maximum: usize) -> Result<(), KnowledgeError> {
    if let Some(value) = value {
        validate_bounded_text(value, maximum, false)?;
    }
    Ok(())
}

fn validate_evidence_path(value: Option<&str>) -> Result<(), KnowledgeError> {
    let Some(path) = value else {
        return Ok(());
    };
    validate_bounded_text(path, MAX_EVIDENCE_PATH_BYTES, false)?;
    if path.starts_with('/')
        || path.contains('\\')
        || path.contains(':')
        || path
            .split('/')
            .any(|component| component.is_empty() || matches!(component, "." | ".."))
    {
        return Err(KnowledgeError::InvalidText);
    }
    Ok(())
}

fn validate_content(value: &str) -> Result<(), KnowledgeError> {
    if value.len() > MAX_EVIDENCE_CONTENT_BYTES {
        return Err(KnowledgeError::TextTooLarge);
    }
    if value.chars().any(|character| {
        character == '\0' || (character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
    }) {
        return Err(KnowledgeError::InvalidText);
    }
    Ok(())
}

fn validate_hash(value: &str) -> Result<(), KnowledgeError> {
    if value.len() != MAX_CONTENT_HASH_BYTES
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(KnowledgeError::InvalidHash);
    }
    Ok(())
}

fn validate_offsets(
    byte_start: u64,
    byte_end: u64,
    line_start: Option<u32>,
    line_end: Option<u32>,
) -> Result<(), KnowledgeError> {
    if byte_start >= byte_end
        || line_start.is_some() != line_end.is_some()
        || line_start
            .zip(line_end)
            .is_some_and(|(start, end)| start == 0 || start > end)
    {
        return Err(KnowledgeError::InvalidOffsets);
    }
    Ok(())
}

fn source_identity(kind: KnowledgeSourceKind, uri: &str, revision: Option<&str>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"DANAI-KNOWLEDGE-SOURCE-V1\0");
    let kind_name = match kind {
        KnowledgeSourceKind::RepositoryFile => "repository_file",
        KnowledgeSourceKind::Documentation => "documentation",
        KnowledgeSourceKind::Issue => "issue",
        KnowledgeSourceKind::PullRequest => "pull_request",
        KnowledgeSourceKind::Commit => "commit",
        KnowledgeSourceKind::CiArtifact => "ci_artifact",
    };
    hasher.update(kind_name.as_bytes());
    hasher.update([0]);
    hasher.update(uri.as_bytes());
    hasher.update([0]);
    if let Some(revision) = revision {
        hasher.update(revision.as_bytes());
    }
    digest_hex(hasher.finalize())
}

fn chunk_identity(
    source_id: &str,
    ordinal: u32,
    byte_start: u64,
    byte_end: u64,
    content_hash: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"DANAI-EVIDENCE-CHUNK-V1\0");
    hasher.update(source_id.as_bytes());
    hasher.update(ordinal.to_be_bytes());
    hasher.update(byte_start.to_be_bytes());
    hasher.update(byte_end.to_be_bytes());
    hasher.update(content_hash.as_bytes());
    digest_hex(hasher.finalize())
}

fn digest_hex(bytes: impl AsRef<[u8]>) -> String {
    let digest = Sha256::digest(bytes);
    let mut output = String::with_capacity(digest.len() * 2);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for byte in digest {
        output.push(char::from(HEX[usize::from(byte >> 4)]));
        output.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_source(uri: &str, hash: &str) -> KnowledgeSource {
        KnowledgeSource::new(
            KnowledgeSourceKind::RepositoryFile,
            uri,
            Some("abc123".to_owned()),
            hash,
            100,
            200,
            Some("text/plain".to_owned()),
            Some("rust".to_owned()),
            EvidenceTrust::Untrusted,
        )
        .expect("valid source")
    }

    fn content_hash(content: &str) -> String {
        digest_hex(content.as_bytes())
    }

    fn chunk(source: &KnowledgeSource, ordinal: u32, content: &str) -> EvidenceChunk {
        EvidenceChunk::new(
            source.id.clone(),
            ordinal,
            Some("src/lib.rs".to_owned()),
            Some("example".to_owned()),
            None,
            0,
            content.len() as u64 + 1,
            Some(1),
            Some(1),
            content,
        )
        .expect("valid evidence chunk")
    }

    #[test]
    fn source_identity_is_stable_for_the_same_source_revision() {
        assert_eq!(
            make_source("repo://owner/project/src/lib.rs", &content_hash("v1")).id,
            make_source("repo://owner/project/src/lib.rs", &content_hash("v2")).id
        );
        assert_ne!(
            make_source("repo://owner/project/src/lib.rs", &content_hash("v1")).id,
            make_source("repo://owner/project/src/main.rs", &content_hash("v1")).id
        );
    }

    #[test]
    fn rejects_malformed_source_metadata_and_timestamps() {
        assert_eq!(
            KnowledgeSource::new(
                KnowledgeSourceKind::Documentation,
                " ",
                None,
                content_hash("doc"),
                1,
                1,
                None,
                None,
                EvidenceTrust::Untrusted,
            ),
            Err(KnowledgeError::InvalidText)
        );
        assert_eq!(
            KnowledgeSource::new(
                KnowledgeSourceKind::Documentation,
                "https://example.test/doc",
                None,
                "not-a-digest",
                1,
                1,
                None,
                None,
                EvidenceTrust::Untrusted,
            ),
            Err(KnowledgeError::InvalidHash)
        );
        assert_eq!(
            KnowledgeSource::new(
                KnowledgeSourceKind::Documentation,
                "https://example.test/doc",
                None,
                content_hash("doc"),
                2,
                1,
                None,
                None,
                EvidenceTrust::Untrusted,
            ),
            Err(KnowledgeError::InvalidTimestampRange)
        );
    }

    #[test]
    fn validates_evidence_provenance_and_source_offsets() {
        let source = make_source("repo://owner/project/src/lib.rs", &content_hash("source"));
        let evidence = chunk(&source, 0, "fn example() {\n    true\n}\n");
        evidence.validate().expect("valid evidence");
        assert!(evidence.content.contains('\n'));
        assert_eq!(evidence.source_id, source.id);
        assert_eq!(evidence.path.as_deref(), Some("src/lib.rs"));
        assert_eq!(
            EvidenceChunk::new(source.id, 1, None, None, None, 5, 5, None, None, "invalid",),
            Err(KnowledgeError::InvalidOffsets)
        );
    }

    #[test]
    fn rejects_noncanonical_evidence_paths() {
        let source = make_source("repo://owner/project/a.rs", &content_hash("source"));
        assert_eq!(
            EvidenceChunk::new(
                source.id,
                0,
                Some("../outside.rs".to_owned()),
                None,
                None,
                0,
                1,
                None,
                None,
                "content",
            ),
            Err(KnowledgeError::InvalidText)
        );
    }

    #[test]
    fn rejects_nul_bytes_in_evidence_content() {
        let source = make_source("repo://owner/project/a.rs", &content_hash("source"));
        assert_eq!(
            EvidenceChunk::new(source.id, 0, None, None, None, 0, 1, None, None, "\0",),
            Err(KnowledgeError::InvalidText)
        );
    }

    #[test]
    fn catalog_sorts_records_and_rejects_duplicate_source_ids() {
        let first = make_source("repo://owner/project/a.rs", &content_hash("a"));
        let duplicate = make_source("repo://owner/project/a.rs", &content_hash("changed"));
        assert_eq!(
            KnowledgeCatalog::new(vec![first, duplicate], Vec::new()),
            Err(KnowledgeError::DuplicateSourceId)
        );
    }

    #[test]
    fn catalog_rejects_duplicate_chunks_and_unknown_sources() {
        let source = make_source("repo://owner/project/a.rs", &content_hash("source"));
        let evidence = chunk(&source, 0, "fn a() {}");
        assert_eq!(
            KnowledgeCatalog::new(vec![source.clone()], vec![evidence.clone(), evidence]),
            Err(KnowledgeError::DuplicateChunkId)
        );
        let orphan = chunk(
            &make_source("repo://owner/project/orphan.rs", &content_hash("orphan")),
            0,
            "orphan",
        );
        assert_eq!(
            KnowledgeCatalog::new(vec![source], vec![orphan]),
            Err(KnowledgeError::UnknownSource)
        );
    }

    #[test]
    fn serializes_deterministically_and_round_trips_current_schema() {
        let source = make_source("repo://owner/project/a.rs", &content_hash("source"));
        let evidence = chunk(&source, 0, "fn a() {}");
        let catalog = KnowledgeCatalog::new(vec![source], vec![evidence]).expect("catalog");
        let first = catalog.to_json().expect("serialized");
        let second = catalog.to_json().expect("serialized again");
        assert_eq!(first, second);
        assert_eq!(KnowledgeCatalog::from_json(&first), Ok(catalog));
    }

    #[test]
    fn deleting_source_removes_chunks_and_marks_source_deleted_idempotently() {
        let source = make_source("repo://owner/project/delete.rs", &content_hash("source"));
        let evidence = chunk(&source, 0, "fn secret() {}");
        let mut catalog =
            KnowledgeCatalog::new(vec![source.clone()], vec![evidence]).expect("catalog");

        assert!(
            catalog
                .delete_source(&source.id, 300)
                .expect("delete source")
        );
        assert_eq!(catalog.chunks.len(), 0);
        let deleted = catalog
            .sources
            .first()
            .expect("source retained as tombstone");
        assert_eq!(deleted.lifecycle, SourceLifecycle::Deleted);
        assert_eq!(deleted.indexing_state, IndexingState::Deleted);
        assert_eq!(deleted.updated_at_unix_ms, 300);
        catalog.validate().expect("valid deleted catalog");

        assert!(
            !catalog
                .delete_source(&source.id, 400)
                .expect("idempotent delete")
        );
        assert_eq!(catalog.sources[0].updated_at_unix_ms, 300);
        assert!(
            !catalog
                .delete_source("missing-source", 400)
                .expect("missing source")
        );
    }

    #[test]
    fn source_deletion_rejects_stale_timestamp_without_mutation() {
        let source = make_source(
            "repo://owner/project/stale-delete.rs",
            &content_hash("source"),
        );
        let evidence = chunk(&source, 0, "fn retained() {}");
        let mut catalog =
            KnowledgeCatalog::new(vec![source.clone()], vec![evidence]).expect("catalog");

        assert_eq!(
            catalog.delete_source(&source.id, 199),
            Err(KnowledgeError::StaleDeletionTimestamp)
        );
        assert_eq!(catalog.sources[0].lifecycle, SourceLifecycle::Active);
        assert_eq!(catalog.chunks.len(), 1);
    }

    #[test]
    fn deleting_chunk_removes_only_the_exact_chunk() {
        let source = make_source("repo://owner/project/chunks.rs", &content_hash("source"));
        let first = chunk(&source, 0, "fn first() {}");
        let second = chunk(&source, 1, "fn second() {}");
        let mut catalog = KnowledgeCatalog::new(vec![source], vec![first.clone(), second.clone()])
            .expect("catalog");

        assert!(catalog.delete_chunk(&first.id));
        assert_eq!(catalog.chunks, vec![second]);
        assert!(!catalog.delete_chunk(&first.id));
        catalog.validate().expect("valid catalog");
    }

    #[test]
    fn rejects_unknown_schema_versions_and_malformed_serialized_data() {
        let source = make_source("repo://owner/project/a.rs", &content_hash("source"));
        let catalog = KnowledgeCatalog::new(vec![source], Vec::new()).expect("catalog");
        let json = catalog.to_json().expect("serialized");
        let future_version = json.replace(
            &format!("\"schema_version\":{KNOWLEDGE_SCHEMA_VERSION}"),
            "\"schema_version\":999",
        );
        assert_eq!(
            KnowledgeCatalog::from_json(&future_version),
            Err(KnowledgeError::UnsupportedSchemaVersion)
        );
        assert_eq!(
            KnowledgeCatalog::from_json("{"),
            Err(KnowledgeError::InvalidSerializedData)
        );
    }

    #[test]
    fn stale_and_deleted_sources_have_explicit_lifecycle_states() {
        let mut stale = make_source("repo://owner/project/stale.rs", &content_hash("stale"));
        stale.lifecycle = SourceLifecycle::Stale;
        stale.indexing_state = IndexingState::Stale;
        stale.validate().expect("stale source is valid");

        let mut deleted = make_source("repo://owner/project/deleted.rs", &content_hash("deleted"));
        deleted.lifecycle = SourceLifecycle::Deleted;
        deleted.indexing_state = IndexingState::Deleted;
        deleted.validate().expect("deleted source is valid");

        deleted.indexing_state = IndexingState::Indexed;
        assert_eq!(
            deleted.validate(),
            Err(KnowledgeError::InconsistentLifecycle)
        );
    }
}
