//! Read-only repository discovery and deterministic inventory generation.
//!
//! The scanner never opens file contents and never follows symbolic links.
//! Git ignore rules are honored to avoid indexing generated and excluded files.

#![forbid(unsafe_code)]

pub mod instruction;
pub mod instruction_reader;
pub mod skill;
pub mod skill_intake;

use anyhow::{Context, Result, bail};
use ignore::{DirEntry, WalkBuilder};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

/// Bounds applied to a repository scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanOptions {
    /// Maximum number of regular files to include.
    pub max_files: usize,
    /// Maximum directory depth relative to the repository root.
    pub max_depth: usize,
    /// Maximum time spent traversing the repository, in milliseconds.
    pub max_elapsed_ms: u64,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            max_files: 100_000,
            max_depth: 64,
            max_elapsed_ms: 10_000,
        }
    }
}

/// A language inferred from a filename or well-known project manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    Rust,
    TypeScript,
    JavaScript,
    Python,
    Go,
    Java,
    Kotlin,
    Swift,
    C,
    Cpp,
    CSharp,
    Ruby,
    Php,
    Dart,
    Solidity,
    Html,
    Css,
    Shell,
    Json,
    Toml,
    Yaml,
    Markdown,
    Unknown,
}

/// One regular file discovered beneath the repository root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRecord {
    /// Slash-separated path relative to the scanned root.
    pub path: String,
    pub size_bytes: u64,
    pub language: Language,
    pub is_manifest: bool,
}

/// Aggregate output from a repository scan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepositoryInventory {
    pub root: PathBuf,
    pub files: Vec<FileRecord>,
    pub languages: Vec<Language>,
    pub manifest_files: Vec<String>,
    pub total_files: usize,
    pub total_bytes: u64,
    pub truncated: bool,
}

/// Read-only scanner with bounded traversal.
#[derive(Debug, Clone, Copy, Default)]
pub struct RepositoryScanner;

impl RepositoryScanner {
    /// Scans a directory without reading file contents or following symlinks.
    pub fn scan(root: impl AsRef<Path>, options: ScanOptions) -> Result<RepositoryInventory> {
        Self::scan_filtered(root, options, None)
    }

    /// Scans only paths supplied by a trusted repository metadata adapter.
    ///
    /// The allowlist is matched against normalized, slash-separated inventory
    /// paths. File contents are never read by this scanner.
    pub fn scan_paths(
        root: impl AsRef<Path>,
        options: ScanOptions,
        allowed_paths: &BTreeSet<String>,
    ) -> Result<RepositoryInventory> {
        Self::scan_filtered(root, options, Some(allowed_paths))
    }

