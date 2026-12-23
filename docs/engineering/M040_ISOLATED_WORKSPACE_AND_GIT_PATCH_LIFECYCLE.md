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
- Existing source-checkout preservation and non-forcing removal tests remain in place.

## Remaining M040 work

This slice does not claim the entire milestone complete. Remaining work includes durable audit integration for worktree creation/application/commit proposals, stronger deterministic interruption and concurrent-modification tests around transaction rollback, and a separately authorized commit capability with recorded commit/tree identity. Remote Git operations must remain independently gated.

## Validation

Run in CI:

- cargo fmt --all -- --check
- cargo metadata --locked --format-version 1
- cargo clippy --workspace --all-targets --all-features -- -D warnings
- cargo test --workspace --all-features
- Linux workspace adversarial filesystem tests
