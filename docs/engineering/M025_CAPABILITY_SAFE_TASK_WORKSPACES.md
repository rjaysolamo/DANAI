# M025 - Capability-safe task workspaces

## Status

Partially implemented: a Linux-only retained-root capability supports bounded no-symlink reads and approved snapshot materialization. Materialization preflights every changed file, stages replacements and rollback copies in the same directory, rechecks file identity/content, and invalidates the workspace after partial failure. Worktree ownership records, durable approval, audit integration, and orchestration remain incomplete. M024 provides the pure in-memory patch transform.

## Objective

Establish a filesystem capability boundary for task-owned disposable workspaces. A caller should be able to operate only beneath an explicitly opened workspace root, with bounded reads and staged writes. The original repository checkout remains read-only.

## Implemented read-only slice

The new `danai-workspace` crate currently provides:

- a `WorkspaceBinding` value containing task, base-revision, and workspace identifiers;
- strict relative-path validation without path normalization;
- an opened root directory handle retained for the lifetime of the capability;
- Linux `openat2` path resolution with `BENEATH`, `NO_MAGICLINKS`, and `NO_SYMLINKS` for root acquisition, plus `NO_XDEV` for reads beneath the root;
- bounded reads of regular files only;
- rejection of symlink paths, hard-linked files, directories/special targets, and oversized content;
- fail-closed behavior on non-Linux targets.

This slice is read-only. It does not create the workspace, persist the binding, stage or replace files, or clean up workspace state. It now accepts the M024 `PatchApplicationResult` through bounded validation and a separate binding check that compares the M024 task, base revision, and workspace identifiers against the retained workspace binding. Validation checks every snapshot path, per-file and aggregate size, the M024 changed-file limit, changed-path uniqueness/membership, exact source-to-result content differences, and patch digest format. The M024 result now has private construction fields and immutable accessors, and carries a domain-separated integrity digest over its complete file map, changed paths, patch digest, and task/workspace binding. M025 requires `verify_integrity()` and checks the result's embedded binding against the retained workspace binding before validating the exact source-to-result transition. This prevents safe external callers from fabricating a result with a struct literal and detects mutation of the result payload. It is still not a durable operator-identity signature or authenticated workspace-ownership record; the caller-supplied workspace binding remains metadata, not proof of authenticated ownership. This slice still does not materialize files.

## Why a separate crate

`danai-worker` is a typed verification executor and intentionally mounts its repository read-only. `danai-patch` parses, reviews, and transforms unified diffs in memory. Neither crate should gain ambient write access. A dedicated `danai-workspace` crate will own the filesystem capability and expose a small API to orchestration.

## Dependency and platform gate

### Selected primitive for the Linux read-only slice

The initial implementation uses **rustix 1.1.6** with its `fs` feature. The choice is intentionally limited to the Linux read-only capability slice, not a claim that the complete workspace transaction API is finished.

Evidence reviewed:

