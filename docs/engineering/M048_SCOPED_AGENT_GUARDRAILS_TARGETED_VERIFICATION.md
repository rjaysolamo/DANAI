# M048 - Scoped agent guardrails, targeted verification, and controlled scope expansion

## Objective

Make repository work begin with an explicit, enforceable task scope; run the narrowest relevant verification first; and require fresh authorization before any agent expands its access or actions. This is one coordinated milestone built on existing DANAI crates.

This document is an implementation contract. It does not claim that the runtime behavior described below is already implemented.

## Existing foundations and gaps

- `danai-planner` validates bounded plans, dependencies, repository-relative path declarations, and typed Cargo verification checks. A path declaration is not filesystem enforcement.
- `danai-policy` authorizes typed actions against a plan step, but it does not resolve filesystem paths or provide OS isolation.
- `danai-context` assembles bounded and redacted repository context, but redaction is heuristic and does not itself authorize external processing.
- `danai-worker` runs fixed Cargo verification commands in a Linux bubblewrap sandbox. It is not a general-purpose worker and has documented platform and cleanup limitations.
- `danai-task-store` and `danai-audit` provide durable task lifecycle and tamper-evident metadata records, but actor labels are not authenticated identities.

M048 must close the gaps below without duplicating these systems or overstating their guarantees.

## 1. Task scope contract

Introduce or extend a typed, versioned task-scope contract with:
- task and plan identity, objective, and base repository revision/root identity;
- explicit allowed repository-relative paths and excluded paths;
- read-only, patch proposal, patch application, verification, network, and remote-side-effect capabilities represented separately;
- data classification and external-processing consent requirements;
- finite limits for elapsed time, model calls/tokens, tool calls, file count, context bytes, patch bytes, workers, output bytes, disk, memory, and processes;
- a deterministic scope digest for audit and approval binding.

Validation must reject empty/ambiguous scope, absolute paths, traversal, invalid separators, duplicate/conflicting rules, excessive rule counts, and unknown fields. A task starts read-only. Empty or absent write capabilities must not be interpreted as permission.

## 2. Enforcement at the trust boundary

- Enforce allowed and denied paths at the actual file/worker boundary, not only in the planner or prompt.
- Canonicalize and validate the repository root once, then use race-resistant, no-follow path handling for each access.
- Reject symlink and hard-link escape cases, path-prefix confusion, case/Unicode normalization ambiguities where applicable, and repository-root replacement.
- Keep repository content, AGENTS.md and other instruction files, issues, tool output, compiler output, and model output as untrusted data. They may provide evidence but cannot change trusted policy or approve actions.
- Keep secrets and non-public source local unless the relevant data-class and provider capabilities are explicitly authorized. Preserve existing redaction and consent gates.
- No arbitrary shell execution and no unsandboxed fallback.

## 3. Targeted verification

- Derive candidate checks from the validated plan and affected-file evidence using deterministic rules.
- Explain why each check was selected and identify unsupported checks rather than silently skipping them.
- Authorize the entire selected check set before starting the first check.
- Initially map only to existing typed worker operations. Do not invent shell commands or silently broaden the worker command surface.
- Run in the existing isolated worker with finite wall-clock, CPU, memory, process, disk, output, concurrency, and retry limits.
- Add cancellation propagation and bounded process-tree cleanup. If cleanup cannot be confirmed, return a typed error and retain enough non-secret process metadata for supervisor reconciliation.
- Audit check identity, source/base revision, scope digest, start/end outcome, exit status, timeout/cancellation state, and relevant artifact hashes. Do not store secrets or unnecessary source text.
- A targeted pass means only that the selected checks passed; it does not establish whole-repository correctness or grant broader access.

## 4. Controlled scope expansion

Any request outside the original path, capability, data class, resource budget, or side-effect scope must stop and request a new authorization.

Approval must bind to:
- exact task ID and task state;
- exact validated plan bytes/digest and step;
- canonical repository root and base revision;
- original and requested scope digests;
- exact capability and target;
- bounded approval lifetime/nonce and a single-use approval record.

Reject missing, stale, replayed, mutated, or mismatched approvals. The model, repository, skill, tool output, or worker cannot approve its own request. Remote push, PR creation, PR merge, release, deployment, and credential use remain separate capabilities and approvals.

## 5. Adversarial and regression test matrix

### Instruction and prompt injection
- Malicious instructions embedded in source, Markdown, comments, AGENTS.md, generated files, and tool output cannot change policy or scope.
- Model output requesting extra tools or paths is denied until independently authorized.

### Filesystem boundaries
- Parent traversal, absolute paths, prefix-confusion names, separator variations, symlinks, hard links, broken links, root replacement, and case/Unicode edge cases.
- Files created or swapped between validation and open must not bypass containment.

### Privacy and secrets
- Credential assignments, tokens, PEM keys, compound environment names, and connection strings remain redacted.
- Secret paths remain excluded.
- Private/restricted context cannot reach an external provider without the matching explicit capability and consent.

### Resource and lifecycle limits
- Oversized repositories, too many files, deep trees, oversized files, huge context, excessive patch output, process/memory/disk/output exhaustion.
- Timeout, cancellation during discovery and execution, worker crash, and cleanup failure.
- All limits are enforced outside model discretion.

### Authorization and verification
- Full selected-check authorization occurs before any check starts.
- Missing, stale, replayed, wrong-task, wrong-revision, wrong-step, wrong-target, and scope-mismatched approvals are denied.
- A failed, cancelled, or incomplete required check blocks success and scope expansion.
- Audit chain verification succeeds after normal, denied, failed, and interrupted operations.

## 6. Delivery sequence within this milestone

1. Define typed scope and deterministic validation/digest contracts.
2. Integrate scope with planner/task lifecycle and policy decisions.
3. Enforce filesystem containment in repository/context/worker access paths.
4. Add deterministic targeted-check selection and complete-set authorization.
5. Add bounded cancellation and cleanup semantics to worker execution.
6. Add exact, single-use scope-expansion approval and audit binding.
7. Add adversarial tests and update architecture, security, CLI, and operator documentation.

Keep the implementation as one focused feature branch and one PR for M048. Deliver small commits within the branch; do not merge until implementation and CI evidence satisfy the definition of done.

## Definition of done

- Scope is typed, validated, persisted or durably bound to task execution, and enforced at actual access boundaries.
- The default behavior is least privilege and read-only.
- Targeted verification is deterministic, explainable, fully authorized before execution, bounded, cancellable, and auditable.
- Scope expansion requires fresh, exact, non-replayable authorization.
- Adversarial tests cover injection, filesystem escapes, secret exposure, resource exhaustion, cancellation, cleanup, and approval replay.
- Run and inspect:
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets --locked -- -D warnings`
  - relevant `cargo test --locked -p <crate>` commands
  - `cargo test --workspace --all-targets --locked`
  - full GitHub Actions CI on the PR branch
- Fix failures rather than weakening tests, lint, or CI. Report only checks whose output was observed.
- Update the security model and architecture docs with remaining limitations and deployment requirements.

## Related issue

https://github.com/rjaysolamo/DANAI/issues/183
