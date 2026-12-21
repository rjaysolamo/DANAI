# M014 - Dependency advisory gate

## Objective

Check the exact committed Cargo dependency graph against the RustSec advisory database on every CI run.

## Implementation

The CI workflow uses the RustSec `audit-check` action to run a Cargo advisory audit against the committed workspace lockfile. This is separate from compilation and tests: code can compile and pass tests while still depending on a crate version with a published security advisory.

The gate does not silently ignore advisories. If a locked dependency is affected, CI fails and the dependency must be upgraded, replaced, or the finding must be explicitly reviewed with a documented exception.

## Scope and limitations

- Audits the locked Rust dependency graph, including transitive dependencies.
- Does not prove that dependencies are free of unknown vulnerabilities.
- Does not replace source review, license policy, SBOM generation, artifact signing, or dependency provenance verification.
- The advisory database is fetched by cargo-audit during CI; availability of that upstream service is a build dependency.

## Verification

CI must pass:
- `cargo metadata --locked --format-version 1`
- RustSec `audit-check` against the committed `Cargo.lock`
- locked formatting, Clippy, and workspace tests;
- bubblewrap sandbox integration;
- CLI smoke tests.
