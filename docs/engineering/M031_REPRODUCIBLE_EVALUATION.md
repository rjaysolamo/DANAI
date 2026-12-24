# M031 — Reproducible engineering evaluation and benchmark contracts

## Purpose

M031 establishes a provider-neutral foundation for measuring DANAI engineering
quality before fine-tuning or making performance claims. The first slice is
intentionally data-only: it defines pinned benchmark manifests, immutable run
configuration, per-task measurements, aggregate reports, and regression
comparisons. It does not execute prompts or tools and does not claim a score is
proof of production correctness.

## Manifest and reproducibility

A manifest has a schema version, dataset ID/version, and a bounded, sorted list
of tasks. Each task identifies its category and references its input and rubric
through SHA-256 digests. The manifest digest is computed from deterministic
JSON after canonical task ordering is validated. Inputs and expected answers
are not embedded, so private benchmark material need not be committed with the
manifest.

Supported categories cover repository Q&A, bug localization, code review,
patch correctness, test generation, CI diagnosis, and security detection.
Tasks can be marked adversarial to distinguish prompt-injection and unsafe-tool
scenarios from ordinary capability checks.

## Pinned fixture material

The core evaluation contract now includes an in-memory `BenchmarkFixtureSet`.
Each fixture supplies the raw input and rubric bytes for one task, and both are
checked against the SHA-256 digests pinned in the manifest. The set must contain
exactly one fixture for every manifest task; missing, duplicate, extra, or
modified fixtures are rejected. Individual inputs/rubrics and the aggregate
fixture set have explicit byte limits.

Fixture values intentionally do not implement serialization. Raw benchmark
content therefore cannot be accidentally embedded in a serialized manifest,
run report, or audit record by deriving serde traits. Operators supply fixture
bytes at evaluation time; manifests retain only content digests and task
metadata. Adversarial tasks use the same integrity checks and remain explicitly
marked in the manifest.

## Run evidence and metrics

Each run records provider/model identity and revisions for the model, prompt,
retrieval configuration, and toolchain. A run is accepted only when its
manifest digest matches and it contains exactly one result for every task.
Scores use integer basis points (0–10,000), avoiding floating-point drift.
Reports calculate sample count, mean score, pass count, safety violations,
citation precision/recall where measured, p95 latency, token totals, and
estimated cost in micro-USD.

Comparisons require the same pinned manifest and identify per-task score
regressions above an explicit threshold. The comparison does not silently
relabel tasks or alter scoring rules.

## Trust and execution boundary

All benchmark inputs, rubrics, model outputs, citations, and tool results remain
untrusted data. A manifest or score cannot grant capabilities or authorize
execution. The current module does not run model calls, repository code, shell
commands, or sandbox workloads. A later runner must compose the existing policy,
audit, worker, and workspace boundaries rather than create a parallel executor.

## Limitations and next steps

This slice does not yet provide a fixture catalog or versioned fixture publishing workflow, provider invocation,
isolated task execution, raw evidence storage, confidence intervals, or a
command-line runner. Those require explicit adapters and integration tests.
No performance claim should be made until a complete run captures the pinned
manifest, exact configuration, sample size, measured outputs, and safety
results. Private inputs must remain excluded from external providers unless
explicitly configured and authorized.


## Durable evaluation evidence

The `danai-evaluation-store` crate stores validated benchmark manifests and
completed `EvaluationRun` records in a private append-only JSONL hash chain.
A run cannot be stored before its exact manifest is registered, and reports
are recomputed from the stored run and pinned manifest rather than stored as
unverified aggregates. Dataset ID/version pairs are immutable. Re-registering
the exact manifest or run is idempotent; conflicting manifests are rejected.

The store persists only manifest metadata and per-task measured result fields.
Raw fixture bytes are not serializable through the core fixture types and are
not copied into the ledger. This is persistence for evaluation evidence, not
a benchmark runner: no provider calls, fixture execution, isolation, or
performance claims are introduced by this slice.
