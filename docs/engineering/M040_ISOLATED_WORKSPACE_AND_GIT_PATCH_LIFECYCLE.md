# M040 — Isolated workspace and approved Git patch lifecycle

## Current implementation slice

This change hardens the existing task-scoped worktree boundary without adding another workspace manager or changing the M024 patch-approval contract.

- A registered worktree can report its current base/head revision and bounded dirty-entry count.
- Inspection verifies that the registered path still resolves beneath its private managed parent, that Git identifies the same worktree root, and that HEAD still matches the recorded base revision.
- Dirty or untracked entries are reported, never reset, cleaned, or overwritten by inspection.
- Opening a capability-rooted workspace now verifies the Git worktree identity before retaining the filesystem root handle.
- The original checkout remains separate from the task worktree.

## Security and lifecycle boundaries

- Worktree creation remains detached and pinned to a full Git object ID.
- Git is invoked with argument vectors, not a shell; hooks and inherited Git control variables remain disabled by the existing adapter.
- Filesystem patch materialization continues to use the M024 approval-bound result and Linux openat2 no-symlink/no-magic-link/no-cross-device resolution.
- Patch materialization preflights all changed targets, stages replacements and rollback copies, checks the approved source bytes, and verifies written bytes.
- A failed or incomplete transaction invalidates the workspace; callers must discard or quarantine it rather than reuse it.
- Remote Git operations remain outside this API. Commit, push, PR, merge, release, and deployment are not implicit effects of patch application.

## Added verification

- A clean worktree reports zero dirty entries.
- Modified and untracked files are counted and preserved.
- A worktree whose HEAD no longer matches its recorded base revision is rejected.
- Audited worktree creation must append a durable `WorkspaceCreated` record before returning; audit failure triggers non-forcing cleanup.
- Audited worktree removal requires a durable start record, never uses force, and records success or failure; dirty worktrees remain intact.
- Audited patch application must append a start record before mutation and a success/failure outcome afterward. If the final record fails, the workspace is invalidated.
- Audit records contain bounded task IDs and byte/duration metadata, not source contents, patch text, or local absolute paths.
- Existing source-checkout preservation and non-forcing removal tests remain in place.

## Remaining M040 work

This slice now includes a separately approved local commit capability. Commit approval is bound to the task, workspace, base revision, patch digest, and changed-path set. Before committing, the worktree must still be at its approved base revision, contain only the approved changed paths, and match the exact computed patch result. The commit is local-only and records its commit ID, tree ID, and parent revision in the returned result; the append-only audit records start, success, or failure. No push, PR creation, merge, release, or deployment is performed. Remaining work includes stronger end-to-end CLI orchestration. The workspace transaction tests now deterministically modify a later target after an earlier replacement has been applied, verify that the earlier replacement is rolled back, preserve the external writer's content, and invalidate the workspace rather than reuse it. Rollback restoration and directory-sync failures are surfaced to the transaction caller; any incomplete rollback invalidates the workspace. Durable operator approval persistence and single-use commit execution are implemented and covered by workspace tests. Remote Git operations must remain independently gated.

## Durable operator commit approvals

The workspace crate now exposes `WorkspaceCommitApprovalStore` for persisting an approval returned by the explicit `GitWorktree::confirm_commit` operation.

- The store is bound to a caller-selected file beneath an existing private directory; approval files and lock files are private on Unix.
- Records are size-bounded, versioned, reject unknown fields, and include a SHA-256 integrity digest to detect accidental or partial corruption. The digest is not an authentication mechanism; filesystem permissions and the caller's explicit confirmation flow remain the trust boundary.
- Saving never overwrites an existing unconsumed approval.
- `take` verifies the record and removes it before returning the approval. This makes the stored approval single-use. If the process stops after consumption but before the local commit, the operator must confirm again; recovery never silently restores commit authority.
- A corrupt record is rejected and retained for operator investigation.
- The caller must still pass the consumed approval to `GitWorktree::commit_approved`, which rechecks task, workspace, base revision, patch digest, changed paths, worktree state, and file contents before committing.
- This API does not trigger a commit, push, PR, merge, release, or deployment by itself.

The worktree API now also exposes `commit_approved_from_store`, which consumes the durable approval and immediately delegates to the existing full commit validation path. The approval is consumed before commit validation/execution; any failure requires fresh operator confirmation. Regression tests verify the stored approval is consumed and cannot be replayed after a successful local commit. Concurrent consumers are serialized by the store lock; exactly one consumer may receive a stored approval.


## CLI worktree lifecycle

The CLI now exposes the existing isolated worktree capability through:

- `danai task workspace create` creates a detached worktree at an explicitly supplied full base revision and records an audited creation event before reporting success.
- `danai task workspace inspect` reopens an existing worktree using the supplied task ID, base revision, and workspace ID, then reports bounded Git state without modifying workspace contents.

Both commands require the source repository, an existing private managed parent directory, and a private durable registry file. Create first reserves the immutable task-to-workspace binding in the registry, then creates the audited worktree. Repeating the same reservation is safe; attempting to bind the task to different workspace identity is rejected. If creation fails after reservation, the same create command can be retried with the identical binding. Inspect requires the supplied identity to match the durable registry before reopening the worktree. The registry stores bounded identity metadata only; it does not store source contents or infer bindings from the task ledger. Inspection never resets, cleans, or removes a worktree. Worktree removal, patch application, local commit, and remote Git operations remain separate capabilities.

Example:

```sh
danai task workspace create \
  --repository /path/to/repository \
  --parent /path/to/private/workspaces \
  --task-id task-123 \
  --base-revision <full-commit-id> \
  --workspace-id workspace-123 \
  --audit-log /path/to/audit.jsonl \\
  --registry /path/to/private/workspaces.json

danai task workspace inspect \
  --repository /path/to/repository \
  --parent /path/to/private/workspaces \
  --task-id task-123 \
  --base-revision <full-commit-id> \
  --workspace-id workspace-123
```

## Durable task-to-workspace registry

`WorkspaceRegistry` persists one immutable `WorkspaceBinding` per task in a bounded, versioned JSON envelope with a SHA-256 corruption-detection digest. Reads validate the complete registry and every binding. A process lock serializes readers and writers; writes use a private temporary file, fsync, atomic rename, and parent-directory sync. The registry and lock file reject symlinks and unsafe permissions. Identical registration is idempotent for recovery after an interrupted create; conflicting identity replacement is rejected. The digest detects accidental corruption and is not an authentication mechanism. The private parent directory remains the trust boundary.

## Validation

Run in CI:

- cargo fmt --all -- --check
- cargo metadata --locked --format-version 1
- cargo clippy --workspace --all-targets --all-features -- -D warnings
- cargo test --workspace --all-features
- Linux workspace adversarial filesystem tests
