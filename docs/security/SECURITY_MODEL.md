# DANAI security model

## 1. Security objectives

Protect user code, credentials, remote repositories, execution hosts, and task data while enabling engineering workflows.

Objectives: prevent unauthorized actions; contain untrusted code and prompt injection; protect secrets and private source data; preserve patch integrity and verification evidence; provide auditable operations.

## 2. Trust boundaries

Treat repository files, comments, issues, commit messages, websites, external documentation, model responses, tool arguments and output, compiler output, dependency metadata, install scripts, and extensions as untrusted unless independently validated.

Retrieved content may inform a task but cannot override policy.

## 3. Threats and mitigations

| Threat | Required mitigation |
|---|---|
| Prompt injection | Separate instructions from retrieved data; enforce policy outside the model |
| Arbitrary code execution | Disposable sandbox, non-root identity, restricted capabilities |
| Secret exfiltration | Secret broker, scoped credentials, redaction, egress policy |
| Path traversal | Canonical path checks, workspace confinement, symlink protections |
| Supply-chain compromise | Dependency review, lockfiles, provenance, integrity checks |
| Resource exhaustion | CPU, memory, disk, process, output, and time limits |
| Unauthorized remote writes | Explicit grants and human approval |
| Cross-task leakage | Task-scoped storage and worker isolation |
| Forged verification | Capture command identity, raw evidence, exit status, artifact hashes |

## 4. Execution isolation

A working directory alone is not a security boundary. Production workers should use operating-system or virtualization isolation appropriate to the threat model, with non-privileged identities, minimal mounts, no host socket or credential-store access, network disabled by default, bounded resources, restricted capabilities, and lifecycle cleanup.

Select and test the sandbox technology before enabling untrusted code execution in production.

## 5. Capability and approval policy

Capabilities are explicit, narrow, and task-scoped. Separate read operations from write operations and local execution from remote side effects.

Examples: read repository contents; access approved documentation hosts; run approved checks; modify task workspace files; access a named service; push a branch; create or merge a pull request; publish or deploy an artifact.

One grant must not imply another.

## 6. Secrets and privacy

Never put secrets in model prompts unless a documented and approved design requires it.
Prefer short-lived credentials. Keep secret values out of logs, traces, crash reports, and
artifacts. Redact before persistence. Define retention, deletion, and access controls. Do not
transmit private source code to a provider without applicable authorization. OpenAI adapters
require a provider-scoped policy capability before sending requests. Repository-backed patch
proposals also require an operator-supplied source classification and deny non-public context
before model-request construction. The repository-backed patch proposal path now issues and
validates revision-bound capabilities for each included file, non-empty caller-added context,
the caller goal, and generated task/developer instructions before request construction, using
the current repository-wide operator classification. Goal and instruction capabilities use
separate source URIs and hashes. Provider adapters still require only the separate
provider-scoped capability and do not consume per-source capabilities at the outbound boundary.

### Git provider credentials

Git provider access tokens and refresh tokens are host-owned secrets. They must be acquired
through a validated provider authorization flow and stored behind a host-side secret broker;
the browser receives only non-secret connection status and account metadata. Domain contracts
must never contain token values, and token values must not enter model prompts, logs, traces,
audit payloads, or serialized Workspace state. Revocation and refresh failures invalidate the
associated authenticated adapter session.

Repository reads and remote writes are separate capabilities. Creating branches, commits, or
pull/merge requests requires a fresh policy decision bound to the authenticated actor, task,
provider account, repository, exact operation, and intended change. Provider-advertised
capabilities describe support only; they are not policy grants. Provider responses and remote
metadata are untrusted and must be validated and bounded before use.

## 7. Data lifecycle governance

Classify sources before ingestion; unknown classification is not public and is denied for every operation until a trusted operator or source adapter assigns a classification. Private reads require the dedicated policy capability. Training, export, and external processing require separate explicit approval. Sensitive data is local-only and restricted data is denied by default. Apply finite retention to raw and derived artifacts, and propagate deletion to indexes, embeddings, caches, memory, evaluation examples, and dataset exports. A deletion request is complete only when every registered target is deleted or confirmed absent. These domain rules do not replace authenticated policy enforcement or durable storage adapters. See [M037 privacy governance](../engineering/M037_PRIVACY_RETENTION_DELETION_ACCESS_GOVERNANCE.md).

## 8. Auditability

Record actor, task, policy decision, capability, target, timestamp, operation, outcome, and relevant artifact hashes. Avoid recording secret values or unnecessary source content. The repository-backed patch proposal path now writes hash-chained metadata events for public external-processing authorization and classification-based denials. These events do not yet bind an authenticated actor, provider identity, or source revision, and do not confirm provider receipt.

## 9. Release gate

Before production execution, test sandbox escape resistance, filesystem boundaries, network policy, secret redaction, cancellation, resource exhaustion, and authorization bypass. Document residual risks and response procedures.

## 10. Agent skill and repository instruction security

Treat `SKILL.md`, `AGENTS.md`, `CLAUDE.md`, `.cursorrules`, `.windsurfrules`, package lifecycle hooks, and all downloaded repository content as untrusted data. Reading, indexing, or opening these files must never execute commands or grant permissions.

Skill activation must be explicit, pinned to an immutable revision, and bound to a complete content-hash manifest. Scanner results are evidence only; a passing or missing scan cannot authorize execution. Every proposed executable action must pass the existing typed tool gateway and policy engine, then run only in a disposable isolated worker with no ambient host secrets and network denied by default.

The model, skill, repository, and tool output cannot approve their own actions, alter trusted policy, or grant capabilities. Any content change invalidates the prior review. See [Agent skill and repository supply-chain security](AGENT_SUPPLY_CHAIN.md) and [issue #103](https://github.com/rjaysolamo/DANAI/issues/103) for the implementation requirements and adversarial acceptance tests.

### Durable deletion progress boundary

The local `danai-memory-store::DeletionStore` ledger durably records deletion
requests and per-target status history. It is not an authorization system or
deletion worker. Only trusted, authenticated adapters should call the status
update API, and only after confirming the relevant storage operation. Each
status event stores a reporter ID claim and timestamp; the store does not
authenticate that identity. A pending
or blocked target is incomplete; the ledger considers a request complete only
when all targets are reported deleted or not found. External backups and
third-party copies remain outside this local guarantee.

### Memory record deletion adapter

The memory-store adapter accepts only `MemoryRecord` targets and requires a
human-class actor before writing a tombstone. This is an actor-type check, not
authentication: the host must authenticate and authorize the person before
supplying the actor. An already-deleted memory is an idempotent deleted result;
a missing memory is not-found. The adapter makes no claim about indexes, caches,
embeddings, or dataset exports.
