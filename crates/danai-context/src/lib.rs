//! Bounded, redacted repository context assembly for model requests.
//!
//! Repository discovery remains read-only. This crate reads only inventoried
//! regular files, applies byte budgets, and redacts common credential forms
//! before returning text to a caller.

#![forbid(unsafe_code)]

pub mod ingestion;

use anyhow::{Context, Result, bail};
use danai_repository::{FileRecord, RepositoryScanner, ScanOptions};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

pub const DEFAULT_MAX_CONTEXT_FILES: usize = 64;
pub const DEFAULT_MAX_FILE_BYTES: usize = 16 * 1024;
pub const DEFAULT_MAX_CONTEXT_BYTES: usize = 128 * 1024;
pub const HARD_MAX_CONTEXT_FILES: usize = 128;
pub const HARD_MAX_FILE_BYTES: usize = 64 * 1024;
pub const HARD_MAX_CONTEXT_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextOptions {
    pub max_files: usize,
    pub max_file_bytes: usize,
    pub max_total_bytes: usize,
    pub max_depth: usize,
    pub max_elapsed_ms: u64,
}

impl Default for ContextOptions {
    fn default() -> Self {
        Self {
            max_files: DEFAULT_MAX_CONTEXT_FILES,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            max_total_bytes: DEFAULT_MAX_CONTEXT_BYTES,
            max_depth: 64,
            max_elapsed_ms: 10_000,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextFile {
    pub path: String,
    pub language: danai_repository::Language,
    pub source_bytes: usize,
    pub content_hash: String,
    pub content: String,
    pub redacted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextSkipReason {
    Oversized,
    Unreadable,
    Binary,
    BudgetExceeded,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextFileOutcome {
    pub path: String,
    pub reason: ContextSkipReason,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepositoryContext {
    pub root: PathBuf,
    pub files: Vec<ContextFile>,
    pub file_outcomes: Vec<ContextFileOutcome>,
    pub total_bytes: usize,
    pub omitted_files: usize,
    pub truncated: bool,
}

/// Builds deterministic, bounded context from a repository inventory.
///
/// Files are never executed. Sensitive paths are excluded by the scanner,
/// and common credential values are redacted before context leaves this crate.
pub fn build_repository_context(
    root: impl AsRef<Path>,
    options: ContextOptions,
) -> Result<RepositoryContext> {
    build_repository_context_inner(root, options, None)
}

/// Builds context only from repository-relative paths supplied by a trusted
/// source-control metadata adapter.
pub fn build_repository_context_for_paths(
    root: impl AsRef<Path>,
    options: ContextOptions,
    allowed_paths: &BTreeSet<String>,
) -> Result<RepositoryContext> {
    build_repository_context_inner(root, options, Some(allowed_paths))
}

fn build_repository_context_inner(
    root: impl AsRef<Path>,
    options: ContextOptions,
    allowed_paths: Option<&BTreeSet<String>>,
) -> Result<RepositoryContext> {
    validate_options(options)?;
    let started = Instant::now();
    let scan_options = ScanOptions {
        max_files: options.max_files,
        max_depth: options.max_depth,
        max_elapsed_ms: options.max_elapsed_ms,
    };
    let inventory = match allowed_paths {
        Some(paths) => RepositoryScanner::scan_paths(root, scan_options, paths)?,
        None => RepositoryScanner::scan(root, scan_options)?,
    };
    let mut files = Vec::new();
    let mut file_outcomes = Vec::new();
    let mut total_bytes = 0_usize;
    let mut omitted_files = 0_usize;
    let mut truncated = inventory.truncated;

    for (index, record) in inventory.files.iter().enumerate() {
        if started.elapsed() >= Duration::from_millis(options.max_elapsed_ms) {
            truncated = true;
            for pending in &inventory.files[index..] {
                omitted_files = omitted_files.saturating_add(1);
                file_outcomes.push(ContextFileOutcome {
                    path: pending.path.clone(),
                    reason: ContextSkipReason::BudgetExceeded,
                });
            }
            break;
        }

        if record.size_bytes > options.max_file_bytes as u64 {
            omitted_files = omitted_files.saturating_add(1);
            truncated = true;
            file_outcomes.push(ContextFileOutcome {
                path: record.path.clone(),
                reason: ContextSkipReason::Oversized,
            });
            continue;
        }

        let Some(source) = read_inventoried_file(&inventory.root, record, options.max_file_bytes)?
        else {
            omitted_files = omitted_files.saturating_add(1);
            file_outcomes.push(ContextFileOutcome {
                path: record.path.clone(),
                reason: ContextSkipReason::Unreadable,
            });
            continue;
        };
        let Ok(source_text) = String::from_utf8(source.clone()) else {
            omitted_files = omitted_files.saturating_add(1);
            file_outcomes.push(ContextFileOutcome {
                path: record.path.clone(),
                reason: ContextSkipReason::Binary,
            });
            continue;
        };
        if source_text.chars().any(|character| {
            character == '\0'
                || (character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
        }) {
            omitted_files = omitted_files.saturating_add(1);
            file_outcomes.push(ContextFileOutcome {
                path: record.path.clone(),
                reason: ContextSkipReason::Binary,
            });
            continue;
        }

        let content = redact_sensitive_content(&source_text);
        let content_bytes = content.len();
        if total_bytes.saturating_add(content_bytes) > options.max_total_bytes {
            omitted_files = omitted_files.saturating_add(1);
            truncated = true;
            file_outcomes.push(ContextFileOutcome {
                path: record.path.clone(),
                reason: ContextSkipReason::BudgetExceeded,
            });
            continue;
        }

        let digest = Sha256::digest(&source);
        files.push(ContextFile {
            path: record.path.clone(),
            language: record.language,
            source_bytes: source.len(),
            content_hash: encode_hex(&digest),
            redacted: content != source_text,
            content,
        });
        total_bytes = total_bytes.saturating_add(content_bytes);
    }

    Ok(RepositoryContext {
        root: inventory.root,
        files,
        file_outcomes,
        total_bytes,
        omitted_files,
        truncated,
    })
}

#[cfg(test)]
mod explicit_path_tests {
    use super::*;
    use std::fs;

    #[test]
    fn context_reads_only_paths_from_the_trusted_allowlist() {
        let root = tempfile::tempdir().expect("temporary repository");
        fs::write(root.path().join("tracked.rs"), "fn tracked() {}").expect("tracked source");
        fs::write(root.path().join("untracked.rs"), "fn untracked() {}")
            .expect("untracked source");
        let allowed = BTreeSet::from(["tracked.rs".to_owned()]);

        let context = build_repository_context_for_paths(
            root.path(),
            ContextOptions::default(),
            &allowed,
        )
        .expect("allowlisted context");

        assert_eq!(context.files.len(), 1);
        assert_eq!(context.files[0].path, "tracked.rs");
    }
}

fn validate_options(options: ContextOptions) -> Result<()> {
    if options.max_files == 0
        || options.max_files > HARD_MAX_CONTEXT_FILES
        || options.max_file_bytes == 0
        || options.max_file_bytes > HARD_MAX_FILE_BYTES
        || options.max_total_bytes == 0
        || options.max_total_bytes > HARD_MAX_CONTEXT_BYTES
        || options.max_depth == 0
        || options.max_depth > 128
        || options.max_elapsed_ms == 0
        || options.max_elapsed_ms > 30_000
    {
        bail!("repository context limits are outside the supported range");
    }
    Ok(())
}

fn read_inventoried_file(
    root: &Path,
    record: &FileRecord,
    max_file_bytes: usize,
) -> Result<Option<Vec<u8>>> {
    let relative = Path::new(&record.path);
    if relative.is_absolute()
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Ok(None);
    }

    let candidate = root.join(relative);
    let before = match fs::symlink_metadata(&candidate) {
        Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => metadata,
        Ok(_) => return Ok(None),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error).context("failed to inspect inventoried file"),
    };
    if before.len() > max_file_bytes as u64 {
        return Ok(None);
    }
    let canonical = match fs::canonicalize(&candidate) {
        Ok(canonical) => canonical,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
            ) =>
        {
            return Ok(None);
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("failed to resolve inventoried file {}", record.path));
        }
    };
    if !canonical.starts_with(root) {
        return Ok(None);
    }

    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = match options.open(&candidate) {
        Ok(file) => file,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error).context("failed to open inventoried file"),
    };
    let opened = match file.metadata() {
        Ok(metadata) => metadata,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error).context("failed to inspect opened repository file"),
    };
    if !opened.is_file() || opened.len() != before.len() {
        return Ok(None);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if before.dev() != opened.dev() || before.ino() != opened.ino() || opened.nlink() > 1 {
            return Ok(None);
        }
    }
    let canonical_after = match fs::canonicalize(&candidate) {
        Ok(canonical) => canonical,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error).context("failed to revalidate inventoried file path"),
    };
    if canonical_after != canonical || !canonical_after.starts_with(root) {
        return Ok(None);
    }

