//! Provenance-aware, bounded repository ingestion.
//!
//! This module composes the existing repository scanner and context redactor.
//! It never executes repository content or performs network access.

#![forbid(unsafe_code)]

use anyhow::{Result, bail};
use danai_core::knowledge::{
    EvidenceChunk, EvidenceTrust, IndexingState, KnowledgeCatalog, KnowledgeSource,
    KnowledgeSourceKind, SourceLifecycle,
};
use danai_policy::PrivateSourceAuthorization;
use danai_repository::Language;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use crate::{
    ContextOptions, ContextSkipReason, RepositoryContext, build_repository_context,
    build_repository_context_for_paths,
};

const MAX_REPOSITORY_URI_BYTES: usize = 1_024;
const MAX_REVISION_BYTES: usize = 180;

/// Explicit source visibility. Private sources require a policy-issued capability.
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
    /// Capability issued by DANAI policy after private-source authorization.
    pub private_authorization: Option<PrivateSourceAuthorization>,
    pub context: ContextOptions,
}

/// Per-source result of comparing the current inventory with the previous catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum IngestionOutcomeKind {
    Indexed,
    Unchanged,
    Changed,
    Removed,
    Ignored,
    Binary,
    Oversized,
    Unreadable,
    BudgetExceeded,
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

/// Ingests only repository-relative paths supplied by a trusted source-control adapter.
///
/// This is the preferred entry point for Git-tracked source files. The caller
/// obtains the allowlist from trusted VCS metadata; the scanner independently
/// validates each path and preserves symlink and traversal protections.
pub fn ingest_repository_for_paths(
    root: impl AsRef<Path>,
    options: &IngestionOptions,
    allowed_paths: &BTreeSet<String>,
    previous: Option<&KnowledgeCatalog>,
) -> Result<RepositoryIngestion> {
    validate_options(options)?;
    let context = build_repository_context_for_paths(root, options.context, allowed_paths)?;
    build_catalog(&context, options, previous)
}

/// Ingests an explicitly configured local documentation source.
///
/// Every allowlisted path must be a Markdown or README document. The caller
/// supplies a stable source URI and revision, so external documentation roots
/// can be represented without fetching remote content or executing files.
pub fn ingest_configured_documentation(
    root: impl AsRef<Path>,
    options: &IngestionOptions,
    allowed_paths: &BTreeSet<String>,
    previous: Option<&KnowledgeCatalog>,
) -> Result<RepositoryIngestion> {
    if allowed_paths.is_empty()
        || allowed_paths
            .iter()
            .any(|path| !is_configured_documentation_path(path))
    {
        bail!("configured documentation paths must contain Markdown or README files");
    }

    ingest_repository_for_paths(root, options, allowed_paths, previous)
}

fn is_configured_documentation_path(path: &str) -> bool {
    let relative = Path::new(path);
    if path.contains(['\\', ':'])
        || relative.is_absolute()
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return false;
    }

    let lower = path.to_ascii_lowercase();
    lower.ends_with(".md")
        || lower.ends_with(".mdx")
        || relative
            .file_name()
            .is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case("readme"))
}

