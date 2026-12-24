# M028: Code-aware parsing and engineering document segmentation

## Scope and trust boundary

`danai-language` accepts caller-supplied UTF-8 text and a repository-relative path. It performs no filesystem access, network access, macro expansion, build invocation, or source execution. Segment content remains untrusted evidence.

Every segment records its path, detected language, kind, stable content-derived identifier, exact byte offsets, and one-based line range. Source-size, segment-count, and segment-size limits are caller supplied. A caller must preserve the parent source revision and hash from M027 when storing these segments.

## Parser support matrix

| Language / format | Current strategy | Status |
|---|---|---|
| Rust | `syn` syntax tree and declaration visitor | Parsed |
| Markdown / MDX | `pulldown-cmark` heading-aware sections | Parsed |
| JSON | `serde_json` validation plus deterministic entry boundaries | Parsed; raw fallback on invalid input |
| TOML | `toml` validation plus deterministic entry boundaries | Parsed; raw fallback on invalid input |
| TypeScript / TSX | Declaration-aware lexical boundaries | Fallback; not compiler validated |
| JavaScript / JSX / MJS / CJS | Declaration-aware lexical boundaries | Fallback; not compiler validated |
| Go | Declaration-aware lexical boundaries | Fallback; not compiler validated |
| C# | Declaration-aware lexical boundaries | Fallback; not compiler validated |
| C / C++ headers and sources | Declaration-aware lexical boundaries | Fallback; not compiler validated |
| Nix | Bounded lexical boundaries | Fallback; not evaluator validated |
| YAML | Deterministic key/entry boundaries | Fallback; not schema validated |
| Other extensions | Bounded raw evidence | Fallback |

Fallback output is explicitly labelled and includes a diagnostic. It must not be represented as compiler- or grammar-validated structure. YAML and the polyglot programming languages remain candidates for dedicated grammar parsers after dependency licensing, MSRV, security, and maintenance review.

## Failure and truncation behavior

Malformed Rust input returns a parse error to the caller; the caller should retain the original M027 evidence and record parser failure. Invalid JSON/TOML returns partial status with bounded raw entry segments and a diagnostic. Unsupported extensions are retained as raw evidence. Oversized input is rejected before parsing. Segment count and segment byte limits mark results as truncated rather than silently claiming completeness.

## Determinism

Segment IDs are SHA-256 digests over path, segment kind, ordinal, and segment content. Repeating segmentation over unchanged input produces identical IDs and spans. A source edit may legitimately change IDs for affected segments. The source revision and raw source hash remain the authoritative parent provenance.
