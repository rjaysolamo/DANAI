//! Provenance-aware, bounded repository ingestion.
//!
//! This module composes the existing repository scanner and context redactor.
//! It never executes repository content or performs network access.

#![forbid(unsafe_code)]

use anyhow::{Result, bail};
use danai_core::knowledge::{
    EvidenceChunk, EvidenceTrust, IndexingState, KnowledgeCatalog, KnowledgeError, KnowledgeSource,
    KnowledgeSourceKind, SourceLifecycle,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::{ContextOptions, RepositoryContext, build_repository_context};

const MAX_REPOSITORY_URI_BYTES: usize = 1_024;
const MAX_REVISION_BYTES: usize = 180;

/// Explicit source visibility. Private sources require a separate authorization flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceVisibility {
    Public,
    Private,
}

/// Configuration for one local repository ingestion operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngestionOptions {
    /// Stable repository URI, for example `repo://owner/project`.
    pub repository_uri: String,
    /// Immutable repository revision supplied by the caller.
    pub revision: String,
    /// Caller-supplied Unix timestamp in milliseconds.
    pub ingested_at_unix_ms: u64,
    pub visibility: SourceVisibility,
    /// Must be explicitly true before a private source may be ingested.
    pub private_source_authorized: bool,
    pub context: ContextOptions,
}

impl Default for IngestionOptions {
    fn default() -> Self {
        Self {
            repository_uri: String::new(),
            revision: String::new(),
            ingested_at_unix_ms: 0,
            visibility: SourceVisibility::Public,
            private_source_authorized: false,
            context: ContextOptions::default(),
        }
    }
}

/// Per-source result of comparing the current inventory with the previous catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IngestionOutcomeKind {
    Indexed,
    Unchanged,
    Changed,
    Removed,
}

/// One deterministic outcome for a repository-relative path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngestionOutcome {
    pub path: String,
    pub kind: IngestionOutcomeKind,
    pub source_id: Option<String>,
}

/// Result of one bounded ingestion pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryIngestion {
    pub catalog: KnowledgeCatalog,
    pub outcomes: Vec<IngestionOutcome>,
    pub omitted_files: usize,
    pub truncated: bool,
}

/// Ingests a local repository into the versioned knowledge catalog.
///
/// The caller supplies repository identity/revision and may pass the previous
/// catalog to enable idempotent refresh and deterministic stale/deletion state.
/// Content is redacted by `danai-context` before it is placed in evidence chunks.
pub fn ingest_repository(
    root: impl AsRef<Path>,
    options: &IngestionOptions,
    previous: Option<&KnowledgeCatalog>,
) -> Result<RepositoryIngestion> {
    validate_options(options)?;

    let context = build_repository_context(root, options.context)?;
    build_catalog(&context, options, previous)
}

fn validate_options(options: &IngestionOptions) -> Result<()> {
    if options.repository_uri.trim().is_empty()
        || options.repository_uri.len() > MAX_REPOSITORY_URI_BYTES
        || options.repository_uri.chars().any(char::is_control)
        || options.revision.trim().is_empty()
        || options.revision.len() > MAX_REVISION_BYTES
        || options.revision.chars().any(char::is_control)
    {
        bail!("repository identity or revision is invalid");
    }
    if options.visibility == SourceVisibility::Private && !options.private_source_authorized {
        bail!("private repository ingestion requires explicit authorization");
    }
    Ok(())
}