fn validate_options(options: &IngestionOptions) -> Result<()> {
    let Some((scheme, location)) = options.repository_uri.split_once("://") else {
        bail!("repository URI must include a scheme and location");
    };
    if scheme.is_empty()
        || !scheme.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '+' | '-' | '.')
        })
        || location.trim().is_empty()
        || location.chars().any(char::is_whitespace)
        || options.repository_uri.len() > MAX_REPOSITORY_URI_BYTES
        || options.repository_uri.chars().any(char::is_control)
        || options.revision.trim().is_empty()
        || options.revision.len() > MAX_REVISION_BYTES
        || options.revision.chars().any(char::is_control)
    {
        bail!("repository identity or revision is invalid");
    }
    if options.visibility == SourceVisibility::Private
        && !options
            .private_authorization
            .as_ref()
            .is_some_and(|authorization| {
                authorization.authorizes_repository(&options.repository_uri)
            })
    {
        bail!("private repository ingestion requires a matching policy authorization capability");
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
                    && source.indexing_state == IndexingState::Indexed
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
        for source in sources
            .values_mut()
            .filter(|source| source.uri == uri && source.lifecycle != SourceLifecycle::Deleted)
        {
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
        )?;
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
            )?;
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

    // Preserve previous evidence and classify paths that are no longer indexed.
    // A path that still exists but is excluded by scanner policy is not confused
    // with a physical deletion.
    let mut reported_skips = BTreeSet::new();
    for source in sources
        .values_mut()
        .filter(|source| source.uri.starts_with(&prefix) && !current_uris.contains(&source.uri))
    {
        if source.lifecycle == SourceLifecycle::Deleted {
            continue;
        }
        let path = source
            .uri
            .strip_prefix(&prefix)
            .unwrap_or_default()
            .to_owned();
        let skip_reason = context
            .file_outcomes
            .iter()
            .find(|outcome| outcome.path == path)
            .map(|outcome| outcome.reason);
        let (kind, lifecycle, indexing_state) = match skip_reason {
            Some(reason) => {
                reported_skips.insert(path.clone());
                let kind = outcome_for_skip(reason);
                (kind, SourceLifecycle::Stale, IndexingState::Stale)
            }
            None if path_exists(&context.root, &path) => (
                IngestionOutcomeKind::Ignored,
                SourceLifecycle::Deleted,
                IndexingState::Deleted,
            ),
            None => (
                IngestionOutcomeKind::Removed,
                SourceLifecycle::Deleted,
                IndexingState::Deleted,
            ),
        };
        source.lifecycle = lifecycle;
        source.indexing_state = indexing_state;
        outcomes.push(IngestionOutcome {
            path,
            kind,
            source_id: Some(source.id.clone()),
        });
    }

    for skipped in &context.file_outcomes {
        if !reported_skips.contains(&skipped.path) {
            outcomes.push(IngestionOutcome {
                path: skipped.path.clone(),
                kind: outcome_for_skip(skipped.reason),
                source_id: None,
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
    )?;

    Ok(RepositoryIngestion {
        catalog,
        outcomes,
        omitted_files: context.omitted_files,
        truncated: context.truncated,
    })
}

fn outcome_for_skip(reason: ContextSkipReason) -> IngestionOutcomeKind {
    match reason {
        ContextSkipReason::Oversized => IngestionOutcomeKind::Oversized,
        ContextSkipReason::Unreadable => IngestionOutcomeKind::Unreadable,
        ContextSkipReason::Binary => IngestionOutcomeKind::Binary,
        ContextSkipReason::BudgetExceeded => IngestionOutcomeKind::BudgetExceeded,
    }
}

fn path_exists(root: &std::path::Path, path: &str) -> bool {
    let relative = PathBuf::from(path);
    if relative.is_absolute()
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return false;
    }
    std::fs::symlink_metadata(root.join(relative)).is_ok()
}

fn is_documentation_path(path: &str, language: Language) -> bool {
    language == Language::Markdown
        || path.starts_with("docs/")
        || path.eq_ignore_ascii_case("readme")
        || path.to_ascii_lowercase().ends_with(".md")
        || path.to_ascii_lowercase().ends_with(".mdx")
}

fn language_name(language: Language) -> &'static str {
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
    use danai_policy::Policy;
    use std::fs;

    fn options() -> IngestionOptions {
        IngestionOptions {
            repository_uri: "repo://owner/project".to_owned(),
            revision: "0123456789abcdef".to_owned(),
            ingested_at_unix_ms: 1_800_000_000_000,
            visibility: SourceVisibility::Public,
            private_authorization: None,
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
        let persisted = result.catalog.to_json().expect("catalog serialization");
        assert!(persisted.contains("[REDACTED]"));
        assert!(!persisted.contains("sensitive-value"));
    }

    #[test]
    fn ingests_only_explicitly_tracked_files_even_when_gitignored() {
        let root = tempfile::tempdir().expect("repository");
        fs::write(root.path().join(".gitignore"), "tracked.md\n").expect("ignore rule");
        fs::write(root.path().join("tracked.md"), "# Tracked").expect("tracked documentation");
        fs::write(root.path().join("untracked.md"), "# Untracked")
            .expect("untracked documentation");
        let allowed = BTreeSet::from(["tracked.md".to_owned()]);

        let result = ingest_repository_for_paths(root.path(), &options(), &allowed, None)
            .expect("tracked ingestion");

        assert_eq!(result.catalog.sources.len(), 1);
        assert_eq!(
            result.catalog.sources[0].uri,
            "repo://owner/project/tracked.md"
        );
    }

    #[test]
    fn ingests_an_explicitly_configured_documentation_root() {
        let root = tempfile::tempdir().expect("documentation root");
        fs::write(root.path().join("README.md"), "# API reference").expect("documentation");
        let allowed = BTreeSet::from(["README.md".to_owned()]);
        let mut configured = options();
        configured.repository_uri = "docs://vendor/api".to_owned();

        let result = ingest_configured_documentation(root.path(), &configured, &allowed, None)
            .expect("configured documentation ingestion");

        assert_eq!(result.catalog.sources.len(), 1);
        assert_eq!(
            result.catalog.sources[0].kind,
            KnowledgeSourceKind::Documentation
        );
        assert_eq!(result.catalog.sources[0].uri, "docs://vendor/api/README.md");
    }

    #[test]
    fn configured_documentation_rejects_non_document_paths() {
        let root = tempfile::tempdir().expect("documentation root");
        fs::write(root.path().join("secrets.json"), "{}").expect("file");
        let allowed = BTreeSet::from(["secrets.json".to_owned()]);

        assert!(ingest_configured_documentation(root.path(), &options(), &allowed, None).is_err());
    }

    #[test]
    fn configured_documentation_rejects_parent_traversal() {
        let root = tempfile::tempdir().expect("documentation root");
        let allowed = BTreeSet::from(["../README.md".to_owned()]);

        assert!(ingest_configured_documentation(root.path(), &options(), &allowed, None).is_err());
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
    fn retries_sources_that_were_not_successfully_indexed() {
        let root = tempfile::tempdir().expect("repository");
        fs::write(root.path().join("src.rs"), "fn main() {}").expect("source");

        let first = ingest_repository(root.path(), &options(), None).expect("first ingestion");
        let mut previous = first.catalog;
        previous.sources[0].indexing_state = IndexingState::Failed;
        let second =
            ingest_repository(root.path(), &options(), Some(&previous)).expect("retry ingestion");

        assert_eq!(second.outcomes[0].kind, IngestionOutcomeKind::Changed);
        assert_eq!(second.catalog.sources.len(), 1);
        assert_eq!(
            second.catalog.sources[0].indexing_state,
            IndexingState::Indexed
        );
    }

    #[test]
    fn changed_content_stales_previous_revision_and_adds_new_evidence() {
        let root = tempfile::tempdir().expect("repository");
        let source_path = root.path().join("src.rs");
        fs::write(&source_path, "fn first() {}").expect("source");

        let first = ingest_repository(root.path(), &options(), None).expect("first ingestion");
        fs::write(&source_path, "fn second() {}").expect("changed source");
        let second =
            ingest_repository(root.path(), &options(), Some(&first.catalog)).expect("refresh");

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
        let second =
            ingest_repository(root.path(), &options(), Some(&first.catalog)).expect("refresh");

        assert_eq!(second.catalog.sources.len(), 1);
        assert_eq!(
            second.catalog.sources[0].lifecycle,
            SourceLifecycle::Deleted
        );
        assert_eq!(
            second.catalog.sources[0].indexing_state,
            IndexingState::Deleted
        );
        assert_eq!(second.outcomes[0].kind, IngestionOutcomeKind::Removed);
    }

    #[test]
    fn ignored_existing_file_is_not_misreported_as_deleted() {
        let root = tempfile::tempdir().expect("repository");
        let source_path = root.path().join("src.rs");
        fs::write(&source_path, "fn main() {}").expect("source");

        let first = ingest_repository(root.path(), &options(), None).expect("first ingestion");
        fs::write(root.path().join(".gitignore"), "src.rs\n").expect("ignore rule");
        let second =
            ingest_repository(root.path(), &options(), Some(&first.catalog)).expect("refresh");

        assert_eq!(
            second.catalog.sources[0].lifecycle,
            SourceLifecycle::Deleted
        );
        assert_eq!(second.outcomes[0].kind, IngestionOutcomeKind::Ignored);
    }

    #[test]
    fn binary_and_oversized_files_have_explicit_outcomes() {
        let root = tempfile::tempdir().expect("repository");
        fs::write(root.path().join("binary.rs"), [0xff, 0xfe]).expect("binary file");
        fs::write(root.path().join("large.rs"), "x".repeat(32)).expect("large file");
        let mut configured = options();
        configured.context.max_file_bytes = 16;

        let result = ingest_repository(root.path(), &configured, None).expect("ingestion");
        assert!(result.outcomes.iter().any(|outcome| {
            outcome.path == "binary.rs" && outcome.kind == IngestionOutcomeKind::Binary
        }));
        assert!(result.outcomes.iter().any(|outcome| {
            outcome.path == "large.rs" && outcome.kind == IngestionOutcomeKind::Oversized
        }));
    }

    #[test]
    fn private_repository_requires_explicit_authorization() {
        let root = tempfile::tempdir().expect("repository");
        let mut private_options = options();
        private_options.visibility = SourceVisibility::Private;

        assert!(ingest_repository(root.path(), &private_options, None).is_err());
        let policy = Policy {
            allow_private_repository_reads: true,
            ..Policy::default()
        };
        private_options.private_authorization = Some(
            policy
                .authorize_private_repository_read(&private_options.repository_uri)
                .expect("explicit private-source policy"),
        );
        assert!(ingest_repository(root.path(), &private_options, None).is_ok());
    }

    #[test]
    fn private_repository_authorization_must_match_repository_uri() {
        let root = tempfile::tempdir().expect("repository");
        let mut private_options = options();
        private_options.visibility = SourceVisibility::Private;
        private_options.private_authorization = Some(
            Policy {
                allow_private_repository_reads: true,
                ..Policy::default()
            }
            .authorize_private_repository_read("repo://another/project")
            .expect("authorization for another repository"),
        );

        assert!(ingest_repository(root.path(), &private_options, None).is_err());
    }

    #[test]
    fn rejects_invalid_repository_identity_and_revision() {
        let root = tempfile::tempdir().expect("repository");
        let mut invalid = options();
        invalid.repository_uri = " ".to_owned();
        assert!(ingest_repository(root.path(), &invalid, None).is_err());
        invalid = options();
        invalid.repository_uri = "owner/project".to_owned();
        assert!(ingest_repository(root.path(), &invalid, None).is_err());
        invalid = options();
        invalid.revision = "bad\nrevision".to_owned();
        assert!(ingest_repository(root.path(), &invalid, None).is_err());
    }
}
