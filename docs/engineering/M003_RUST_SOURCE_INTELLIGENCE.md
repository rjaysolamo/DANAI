# M003 - Rust source intelligence

## Objective

Introduce syntax-aware Rust source analysis without executing repository code or relying on filename heuristics.

## Initial implementation

The `danai-language` crate parses caller-supplied Rust source text with `syn` and emits:
- declarations for modules, functions, structs, enums, traits, methods, constants, statics, type aliases, and unions;
- declaration visibility and source line ranges;
- normalized, sorted, deduplicated `use` import paths;
- source path and line count.

## Safety and resource boundaries

- Source is supplied by the caller; the analyzer does not open files or traverse paths.
- Reject non-`.rs` paths and source larger than the caller-provided byte limit.
- Parsing is syntax-only: no macro expansion, procedural macro execution, build scripts, compiler invocation, or dependency resolution.
- External module files are not followed.
- Syntax errors are returned as errors rather than silently producing partial analysis.

## CLI usage

The analyzer can consume source text from standard input without opening files itself:

```bash
cat src/lib.rs | cargo run -p danai -- source analyze-rust --path src/lib.rs
```

The CLI enforces a default 1 MiB input cap. Use `--max-source-bytes` to set a lower limit.

## Known limitations

This is a Rust syntax index, not a complete semantic model. It does not resolve names, infer types, expand macros, evaluate conditional compilation, follow out-of-line modules, or identify generated declarations. Symbol visibility is syntactic and does not model re-exports or effective reachability.

## Verification

Tests cover nested declarations, methods, grouped imports, deterministic import ordering, visibility, line ranges, invalid syntax, path validation, and source-size limits. CI must pass formatting, Clippy, and all workspace tests before merge.