fn build_catalog(
    context: &RepositoryContext,
    options: &IngestionOptions,
    previous: Option<&KnowledgeCatalog>,
) -> Result<RepositoryIngestion> {
    let mut sources = BTreeMap::new();
    let mut chunks = BTreeMap::new();
    if let Some(previous) = previous {
        for source in &previous.sources {
            sources.insert(source.id.clone(), source.clone());
        }
        for chunk in &previous.chunks {
            chunks.insert(chunk.id.clone(), chunk.clone());
        }
    }

    let prefix = format!("{}/", options.repository_uri.trim_end_matches('/'));
    let mut current_uris = BTreeSet::new();
    let mut outcomes = Vec::new();

    for file in &context.files {
        let uri = format!("{prefix}{}", file.path);
        current_uris.insert(uri.clone());
        let revision = format!("{}:{}", options.revision, file.content_hash);

        let unchanged = sources
            .values()
            .find(|source| {
                source.uri == uri
                    && source.revision.as_deref() == Some(revision.as_str())
                    && source.content_hash == file.content_hash
                    && source.lifecycle == SourceLifecycle::Active
            })
            .cloned();

        if let Some(source) = unchanged {
            outcomes.push(IngestionOutcome {
                path: file.path.clone(),
                kind: IngestionOutcomeKind::Unchanged,
                source_id: Some(source.id),
            });
            continue;
        }

        let mut changed = false;
        for source in sources.values_mut().filter(|source| {
            source.uri == uri && source.lifecycle != SourceLifecycle::Deleted
        }) {
            source.lifecycle = SourceLifecycle::Stale;
            source.indexing_state = IndexingState::Stale;
            changed = true;
        }

        let kind = if is_documentation_path(&file.path, file.language) {
            KnowledgeSourceKind::Documentation
        } else {
            KnowledgeSourceKind::RepositoryFile
        };
        let mut source = KnowledgeSource::new(
            kind,
            uri,
            Some(revision),
            file.content_hash.clone(),
            options.ingested_at_unix_ms,
            options.ingested_at_unix_ms,
            Some(media_type(&file.path).to_owned()),
            Some(language_name(file.language).to_owned()),
            EvidenceTrust::Untrusted,
        )
        .map_err(KnowledgeError::into)?;
        source.indexing_state = IndexingState::Indexed;

        let source_id = source.id.clone();
        sources.insert(source_id.clone(), source);

        // Empty files retain source provenance but do not create zero-length chunks.
        if !file.content.is_empty() && file.source_bytes > 0 {
            let chunk = EvidenceChunk::new(
                source_id.clone(),
                0,
                Some(file.path.clone()),
                None,
                None,
                0,
                file.source_bytes as u64,
                None,
                None,
                file.content.clone(),
            )
            .map_err(KnowledgeError::into)?;
            chunks.insert(chunk.id.clone(), chunk);
        }

        outcomes.push(IngestionOutcome {
            path: file.path.clone(),
            kind: if changed {
                IngestionOutcomeKind::Changed
            } else {
                IngestionOutcomeKind::Indexed
            },
            source_id: Some(source_id),
        });
    }

    // Preserve previous evidence and turn sources absent from this complete
    // inventory into tombstones. The scanner's ignore and sensitive-path rules
    // are applied before this comparison.
    for source in sources.values_mut().filter(|source| {
        source.uri.starts_with(&prefix) && !current_uris.contains(&source.uri)
    }) {
        if source.lifecycle != SourceLifecycle::Deleted {
            source.lifecycle = SourceLifecycle::Deleted;
            source.indexing_state = IndexingState::Deleted;
            let path = source.uri.strip_prefix(&prefix).unwrap_or_default().to_owned();
            outcomes.push(IngestionOutcome {
                path,
                kind: IngestionOutcomeKind::Removed,
                source_id: Some(source.id.clone()),
            });
        }
    }

    outcomes.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then(left.kind.cmp(&right.kind))
            .then(left.source_id.cmp(&right.source_id))
    });

    let catalog = KnowledgeCatalog::new(
        sources.into_values().collect(),
        chunks.into_values().collect(),
    )
    .map_err(KnowledgeError::into)?;

    Ok(RepositoryIngestion {
        catalog,
        outcomes,
        omitted_files: context.omitted_files,
        truncated: context.truncated,
    })
}

fn is_documentation_path(path: &str, language: crate::danai_repository::Language) -> bool {
    language == crate::danai_repository::Language::Markdown
        || path.starts_with("docs/")
        || path.eq_ignore_ascii_case("readme")
        || path.to_ascii_lowercase().ends_with(".md")
        || path.to_ascii_lowercase().ends_with(".mdx")
}

fn language_name(language: crate::danai_repository::Language) -> &'static str {
    use crate::danai_repository::Language;
    match language {
        Language::Rust => "rust",
        Language::TypeScript => "typescript",
        Language::JavaScript => "javascript",
        Language::Python => "python",
        Language::Go => "go",
        Language::Java => "java",
        Language::Kotlin => "kotlin",
        Language::Swift => "swift",
        Language::C => "c",
        Language::Cpp => "cpp",
        Language::CSharp => "csharp",
        Language::Ruby => "ruby",
        Language::Php => "php",
        Language::Dart => "dart",
        Language::Solidity => "solidity",
        Language::Html => "html",
        Language::Css => "css",
        Language::Shell => "shell",
        Language::Json => "json",
        Language::Toml => "toml",
        Language::Yaml => "yaml",
        Language::Markdown => "markdown",
        Language::Unknown => "unknown",
    }
}

