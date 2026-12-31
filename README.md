# DANAI

<img width="553" height="309" alt="DANAI Robot Engineering Animation" src="https://github.com/user-attachments/assets/74fef2d1-dca6-4394-9a6a-76620d58c186" />

DANAI is an AI engineering agent project intended to help engineers understand, build, debug, review, and verify software across programming languages and engineering domains.

Its target architecture combines repository intelligence, authoritative documentation retrieval, model-provider integrations, controlled tool execution, and verifiable engineering workflows. The current implementation provides a growing subset of these capabilities, with the goal of moving from an engineering task to a tested, explainable result while keeping humans in control of consequential changes.

## Project status

DANAI is an early-stage engineering agent foundation. The current Rust workspace includes:

- Read-only repository inventory, Rust source analysis, Markdown indexing, and bounded redacted repository context.
- Provider-neutral model contracts, deterministic local stub provider, and OpenAI Chat Completions / Responses adapters with a bounded blocking HTTPS transport.
- Bounded engineering-plan validation and a single-call plan-proposal runtime.
- Task lifecycle and audit contracts, explicit policy authorization, privacy governance contracts, and typed verification checks.
- Reproducible benchmark workflow for pinned manifests, bounded provider-backed task execution, local deterministic scoring, measured reports, regression comparisons, and append-only evidence verification.
- A Linux bubblewrap worker for approved Cargo verification only; no arbitrary shell execution.
- Bounded unified-diff review and model-assisted patch proposals; proposals are not applied automatically.
- Tamper-evident audit logging, locked dependency verification, and a RustSec advisory gate.

The first OpenAI provider path and consent-gated plan proposal CLI are implemented, but the full autonomous workflow is not complete. Persistent multi-agent orchestration, general language workers, policy-gated patch application, tool gateway integration, and end-to-end agent scheduling remain future work. The verification worker is limited to typed Cargo checks and is not a general-purpose code execution service.

