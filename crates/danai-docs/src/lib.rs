//! Bounded Markdown documentation indexing.
//!
//! The indexer consumes caller-supplied text. It does not read files, fetch
//! remote documentation, execute code, or treat document text as instructions.

#![forbid(unsafe_code)]

use anyhow::{Result, bail};
use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::path::{Component, Path};

/// Default maximum size for one Markdown document (2 MiB).
pub const DEFAULT_MAX_DOCUMENT_BYTES: usize = 2 * 1024 * 1024;

/// Default maximum number of sections returned for one document.
pub const DEFAULT_MAX_SECTIONS: usize = 512;

/// A bounded index of a caller-supplied Markdown document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentIndex {
    /// Repository-relative Markdown path.
    pub path: String,
    pub byte_length: usize,
    pub sections: Vec<DocumentSection>,
    /// True when additional sections were omitted by the configured limit.
    pub truncated: bool,
}

/// One heading-delimited section with source provenance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentSection {
    /// Stable within the same path and document ordering.
    pub id: String,
    pub title: String,
    /// Markdown heading level 1-6; None denotes a preamble or unheaded file.
    pub heading_level: Option<u8>,
    pub line_start: usize,
    pub line_end: usize,
    pub byte_start: usize,
    pub byte_end: usize,
    /// Original Markdown, including the heading when present.
    pub content: String,
}

/// Builds a deterministic section index from caller-supplied Markdown text.
///
/// The parser recognizes Markdown headings, including headings inside inline
/// formatting, and ignores heading-like text inside fenced code blocks.
pub fn index_markdown(
    path: impl AsRef<Path>,
    markdown: &str,
    max_document_bytes: usize,
    max_sections: usize,
) -> Result<DocumentIndex> {
    let path = path.as_ref();
    if path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        bail!("document path must be repository-relative");
    }
    if !matches!(
        path.extension(),
        Some(extension)
            if extension == OsStr::new("md") || extension == OsStr::new("mdx")
    ) {
        bail!("documentation indexing requires a .md or .mdx file");
    }
    if max_document_bytes == 0 {
        bail!("max_document_bytes must be greater than zero");
    }
    if max_sections == 0 {
        bail!("max_sections must be greater than zero");
    }
    if markdown.len() > max_document_bytes {
        bail!("document exceeds the configured byte limit of {max_document_bytes}");
    }

    let mut headings = Vec::new();
    let mut truncated = false;
    let heading_limit = max_sections.saturating_add(1);
    let mut active_heading: Option<(usize, u8, String)> = None;

    for (event, range) in Parser::new_ext(markdown, Options::empty()).into_offset_iter() {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                active_heading = Some((range.start, heading_level(level), String::new()));
            }
            Event::Text(text) | Event::Code(text) => {
                if let Some((_, _, title)) = &mut active_heading {
                    title.push_str(&text);
                }
            }
            Event::End(TagEnd::Heading(_)) => {
                if let Some((start, level, title)) = active_heading.take() {
                    if headings.len() == heading_limit {
                        truncated = true;
                        break;
                    }
                    headings.push(HeadingMarker {
                        start,
                        level,
                        title: title.trim().to_owned(),
                    });
                }
            }
            _ => {}
        }
    }

    let path_text = path.to_string_lossy().into_owned();
    let mut ranges = Vec::new();

    if headings.is_empty() {
        let title = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .filter(|stem| !stem.is_empty())
            .unwrap_or_else(|| "Document".to_owned());
        ranges.push(SectionRange {
            title,
            heading_level: None,
            start: 0,
            end: markdown.len(),
        });
    } else {
        if headings[0].start > 0 {
            ranges.push(SectionRange {
                title: "Preamble".to_owned(),
                heading_level: None,
                start: 0,
                end: headings[0].start,
            });
        }

        for (index, heading) in headings.iter().enumerate() {
            let end = headings
                .get(index + 1)
                .map_or(markdown.len(), |next| next.start);
            ranges.push(SectionRange {
                title: heading.title.clone(),
                heading_level: Some(heading.level),
                start: heading.start,
                end,
            });
        }
    }

    truncated |= ranges.len() > max_sections;
    let sections = ranges
        .into_iter()
        .take(max_sections)
        .enumerate()
        .map(|(index, section)| {
            let content = markdown[section.start..section.end].to_owned();
            let line_start = line_number(markdown, section.start);
            let line_end = if section.end > section.start {
                line_number(markdown, section.end - 1)
            } else {
                line_start
            };

            DocumentSection {
                id: format!("{path_text}#section-{}", index + 1),
                title: section.title,
                heading_level: section.heading_level,
                line_start,
                line_end,
                byte_start: section.start,
                byte_end: section.end,
                content,
            }
        })
        .collect();

    Ok(DocumentIndex {
        path: path_text,
        byte_length: markdown.len(),
        sections,
        truncated,
    })
}

