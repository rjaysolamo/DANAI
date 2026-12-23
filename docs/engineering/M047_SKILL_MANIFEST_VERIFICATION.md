# M047 — Immutable skill manifest verification

## Implemented slice

The `danai-repository::skill` module provides a bounded, data-only integrity check for skill artifacts:

- Pins the source identifier to a full 40- or 64-character hexadecimal revision.
- Records a complete, sorted file manifest with SHA-256 content digests.
- Rejects duplicate, absolute, traversal, Windows-style, empty, and control-character paths.
- Requires the verified artifact to contain exactly the expected files.
- Rejects changed bytes, oversized individual files, oversized manifests, and aggregate size over the configured limit.
- Computes a stable digest over the source, revision, and sorted file manifest.

The verifier receives already-read byte slices. It performs no filesystem access, instruction parsing, process execution, network access, activation, scanning, or authorization.

## Security limits

A matching digest proves only that the supplied bytes match the supplied manifest. It does not prove publisher identity, benign behavior, license compliance, or absence of malware. A malicious artifact can be perfectly hash-consistent.

The manifest is not a capability and must not be treated as approval to execute. A future host integration must independently bind human review and policy authorization to the artifact digest, then enforce execution through the existing typed tool gateway and isolated worker.

## Bounds

- 1,024 files per manifest.
- 4 KiB maximum path length.
- 1 MiB maximum per file.
- 16 MiB maximum total artifact bytes.
- 2 KiB maximum source identifier.
- Full 40- or 64-character hexadecimal source revision.

## Verification

Unit tests cover exact and order-independent file verification, changed content, missing/extra/duplicate files, traversal and platform-specific paths, invalid revisions/digests, and per-file size limits.

Run:

```sh
cargo fmt --all -- --check
cargo check --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```

The CI result is the acceptance evidence; this document does not claim those commands have passed locally.


## Approval binding follow-up

The runtime tool gateway can bind a one-shot human approval to additional reviewed context. Skill activation callers must pass the verified manifest digest as this context when issuing and consuming approval. A changed or omitted digest invalidates the approval, even when the tool, task, target, and input are otherwise unchanged.

This is an additional scope constraint, not an authorization source: the host still issues approval only after an explicit human or trusted approval-service decision, and the existing policy session must independently allow the action. The manifest digest does not establish publisher trust or safety. General skill execution remains disabled until the remaining isolation, secret, network, audit, and adversarial runtime controls are complete.