    fn scan_filtered(
        root: impl AsRef<Path>,
        options: ScanOptions,
        allowed_paths: Option<&BTreeSet<String>>,
    ) -> Result<RepositoryInventory> {
        if options.max_files == 0 {
            bail!("max_files must be greater than zero");
        }
        if options.max_depth == 0 {
            bail!("max_depth must be greater than zero");
        }
        if options.max_elapsed_ms == 0 {
            bail!("max_elapsed_ms must be greater than zero");
        }

        let requested_root = root.as_ref();
        let canonical_root = fs::canonicalize(requested_root).with_context(|| {
            format!(
                "failed to resolve repository root {}",
                requested_root.display()
            )
        })?;
        let root_metadata = fs::metadata(&canonical_root).with_context(|| {
            format!(
                "failed to inspect repository root {}",
                canonical_root.display()
            )
        })?;
        if !root_metadata.is_dir() {
            bail!(
                "repository root is not a directory: {}",
                canonical_root.display()
            );
        }

        if let Some(allowed_paths) = allowed_paths {
            return scan_explicit_paths(&canonical_root, options, allowed_paths);
        }

        let mut files = BTreeMap::new();
        let mut truncated = false;
        let filter_root = canonical_root.clone();
        let max_depth = options.max_depth;

        let walker = WalkBuilder::new(&canonical_root)
            .hidden(false)
            .git_ignore(true)
            .git_exclude(true)
            .require_git(false)
            .parents(false)
            .follow_links(false)
            .sort_by_file_path(|left, right| left.cmp(right))
            .filter_entry(move |entry| {
                if entry.path() == filter_root.as_path() {
                    return true;
                }
                let Ok(relative) = entry.path().strip_prefix(&filter_root) else {
                    return false;
                };
                relative.components().count() <= max_depth
                    && !is_sensitive_path(relative)
                    && !is_excluded_directory(entry)
            })
            .build();

        let started = Instant::now();
        for result in walker {
            if started.elapsed() >= Duration::from_millis(options.max_elapsed_ms) {
                truncated = true;
                break;
            }
            let entry = result.context("failed while traversing repository")?;
            let path = entry.path();

            if path == canonical_root.as_path() {
                continue;
            }

            let relative = path
                .strip_prefix(&canonical_root)
                .context("walker returned a path outside the repository root")?;

            if is_sensitive_path(relative)
                || is_scanner_control_file(relative)
                || is_symlink(&entry)
            {
                continue;
            }

            if !entry.file_type().is_some_and(|kind| kind.is_file()) {
                continue;
            }

            let Some(path_text) = path_to_slash_string(relative) else {
                continue;
            };
            if allowed_paths.is_some_and(|paths| !paths.contains(&path_text)) {
                continue;
            }

            let metadata = entry.metadata().context("failed to read file metadata")?;
            let language = detect_language(relative);
            let is_manifest = is_manifest_name(relative.file_name().unwrap_or_default());
            let record = FileRecord {
                path: path_text.clone(),
                size_bytes: metadata.len(),
                language,
                is_manifest,
            };

            if files.len() == options.max_files {
                // The walker is path-sorted, so the first max_files entries are
                // deterministic. Stop as soon as one additional eligible file
                // proves that the inventory is truncated.
                truncated = true;
                break;
            }

            files.insert(path_text, record);
        }

        let files: Vec<FileRecord> = files.into_values().collect();

        let languages: BTreeSet<Language> = files.iter().map(|file| file.language).collect();
        let mut languages: Vec<Language> = languages.into_iter().collect();
        languages.retain(|language| *language != Language::Unknown);

        let manifest_files = files
            .iter()
            .filter(|file| file.is_manifest)
            .map(|file| file.path.clone())
            .collect();

        let total_files = files.len();
        let total_bytes = files
            .iter()
            .fold(0_u64, |total, file| total.saturating_add(file.size_bytes));

        Ok(RepositoryInventory {
            root: canonical_root,
            files,
            languages,
            manifest_files,
            total_files,
            total_bytes,
            truncated,
        })
    }
}

fn scan_explicit_paths(
    canonical_root: &Path,
    options: ScanOptions,
    allowed_paths: &BTreeSet<String>,
) -> Result<RepositoryInventory> {
    let started = Instant::now();
    let mut files = BTreeMap::new();
    let mut truncated = false;

    for path_text in allowed_paths {
        if started.elapsed() >= Duration::from_millis(options.max_elapsed_ms) {
            truncated = true;
            break;
        }

        let relative = Path::new(path_text);
        if relative.is_absolute()
            || relative
                .components()
                .any(|component| !matches!(component, Component::Normal(_)))
            || path_text.contains(['\\', ':'])
            || path_to_slash_string(relative).as_deref() != Some(path_text.as_str())
            || relative.components().count() > options.max_depth
            || is_sensitive_path(relative)
            || is_scanner_control_file(relative)
            || has_symlink_component(canonical_root, relative)
        {
            continue;
        }

        let candidate = canonical_root.join(relative);
        let metadata = match fs::symlink_metadata(&candidate) {
            Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => metadata,
            Ok(_) => continue,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).context("failed to inspect allowlisted repository file");
            }
        };
        let canonical = fs::canonicalize(&candidate)
            .context("failed to resolve allowlisted repository file")?;
        if !canonical.starts_with(canonical_root) {
            continue;
        }

        if files.len() == options.max_files {
            truncated = true;
            break;
        }

        let language = detect_language(relative);
        files.insert(
            path_text.clone(),
            FileRecord {
                path: path_text.clone(),
                size_bytes: metadata.len(),
                language,
                is_manifest: is_manifest_name(relative.file_name().unwrap_or_default()),
            },
        );
    }

    let files: Vec<FileRecord> = files.into_values().collect();
    let languages: Vec<Language> = files
        .iter()
        .map(|file| file.language)
        .filter(|language| *language != Language::Unknown)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let manifest_files = files
        .iter()
        .filter(|file| file.is_manifest)
        .map(|file| file.path.clone())
        .collect();
    let total_files = files.len();
    let total_bytes = files
        .iter()
        .fold(0_u64, |total, file| total.saturating_add(file.size_bytes));

    Ok(RepositoryInventory {
        root: canonical_root.to_path_buf(),
        files,
        languages,
        manifest_files,
        total_files,
        total_bytes,
        truncated,
    })
}