    let mut bytes = Vec::with_capacity(opened.len().min(max_file_bytes as u64) as usize);
    if let Err(error) = file
        .take(max_file_bytes.saturating_add(1) as u64)
        .read_to_end(&mut bytes)
    {
        if matches!(
            error.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
        ) {
            return Ok(None);
        }
        return Err(error).context("failed to read inventoried repository file");
    }
    if bytes.len() > max_file_bytes || bytes.len() as u64 != opened.len() {
        return Ok(None);
    }
    Ok(Some(bytes))
}

pub fn redact_sensitive_content(source: &str) -> String {
    let mut output = String::with_capacity(source.len());
    let mut in_private_key = false;

    for line in source.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let upper = trimmed.to_ascii_uppercase();

        if upper.contains("-----BEGIN ") && upper.contains("PRIVATE KEY-----") {
            in_private_key = true;
            output.push_str("[REDACTED PRIVATE KEY]\n");
            continue;
        }
        if in_private_key {
            if upper.contains("-----END ") && upper.contains("PRIVATE KEY-----") {
                in_private_key = false;
            }
            continue;
        }

        let mut redacted_line = String::with_capacity(line.len());
        let mut cursor = 0;
        while cursor < line.len() {
            let remaining = &line[cursor..];
            let lower_remaining = remaining.to_ascii_lowercase();
            let Some((value_start, value_end)) = credential_assignment(&lower_remaining, remaining)
            else {
                redacted_line.push_str(remaining);
                break;
            };
            redacted_line.push_str(&remaining[..value_start]);
            redacted_line.push_str("[REDACTED]");
            cursor += value_end;
        }

        output.push_str(&redact_known_tokens(&redacted_line));
    }

    output
}

