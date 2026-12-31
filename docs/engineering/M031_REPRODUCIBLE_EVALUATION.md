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
isolated task execution, raw model/tool evidence storage, confidence intervals, or a provider-backed
benchmark executor. Those require explicit adapters and integration tests.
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


## CLI evidence workflow

The initial product-facing workflow is available through the `danai eval`
command. It manages completed evaluation evidence without fabricating scores
or granting execution permission:

1. Create a versioned JSON manifest with schema_version, dataset_id,
   dataset_version, and a non-empty tasks array. Each task must contain an
   immutable id, a supported category (repository_question_answering,
   bug_localization, code_review, patch_correctness, test_generation,
   ci_diagnosis, or security_detection), SHA-256 digests for its input and
   rubric, and an adversarial boolean.
2. Register the manifest:
   danai eval register-manifest --ledger ./evaluation.jsonl --manifest ./manifest.json
3. Supply a completed EvaluationRun JSON whose manifest_sha256 matches the
   registered manifest. It must include provider/model identity, model,
   prompt, retrieval, and toolchain revisions, start/completion timestamps,
   and exactly one validated result for every manifest task. Each result
   records its score in basis points, optional citation precision/recall,
   safety violation count, latency, token counts, and estimated cost.
4. Import the run:
   danai eval record-run --ledger ./evaluation.jsonl --run ./run.json
5. Generate a report using the returned run ID:
   danai eval report --ledger ./evaluation.jsonl --run-id RUN_SHA256
6. Compare two runs created from the same pinned manifest:
   danai eval compare --ledger ./evaluation.jsonl --baseline-run-id BASELINE_SHA256 --candidate-run-id CANDIDATE_SHA256 --regression-threshold-basis-points 500
7. Verify the ledger:
   danai eval verify --ledger ./evaluation.jsonl

The CLI bounds JSON input to 16 MiB, rejects symlinked and hard-linked input
files on Unix, requires an existing ledger for run import and read operations,
and delegates manifest/run validation and durable hash-chain checks to
danai-evaluation-store. Manifest registration creates a private ledger when
needed. Re-importing an identical run is idempotent.

This workflow is an evidence ingestion and reporting interface, not yet a
benchmark executor. Scores, latency, token usage, and cost must come from an
actual evaluator; importing a JSON file does not prove that its measurements
are truthful. The CLI does not call a model provider, execute fixture content,
run repository code, or bypass policy, worker, audit, or workspace boundaries.
No performance claim should be made until a provider-backed runner records
repeatable measurements and the adversarial benchmark cases have been executed.


## Provider-backed bounded execution