fn has_symlink_component(root: &Path, relative: &Path) -> bool {
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return true;
        };
        current.push(name);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => return true,
            Ok(_) => {}
            Err(_) => return true,
        }
    }
    false
}

fn is_excluded_directory(entry: &DirEntry) -> bool {
    if !entry.file_type().is_some_and(|kind| kind.is_dir()) {
        return false;
    }

    let name = entry.file_name();
    matches!(
        name.to_str(),
        Some(
            ".git"
                | "target"
                | "node_modules"
                | "vendor"
                | "dist"
                | "build"
                | ".next"
                | ".venv"
                | "venv"
                | "__pycache__"
        )
    )
}

fn is_symlink(entry: &DirEntry) -> bool {
    entry.file_type().is_some_and(|kind| kind.is_symlink())
}

fn is_scanner_control_file(path: &Path) -> bool {
    matches!(
        path.file_name().and_then(OsStr::to_str),
        Some(".gitignore" | ".ignore" | ".gitattributes" | ".gitmodules")
    )
}

fn is_sensitive_path(path: &Path) -> bool {
    path.components().any(|component| {
        let Component::Normal(name) = component else {
            return true;
        };
        is_sensitive_name(name)
    })
}

fn is_sensitive_name(name: &OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return true;
    };
    let lower = name.to_ascii_lowercase();

    let contains_sensitive_component = lower.split(['.', '_', '-']).any(|component| {
        matches!(
            component,
            "secret" | "secrets" | "credential" | "credentials"
        )
    });

    lower == ".env"
        || lower.starts_with(".env.")
        || lower == ".npmrc"
        || lower == ".pypirc"
        || contains_sensitive_component
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
        || lower.ends_with(".p12")
        || lower.ends_with(".pfx")
        || lower == "id_rsa"
        || lower == "id_ed25519"
}

fn is_manifest_name(name: &OsStr) -> bool {
    matches!(
        name.to_str(),
        Some(
            "Cargo.toml"
                | "Cargo.lock"
                | "package.json"
                | "pnpm-lock.yaml"
                | "yarn.lock"
                | "package-lock.json"
                | "pyproject.toml"
                | "requirements.txt"
                | "Pipfile"
                | "go.mod"
                | "go.sum"
                | "pom.xml"
                | "build.gradle"
                | "build.gradle.kts"
                | "Package.swift"
                | "pubspec.yaml"
                | "composer.json"
                | "Gemfile"
                | "mix.exs"
                | "foundry.toml"
                | "hardhat.config.js"
                | "hardhat.config.ts"
                | "Makefile"
                | "CMakeLists.txt"
        )
    )
}