fn credential_assignment(lower: &str, original: &str) -> Option<(usize, usize)> {
    let markers = [
        "api_key",
        "api-key",
        "apikey",
        "privatekey",
        "accesskey",
        "clientsecret",
        "secretkey",
        "secret",
        "password",
        "passwd",
        "token",
        "private_key",
        "private-key",
        "access_key",
        "access-key",
        "client_secret",
        "authorization",
        "database_url",
        "db_url",
        "connection_string",
        "connection_uri",
        "mongodb_uri",
        "mongo_uri",
        "redis_url",
        "postgres_url",
        "dsn",
    ];
    let (marker_at, marker) = markers
        .iter()
        .filter_map(|marker| {
            lower
                .match_indices(*marker)
                .find(|(index, _)| {
                    let before = lower[..*index].chars().next_back();
                    let after = lower[*index + marker.len()..].chars().next();
                    let is_boundary = |character: Option<char>| {
                        character.is_none_or(|value| !value.is_ascii_alphanumeric())
                    };
                    is_boundary(before) && is_boundary(after)
                })
                .map(|(index, _)| (index, *marker))
        })
        .min_by_key(|(index, _)| *index)?;
    let after_marker = marker_at + marker.len();
    let remainder = &original[after_marker..];
    let leading = remainder.len() - remainder.trim_start().len();
    let candidate = &remainder[leading..];
    let delimiter_offset = candidate.find(['=', ':'])?;
    let after_delimiter = after_marker + leading + delimiter_offset + 1;
    let line_end = original.trim_end_matches(['\r', '\n']).len();
    let value_start = (after_delimiter + original[after_delimiter..].len()
        - original[after_delimiter..].trim_start().len())
    .min(line_end);

    let quote = original.as_bytes().get(value_start).copied();
    let value_end = match quote {
        Some(b'"' | b'\'') => {
            let quote = quote?;
            let mut escaped = false;
            let mut closing = None;
            for (offset, byte) in original.as_bytes()[value_start + 1..line_end]
                .iter()
                .copied()
                .enumerate()
            {
                if escaped {
                    escaped = false;
                } else if byte == b'\\' {
                    escaped = true;
                } else if byte == quote {
                    closing = Some(value_start + offset + 2);
                    break;
                }
            }
            closing.unwrap_or(line_end)
        }
        _ => line_end,
    };

    Some((value_start, value_end))
}

