# M004 - Markdown documentation intelligence

## Objective

Create a bounded, provenance-preserving index of repository documentation before retrieval or model context assembly is introduced.

## Initial implementation

The danai-docs crate parses caller-supplied Markdown and returns heading-delimited sections with:
- stable section IDs scoped to the document path and ordering;
- heading titles and levels;
- original Markdown content;
- byte ranges and line ranges;
- a truncation flag when the configured section limit is reached.

ATX and Setext headings are recognized by the Markdown parser. Heading-like text inside fenced code blocks is not treated as a section boundary. Documents without headings are returned as one section; text before the first heading is retained as a preamble.

## Safety and resource boundaries

- Callers supply document text; the indexer does not read files or fetch remote documentation.
- Accept only repository-relative .md and .mdx paths without parent traversal.
- Enforce caller-provided byte and section limits.
- Preserve source text as untrusted data; it never becomes an instruction or policy input.
- No HTML rendering, script execution, link fetching, or external resource resolution occurs.

## CLI usage

The indexer can consume Markdown from standard input without opening the source path:

```bash
cat docs/architecture/SYSTEM_ARCHITECTURE.md | cargo run -p danai -- docs index-markdown --path docs/architecture/SYSTEM_ARCHITECTURE.md
```

Use `--max-document-bytes` and `--max-sections` to lower the default limits.

## Known limitations

This is a structural Markdown index, not semantic documentation retrieval. It does not resolve links, ingest remote sites, interpret MDX components, extract code semantics, or rank evidence for a task. Section IDs depend on document ordering and are not content hashes.

## Verification

Tests cover headings, heading levels, source ranges, preambles, fenced code blocks, unheaded documents, truncation, path validation, and size limits. CI must pass formatting, Clippy, and all workspace tests before merge.