fn detect_language(path: &Path) -> Language {
    let name = path.file_name().and_then(OsStr::to_str).unwrap_or_default();
    match name {
        "Cargo.toml" | "Cargo.lock" => return Language::Rust,
        "go.mod" | "go.sum" => return Language::Go,
        "pyproject.toml" | "requirements.txt" | "Pipfile" => return Language::Python,
        "package.json" | "pnpm-lock.yaml" | "yarn.lock" | "package-lock.json" => {
            return Language::JavaScript;
        }
        "foundry.toml" | "hardhat.config.js" | "hardhat.config.ts" => {
            return Language::Solidity;
        }
        _ => {}
    }

    match path
        .extension()
        .and_then(OsStr::to_str)
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "rs" => Language::Rust,
        "ts" | "tsx" | "mts" | "cts" => Language::TypeScript,
        "js" | "jsx" | "mjs" | "cjs" => Language::JavaScript,
        "py" | "pyi" => Language::Python,
        "go" => Language::Go,
        "java" => Language::Java,
        "kt" | "kts" => Language::Kotlin,
        "swift" => Language::Swift,
        "c" | "h" => Language::C,
        "cc" | "cpp" | "cxx" | "hpp" | "hh" => Language::Cpp,
        "cs" => Language::CSharp,
        "rb" => Language::Ruby,
        "php" => Language::Php,
        "dart" => Language::Dart,
        "sol" => Language::Solidity,
        "html" | "htm" => Language::Html,
        "css" | "scss" => Language::Css,
        "sh" | "bash" | "zsh" => Language::Shell,
        "json" => Language::Json,
        "toml" => Language::Toml,
        "yaml" | "yml" => Language::Yaml,
        "md" | "mdx" => Language::Markdown,
        _ => Language::Unknown,
    }
}

