# M024 - Approval-gated patch application in isolated workspaces

## Status

Partially implemented: the pure in-memory snapshot transform and approval binding are implemented. The Linux workspace crate now materializes an approved result through staged, directory-relative replacement with preflight and rollback files. Durable operator approval, audit integration, sandbox orchestration, and CLI wiring remain incomplete.

## Objective

Add a narrowly scoped capability that applies a previously reviewed unified diff to a task-owned disposable workspace. The original checkout remains read-only. Model output is untrusted data; only the policy engine and a matching explicit approval can authorize mutation.

## Existing boundaries

- `danai-patch` parses bounded text-only unified diffs and authorizes changed paths, but does not apply patches.
- `danai-worker` executes fixed typed Cargo checks in a Linux bubblewrap sandbox. Its repository mount is read-only.
- `danai-task-store` persists task lifecycle events and a hash-chained ledger.
- M023 binds high-risk verification approval to plan bytes, step identity, and canonical repository root. That approval is not reusable as patch-application approval.
- Remote Git operations (commit, push, PR, merge, release, deployment) are not part of this milestone.

## Implemented slice

The `danai-patch::apply` module currently provides a pure in-memory snapshot transform:

- Re-runs the bounded unified-diff review through a proposal policy session.
- Requires a distinct opaque approval value bound to exact patch bytes, task ID, base revision, workspace ID, step metadata, declared path scopes, and the exact source snapshot.
- Uses a separate application policy session; patch application remains disabled by default in `Policy::default()`.
- Preflights each target file and hunk against LF-terminated UTF-8 text.
- Computes all replacements before returning a new `BTreeMap`; the input snapshot is never mutated.
- Returns an opaque `PatchApplicationResult`: its snapshot, changed paths, patch digest, and binding are exposed through immutable accessors, while construction fields remain private to `danai-patch`.
- Carries a domain-separated integrity digest over the complete result snapshot and metadata; consumers can call `verify_integrity()` before trusting the result. This detects accidental/internal post-application mutation but is not a durable operator-identity signature or persistent approval record.
- Enforces bounds on snapshot file count and aggregate bytes.

This is not filesystem patch application. The module does not create a worktree, inspect symlinks, persist approvals, write files, run verification, or invoke Git. The approval constructor is a caller boundary: orchestration must call it only after explicit operator confirmation and must persist/authenticate that decision separately.

## Required lifecycle

1. Resolve and record the source repository's canonical root and base commit/tree.
2. Create a task-owned disposable worktree or workspace from that exact base. Do not copy arbitrary untracked files or credentials into it.
3. Build a bounded patch proposal from a validated plan step and review it with the existing unified-diff parser and policy session.
4. Compute a domain-separated digest over the exact patch bytes, base tree, task ID, workspace identity, step ID, and normalized authorized path scopes.
5. For high-risk changes, persist a distinct patch-application approval request. Approval must be a separate invocation and must match every digest input. A task verification approval does not satisfy this requirement.
6. Before writing, validate all target paths and file states in a complete preflight pass. Reject the entire patch if any target fails.
7. Apply only to the disposable workspace using safe file creation/replacement semantics. Never follow symlinks or write through an unexpected file type.
8. Re-read the resulting files and compare the applied result against the reviewed patch's expected changes.
9. Run only separately authorized typed verification checks against the disposable workspace.
10. Record bounded audit metadata and return a precise state: proposed, reviewed, approval-required, applied-to-workspace, verified, or failed.

## API and crate boundaries

Prefer a dedicated application service or narrowly scoped `danai-patch` API with explicit inputs:

- immutable reviewed patch and its digest;
- validated plan step and policy decision;
- task ID and task-scoped approval evidence;
- canonical base revision and disposable workspace identity;
- bounded filesystem and output limits;
- append-only audit sink.

The filesystem mutator must not accept arbitrary shell commands, model clients, remote URLs, or user-selected executables. Keep diff parsing, policy evaluation, approval validation, workspace management, and filesystem mutation as separate units.

## Filesystem safety requirements

- Reject absolute paths, empty paths, parent traversal, platform-specific prefix/root components, NUL bytes, and paths outside declared scopes.
- Reject symlinked path components and symlink targets. Revalidate immediately before each mutation to reduce time-of-check/time-of-use exposure.
- Accept only regular files and explicitly supported new-file cases. Reject devices, sockets, FIFOs, directories as file targets, hard-link surprises, and unsupported metadata.
- Do not follow symlinks during reads, staging, or writes. Use directory-relative/no-follow primitives where supported; document and test platform limitations.
- Preflight every file before the first write. Detect modified/deleted/untracked conflicts and fail closed.
- Bound patch bytes, file count, per-file bytes, total bytes, path length, and operation count.
- Stage complete replacement content in task-private temporary files, flush as required, and atomically rename within the same filesystem where supported.
- On partial failure, mark the workspace invalid and discard it safely; never attempt destructive cleanup outside its canonical root.
- Do not use `git reset --hard`, `git clean`, shelling out to `patch`, or a generic command executor.

## Approval and audit

A patch approval is independent of high-risk plan verification approval. Bind it to exact patch bytes, base tree, task, step, workspace identity, and normalized path scopes. Reject stale approvals and replay against another task or workspace.

Audit only bounded metadata: actor label, task ID, operation, patch digest, base revision, changed paths, byte counts, policy result, approval reference, timestamps, and outcome. Do not persist raw patches, source contents, prompts, API keys, or environment values. Actor labels are caller-supplied metadata, not authenticated identities.

## Explicit non-goals

- No writes to the original repository checkout.
- No arbitrary shell or executable invocation.
- No automatic dependency installation or network access.
- No commit, branch push, pull request, merge, release, or deployment.
- No silent conflict resolution or overwriting unrelated changes.
- No assumption that a reviewed patch is correct merely because a model produced it.

## Test plan

### Unit tests
- path normalization and scope matching;
- approval digest stability and domain separation;
- patch-to-expected-file-change mapping;
- size and operation limits;
- state transitions and retry semantics.

### Filesystem adversarial tests
- absolute and parent-traversal paths;
- symlink at every path component and swapped symlink race;
- hard links and special files;
- duplicate paths and case/Unicode normalization collisions where applicable;
- stale base revision and dirty workspace;
- file permissions and pre-existing target conflicts;
- disk/write/rename failure after preflight;
- cleanup confinement and partial-application invalidation.

### Integration tests
- successful multi-file patch in a disposable worktree;
- rejection before writes when one file in a multi-file patch is invalid;
- approval cannot be reused after patch, base, step, task, scope, or workspace changes;
- original checkout content and Git status remain unchanged;
- authorized typed verification runs against the resulting workspace;
- audit output contains metadata only.

## Acceptance criteria

- No mutation occurs before patch parsing, path authorization, full preflight, and required approval all succeed.
- The original source checkout is unchanged on success and every failure path.
- Every write is confined to the task-owned workspace.
- Stale or mismatched approvals are rejected.
- Adversarial path and symlink tests pass on supported platforms.
- CI runs formatting, locked metadata, Clippy, workspace tests, and relevant Linux integration tests.
- Documentation distinguishes proposal, review, approval, workspace application, verification, commit, push, and merge.
