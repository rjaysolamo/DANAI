# M013 - Production hardening baseline

## Objective

Make unsafe implementation choices fail at compile time and make CI prove that the committed dependency lockfile is the one being built and tested.

## Implemented controls

### Unsafe Rust prohibition

Every DANAI workspace crate and the CLI binary declares `#![forbid(unsafe_code)]`. Any future unsafe block or unsafe function in first-party crate code is a hard compiler error. This does not prohibit unsafe code inside third-party dependencies; those remain governed by dependency review and sandbox boundaries.

### Locked dependency verification

CI now runs Cargo metadata, Clippy, the full workspace test suite, sandbox integration, and CLI smoke tests with `--locked`. A stale or missing lockfile update therefore fails instead of silently changing the dependency graph during verification.

### Existing runtime boundaries

The existing Linux worker remains limited to typed verification checks, a read-only repository mount, offline Cargo, disabled networking, bounded output, and no unsandboxed fallback. The policy layer still requires explicit authorization for worker operations. M013 does not expand those capabilities.

## Verification

The required GitHub Actions checks are:
- `cargo metadata --locked --format-version 1`
- `cargo fmt --all -- --check`
- `cargo clippy --locked --workspace --all-targets -- -D warnings`
- `cargo test --locked --workspace --all-targets`
- the bubblewrap sandbox integration test
- CLI smoke tests, including audit-chain verification

## Residual risks

This is a production-hardening baseline, not a production certification. It does not yet provide a dependency advisory/license gate, SBOM generation, signed releases, artifact provenance, resource quotas for every worker dimension, remote secret brokering, key-backed audit signatures, or sandbox escape testing. Untrusted code execution must remain disabled outside the existing constrained verification worker until those controls are implemented and reviewed.