- [rustix 1.1.6 filesystem module](https://docs.rs/rustix/1.1.6/rustix/fs/index.html) exposes `openat2`, `openat`, `renameat`, and `renameat_with`.
- [rustix `openat`](https://docs.rs/rustix/1.1.6/rustix/fs/fn.openat.html) provides directory-handle-relative opens.
- [rustix `OFlags`](https://docs.rs/rustix/1.1.6/rustix/fs/struct.OFlags.html) exposes exclusive creation and no-follow flags.
- The crate currently uses `openat2` with Linux resolution constraints and deliberately has no path-string fallback.

The selected API is not yet sufficient evidence for staged multi-file replacement, cleanup, or durable workspace ownership. Those behaviors remain gated on implementation and adversarial tests. The crate's non-Linux implementation returns `UnsupportedPlatform`; it does not silently substitute weaker primitives.

Before extending the implementation, continue evaluating maintained safe Rust capability-filesystem libraries against all of the following:

- safe Rust API; do not relax `#![forbid(unsafe_code)]` in DANAI crates;
- directory-handle-relative traversal and mutation;
- no-follow behavior for every path component, not merely a final `symlink_metadata` check;
- atomic replacement within the opened workspace;
- explicit support and documented limitations for Linux and other target platforms;
- MSRV compatibility with Rust 1.85;
- auditable behavior for hard links, special files, and root replacement.

Do not choose a dependency based only on its name or a marketing claim. Record the exact crate version, API surface, platform behavior, and test evidence before adding it to the workspace. If no suitable safe API is available for a platform, return an unsupported-platform error rather than falling back to a racy check-then-open sequence.

## Proposed API boundary

The initial public API should be deliberately small:

- open an existing task workspace root and retain its directory capability;
- validate a repository-relative path against strict syntax and configured scopes;
- inspect a target as missing or a regular file without following symlinks;
- read bounded regular-file contents;
- preflight a complete set of replacement files before any mutation;
- stage replacement contents in private temporary files beneath the root;
- atomically replace targets on the same filesystem;
- mark the workspace invalid after any partial-application failure;
- remove only task-owned staging artifacts through the retained root capability.

Do not expose arbitrary path-based recursive deletion, arbitrary shell commands, or a generic write API to model-facing code.

## Workspace identity and lifecycle

Each workspace is bound to:

- a generated opaque workspace ID;
- one task ID;
- one canonical base revision/tree identifier;
- the intended repository identity;
- a private root directory created by trusted orchestration.

The workspace manager must not infer ownership from a caller-supplied directory name. It must verify the opened root and its ownership/permissions before use. A stale or replaced root must fail closed.

The source checkout is never a workspace. A workspace must be created from a known base snapshot by trusted orchestration; copying credentials, environment files, arbitrary untracked files, or host Cargo configuration is prohibited.

## Patch application flow

1. Obtain the immutable M024 `PatchApplicationResult` and its approval binding.
2. Verify task, base revision, workspace ID, and patch digest against the workspace record.
3. Validate every changed path and scope.
4. Preflight every target and enforce file-count, path-length, per-file, and aggregate-byte limits.
5. Stage all replacement contents within the workspace using exclusive creation.
6. Flush staged data as required by the supported platform.
7. Revalidate target identities immediately before replacement.
8. Atomically replace each target using the capability API.
9. If any replacement fails after the first mutation, mark the workspace invalid and discard it only through the retained root capability; never claim rollback succeeded unless verified.
10. Re-read changed files and compare them to the expected M024 snapshot.
11. Record bounded metadata only; do not log raw patch or source contents.

The application policy remains disabled by default. Adding this crate must not automatically enable filesystem writes or connect them to the CLI.

## Security requirements

- Reject absolute paths, empty paths, parent traversal, platform prefixes/root components, NUL/control bytes, and paths outside declared scopes.
- Reject symlinks in every component and at the target.
- Reject directories, devices, sockets, FIFOs, and unsupported file types as patch targets.
- Treat hard-link behavior explicitly; do not overwrite a target whose identity violates the selected library's documented safe semantics.
- Use directory capabilities for all reads, creates, renames, and cleanup.
- Bound file count, path bytes, per-file bytes, total bytes, staging bytes, and operation count.
- Avoid TOCTOU patterns based on canonicalizing a string path and later opening that path from ambient process context.
- Never write to the original checkout.
- Do not invoke `git reset --hard`, `git clean`, shell `patch`, or a generic command runner.

## Audit

Audit records may include task ID, workspace ID, base revision, patch digest, normalized changed paths, byte counts, policy result, approval reference, and outcome. Do not persist raw patch bytes, source contents, prompts, API keys, or environment values. Caller-provided actor labels are metadata, not authenticated identities.

## Tests

### Path and capability tests

- absolute, empty, parent traversal, prefix, NUL, and control-character paths;
- scope escape and path normalization edge cases;
- symlink at each parent level and at the target;
- workspace root rename/replacement and stale handle behavior;
- hard-link and special-file handling;
- missing targets and regular-file targets.

### Transaction and bounds tests

- all-target preflight prevents writes when any target is invalid;
- exclusive staging prevents temporary-name collisions;
- atomic same-filesystem replacement;
- per-file, aggregate, file-count, path-length, and operation limits;
- injected staging, flush, and rename failures;
- partial mutation invalidates the workspace;
- cleanup remains confined to the retained root.

### Integration tests

- successful multi-file materialization from an M024 snapshot;
- original checkout bytes and Git status remain unchanged;
- changed files match the expected snapshot exactly;
- approval cannot be replayed for another task, base, step, scope, or workspace;
- audit output contains metadata only;
- unsupported platforms fail closed.

## Explicit non-goals

- No automatic commit, push, pull request, merge, release, or deployment.
- No arbitrary shell or executable invocation.
- No network access or dependency installation.
- No model-facing direct filesystem handles.
- No automatic enablement of patch application policy.

## Acceptance criteria

- Dependency and platform behavior are documented with source-backed evidence.
- The filesystem API is rooted in retained directory capabilities.
- No-follow guarantees do not depend on racy path-string checks.
- All preflight checks complete before the first write.
- Partial failures invalidate the workspace and are surfaced accurately.
- The original checkout remains unchanged.
- CI passes formatting, locked metadata, Clippy, workspace tests, Linux adversarial tests, and Rust 1.85 MSRV.