fn media_type(path: &str) -> &'static str {
    match path.rsplit_once('.').map(|(_, extension)| extension) {
        Some("md" | "mdx") => "text/markdown",
        Some("json") => "application/json",
        Some("toml") => "application/toml",
        Some("yaml" | "yml") => "application/yaml",
        Some("html" | "htm") => "text/html",
        Some("css") => "text/css",
        _ => "text/plain",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn options() -> IngestionOptions {
        IngestionOptions {
            repository_uri: "repo://owner/project".to_owned(),
            revision: "0123456789abcdef".to_owned(),
            ingested_at_unix_ms: 1_800_000_000_000,
            visibility: SourceVisibility::Public,
            private_source_authorized: false,
            context: ContextOptions::default(),
        }
    }

    #[test]
    fn ingests_redacted_source_with_provenance_and_documentation_kind() {
        let root = tempfile::tempdir().expect("repository");
        fs::create_dir(root.path().join("docs")).expect("docs directory");
        fs::write(
            root.path().join("docs/guide.md"),
            "# Guide\nAPI_KEY = \"sensitive-value\"\n",
        )
        .expect("documentation");

        let result = ingest_repository(root.path(), &options(), None).expect("ingestion");
        assert_eq!(result.catalog.sources.len(), 1);
        assert_eq!(result.catalog.chunks.len(), 1);
        let source = &result.catalog.sources[0];
        let chunk = &result.catalog.chunks[0];

        assert_eq!(source.kind, KnowledgeSourceKind::Documentation);
        assert_eq!(source.uri, "repo://owner/project/docs/guide.md");
        assert_eq!(source.trust, EvidenceTrust::Untrusted);
        assert_eq!(source.indexing_state, IndexingState::Indexed);
        assert!(chunk.content.contains("[REDACTED]"));
        assert!(!chunk.content.contains("sensitive-value"));
        assert_eq!(chunk.source_id, source.id);
        assert_eq!(result.outcomes[0].kind, IngestionOutcomeKind::Indexed);
    }

    #[test]
    fn unchanged_ingestion_is_idempotent() {
        let root = tempfile::tempdir().expect("repository");
        fs::write(root.path().join("src.rs"), "fn main() {}").expect("source");

        let first = ingest_repository(root.path(), &options(), None).expect("first ingestion");
        let second = ingest_repository(root.path(), &options(), Some(&first.catalog))
            .expect("incremental ingestion");

        assert_eq!(first.catalog, second.catalog);
        assert_eq!(second.outcomes[0].kind, IngestionOutcomeKind::Unchanged);
    }

    #[test]
    fn changed_content_stales_previous_revision_and_adds_new_evidence() {
        let root = tempfile::tempdir().expect("repository");
        let source_path = root.path().join("src.rs");
        fs::write(&source_path, "fn first() {}").expect("source");

        let first = ingest_repository(root.path(), &options(), None).expect("first ingestion");
        fs::write(&source_path, "fn second() {}").expect("changed source");
        let second = ingest_repository(root.path(), &options(), Some(&first.catalog))
            .expect("refresh");

        assert_eq!(second.catalog.sources.len(), 2);
        assert_eq!(second.catalog.chunks.len(), 2);
        assert!(second.catalog.sources.iter().any(|source| {
            source.lifecycle == SourceLifecycle::Stale
                && source.indexing_state == IndexingState::Stale
        }));
        assert!(second.catalog.sources.iter().any(|source| {
            source.lifecycle == SourceLifecycle::Active
                && source.indexing_state == IndexingState::Indexed
        }));
        assert_eq!(second.outcomes[0].kind, IngestionOutcomeKind::Changed);
    }

    #[test]
    fn removed_file_becomes_a_deletion_tombstone() {
        let root = tempfile::tempdir().expect("repository");
        let source_path = root.path().join("src.rs");
        fs::write(&source_path, "fn main() {}").expect("source");

        let first = ingest_repository(root.path(), &options(), None).expect("first ingestion");
        fs::remove_file(source_path).expect("remove source");
        let second = ingest_repository(root.path(), &options(), Some(&first.catalog))
            .expect("refresh");

        assert_eq!(second.catalog.sources.len(), 1);
        assert_eq!(second.catalog.sources[0].lifecycle, SourceLifecycle::Deleted);
        assert_eq!(second.catalog.sources[0].indexing_state, IndexingState::Deleted);
        assert_eq!(second.outcomes[0].kind, IngestionOutcomeKind::Removed);
    }

    #[test]
    fn private_repository_requires_explicit_authorization() {
        let root = tempfile::tempdir().expect("repository");
        let mut private_options = options();
        private_options.visibility = SourceVisibility::Private;

        assert!(ingest_repository(root.path(), &private_options, None).is_err());
        private_options.private_source_authorized = true;
        assert!(ingest_repository(root.path(), &private_options, None).is_ok());
    }

    #[test]
    fn rejects_invalid_repository_identity_and_revision() {
        let root = tempfile::tempdir().expect("repository");
        let mut invalid = options();
        invalid.repository_uri = " ".to_owned();
        assert!(ingest_repository(root.path(), &invalid, None).is_err());
        invalid = options();
        invalid.revision = "bad\nrevision".to_owned();
        assert!(ingest_repository(root.path(), &invalid, None).is_err());
    }
}