M024 now includes a pure in-memory snapshot patch transform in `danai-patch`, with separate review/application policy sessions and approval binding to the exact patch, task, base revision, workspace, plan step, scopes, and source snapshot. It does not write files or create worktrees. Filesystem-safe application, durable operator approval, sandbox integration, and CLI orchestration remain unfinished. See [M024 Approval-gated patch application](docs/engineering/M024_APPROVAL_GATED_PATCH_APPLICATION.md) and [issue #36](https://github.com/rjaysolamo/DANAI/issues/36).

M025 now includes an initial Linux read-only workspace capability using no-symlink path resolution and bounded regular-file reads. Workspace creation, staged writes, durable ownership/approval, and patch materialization remain disabled pending adversarial write-path implementation. See [M025 Capability-safe task workspaces](docs/engineering/M025_CAPABILITY_SAFE_TASK_WORKSPACES.md) and [issue #37](https://github.com/rjaysolamo/DANAI/issues/37).

### Skill artifact integrity (M047)

The `danai-repository::skill` module validates a pinned source revision and complete SHA-256 file manifest before an artifact can be considered unchanged. It rejects path traversal, duplicate or missing files, extra files, changed content, and oversized artifacts. Files are treated as opaque bytes: this check does not parse or execute skill instructions, authorize tools, or prove that a skill is safe. Scanner results are not authorization. General-purpose skill execution remains disabled until the policy, isolation, secret, network, audit, and adversarial gates are implemented.

See [M047 skill manifest verification](docs/engineering/M047_SKILL_MANIFEST_VERIFICATION.md) and [issue #103](https://github.com/rjaysolamo/DANAI/issues/103).

### Privacy governance (M037)\n\nThe `danai-core::privacy` module defines data classification, explicit training/export/external-processing gates, finite retention rules, and deletion progress contracts. These are domain contracts only; durable enforcement across storage, provider, cache, backup, and export adapters is not yet implemented. See [M037 privacy governance](docs/engineering/M037_PRIVACY_RETENTION_DELETION_ACCESS_GOVERNANCE.md) and [issue #50](https://github.com/rjaysolamo/DANAI/issues/50).\n\n## Design principles

- Safety before autonomy: every action has an explicit permission boundary.
- Evidence over assumptions: recommendations and changes are traceable to source material and verification.
- Human control: consequential operations require clear authorization and review.
- Least privilege: tools receive only the access needed for a task.
- Reproducibility: capture inputs, configuration, tool versions, and verification outcomes.
- Modularity: keep domain logic independent from providers and integrations.
- Polyglot by contract: support languages through explicit worker and adapter interfaces.
- Incremental delivery: prefer small, reviewable changes with tests and rollback paths.

## Architecture

- [System architecture](docs/architecture/SYSTEM_ARCHITECTURE.md)
- [Crate design](docs/architecture/CRATE_DESIGN.md)
- [Polyglot architecture](docs/architecture/POLYGLOT_ARCHITECTURE.md)
- [Agent execution lifecycle](docs/architecture/AGENT_EXECUTION.md)
- [Security model](docs/security/SECURITY_MODEL.md)
- [Quality standards](docs/engineering/QUALITY_STANDARDS.md)

## Intended capabilities

1. Understand repositories and build/test conventions.
2. Retrieve and ground answers in source code and authoritative documentation.
3. Plan engineering tasks and identify affected components.
4. Execute approved tools in isolated, policy-controlled environments.
5. Propose changes as reviewable patches.
6. Run relevant formatting, linting, tests, and verification.
7. Explain what changed and what evidence supports the result.

These are product goals, not claims that features are already implemented.

### Scoped agent guardrails and targeted verification (M048)

M048 defines the coordinated implementation of task-scoped permissions, targeted verification, and approval-gated scope expansion. The engineering contract and adversarial acceptance matrix are documented in [M048](docs/engineering/M048_SCOPED_AGENT_GUARDRAILS_TARGETED_VERIFICATION.md) and tracked in [issue #183](https://github.com/rjaysolamo/DANAI/issues/183).

This is a planned implementation milestone, not a claim that all runtime enforcement is already available. Existing plan scopes are declarative, policy decisions do not replace filesystem/OS isolation, and verification currently uses the fixed typed Cargo checks supported by the worker.

## Development

DANAI uses a Rust 2024 workspace. Read [AGENTS.md](AGENTS.md) and follow [CONTRIBUTING.md](CONTRIBUTING.md).

### Repository inspection

The current read-only inventory command discovers local files, detects common languages and manifests, respects Git ignore rules, skips common generated and credential paths, and does not follow symbolic links or read source contents.

```bash
cargo run -p danai -- repository inspect /path/to/repository
cargo run -p danai -- repository inspect /path/to/repository --list-files
```

Use `--max-files` and `--max-depth` to control the inventory size and traversal depth. The scanner is heuristic: file extensions and manifest names are not a complete semantic understanding of a codebase.

### Rust source analysis

The analyzer accepts source text on standard input. This keeps file access explicit and outside the parser:

```bash
cat src/lib.rs | cargo run -p danai -- source analyze-rust --path src/lib.rs
```

Use `--max-source-bytes` to lower the default 1 MiB input limit. DANAI parses the supplied text without executing macros or repository code.

See [M003 Rust source intelligence](docs/engineering/M003_RUST_SOURCE_INTELLIGENCE.md).

### Markdown documentation indexing

The analyzer accepts Markdown on standard input:

```bash
cat docs/architecture/SYSTEM_ARCHITECTURE.md | cargo run -p danai -- docs index-markdown --path docs/architecture/SYSTEM_ARCHITECTURE.md
```

It records headings, source line and byte ranges, original content, and truncation status. It does not read files, fetch URLs, render HTML, or execute MDX.

See [M004 Markdown documentation intelligence](docs/engineering/M004_MARKDOWN_DOCUMENTATION_INTELLIGENCE.md).

### Model provider boundary

The `danai-model` crate defines provider-neutral requests, responses, capabilities, typed errors, and a `ModelProvider` interface. A deterministic local stub is available for tests. OpenAI Chat Completions and Responses adapters are available through the `danai-provider-openai` crate, with a bounded reqwest/rustls HTTPS transport. Credentials are read from `DANAI_OPENAI_API_KEY` and are never persisted by the provider crate.

See [M005 Model provider contracts](docs/engineering/M005_MODEL_PROVIDER_CONTRACTS.md) and [M018 OpenAI HTTPS transport](docs/engineering/M018_OPENAI_HTTPS_TRANSPORT.md).

### Engineering plan validation

The `danai-planner` crate validates bounded task plans, dependency graphs, repository-relative path scopes, and typed Cargo verification checks. It computes deterministic execution order but does not execute steps or grant permissions.

See [M006 Engineering plan validation](docs/engineering/M006_ENGINEERING_PLAN_VALIDATION.md).

### Plan validation CLI

Validate a JSON engineering plan from standard input and print its deterministic dependency order:

```bash
cat plan.json | cargo run -p danai -- plan validate
```

The command reads at most 1 MiB by default, rejects unknown JSON fields through the plan schema, and never executes plan steps.

### Bounded planning runtime

The `danai-runtime` crate makes one bounded model call, parses JSON into an engineering plan, and validates the result before returning it. It exposes no repository tools, shell execution, file writes, or network access.

See [M007 Bounded planning runtime](docs/engineering/M007_BOUNDED_PLANNING_RUNTIME.md).

### OpenAI plan proposal CLI

DANAI can request one plan from the OpenAI Responses API. This command sends only the goal supplied on standard input; it does not automatically collect repository files or execute proposed steps. External transmission requires the explicit `--allow-external-provider` flag, and the API key must be supplied through `DANAI_OPENAI_API_KEY`.

```bash
export DANAI_OPENAI_API_KEY="..."
mkdir -p .danai
printf '%s' "Review the authentication module and propose a bounded test plan." \
  | cargo run --locked -p danai -- plan propose \
      --allow-external-provider \
      --model "$DANAI_OPENAI_MODEL" \
      --context-window-tokens "$DANAI_MODEL_CONTEXT_TOKENS" \
      --model-max-output-tokens "$DANAI_MODEL_MAX_OUTPUT_TOKENS" \
      --audit-log .danai/plan-audit.jsonl
```

The command validates token limits, bounds goal input, records typed audit metadata without storing the goal text, validates the returned JSON plan, and prints the plan as JSON. It does not execute plan steps, modify files, or grant tool permissions. The audit log's parent directory must already exist. Use model limits documented by the selected model; DANAI does not guess them.

See [M019 OpenAI plan proposal CLI](docs/engineering/M019_OPENAI_PLAN_PROPOSAL_CLI.md).

### Policy-gated plan verification

Run only the typed Cargo checks declared by a validated plan step:

```bash
cargo run --locked -p danai -- plan verify \
  --plan .danai/plan.json \
  --step verify-core \
  --repository . \
  --audit-log .danai/verification-audit.jsonl \
  --toolchain-root /opt/rust-toolchain \
  --cargo-registry "$HOME/.cargo/registry" \
  --cargo-git "$HOME/.cargo/git"
```

Verification runs inside the Linux bubblewrap worker with the repository mounted read-only, networking disabled, a cleared environment, offline Cargo caches, bounded resources, and a timeout. High-risk steps require `--approve-high-risk`. The command cannot run arbitrary shell commands or modify the repository.

See [M021 Policy-gated plan verification](docs/engineering/M021_POLICY_GATED_PLAN_VERIFICATION.md).

### Persistent task lifecycle

The `danai-task-store` crate persists task creation and legal state transitions in a private, append-only, hash-chained JSONL ledger. The `danai task` CLI supports create, list, get, transition, and verify operations. Task records contain only a short description and actor/correlation metadata; they do not store prompts, source contents, tool arguments, provider output, or credentials.

```bash
mkdir -p .danai
TASK_STORE=.danai/tasks.jsonl

task_json=$(cargo run --locked -p danai -- task create \
  --store "$TASK_STORE" \
  --description "Implement bounded feature" \
  --actor operator)
TASK_ID=$(printf '%s' "$task_json" | jq -r '.id')

cargo run --locked -p danai -- task transition \
  --store "$TASK_STORE" --task-id "$TASK_ID" --event start --actor agent
cargo run --locked -p danai -- task transition \
  --store "$TASK_STORE" --task-id "$TASK_ID" --event require-approval --actor agent
cargo run --locked -p danai -- task transition \
  --store "$TASK_STORE" --task-id "$TASK_ID" --event approve --actor operator
cargo run --locked -p danai -- task transition \
  --store "$TASK_STORE" --task-id "$TASK_ID" --event succeed --actor agent
cargo run --locked -p danai -- task verify --store "$TASK_STORE"
```

Transitions are validated against the domain state machine. The ledger uses exclusive file locks for writes, rejects symlinks and hard links, enforces private file permissions on Unix, and verifies sequence numbers, transition legality, and the SHA-256 hash chain when opened.

See [M008 task lifecycle and audit](docs/engineering/M008_TASK_LIFECYCLE_AND_AUDIT.md) and [M022 Persistent task ledger](docs/engineering/M022_PERSISTENT_TASK_LEDGER.md).

### Task-scoped verification orchestration

The `danai task run-verification` command connects a running task to one validated, dependency-free plan step and the existing isolated verification worker. Low- and medium-risk checks require the task to be running. High-risk checks first move the task into `awaiting_approval` with a SHA-256 binding to the exact plan bytes, step, and canonical repository root; a separate invocation with `--approve-high-risk` must match that binding before recording approval and execution. The task is marked succeeded only when every declared check passes, and failed when a check fails or the worker errors.

All declared checks are policy-authorized before the first check runs. Verification remains limited to typed Cargo commands in the Linux sandbox; the repository is mounted read-only and networking is disabled. Actor values are audit metadata supplied by the CLI caller, not authenticated identities. High-risk verification reserves `--correlation-id` for its approval binding.

```bash
cargo run --locked -p danai -- task run-verification \
  --store .danai/tasks.jsonl \
  --task-id "$TASK_ID" \
  --plan .danai/plan.json \
  --step verify-core \
  --repository . \
  --actor operator \
  --audit-log .danai/verification-audit.jsonl

# For a high-risk step, the first invocation records an approval request.
# Review it, then repeat with --approve-high-risk to record approval and run.
```

See [M023 Task verification orchestration](docs/engineering/M023_TASK_VERIFICATION_ORCHESTRATION.md).
### Policy authorization

The `danai-policy` crate evaluates typed worker actions against step path scopes, risk approvals, denied paths, patch-size limits, and per-step action budgets. Patch application is disabled by default. Decisions do not execute actions or replace OS sandboxing.

See [M008 Policy authorization](docs/engineering/M008_POLICY_AUTHORIZATION.md).

### Sandboxed verification worker

The `danai-worker` crate maps policy-authorized typed Cargo checks to fixed commands inside a Linux bubblewrap sandbox. It disables networking, mounts the repository and toolchain read-only, bounds resources and output, and refuses unsandboxed fallback. The host must configure trusted bubblewrap, prlimit, Rust toolchain, and offline cache paths.

See [M009 Sandboxed verification worker](docs/engineering/M009_SANDBOXED_VERIFICATION_WORKER.md).

### Unified diff review

The `danai-patch` crate validates bounded text-only Git diffs, checks hunk counts, authorizes each changed path through the policy layer, and returns a change summary. It does not read or modify repository files or apply patches.

See [M010 Unified diff review](docs/engineering/M010_UNIFIED_DIFF_REVIEW.md).

### Model-assisted patch proposals

The `danai-patch` proposal API asks the configured model for a unified diff, then validates its structure and authorizes every changed path. The `danai patch propose` CLI can assemble a bounded, redacted local repository snapshot from a validated plan step, request one patch, and return the reviewed diff. It requires explicit external-provider consent and never applies the patch.

See [M011 Model patch proposals](docs/engineering/M011_MODEL_PATCH_PROPOSALS.md) and [M020 Policy-reviewed patch CLI](docs/engineering/M020_POLICY_REVIEWED_PATCH_CLI.md).

### Tamper-evident audit log

The `danai-audit` crate appends typed execution metadata to a locked JSONL log with a SHA-256 hash chain, bounded records, and full-chain verification. It intentionally excludes prompts, source text, patch bodies, and credentials.

See [M012 Tamper-evident audit log](docs/engineering/M012_TAMPER_EVIDENT_AUDIT_LOG.md).

### Production hardening baseline

All first-party Rust crates forbid unsafe Rust, and CI verifies the workspace against the committed lockfile with locked Cargo commands.

See [M013 Production hardening](docs/engineering/M013_PRODUCTION_HARDENING.md).

### Dependency advisory gate

CI runs RustSec checks against the committed dependency graph using `cargo audit`.

See [M014 Dependency advisory gate](docs/engineering/M014_DEPENDENCY_ADVISORY_GATE.md).

### OpenAI provider adapters

The `danai-provider-openai` crate provides Chat Completions and Responses API adapters plus `OpenAiHttpTransport`, a blocking reqwest/rustls client with fixed endpoint allowlisting, HTTPS-only requests, disabled redirects, finite timeouts, bounded request/response bodies, and sanitized errors. The transport is available as `danai_provider_openai::http::OpenAiHttpTransport`. See [M016](docs/engineering/M016_OPENAI_PROVIDER_ADAPTER.md), [M017](docs/engineering/M017_OPENAI_RESPONSES_ADAPTER.md), and [M018 concrete HTTPS transport](docs/engineering/M018_OPENAI_HTTPS_TRANSPORT.md) for supported behavior and limitations.

### Bounded repository context

The `danai-context` crate assembles deterministic, byte-bounded, redacted source context from the repository inventory. The patch proposer can use this context directly.

See [M015 Bounded repository context](docs/engineering/M015_BOUNDED_REPOSITORY_CONTEXT.md).

## Security

Do not run untrusted repository code with ambient host permissions. Review [SECURITY.md](SECURITY.md) and the [security model](docs/security/SECURITY_MODEL.md).

## License

The project license has not yet been selected. Until a license is added, do not assume the repository grants permission to redistribute or reuse its contents.
