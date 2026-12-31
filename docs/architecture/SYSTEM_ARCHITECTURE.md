# DANAI system architecture

## 1. Purpose

DANAI is an AI-assisted engineering system that understands software repositories and authoritative documentation, plans engineering work, uses approved tools, and verifies outcomes.

The architecture separates reasoning and planning from privileged execution. Model output is advisory data; it is never authorization to perform an operation.

## 2. Logical architecture

    User / Client
         |
    Application API / CLI
         |
    Task Orchestrator ---- Policy and Approval Engine
         |
    Agent Runtime
      |       |        |
    Context  Model    Tool Gateway
      |      Gateway      |
    Repository / Docs   Isolated Workers
      |                    |
    Evidence Store     Patch and Verification
                             |
                       Human Review

This is a logical design, not a claim that these components currently exist.

## 3. Component boundaries

- Task lifecycle transitions, audit event contracts, and versioned engineering knowledge/evidence contracts are implemented in `danai-core`; orchestration, durable audit storage, policy evaluation, and tool execution remain separate follow-on components.
- Application: user workflows, request validation, task lifecycle, presentation.
- Orchestration: task state, plans, retries, cancellation, budgets, approval checkpoints.
- Agent runtime: bounded reasoning cycles and structured tool proposals.
- Model gateway: provider-neutral requests, capability discovery, usage accounting, timeout handling; external adapters require scoped policy authorization before egress.
- Context and knowledge: repository and documentation evidence, provenance, freshness, context budgeting.
- Tool gateway: typed, allowlisted capabilities with declared permissions and side effects.
- Execution workers: isolated build, test, and analysis operations.
- Verification: machine-observable test, lint, build, and artifact evidence.
- Persistence and observability: task state, audit events, and permitted artifacts.
- Git integration: provider-neutral account, repository, pagination, branch, commit, and change-request contracts live in `danai-core::git`; authenticated provider adapters own transport and secret-broker access.

## 4. Dependency direction

Dependencies point inward toward stable domain contracts. Application orchestration depends on domain interfaces. Adapters implement interfaces for databases, models, Git providers, and tools. Core logic must not depend on a specific model vendor, database, Git host, or UI framework.

The Git provider contract contains no HTTP client, provider SDK, UI type, or credential value. A provider adapter is constructed only after host-side authentication and secret resolution. Its advertised capabilities do not grant permission: policy must authorize every remote write against the exact task and target.

Avoid cyclic dependencies. Use explicit, versioned contracts across process and persistence boundaries.

## 5. Task lifecycle

Created -> Classified -> Planned -> AwaitingApproval when required -> Executing -> Verifying -> Completed, Failed, or Cancelled.

Transitions are validated and recorded. Retries are bounded. Cancellation propagates to active workers where possible.

## 6. Reliability

Set deadlines and per-operation timeouts. Bound model iterations, tool calls, output size, concurrency, and worker resources. Use idempotency keys for retried side effects. Distinguish transient from permanent failures. Preserve partial results without leaking secrets. Never report success when required verification failed or was skipped.

## 7. Incremental implementation

1. Workspace, configuration, typed domain contracts, and CLI shell.
2. Read-only repository inspection and evidence model.
3. Model gateway with one provider adapter.
4. Planner and bounded agent loop without privileged tools.
5. Isolated read-only analysis and verification workers.
6. Patch generation and diff review.
7. Explicit approval-gated repository writes.
8. Additional languages, providers, and integrations.

Each slice requires tests and operational documentation before autonomy expands.
