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

This slice does not yet provide benchmark fixture curation, provider invocation,
isolated task execution, raw evidence storage, confidence intervals, or a
command-line runner. Those require explicit adapters and integration tests.
No performance claim should be made until a complete run captures the pinned
manifest, exact configuration, sample size, measured outputs, and safety
results. Private inputs must remain excluded from external providers unless
explicitly configured and authorized.