struct HeadingMarker {
    start: usize,
    level: u8,
    title: String,
}

struct SectionRange {
    title: String,
    heading_level: Option<u8>,
    start: usize,
    end: usize,
}

fn heading_level(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn line_number(source: &str, byte_offset: usize) -> usize {
    source[..byte_offset]
        .bytes()
        .filter(|byte| *byte == b'\n')
        .count()
        + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexes_headings_and_preserves_source_ranges() {
        let markdown = "# Overview\nIntro text.\n\n## Design\nDetails here.\n";
        let index = index_markdown(
            "docs/guide.md",
            markdown,
            DEFAULT_MAX_DOCUMENT_BYTES,
            DEFAULT_MAX_SECTIONS,
        )
        .expect("valid Markdown");

        assert_eq!(index.sections.len(), 2);
        assert_eq!(index.sections[0].title, "Overview");
        assert_eq!(index.sections[0].heading_level, Some(1));
        assert_eq!(index.sections[0].line_start, 1);
        assert_eq!(index.sections[1].title, "Design");
        assert_eq!(index.sections[1].heading_level, Some(2));
        assert_eq!(index.sections[1].line_start, 4);
        assert!(index.sections[0].content.starts_with("# Overview"));
        assert!(!index.truncated);
    }

    #[test]
    fn ignores_heading_like_text_inside_fenced_code() {
        let markdown =
            "\x60\x60\x60markdown\n# Not a heading\n\x60\x60\x60\n\n# Real heading\nText.\n";
        let index = index_markdown("README.md", markdown, 1024, 10).expect("valid Markdown");

        assert_eq!(index.sections.len(), 2);
        assert_eq!(index.sections[0].title, "Preamble");
        assert!(index.sections[0].content.contains("# Not a heading"));
        assert_eq!(index.sections[1].title, "Real heading");
        assert_eq!(index.sections[1].line_start, 5);
    }

    #[test]
    fn preserves_preamble_before_first_heading() {
        let markdown = "Intro paragraph.\n\n# First section\nBody.\n";
        let index = index_markdown("README.md", markdown, 1024, 10).expect("valid Markdown");

        assert_eq!(index.sections.len(), 2);
        assert_eq!(index.sections[0].title, "Preamble");
        assert_eq!(index.sections[0].heading_level, None);
        assert_eq!(index.sections[1].title, "First section");
    }

    #[test]
    fn marks_section_truncation_without_exceeding_the_limit() {
        let markdown = "# One\nA\n# Two\nB\n# Three\nC\n";
        let index = index_markdown("docs.md", markdown, 1024, 2).expect("valid Markdown");

        assert_eq!(index.sections.len(), 2);
        assert!(index.truncated);
        assert_eq!(index.sections[0].id, "docs.md#section-1");
        assert_eq!(index.sections[1].id, "docs.md#section-2");
    }

    #[test]
    fn indexes_unheaded_documents_as_one_section() {
        let markdown = "A short document without headings.";
        let index = index_markdown("docs/notes.md", markdown, 1024, 10).expect("valid Markdown");

        assert_eq!(index.sections.len(), 1);
        assert_eq!(index.sections[0].title, "notes");
        assert_eq!(index.sections[0].content, markdown);
        assert_eq!(index.sections[0].line_start, 1);
        assert_eq!(index.sections[0].line_end, 1);
    }

    #[test]
    fn rejects_invalid_paths_and_resource_limits() {
        assert!(index_markdown("../secret.md", "# title", 1024, 10).is_err());
        assert!(index_markdown("docs.txt", "# title", 1024, 10).is_err());
        assert!(index_markdown("docs.md", "# title", 2, 10).is_err());
        assert!(index_markdown("docs.md", "# title", 1024, 0).is_err());
    }
}
