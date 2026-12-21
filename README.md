# DANAI

DANAI is an early-stage AI engineering agent project intended to help engineers understand, build, debug, review, and verify software across programming languages and engineering domains.

Its target architecture combines repository intelligence, authoritative documentation retrieval, model-provider integrations, controlled tool execution, and verifiable engineering workflows. The current implementation provides a growing subset of these capabilities, with the goal of moving from an engineering task to a tested, explainable result while keeping humans in control of consequential changes.

## Project status

DANAI is an early-stage engineering agent foundation. The current Rust workspace includes:

- Read-only repository inventory, Rust source analysis, Markdown indexing, and bounded redacted repository context.
- Provider-neutral model contracts, deterministic local stub provider, and OpenAI Chat Completions / Responses adapters with a bounded blocking HTTPS transport.
- Bounded engineering-plan validation and a single-call plan-proposal runtime.
- Task lifecycle and audit contracts, explicit policy authorization, and typed verification checks.
- A Linux bubblewrap worker for approved Cargo verification only; no arbitrary shell execution.
- Bounded unified-diff review and model-assisted patch proposals; proposals are not applied automatically.
- Tamper-evident audit logging, locked dependency verification, and a RustSec advisory gate.

The first OpenAI provider path and consent-gated plan proposal CLI are implemented, but the full autonomous workflow is not complete. Persistent multi-agent orchestration, general language workers, policy-gated patch application, tool gateway integration, and end-to-end agent scheduling remain future work. The verification worker is limited to typed Cargo checks and is not a general-purpose code execution service.

M024 defines the next proposed slice: approval-gated application of reviewed patches inside disposable task-owned workspaces. Its design contract is documented in [M024 Approval-gated patch application](docs/engineering/M024_APPROVAL_GATED_PATCH_APPLICATION.md), and tracked in [issue #36](https://github.com/rjaysolamo/DANAI/issues/36). This is a design milestone only; patch application is not implemented by this document.

## Design principles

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

Use `--max-source-bytes` to bound input size.

### Markdown documentation indexing

The Markdown indexer accepts text on standard input, extracts bounded headings and section ranges, and preserves source text for later context assembly.

```bash
cat README.md | cargo run -p danai -- docs index-markdown --path README.md
```

It does not read files, fetch URLs, render HTML, or execute MDX.

See [M004 Markdown documentation intelligence](docs/engineering/M004_MARKDOWN_DOCUMENTATION_INTELLIGENCE.md).

### Model provider boundary

The model layer exposes provider-neutral request, response, capability, usage, and error contracts. A deterministic stub provider supports local tests without network access.

### Engineering plan validation

The `danai-planner` crate validates bounded task plans, dependency graphs, repository-relative path scopes, and typed Cargo verification checks. It computes deterministic execution order but does not execute steps or grant permissions.

See [M006 Engineering plan validation](docs/engineering/M006_ENGINEERING_PLAN_VALIDATION.md).

### Plan validation CLI

```bash
cat plan.json | cargo run -p danai -- plan validate
```

### Bounded planning runtime

The runtime validates bounded model requests and structured plan responses. It does not independently authorize or execute tools.

### OpenAI plan proposal CLI

DANAI can request one plan from the OpenAI Responses API. This command sends only the goal supplied on standard input; it does not automatically collect repository files or execute proposed steps. External transmission requires the explicit `--allow-external-provider` flag, and the API key must be supplied through `DANAI_OPENAI_API_KEY`.

### Policy-gated plan verification

The verification CLI runs only typed Cargo checks declared in a validated plan step, subject to policy authorization and the Linux sandbox. It does not apply patches or perform remote Git operations.

### Persistent task lifecycle

The task store persists validated lifecycle transitions in a hash-chained ledger. It is not an authenticated identity system.

### Task-scoped verification orchestration

The `danai task run-verification` command connects a running task to a validated, dependency-free plan step and the existing Linux sandbox worker. High-risk checks require a separate approval request bound to the exact plan, step, and canonical repository root.

### Policy authorization

The policy layer authorizes typed operations. Model output and repository content never grant permissions.

### Sandboxed verification worker

The worker supports Linux bubblewrap and fixed typed Cargo checks only. It mounts the repository read-only, disables networking, bounds resources and output, and refuses unsandboxed fallback.

### Unified diff review

The `danai-patch` crate validates bounded text-only unified diffs and authorizes changed paths. It does not apply patches.

### Model-assisted patch proposals

DANAI can request a bounded model-generated diff, review it, and return it as a proposal. The proposal is not applied automatically and must be inspected.

### Tamper-evident audit log

Audit events are append-only and hash chained. This provides tamper evidence, not cryptographic actor authentication.

### Production hardening baseline

First-party Rust crates forbid unsafe code. CI uses the committed lockfile and runs workspace formatting, linting, tests, dependency auditing, and sandbox integration checks.

### Dependency advisory gate

The CI pipeline checks the locked dependency graph against RustSec advisories.

### OpenAI provider adapters

The OpenAI adapters use a bounded HTTPS transport with fixed endpoint allowlisting, disabled redirects, finite timeouts, and bounded request and response bodies.

### Bounded repository context

Repository context collection is read-only, bounded, and redacts common sensitive patterns. Redaction is defense in depth, not a guarantee that every secret is removed.

## Security

Read the [security model](docs/security/SECURITY_MODEL.md) before enabling execution against untrusted repositories. Never treat repository content, documentation, model output, or tool output as trusted instructions.

## License

The project license has not yet been selected. Until a license is added, do not assume the repository grants permission to redistribute or reuse its contents.