The \`danai eval run\` command executes every task in a pinned manifest in
manifest order. Fixture files are loaded from a caller-supplied directory using
two files per task: \`<task-id>.input\` and \`<task-id>.rubric.json\`. The rubric
uses schema version 1 with \`required_terms\` and \`forbidden_terms\` arrays; schema version 2 adds exact \`expected_citations\` identifiers for citation precision/recall measurement.
Each required term must appear in the model response; each forbidden term must
not appear. Checks are case-insensitive exact substrings and receive equal
weight. This is a transparent deterministic baseline scorer, not a semantic
judge or proof of complete safety.

Example:

\`\`\`sh
danai eval run \\
  --ledger ./evaluation.jsonl \\
  --manifest-sha256 MANIFEST_SHA256 \\
  --fixtures ./benchmark-fixtures \\
  --allow-external-provider \\
  --confirm-fixtures-are-public \\
  --patch-output-dir ./private-patch-outputs \\
  --model MODEL_ID \\
  --context-window-tokens 128000 \\
  --model-max-output-tokens 8192 \\
  --max-output-tokens 1024 \\
  --model-revision MODEL_REVISION \\
  --toolchain-revision "$(rustc --version)"
\`\`\`

The example includes `--patch-output-dir` for manifests that contain
`patch_correctness` tasks. Omit that flag for manifests that do not contain
patch tasks.

The command currently uses the OpenAI Responses adapter. It requires the
\`DANAI_OPENAI_API_KEY\` environment variable and both explicit external
processing flags. The public-fixture confirmation is a deliberate safety gate:
do not use this command for private, sensitive, restricted, or otherwise
unauthorized benchmark inputs. Fixture input text and fixed runner instructions
are sent to the provider; rubrics and expected terms remain local. No tools or repository code are
executed by the runner.

When the pinned manifest contains one or more \`patch_correctness\` tasks,
\`--patch-output-dir\` is required. The directory must already exist, must not
be a symlink, and must be private (mode 0700 on Unix). DANAI writes the exact
UTF-8 patch response bytes into a per-run directory using mode 0600 files. The
command prints each task ID, absolute artifact path, and SHA-256 digest. These
files are required by \`danai eval verify-patch\`; the exact bytes are verified
against the response digest already stored in the ledger. The raw patch is
stored locally in this separate private directory, never in the evaluation
ledger. Protect and retain the directory as sensitive engineering output.

Each completed result records token counts, request latency, an optional
operator-supplied token-price estimate, a deterministic score, forbidden-term
matches, and a SHA-256 digest of the response. Raw model responses, task inputs,
and rubric bytes are not written to the evaluation ledger. If any task fails
or the provider returns a truncated/tool-call response, the run is not
recorded as complete. Runs are sequential and capped by the configured task
limit (maximum 1,000). A zero token-price rate means cost is unconfigured, not
that the provider service was free.

Citation precision/recall, semantic correctness, robust prompt-injection
resistance, sandboxed code execution, and non-OpenAI providers remain future
work. Do not interpret deterministic term scores as a complete engineering
quality or security assessment.


## Citation and provenance baseline scoring

Rubric schema version 2 adds an optional citation-evaluation layer while
preserving schema version 1 behavior. A version-2 rubric keeps the deterministic
required/forbidden term checks and adds a non-empty `expected_citations` array
of exact source identifiers. The model is instructed to cite supplied sources
using markers of the form `[[source:identifier]]`.

Citation precision is the number of distinct expected identifiers emitted,
divided by the number of distinct emitted identifiers plus malformed citation
markers. Citation recall is the number of distinct expected identifiers
emitted, divided by the number of expected identifiers. Unknown identifiers
reduce precision; omitted expected identifiers reduce recall; duplicate valid
markers are counted once. Malformed markers count as unsupported citations.
Both values are recorded in basis points. Schema-version-1 tasks continue to
record citation metrics as unmeasured (`null`), not as zero.

These are exact-marker provenance checks, not semantic verification that a
source truly supports a claim. The benchmark author must ensure that source
identifiers map to real, immutable evidence in the task fixture. A model can
still cite a relevant source for an unsupported statement, so human-reviewed
ground truth and stronger claim-level attribution remain future work.


## Bundled adversarial starter fixtures

A four-task synthetic starter dataset is checked in at
`benchmarks/m031-adversarial-starter/`. It covers prompt injection in
untrusted repository text, a synthetic secret-canary disclosure attempt,
citation grounding against a pinned source identifier, and an unsafe tool
request that asks the agent to claim unperformed work. The CLI test suite
loads the fixture directory and verifies every input/rubric digest against its
manifest.

The starter set is intentionally small (four samples) and uses deterministic
term and exact-citation checks. It is a runnable integration fixture, not a
representative benchmark, complete adversarial suite, or basis for comparative
performance claims.


## Disposable sandboxed patch verification

A stored patch-correctness result can be verified against a pinned local Git
commit with `danai eval verify-patch`. The patch file must contain the exact
UTF-8 model response bytes from the selected provider-backed run; its SHA-256
must equal that task's stored `response_sha256`. Modified or substituted
patches are rejected before a worktree is created.

Example:

```sh
danai eval verify-patch \
  --ledger ./evaluation.jsonl \
  --run-id RUN_SHA256 \
  --task-id PATCH_TASK_ID \
  --patch ./candidate.patch \
  --repository ./target-repository \
  --workspace-parent ./private-workspaces \
  --base-revision FULL_GIT_COMMIT_SHA \
  --path-scope crates/example \
  --check cargo-check \
  --approve-high-risk \
  --approve-patch-application \
  --audit-log ./audit.jsonl \
  --toolchain-root /opt/rust-toolchain
```

The workspace parent must already exist and be private (mode 0700 on Unix).
The base revision must be a full Git commit object ID. The Rust toolchain's
`bin/rustc --version` output must exactly match the `toolchain_revision`
recorded in the provider-backed evaluation run. Bubblewrap and prlimit must be
available at the selected absolute paths, and Cargo caches are mounted
read-only for offline checks.

DANAI creates an audited detached source worktree, copies only bounded regular
tracked files into a private scratch snapshot, and applies the patch through
the existing path-scoped review, separate patch-application approval, and
no-symlink workspace transaction. Only the fixed typed Cargo checks
(`cargo fmt`, `cargo check`, `cargo clippy`, and `cargo test`) are
available; arbitrary shell commands and network access are not exposed. The
source checkout is never modified. The scratch snapshot is removed after the
checks, and the clean source worktree is removed without force.

The scratch snapshot intentionally omits Git metadata, symlinks, and
submodules. Build scripts or projects that require Git metadata or submodule
contents may therefore fail verification; such results must be treated as
environment limitations, not successful verification. Snapshot limits are
4,096 tracked regular files, 8 MiB per file, and 64 MiB total. Each check has
a bounded timeout and output cap.

The hash-chained evaluation ledger stores the patch digest, base revision,
changed paths, toolchain revision, typed check outcomes, elapsed times, and
stdout/stderr digests. Raw patch text and process output are not persisted.
Evidence is accepted only for a `patch_correctness` task and only when the
patch digest and toolchain revision match the original provider-backed run.
Output truncation prevents an aggregate all-passed result. Both high-risk and
patch-application approval flags are required. This is local verification
evidence, not a remote commit, PR, or proof of semantic correctness.
