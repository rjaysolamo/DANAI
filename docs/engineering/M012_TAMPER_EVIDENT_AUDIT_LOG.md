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

## Safety and integrity boundaries

- The hash chain detects accidental edits, deletion, insertion, and reordering when verified against a trusted head hash.
- A local attacker with write access to the complete log can recompute the chain. This is tamper-evident, not cryptographically authenticated or tamper-proof.
- The log file and its containing directory still require appropriate operating-system permissions and backup controls.
- Append operations re-verify the existing chain while holding a file lock, preventing concurrent writers from silently branching the chain.
- Unix file creation uses no-follow semantics and mode 0600.

## Known limitations

This milestone does not provide remote log shipping, key-backed signatures, rotation, retention policy, encryption at rest, dashboards, or automatic integration into every runtime event. Full-chain verification on every append is intentionally conservative and may become expensive for very large logs.

## Verification

Tests cover append/verify, content tampering, incomplete final records, invalid paths and IDs, and concurrent writers using separate log handles.

## CI verification note

The workspace is formatted with `cargo fmt --all`. The required CI run must still pass Clippy, the complete workspace test suite, sandbox integration, and CLI smoke tests before this milestone is eligible to merge.
