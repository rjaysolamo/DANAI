# Crate design and dependency rules

## 1. Goal

Crates represent stable responsibilities and trust boundaries, not every small module. Start with a small workspace and split crates when independent ownership, reuse, compile-time isolation, or security boundaries justify it.

## 2. Candidate logical components

| Component | Responsibility |
|---|---|
| danai-core | Stable domain types, identifiers, task states, contracts |
| danai-config | Configuration loading, validation, redacted diagnostics |
| danai-application | Use cases and application orchestration |
| danai-agent | Bounded agent loop, planning, model/tool protocol |
| danai-models | Provider-neutral model contracts |
| danai-providers | Model-provider adapters |
| danai-context | Context assembly and evidence selection |
| danai-knowledge | Knowledge records, provenance, freshness, retrieval |
| danai-repository | Repository discovery, metadata, diffs, Git abstractions |
| danai-github | GitHub-specific API adapter |
| danai-docs | Documentation source adapters and ingestion |
| danai-language | Language detection and toolchain contracts |
| danai-tools | Typed tool registry and capability descriptions |
| danai-runtime | Worker lifecycle, isolation, limits, cancellation |
| danai-security | Policy, permissions, approvals, redaction |
| danai-verification | Check execution models and evidence evaluation |
| danai-storage | Persistence adapters and migrations |
| danai-observability | Structured events, metrics, tracing, audit sinks |
| danai-cli | Command-line interface |
| danai-extensions | Versioned extension interfaces |

These are candidate boundaries, not a requirement to create every crate immediately.

## 3. Initial workspace

Start with the minimum vertical slice, likely danai-core, danai-config, danai-application, and danai-cli. Introduce agent, provider, repository, runtime, and storage crates as their contracts become concrete.

## 4. Dependency rules

1. Core domain types do not depend on infrastructure adapters.
2. Patch proposal orchestration may depend on provider-neutral `danai-core::privacy`
   contracts to gate repository context before model-request construction.
3. Provider adapters implement model contracts and enforce provider-scoped egress capabilities at the outbound boundary; application logic does not import provider SDKs.
4. Git-host adapters implement repository contracts; orchestration does not depend on GitHub-specific types.
5. Tool execution passes through policy and capability checks.
6. Workers communicate through bounded, validated contracts.
7. Persistence models do not leak database-specific types into domain APIs.
8. Observability is not a hidden dependency for business correctness.
9. Avoid cyclic dependencies and broad shared utility crates.

## 5. Public API discipline

Keep public APIs small and intentional. Prefer explicit serializable boundary types. Add schema versions to durable formats. Do not expose provider SDK types, raw database rows, or unvalidated external payloads. Document invariants and error behavior.

## 6. Crate extraction criteria

Create a separate crate when it has a distinct trust boundary, independent testing or release needs, a stable reusable interface, dependencies that should be isolated, or multiple consumers. Otherwise, prefer a module.


## Evaluation evidence persistence

The `danai-core::evaluation` manifest and run contracts remain provider-neutral.
The `danai-evaluation-store` crate is a separate local persistence adapter.
It depends inward on `danai-core`, verifies pinned manifests and complete
one-result-per-task runs, and stores immutable records in its own hash-chained
ledger. It does not execute providers or benchmark workloads.