fn redact_known_tokens(line: &str) -> String {
    let prefixes = [
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
        "sk-",
        "AKIA",
    ];
    let mut output = String::with_capacity(line.len());
    let mut cursor = 0;

    while cursor < line.len() {
        let remaining = &line[cursor..];
        let next = prefixes
            .iter()
            .filter_map(|prefix| remaining.find(prefix).map(|position| (position, *prefix)))
            .min_by_key(|(position, _)| *position);

        let Some((position, prefix)) = next else {
            output.push_str(remaining);
            break;
        };
        output.push_str(&remaining[..position]);
        let token_start = cursor + position;
        let token_end_start = token_start + prefix.len();
        let mut token_end = token_end_start;
        for (offset, character) in line[token_end_start..].char_indices() {
            if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
                token_end = token_end_start + offset + character.len_utf8();
            } else {
                break;
            }
        }
        if token_end == token_end_start {
            output.push_str(prefix);
            cursor = token_end_start;
        } else {
            output.push_str("[REDACTED TOKEN]");
            cursor = token_end;
        }
    }

    output
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 0x0f) as usize] as char);
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn builds_sorted_context_with_hashes_and_secret_redaction() {
        let root = tempfile::tempdir().expect("temporary repository");
        fs::create_dir(root.path().join("src")).expect("source directory");
        fs::write(root.path().join("src/lib.rs"), "pub fn example() {}\n").expect("source");
        fs::write(
            root.path().join("src/config.rs"),
            "const API_KEY: &str = \"sk-supersecretvalue123456\";\n",
        )
        .expect("config source");

        let context = build_repository_context(root.path(), ContextOptions::default())
            .expect("context assembly");

        assert_eq!(context.files.len(), 2);
        assert_eq!(context.files[0].path, "src/config.rs");
        assert!(context.files[0].redacted);
        assert!(!context.files[0].content.contains("supersecretvalue"));
        assert!(context.files[0].content_hash.len() == 64);
        assert!(context.files[1].content.contains("pub fn example"));
        assert!(!context.truncated);
    }

    #[test]
    fn redacts_quoted_json_credentials_and_preserves_unrelated_identifiers() {
        let source = concat!(
            "{\"apiKey\": \"json-secret-value\", \"password\": \"second-json-secret\", \"status\": \"active\"}\n",
            "const monkey = \"not-a-secret-value\";\n",
            "const secretariat = \"not-a-secret-either\";\n",
            "const API_KEY: &str = \"ordinary-secret-value\";\n",
            "const MY_API_KEY = \"compound-api-secret\";\n",
            "const DATABASE_PASSWORD = \"compound-db-secret\";\n",
            "const AWS_SECRET_ACCESS_KEY = \"compound-aws-secret\";\n",
            "const DATABASE_URL = \"postgres://db-user:db-password@db.example/app\";\n",
            "const REDIS_URL = \"redis://cache-user:cache-password@cache.example\";\n",
        );

        let redacted = redact_sensitive_content(source);
        assert!(!redacted.contains("json-secret-value"));
        assert!(!redacted.contains("second-json-secret"));
        assert!(!redacted.contains("ordinary-secret-value"));
        assert!(!redacted.contains("compound-api-secret"));
        assert!(!redacted.contains("compound-db-secret"));
        assert!(!redacted.contains("compound-aws-secret"));
        assert!(!redacted.contains("db-user"));
        assert!(!redacted.contains("db-password"));
        assert!(!redacted.contains("cache-user"));
        assert!(!redacted.contains("cache-password"));
        assert!(redacted.contains("\"status\": \"active\""));
        assert!(redacted.contains("not-a-secret-value"));
        assert!(redacted.contains("not-a-secret-either"));
    }

    #[test]
    fn redacts_empty_credential_assignments_without_panicking() {
        assert_eq!(redact_sensitive_content("TOKEN=\n"), "TOKEN=[REDACTED]\n");
    }

    #[test]
    fn redacts_unlabelled_tokens_and_private_key_blocks() {
        let source = concat!(
            "const apiKey = \"ordinary-secret-value\";\n",
            "const opaque = \"ghp_abcdefghijklmnopqrstuvwxyz0123456789\";\n",
            "-----BEGIN PRIVATE KEY-----\n",
            "private-key-material\n",
            "-----END PRIVATE KEY-----\n",
        );

        let redacted = redact_sensitive_content(source);
        assert!(!redacted.contains("ordinary-secret-value"));
        assert!(!redacted.contains("ghp_abcdefghijklmnopqrstuvwxyz"));
        assert!(!redacted.contains("private-key-material"));
        assert!(redacted.contains("[REDACTED PRIVATE KEY]"));
    }

    #[test]
    fn enforces_file_and_total_byte_budgets() {
        let root = tempfile::tempdir().expect("temporary repository");
        fs::write(root.path().join("a.rs"), "0123456789").expect("file a");
        fs::write(root.path().join("b.rs"), "abcdefghij").expect("file b");

        let context = build_repository_context(
            root.path(),
            ContextOptions {
                max_files: 8,
                max_file_bytes: 10,
                max_total_bytes: 10,
                max_depth: 8,
                max_elapsed_ms: 10_000,
            },
        )
        .expect("bounded context");

        assert_eq!(context.files.len(), 1);
        assert_eq!(context.total_bytes, 10);
        assert_eq!(context.omitted_files, 1);
        assert_eq!(context.file_outcomes[0].path, "b.rs");
        assert_eq!(
            context.file_outcomes[0].reason,
            ContextSkipReason::BudgetExceeded
        );
        assert!(context.truncated);
    }

    #[test]
    fn skips_binary_and_oversized_files() {
        let root = tempfile::tempdir().expect("temporary repository");
        fs::write(root.path().join("binary.rs"), [0xff, 0xfe, 0xfd]).expect("binary");
        fs::write(root.path().join("large.rs"), "x".repeat(32)).expect("large");

        let context = build_repository_context(
            root.path(),
            ContextOptions {
                max_files: 8,
                max_file_bytes: 16,
                max_total_bytes: 64,
                max_depth: 8,
                max_elapsed_ms: 10_000,
            },
        )
        .expect("bounded context");

        assert!(context.files.is_empty());
        assert_eq!(context.omitted_files, 2);
        assert!(context.file_outcomes.iter().any(|outcome| {
            outcome.path == "binary.rs" && outcome.reason == ContextSkipReason::Binary
        }));
        assert!(context.file_outcomes.iter().any(|outcome| {
            outcome.path == "large.rs" && outcome.reason == ContextSkipReason::Oversized
        }));
        assert!(context.truncated);
    }

    #[test]
    fn skips_utf8_files_with_binary_control_bytes() {
        let root = tempfile::tempdir().expect("temporary repository");
        fs::write(root.path().join("binary.rs"), "valid text\0binary control")
            .expect("binary-like UTF-8 file");

        let context = build_repository_context(root.path(), ContextOptions::default())
            .expect("context assembly");

        assert!(context.files.is_empty());
        assert_eq!(context.file_outcomes.len(), 1);
        assert_eq!(context.file_outcomes[0].reason, ContextSkipReason::Binary);
    }

    #[cfg(unix)]
    #[test]
    fn excludes_hard_links_to_files_outside_repository() {
        let root = tempfile::tempdir().expect("temporary repository");
        let outside = tempfile::tempdir().expect("outside directory");
        fs::write(
            outside.path().join("secret.rs"),
            "const API_KEY: &str = \"outside-hardlink-secret\";",
        )
        .expect("outside secret");
        fs::hard_link(
            outside.path().join("secret.rs"),
            root.path().join("linked.rs"),
        )
        .expect("create hard link");

        let context = build_repository_context(root.path(), ContextOptions::default())
            .expect("context assembly");
        assert!(context.files.is_empty());
        assert_eq!(context.omitted_files, 1);
    }

    #[test]
    fn rejects_zero_and_excessive_limits() {
        let root = tempfile::tempdir().expect("temporary repository");
        let error = build_repository_context(
            root.path(),
            ContextOptions {
                max_files: 0,
                ..ContextOptions::default()
            },
        )
        .expect_err("zero file limit");
        assert!(error.to_string().contains("limits"));
    }

    #[cfg(unix)]
    #[test]
    fn excludes_symlinks_to_files_outside_repository() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().expect("temporary repository");
        let outside = tempfile::tempdir().expect("outside directory");
        fs::write(
            outside.path().join("secret.rs"),
            "const SECRET: &str = \"outside\";",
        )
        .expect("outside secret");
        symlink(
            outside.path().join("secret.rs"),
            root.path().join("linked.rs"),
        )
        .expect("create symlink");

        let context = build_repository_context(root.path(), ContextOptions::default())
            .expect("context assembly");
        assert!(context.files.is_empty());
    }
}
