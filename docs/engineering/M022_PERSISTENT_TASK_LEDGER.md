# M022 - Persistent task lifecycle ledger

## Objective

Persist the task lifecycle domain already defined in `danai-core` and expose its transitions through the CLI. The ledger is append-only, bounded, process-safe, and hash-chained.

## CLI

```text
danai task create --store <PATH> --description <TEXT> --actor <ACTOR>
danai task list --store <PATH>
danai task get --store <PATH> --task-id <UUID>
danai task transition --store <PATH> --task-id <UUID> --event <EVENT> --actor <ACTOR>
danai task verify --store <PATH>
```

Supported events are `start`, `require-approval`, `approve`, `reject`, `succeed`, `fail`, and `cancel`. The domain state machine validates every transition. A transition from an invalid state is rejected without appending a record. Ledger corruption, an incomplete trailing record, or an invalid transition history causes the store to fail closed; it never repairs or skips records automatically. Approval and rejection remain explicit actor-driven events.

## Ledger format and integrity

Each JSONL record contains a monotonic sequence number, a typed task creation or transition event, the previous record hash, and a SHA-256 hash over the canonical serialized payload. The chain starts from a fixed genesis hash. Every open, read, transition, and verify operation validates the complete chain and replays the task state machine.

The ledger is bounded to 64 MiB, with each record bounded to 64 KiB. Descriptions are limited to 4 KiB. Actor and correlation metadata use the domain's existing byte limits. Unknown JSON fields and non-canonical JSON encodings (including duplicate-key or whitespace variants) are rejected.

## File safety and concurrency

- Writes use an exclusive OS file lock; reads use a shared lock.
- Each append is synced to disk before success is returned.
- The final ledger path must be a regular file, not a symlink or hard link.
- On Unix, the file must have private permissions (no group/other access); new files are created with mode 0600.
- The parent directory must already exist and is canonicalized before opening the file.
- Read-only CLI commands use `open_existing` and do not create a missing ledger. Only `task create` can create the file.

The hash chain is tamper-evident, not a keyed signature. An attacker able to rewrite the entire ledger can recompute the chain; store the ledger in a protected directory and use external backups or signatures if stronger provenance is required.

## Data minimization

The ledger stores task IDs, short task descriptions, status transitions, actor names, timestamps, and optional correlation IDs. It does not store prompts, source contents, tool arguments, provider output, API keys, or credentials. Avoid placing secrets or full prompts in task descriptions.

## Limitations

- The store is a single append-only file; there is no compaction or retention policy yet.
- There is no multi-agent scheduler or automatic worker dispatch. The ledger persists task state and explicit approval transitions only.
- File locking and private-permission checks are OS-dependent; the supported CI platform is Linux.
- A damaged or truncated record fails closed; the store does not attempt automatic repair.

## Verification

Unit tests cover lifecycle replay, legal and illegal transitions, reopen persistence, metadata bounds, hash-chain corruption, incomplete trailing records, concurrent writers using independent handles, symlink and hard-link rejection, and Unix private-permission enforcement. Ledger reads are capped while streaming and fail closed if the file size changes between metadata inspection and read completion. CI runs a complete create/start/require-approval/approve/succeed flow, verifies list/get output and the chain, and confirms read-only commands do not create missing files.