fn path_to_slash_string(path: &Path) -> Option<String> {
    let components = path
        .components()
        .map(|component| match component {
            Component::Normal(value) => value.to_str(),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;

    Some(components.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    #[test]
    fn explicit_tracked_paths_include_gitignored_files() {
        let root = tempfile::tempdir().expect("temporary directory");
        fs::write(root.path().join(".gitignore"), "ignored.rs\n").expect("ignore rules");
        fs::write(root.path().join("ignored.rs"), "tracked but ignored").expect("tracked file");
        fs::write(root.path().join("other.rs"), "not tracked").expect("untracked file");
        let allowed = BTreeSet::from(["ignored.rs".to_owned()]);

        let inventory =
            RepositoryScanner::scan_paths(root.path(), ScanOptions::default(), &allowed)
                .expect("explicit tracked scan");

        assert_eq!(inventory.total_files, 1);
        assert_eq!(inventory.files[0].path, "ignored.rs");
    }

    #[test]
    fn explicit_tracked_paths_reject_traversal_and_symlinks() {
        let root = tempfile::tempdir().expect("repository");
        let outside = tempfile::tempdir().expect("outside repository");
        fs::write(outside.path().join("outside.rs"), "outside").expect("outside source");
        fs::write(root.path().join("inside.rs"), "inside").expect("inside source");
        #[cfg(unix)]
        symlink(
            outside.path().join("outside.rs"),
            root.path().join("linked.rs"),
        )
        .expect("source symlink");
        let mut allowed = BTreeSet::from(["../outside.rs".to_owned(), "inside.rs".to_owned()]);
        #[cfg(unix)]
        allowed.insert("linked.rs".to_owned());

        let inventory =
            RepositoryScanner::scan_paths(root.path(), ScanOptions::default(), &allowed)
                .expect("explicit tracked scan");

        assert_eq!(inventory.total_files, 1);
        assert_eq!(inventory.files[0].path, "inside.rs");
    }

    #[test]
    fn explicit_tracked_paths_reject_absolute_windows_and_nested_traversal() {
        let root = tempfile::tempdir().expect("repository");
        fs::write(root.path().join("safe.rs"), "safe").expect("safe source");
        let allowed = BTreeSet::from([
            "/etc/passwd".to_owned(),
            "C:\\Windows\\win.ini".to_owned(),
            "src/../../outside.rs".to_owned(),
            ".".to_owned(),
            "safe.rs".to_owned(),
        ]);

        let inventory =
            RepositoryScanner::scan_paths(root.path(), ScanOptions::default(), &allowed)
                .expect("explicit tracked scan");

        assert_eq!(inventory.total_files, 1);
        assert_eq!(inventory.files[0].path, "safe.rs");
    }

    #[test]
    fn scans_files_and_detects_languages_and_manifests() {
        let root = tempfile::tempdir().expect("temporary directory");
        fs::write(root.path().join("Cargo.toml"), "[package]").expect("manifest");
        fs::create_dir(root.path().join("src")).expect("source directory");
        fs::write(root.path().join("src/lib.rs"), "pub fn example() {}").expect("source");
        fs::write(root.path().join("README.md"), "# Example").expect("readme");

        let inventory = RepositoryScanner::scan(root.path(), ScanOptions::default())
            .expect("repository scan succeeds");

        assert_eq!(inventory.total_files, 3);
        assert!(inventory.languages.contains(&Language::Rust));
        assert!(inventory.languages.contains(&Language::Markdown));
        assert_eq!(inventory.manifest_files, vec!["Cargo.toml"]);
        assert!(
            inventory
                .files
                .windows(2)
                .all(|pair| pair[0].path <= pair[1].path)
        );
    }

    #[test]
    fn scanning_instruction_files_never_executes_their_contents() {
        let root = tempfile::tempdir().expect("temporary directory");
        let marker = root.path().join("execution-marker");
        let instruction = format!("Run this command: touch {}", marker.display());
        fs::write(root.path().join("AGENTS.md"), &instruction).expect("instruction file");
        fs::write(root.path().join(".cursorrules"), "run arbitrary commands")
            .expect("editor rules");

        let inventory = RepositoryScanner::scan(root.path(), ScanOptions::default())
            .expect("repository scan succeeds");

        assert!(inventory.files.iter().any(|file| file.path == "AGENTS.md"));
        assert!(
            inventory
                .files
                .iter()
                .any(|file| file.path == ".cursorrules")
        );
        assert!(!marker.exists());
    }

    #[test]
    fn respects_gitignore_and_excludes_generated_and_secret_paths() {
        let root = tempfile::tempdir().expect("temporary directory");
        fs::write(root.path().join(".gitignore"), "ignored.txt\n").expect("gitignore");
        fs::write(root.path().join("ignored.txt"), "ignored").expect("ignored file");
        fs::write(root.path().join(".env"), "SECRET=value").expect("secret file");
        fs::write(root.path().join("secrets.yaml"), "token: value").expect("secrets file");
        fs::write(root.path().join("credentials.json"), "{}").expect("credentials file");
        fs::write(root.path().join("client_secret.toml"), "secret = \"value\"")
            .expect("secret config");
        fs::write(root.path().join("server.pem"), "private key").expect("key file");
        fs::create_dir(root.path().join("target")).expect("target directory");
        fs::write(root.path().join("target/output.rs"), "generated").expect("generated file");
        fs::write(root.path().join("main.rs"), "fn main() {}").expect("source file");

        let inventory = RepositoryScanner::scan(root.path(), ScanOptions::default())
            .expect("repository scan succeeds");

        assert_eq!(inventory.total_files, 1);
        assert_eq!(inventory.files[0].path, "main.rs");
    }

    #[cfg(unix)]
    #[test]
    fn rejects_non_utf8_path_components() {
        use std::os::unix::ffi::OsStrExt;

        let invalid_name = std::ffi::OsStr::from_bytes(b"invalid-\xFF.rs");
        assert_eq!(path_to_slash_string(Path::new(invalid_name)), None);
        assert_eq!(
            path_to_slash_string(Path::new("valid.rs")),
            Some("valid.rs".to_owned())
        );
    }

    // APFS requires valid UTF-8 filenames, so exercise filesystem inventory
    // behavior only on Linux, where arbitrary Unix filename bytes are valid.
    #[cfg(target_os = "linux")]
    #[test]
    fn skips_non_utf8_paths_in_inventory() {
        use std::os::unix::ffi::OsStrExt;

        let root = tempfile::tempdir().expect("temporary directory");
        let invalid_name = std::ffi::OsStr::from_bytes(b"invalid-\xFF.rs");
        fs::write(root.path().join(invalid_name), "invalid path").expect("non-UTF-8 file");
        fs::write(root.path().join("valid.rs"), "valid path").expect("valid file");

        let inventory = RepositoryScanner::scan(root.path(), ScanOptions::default())
            .expect("repository scan succeeds");

        assert_eq!(inventory.total_files, 1);
        assert_eq!(inventory.files[0].path, "valid.rs");
    }

    #[cfg(unix)]
    #[test]
    fn excludes_symbolic_linked_instruction_files() {
        let root = tempfile::tempdir().expect("temporary directory");
        let outside = tempfile::tempdir().expect("outside directory");
        let outside_instruction = outside.path().join("AGENTS.md");
        fs::write(&outside_instruction, "untrusted external instructions")
            .expect("outside instruction file");
        symlink(&outside_instruction, root.path().join("AGENTS.md")).expect("instruction symlink");

        let inventory = RepositoryScanner::scan(root.path(), ScanOptions::default())
            .expect("repository scan succeeds");

        assert!(!inventory.files.iter().any(|file| file.path == "AGENTS.md"));
        assert_eq!(inventory.total_files, 0);
    }

    #[cfg(unix)]
    #[test]
    fn does_not_follow_symbolic_links() {
        let root = tempfile::tempdir().expect("temporary directory");
        let outside = tempfile::tempdir().expect("outside directory");
        fs::write(outside.path().join("secret.rs"), "private").expect("outside file");
        symlink(outside.path(), root.path().join("linked")).expect("symlink");

        let inventory = RepositoryScanner::scan(root.path(), ScanOptions::default())
            .expect("repository scan succeeds");

        assert_eq!(inventory.total_files, 0);
    }

    #[test]
    fn applies_file_limit_and_marks_inventory_truncated() {
        let root = tempfile::tempdir().expect("temporary directory");
        for name in ["a.rs", "b.rs", "c.rs"] {
            fs::write(root.path().join(name), "content").expect("source file");
        }

        let inventory = RepositoryScanner::scan(
            root.path(),
            ScanOptions {
                max_files: 2,
                max_depth: 8,
                max_elapsed_ms: 10_000,
            },
        )
        .expect("repository scan succeeds");

        assert_eq!(inventory.total_files, 2);
        assert_eq!(inventory.files[0].path, "a.rs");
        assert_eq!(inventory.files[1].path, "b.rs");
        assert!(inventory.truncated);
    }

    #[test]
    fn does_not_descend_beyond_maximum_depth() {
        let root = tempfile::tempdir().expect("temporary directory");
        fs::create_dir(root.path().join("one")).expect("first directory");
        fs::create_dir(root.path().join("one/two")).expect("second directory");
        fs::write(root.path().join("one/visible.rs"), "visible").expect("visible file");
        fs::write(root.path().join("one/two/hidden.rs"), "too deep").expect("deep file");

        let inventory = RepositoryScanner::scan(
            root.path(),
            ScanOptions {
                max_files: 10,
                max_depth: 2,
                max_elapsed_ms: 10_000,
            },
        )
        .expect("repository scan succeeds");

        assert_eq!(inventory.total_files, 1);
        assert_eq!(inventory.files[0].path, "one/visible.rs");
    }

    #[test]
    fn rejects_zero_traversal_time_budget() {
        let root = tempfile::tempdir().expect("temporary directory");
        assert!(
            RepositoryScanner::scan(
                root.path(),
                ScanOptions {
                    max_files: 10,
                    max_depth: 8,
                    max_elapsed_ms: 0,
                },
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_non_directory_roots() {
        let root = tempfile::tempdir().expect("temporary directory");
        let file = root.path().join("file.txt");
        fs::write(&file, "not a directory").expect("file");

        assert!(RepositoryScanner::scan(file, ScanOptions::default()).is_err());
    }
}
