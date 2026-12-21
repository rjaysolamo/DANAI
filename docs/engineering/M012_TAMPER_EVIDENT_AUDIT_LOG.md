# M012 - Tamper-evident audit log

## Objective

Persist typed execution metadata in an append-only JSONL log with a verifiable SHA-256 hash chain.

## Initial implementation

The danai-audit crate provides:
- typed event kinds and outcomes;
- structured step IDs, resource paths, byte counts, and duration metrics;
- monotonically increasing record sequence numbers;
- timestamps and previous-record hashes;
- SHA-256 hashes over deterministic serialized record payloads;
- append operations protected by OS file locks;
- fsync-backed writes and full-chain verification before every append;
- record, path, and total file size limits;
- symlink rejection and restrictive Unix file creation permissions.

The log deliberately has no arbitrary free-form message field. It does not store prompts, source contents, patch bodies, credentials, or raw model responses.

## Runtime integration

The runtime exposes audited plan-proposal, patch-proposal, and sandbox-verification entry points. These append typed outcomes and byte/duration metadata only; they never persist raw goals, source context, model output, or patch bodies. The CLI exposes `danai audit verify <PATH>` to validate the complete chain and print its record count and head hash.

## Safety and integrity boundaries

- The hash chain detects accidental edits, deletion, insertion, and reordering when verified against a trusted head hash.
- A local attacker with write access to the complete log can recompute the chain. This is tamper-evident, not cryptographically authenticated or tamper-proof.
- The log file and its containing directory still require appropriate operating-system permissions and backup controls.
- Append operations re-verify the existing chain while holding a file lock, preventing concurrent writers from silently branching the chain.
- Unix file creation uses no-follow semantics and mode 0600.
- Existing audit paths must resolve to regular files; symlinks, directories, and other special files are rejected.
- A failed append releases the file lock before returning, so a transient corrupt-chain error cannot permanently block later operations.

## Known limitations

This milestone does not provide remote log shipping, key-backed signatures, rotation, retention policy, encryption at rest, dashboards, or automatic integration into every runtime event. Full-chain verification on every append is intentionally conservative and may become expensive for very large logs.

## Verification

Tests cover append/verify, content tampering, incomplete final records, invalid paths and IDs, failed-append lock release, and concurrent writers using separate log handles. CI also smoke-tests the audit verification CLI.

## CI verification note

The workspace is formatted with `cargo fmt --all`. CI has passed `cargo fmt --all -- --check`, Clippy with warnings denied, the full workspace test suite, the bubblewrap sandbox integration test, and CLI smoke tests on the previous implementation revision. The latest revision must pass the same gates before merge.
