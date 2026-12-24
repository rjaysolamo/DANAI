//! Deterministic, bounded source segmentation with explicit parser quality.
//!
//! This module is pure: callers provide repository-relative paths and UTF-8
//! source text. It never reads files, executes source, or expands macros.

#![forbid(unsafe_code)]

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::path::{Component, Path};

#[cfg(test)]
use crate::DEFAULT_MAX_SOURCE_BYTES;
use crate::{SymbolKind, analyze_rust_source};

pub const DEFAULT_MAX_SEGMENTS: usize = 512;
pub const DEFAULT_MAX_SEGMENT_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceLanguage {
    Rust,
    TypeScript,
    JavaScript,
    Go,
    CSharp,
    Cpp,
    Nix,
    Markdown,
    Toml,
    Yaml,
    Json,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParserStatus {
    Parsed,
    Partial,
    Fallback,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SegmentKind {
    Declaration,
    DocumentSection,
    ConfigurationEntry,
    RawText,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceSegment {
    /// Stable for identical path, segment kind, ordinal, and content.
    pub id: String,
    pub path: String,
    pub language: SourceLanguage,
    pub kind: SegmentKind,
    pub name: Option<String>,
    pub parent_id: Option<String>,
    pub line_start: usize,
    pub line_end: usize,
    pub byte_start: usize,
    pub byte_end: usize,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SegmentationResult {
    pub path: String,
    pub language: SourceLanguage,
    pub parser_status: ParserStatus,
    pub parser_name: String,
    pub diagnostics: Vec<String>,
    pub symbols: Vec<crate::Symbol>,
    pub imports: Vec<String>,
    pub doc_comments: Vec<String>,
    pub segments: Vec<SourceSegment>,
    pub truncated: bool,
}

/// Segments source without filesystem access or execution.
///
/// Syntax-aware parsing is used for Rust and Markdown. JSON and TOML are
/// validated with their existing parsers before deterministic entry fallback.
/// Other listed programming/configuration languages use declaration-aware
/// lexical boundaries and are explicitly marked as fallback parsing.
pub fn segment_source(
    path: impl AsRef<Path>,
    source: &str,
    max_source_bytes: usize,
    max_segments: usize,
    max_segment_bytes: usize,
) -> Result<SegmentationResult> {
    let path = path.as_ref();
    validate_path(path)?;
    if max_source_bytes == 0 || max_segments == 0 || max_segment_bytes == 0 {
        bail!("segmentation limits must be greater than zero");
    }
    if source.len() > max_source_bytes {
        bail!("source exceeds the configured byte limit of {max_source_bytes}");
    }

    let path_text = path.to_string_lossy().into_owned();
    let language = detect_language(path);
    if language == SourceLanguage::Unsupported {
        return Ok(raw_result(
            path_text,
            language,
            ParserStatus::Fallback,
            "bounded-raw",
            "unsupported file extension; retained as raw evidence",
            source,
            max_segments,
            max_segment_bytes,
        ));
    }

    match language {
        SourceLanguage::Rust => segment_rust(
            &path_text,
            source,
            max_source_bytes,
            max_segments,
            max_segment_bytes,
        ),
        SourceLanguage::Markdown => segment_markdown(
            &path_text,
            source,
            max_source_bytes,
            max_segments,
            max_segment_bytes,
        ),
        SourceLanguage::Json => segment_validated_config(
            &path_text,
            source,
            language,
            "serde_json",
            serde_json::from_str::<serde_json::Value>(source).map(|_| ()),
            max_segments,
            max_segment_bytes,
        ),
        SourceLanguage::Toml => segment_validated_config(
            &path_text,
            source,
            language,
            "toml",
            toml::from_str::<toml::Value>(source).map(|_| ()),
            max_segments,
            max_segment_bytes,
        ),
        SourceLanguage::Yaml => Ok(segment_yaml_fallback(
            &path_text,
            source,
            max_segments,
            max_segment_bytes,
        )),
        _ => Ok(segment_lexical(
            &path_text,
            source,
            language,
            max_segments,
            max_segment_bytes,
        )),
    }
}

fn validate_path(path: &Path) -> Result<()> {
    if path.as_os_str().is_empty()
        || path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        bail!("source path must be a non-empty repository-relative path");
    }
    Ok(())
}

fn detect_language(path: &Path) -> SourceLanguage {
    match path.extension().and_then(OsStr::to_str).unwrap_or_default() {
        "rs" => SourceLanguage::Rust,
        "ts" | "tsx" => SourceLanguage::TypeScript,
        "js" | "jsx" | "mjs" | "cjs" => SourceLanguage::JavaScript,
        "go" => SourceLanguage::Go,
        "cs" => SourceLanguage::CSharp,
        "c" | "cc" | "cpp" | "cxx" | "h" | "hh" | "hpp" | "hxx" => SourceLanguage::Cpp,
        "nix" => SourceLanguage::Nix,
        "md" | "mdx" => SourceLanguage::Markdown,
        "toml" => SourceLanguage::Toml,
        "yaml" | "yml" => SourceLanguage::Yaml,
        "json" => SourceLanguage::Json,
        _ => SourceLanguage::Unsupported,
    }
}

fn segment_rust(
    path: &str,
    source: &str,
    max_source_bytes: usize,
    max_segments: usize,
    max_segment_bytes: usize,
) -> Result<SegmentationResult> {
    let analysis = match analyze_rust_source(path, source, max_source_bytes) {
        Ok(analysis) => analysis,
        Err(error) => {
            return Ok(raw_result(
                path.to_owned(),
                SourceLanguage::Rust,
                ParserStatus::Partial,
                "syn",
                &format!("Rust parser failed; retained bounded raw evidence: {error}"),
                source,
                max_segments,
                max_segment_bytes,
            ));
        }
    };
    let symbols = analysis.symbols.clone();
    let imports = analysis.imports.clone();
    let doc_comments = extract_doc_comments(source);
    let mut entries = Vec::new();
    let mut module_ids = Vec::new();
    let mut truncated = false;

    for (ordinal, symbol) in symbols.iter().enumerate() {
        if entries.len() >= max_segments {
            truncated = true;
            break;
        }
        let start = line_offset(source, symbol.line_start);
        let end = line_end_offset(source, symbol.line_end);
        if end.saturating_sub(start) > max_segment_bytes {
            truncated = true;
            continue;
        }
        let segment = make_segment(
            path,
            SourceLanguage::Rust,
            SegmentKind::Declaration,
            Some(symbol.name.clone()),
            source,
            start,
            end,
            ordinal,
        );
        if symbol.kind == SymbolKind::Module {
            module_ids.push((
                ordinal,
                symbol.line_start,
                symbol.line_end,
                segment.id.clone(),
            ));
        }
        entries.push((ordinal, symbol.line_start, symbol.line_end, segment));
    }

    for (ordinal, line_start, line_end, segment) in &mut entries {
        let parent = module_ids
            .iter()
            .filter(|(module_ordinal, module_start, module_end, _)| {
                *module_ordinal != *ordinal
                    && module_start <= line_start
                    && module_end >= line_end
                    && (module_start < line_start || module_end > line_end)
            })
            .min_by_key(|(_, module_start, module_end, _)| *module_end - *module_start);
        segment.parent_id = parent.map(|(_, _, _, id)| id.clone());
    }

    let mut segments: Vec<SourceSegment> = entries
        .into_iter()
        .map(|(_, _, _, segment)| segment)
        .collect();
    if segments.is_empty() && !source.is_empty() {
        if source.len() <= max_segment_bytes && max_segments > 0 {
            segments.push(make_segment(
                path,
                SourceLanguage::Rust,
                SegmentKind::RawText,
                None,
                source,
                0,
                source.len(),
                0,
            ));
        } else {
            truncated = true;
        }
    }

    Ok(SegmentationResult {
        path: path.to_owned(),
        language: SourceLanguage::Rust,
        parser_status: ParserStatus::Parsed,
        parser_name: "syn".to_owned(),
        diagnostics: Vec::new(),
        symbols,
        imports,
        doc_comments,
        segments,
        truncated,
    })
}

fn segment_markdown(
    path: &str,
    source: &str,
    max_source_bytes: usize,
    max_segments: usize,
    max_segment_bytes: usize,
) -> Result<SegmentationResult> {
    let index = danai_docs::index_markdown(path, source, max_source_bytes, max_segments)?;
    let mut segments = Vec::new();
    let mut truncated = index.truncated;
    for (ordinal, section) in index.sections.iter().enumerate() {
        if section.content.len() > max_segment_bytes {
            truncated = true;
            continue;
        }
        segments.push(make_segment(
            path,
            SourceLanguage::Markdown,
            SegmentKind::DocumentSection,
            Some(section.title.clone()),
            source,
            section.byte_start,
            section.byte_end,
            ordinal,
        ));
    }
    Ok(SegmentationResult {
        path: path.to_owned(),
        language: SourceLanguage::Markdown,
        parser_status: ParserStatus::Parsed,
        parser_name: "pulldown-cmark".to_owned(),
        diagnostics: Vec::new(),
        symbols: Vec::new(),
        imports: Vec::new(),
        doc_comments: Vec::new(),
        segments,
        truncated,
    })
}

fn segment_validated_config(
    path: &str,
    source: &str,
    language: SourceLanguage,
    parser_name: &str,
    validation: std::result::Result<(), impl std::fmt::Display>,
    max_segments: usize,
    max_segment_bytes: usize,
) -> Result<SegmentationResult> {
    let (status, diagnostics) = match validation {
        Ok(()) => (ParserStatus::Parsed, Vec::new()),
        Err(error) => (
            ParserStatus::Partial,
            vec![format!(
                "{parser_name} validation failed; retained bounded raw entries: {error}"
            )],
        ),
    };
    let (segments, truncated) =
        config_entries(path, source, language, max_segments, max_segment_bytes);
    Ok(SegmentationResult {
        path: path.to_owned(),
        language,
        parser_status: status,
        parser_name: parser_name.to_owned(),
        diagnostics,
        symbols: Vec::new(),
        imports: extract_imports(source, language),
        doc_comments: extract_doc_comments(source),
        segments,
        truncated,
    })
}

fn segment_yaml_fallback(
    path: &str,
    source: &str,
    max_segments: usize,
    max_segment_bytes: usize,
) -> SegmentationResult {
    let (segments, truncated) = config_entries(
        path,
        source,
        SourceLanguage::Yaml,
        max_segments,
        max_segment_bytes,
    );
    SegmentationResult {
        path: path.to_owned(),
        language: SourceLanguage::Yaml,
        parser_status: ParserStatus::Fallback,
        parser_name: "bounded-yaml-entry-boundaries".to_owned(),
        diagnostics: vec![
            "YAML is segmented using deterministic key boundaries; no YAML grammar or schema validation is performed.".to_owned(),
        ],
        symbols: Vec::new(),
        imports: Vec::new(),
        doc_comments: extract_doc_comments(source),
        segments,
        truncated,
    }
}

fn config_entries(
    path: &str,
    source: &str,
    language: SourceLanguage,
    max_segments: usize,
    max_segment_bytes: usize,
) -> (Vec<SourceSegment>, bool) {
    let mut starts = Vec::new();
    let mut offset = 0;
    for line in source.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let is_entry = match language {
            SourceLanguage::Json => trimmed.starts_with('"') && trimmed.contains(':'),
            SourceLanguage::Toml => {
                trimmed.starts_with('[') && trimmed.ends_with("]\n")
                    || (trimmed.contains('=') && !trimmed.starts_with('#'))
            }
            SourceLanguage::Yaml => {
                !trimmed.is_empty()
                    && !trimmed.starts_with('#')
                    && !trimmed.starts_with('-')
                    && trimmed.contains(':')
            }
            _ => false,
        };
        if is_entry {
            starts.push(offset);
        }
        offset += line.len();
    }
    if starts.first().copied().unwrap_or(0) > 0 {
        starts.insert(0, 0);
    }
    if starts.is_empty() && !source.is_empty() {
        starts.push(0);
    }
    starts.sort_unstable();
    starts.dedup();

    let mut segments = Vec::new();
    let mut truncated = starts.len() > max_segments;
    for (ordinal, start) in starts.iter().copied().enumerate() {
        if ordinal >= max_segments {
            truncated = true;
            break;
        }
        let end = starts.get(ordinal + 1).copied().unwrap_or(source.len());
        if end.saturating_sub(start) > max_segment_bytes {
            truncated = true;
            continue;
        }
        let first_line = source[start..end].lines().next().unwrap_or_default().trim();
        let name = first_line
            .split([':', '=', '['])
            .next()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        segments.push(make_segment(
            path,
            language,
            SegmentKind::ConfigurationEntry,
            name,
            source,
            start,
            end,
            ordinal,
        ));
    }
    (segments, truncated)
}

fn segment_lexical(
    path: &str,
    source: &str,
    language: SourceLanguage,
    max_segments: usize,
    max_segment_bytes: usize,
) -> SegmentationResult {
    let mut starts = Vec::new();
    let mut offset = 0;
    for line in source.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if looks_like_declaration(trimmed, language) {
            starts.push(offset);
        }
        offset += line.len();
    }
    if starts.first().copied().unwrap_or(0) > 0 {
        starts.insert(0, 0);
    }
    if starts.is_empty() && !source.is_empty() {
        starts.push(0);
    }
    starts.sort_unstable();
    starts.dedup();

    let mut segments = Vec::new();
    let mut truncated = starts.len() > max_segments;
    for (ordinal, start) in starts.iter().copied().enumerate().take(max_segments) {
        let end = starts.get(ordinal + 1).copied().unwrap_or(source.len());
        if end.saturating_sub(start) > max_segment_bytes {
            truncated = true;
            continue;
        }
        let first_line = source[start..end].lines().next().unwrap_or_default().trim();
        let name = declaration_name(first_line);
        segments.push(make_segment(
            path,
            language,
            SegmentKind::Declaration,
            name,
            source,
            start,
            end,
            ordinal,
        ));
    }

    SegmentationResult {
        path: path.to_owned(),
        language,
        parser_status: ParserStatus::Fallback,
        parser_name: "bounded-lexical-boundaries".to_owned(),
        diagnostics: vec![
            "No grammar parser is configured for this language; boundaries are heuristic and must not be treated as compiler-validated syntax.".to_owned(),
        ],
        symbols: Vec::new(),
        imports: extract_imports(source, language),
        doc_comments: extract_doc_comments(source),
        segments,
        truncated,
    }
}

fn looks_like_declaration(line: &str, language: SourceLanguage) -> bool {
    let patterns: &[&str] = match language {
        SourceLanguage::TypeScript | SourceLanguage::JavaScript => &[
            "export ",
            "export{",
            "export{",
            "function ",
            "async function ",
            "class ",
            "interface ",
            "type ",
            "enum ",
            "const ",
            "let ",
            "var ",
        ],
        SourceLanguage::Go => &["package ", "func ", "type ", "var ", "const "],
        SourceLanguage::CSharp => &[
            "namespace ",
            "public ",
            "internal ",
            "private ",
            "protected ",
            "class ",
            "struct ",
            "interface ",
            "enum ",
            "record ",
        ],
        SourceLanguage::Cpp => &[
            "namespace ",
            "class ",
            "struct ",
            "enum ",
            "template<",
            "template <",
            "using ",
            "#include ",
        ],
        SourceLanguage::Nix => &["let", "with ", "{", "in "],
        _ => &[],
    };
    patterns.iter().any(|pattern| line.starts_with(pattern))
}

fn declaration_name(line: &str) -> Option<String> {
    let line = line.trim_start_matches("export ").trim();
    let keyword = [
        "async function ",
        "function ",
        "class ",
        "interface ",
        "type ",
        "enum ",
        "func ",
        "namespace ",
        "struct ",
        "record ",
        "package ",
        "const ",
        "let ",
        "var ",
        "using ",
    ]
    .iter()
    .find(|keyword| line.starts_with(**keyword))?;
    let remainder = line.strip_prefix(keyword)?.trim_start();
    let name: String = remainder
        .chars()
        .take_while(|character| {
            character.is_alphanumeric() || *character == '_' || *character == '$'
        })
        .collect();
    (!name.is_empty()).then_some(name)
}

#[allow(clippy::too_many_arguments)]
fn raw_result(
    path: String,
    language: SourceLanguage,
    parser_status: ParserStatus,
    parser_name: &str,
    diagnostic: &str,
    source: &str,
    max_segments: usize,
    max_segment_bytes: usize,
) -> SegmentationResult {
    let mut segments = Vec::new();
    let mut start = 0;
    let mut truncated = false;

    while start < source.len() {
        if segments.len() >= max_segments {
            truncated = true;
            break;
        }

        let target = start.saturating_add(max_segment_bytes);
        let end = source
            .char_indices()
            .map(|(offset, _)| offset)
            .find(|offset| *offset > start && *offset >= target)
            .unwrap_or(source.len());

        segments.push(make_segment(
            &path,
            language,
            SegmentKind::RawText,
            None,
            source,
            start,
            end,
            segments.len(),
        ));
        start = end;
    }

    SegmentationResult {
        path,
        language,
        parser_status,
        parser_name: parser_name.to_owned(),
        diagnostics: vec![diagnostic.to_owned()],
        symbols: Vec::new(),
        imports: Vec::new(),
        doc_comments: extract_doc_comments(source),
        segments,
        truncated,
    }
}

fn line_end_offset(source: &str, line: usize) -> usize {
    let next_line = line.saturating_add(1);
    line_offset(source, next_line)
}

fn line_offset(source: &str, line: usize) -> usize {
    if line <= 1 {
        return 0;
    }
    source
        .match_indices('\n')
        .nth(line.saturating_sub(2))
        .map_or(source.len(), |(offset, _)| offset + 1)
}

fn extract_imports(source: &str, language: SourceLanguage) -> Vec<String> {
    let mut imports = std::collections::BTreeSet::new();
    for line in source.lines() {
        let trimmed = line.trim();
        let candidate = match language {
            SourceLanguage::TypeScript | SourceLanguage::JavaScript
                if trimmed.starts_with("import ") =>
            {
                Some(trimmed)
            }
            SourceLanguage::Go if trimmed.starts_with("import ") => Some(trimmed),
            SourceLanguage::CSharp if trimmed.starts_with("using ") => Some(trimmed),
            SourceLanguage::Cpp if trimmed.starts_with("#include ") => Some(trimmed),
            _ => None,
        };
        if let Some(candidate) = candidate {
            imports.insert(candidate.to_owned());
        }
    }
    imports.into_iter().collect()
}

fn extract_doc_comments(source: &str) -> Vec<String> {
    source
        .lines()
        .map(str::trim)
        .filter(|line| {
            line.starts_with("///")
                || line.starts_with("//!")
                || line.starts_with("/**")
                || line.starts_with('*')
                || line.starts_with("*/")
        })
        .map(str::to_owned)
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn make_segment(
    path: &str,
    language: SourceLanguage,
    kind: SegmentKind,
    name: Option<String>,
    source: &str,
    start: usize,
    end: usize,
    ordinal: usize,
) -> SourceSegment {
    let content = source.get(start..end).unwrap_or_default().to_owned();
    let mut hasher = Sha256::new();
    hasher.update(path.as_bytes());
    hasher.update([0]);
    hasher.update(format!("{kind:?}").as_bytes());
    hasher.update([0]);
    hasher.update(ordinal.to_le_bytes());
    hasher.update([0]);
    hasher.update(content.as_bytes());
    let id = format!("{:x}", hasher.finalize());
    let line_start = source[..start]
        .bytes()
        .filter(|byte| *byte == b'\n')
        .count()
        + 1;
    let line_end = if end > start {
        source[..end].bytes().filter(|byte| *byte == b'\n').count()
            + usize::from(!source[..end].ends_with('\n'))
    } else {
        line_start
    };
    SourceSegment {
        id,
        path: path.to_owned(),
        language,
        kind,
        name,
        parent_id: None,
        line_start,
        line_end: line_end.max(line_start),
        byte_start: start,
        byte_end: end,
        content,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(path: &str, source: &str) -> SegmentationResult {
        segment_source(
            path,
            source,
            DEFAULT_MAX_SOURCE_BYTES,
            DEFAULT_MAX_SEGMENTS,
            DEFAULT_MAX_SEGMENT_BYTES,
        )
        .expect("source should be segmented")
    }

    #[test]
    fn rust_uses_syntax_parser_and_preserves_nested_symbol_provenance() {
        let result = segment(
            "src/lib.rs",
            "pub mod api {\n    pub struct User;\n    pub fn load() {}\n}\n",
        );
        assert_eq!(result.parser_status, ParserStatus::Parsed);
        assert_eq!(result.parser_name, "syn");
        let module = result
            .segments
            .iter()
            .find(|part| part.name.as_deref() == Some("api"))
            .expect("module segment");
        assert!(result.segments.iter().any(|part| {
            part.name.as_deref() == Some("User")
                && part.parent_id.as_deref() == Some(module.id.as_str())
        }));
        assert!(
            result
                .segments
                .iter()
                .all(|part| part.byte_start <= part.byte_end)
        );
    }

    #[test]
    fn markdown_uses_heading_aware_parser() {
        let result = segment("docs/guide.md", "# Intro\nText\n\n## Design\nMore\n");
        assert_eq!(result.parser_status, ParserStatus::Parsed);
        assert_eq!(result.parser_name, "pulldown-cmark");
        assert_eq!(result.segments.len(), 2);
        assert_eq!(result.segments[1].name.as_deref(), Some("Design"));
    }

    #[test]
    fn supported_polyglot_sources_use_explicit_lexical_fallback() {
        for (path, source, language) in [
            (
                "src/main.ts",
                "export function run() {}\n",
                SourceLanguage::TypeScript,
            ),
            (
                "src/main.js",
                "class Runner {}\n",
                SourceLanguage::JavaScript,
            ),
            (
                "main.go",
                "package main\nfunc main() {}\n",
                SourceLanguage::Go,
            ),
            (
                "Program.cs",
                "public class Program {}\n",
                SourceLanguage::CSharp,
            ),
            ("main.cpp", "class Program {};\n", SourceLanguage::Cpp),
            ("flake.nix", "{ outputs = {};\n", SourceLanguage::Nix),
        ] {
            let result = segment(path, source);
            assert_eq!(result.language, language);
            assert_eq!(result.parser_status, ParserStatus::Fallback);
            assert!(!result.segments.is_empty());
            assert!(!result.diagnostics.is_empty());
        }
    }

    #[test]
    fn json_and_toml_are_validated_before_configuration_segmentation() {
        let json = segment(
            "config/app.json",
            "{\n  \"name\": \"danai\",\n  \"enabled\": true\n}\n",
        );
        assert_eq!(json.parser_status, ParserStatus::Parsed);
        assert_eq!(json.parser_name, "serde_json");

        let toml = segment(
            "Cargo.toml",
            "[package]\nname = \"danai\"\nversion = \"0.1.0\"\n",
        );
        assert_eq!(toml.parser_status, ParserStatus::Parsed);
        assert_eq!(toml.parser_name, "toml");
    }

    #[test]
    fn malformed_json_retains_raw_evidence_with_partial_status() {
        let result = segment("config/app.json", "{\"name\": ");
        assert_eq!(result.parser_status, ParserStatus::Partial);
        assert!(!result.segments.is_empty());
        assert!(result.diagnostics[0].contains("validation failed"));
    }

    #[test]
    fn yaml_uses_explicit_fallback_and_keeps_entries() {
        let result = segment("config/app.yaml", "name: danai\nfeatures:\n  - rust\n");
        assert_eq!(result.language, SourceLanguage::Yaml);
        assert_eq!(result.parser_status, ParserStatus::Fallback);
        assert_eq!(result.parser_name, "bounded-yaml-entry-boundaries");
        assert_eq!(result.segments.len(), 2);
        assert!(
            result
                .segments
                .iter()
                .all(|segment| segment.kind == SegmentKind::ConfigurationEntry)
        );
    }

    #[test]
    fn unchanged_input_has_stable_segment_ids_and_exact_byte_spans() {
        let first = segment("src/main.ts", "export function run() {}\n");
        let second = segment("src/main.ts", "export function run() {}\n");
        assert_eq!(first.segments, second.segments);
        for part in first.segments {
            assert_eq!(
                &"export function run() {}\n"[part.byte_start..part.byte_end],
                part.content.as_str()
            );
        }
    }

    #[test]
    fn malformed_rust_returns_partial_status_and_bounded_raw_evidence() {
        let result = segment("src/broken.rs", "pub fn broken(\n");
        assert_eq!(result.parser_status, ParserStatus::Partial);
        assert_eq!(result.parser_name, "syn");
        assert!(!result.segments.is_empty());
        assert!(result.diagnostics[0].contains("parser failed"));
        assert_eq!(result.segments[0].content, "pub fn broken(\n");
    }

    #[test]
    fn rust_analysis_exposes_imports_symbols_and_doc_comments() {
        let result = segment(
            "src/lib.rs",
            "/// Public API docs\nuse std::fmt;\npub struct Item;\n",
        );
        assert!(result.imports.contains(&"std::fmt".to_owned()));
        assert!(result.symbols.iter().any(|symbol| symbol.name == "Item"));
        assert_eq!(result.doc_comments, vec!["/// Public API docs"]);
    }

    #[test]
    fn unicode_source_spans_remain_valid_utf8_boundaries() {
        let source = "/// café docs\npub fn résumé() {}\n";
        let result = segment("src/unicode.rs", source);
        for part in result.segments {
            assert_eq!(
                source.get(part.byte_start..part.byte_end),
                Some(part.content.as_str())
            );
        }
    }

    #[test]
    fn oversized_segments_are_reported_as_truncated() {
        let source = "pub fn first() { let value = 1; let other = 2; }\n";
        let result = segment_source("src/large.rs", source, 1024, 8, 8)
            .expect("source is within the source limit");
        assert!(result.truncated);
    }

    #[test]
    fn rejects_unsafe_paths_and_enforces_source_limit() {
        assert!(segment_source("../secret.rs", "fn main() {}", 1024, 10, 1024).is_err());
        assert!(segment_source("/tmp/secret.rs", "fn main() {}", 1024, 10, 1024).is_err());
        assert!(segment_source("src/main.rs", "fn main() {}", 4, 10, 1024).is_err());
    }

    #[test]
    fn unsupported_files_are_preserved_as_bounded_raw_evidence() {
        let result = segment("assets/notes.txt", "plain text");
        assert_eq!(result.language, SourceLanguage::Unsupported);
        assert_eq!(result.parser_status, ParserStatus::Fallback);
        assert_eq!(result.segments[0].content, "plain text");
    }
}
