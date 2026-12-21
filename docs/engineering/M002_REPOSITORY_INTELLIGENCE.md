# M002 - Repository intelligence

## Objective

Add a read-only, bounded repository inventory capability before source parsing, model use, or execution are introduced.

## Initial implementation

The danai-repository crate discovers regular files beneath a caller-selected root and emits a deterministic inventory containing relative paths, byte sizes, inferred languages, manifest paths, aggregate counts, and a truncation indicator.

## Safety properties

- Canonicalize and validate the requested root before traversal.
- Never follow symbolic links.
- Honor repository .gitignore and .git/info/exclude rules through the ignore walker.
- Exclude common generated directories such as target, node_modules, vendor, dist, build, .next, virtual environments, and Python caches.
- Exclude common credential and private-key filenames and extensions.
- Do not read file contents, invoke Git, execute build tools, or access remote services.
- Bound depth and file count; report when the file limit truncates results.
- Sort output paths to make inventories deterministic.

The scanner is an inventory primitive, not a complete language parser or security scanner. Filename-based language detection is heuristic and must not be treated as proof of a project's complete language composition.

## Verification

Tests cover manifest and language detection, deterministic ordering, gitignore handling, sensitive-path exclusion, generated directories, symlink non-following, file limits, and invalid roots. CI is responsible for running formatting, Clippy, and tests; do not claim success until the workflow result is observed.
