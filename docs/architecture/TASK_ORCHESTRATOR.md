# Dependency-aware Task Orchestrator

## Scope and contracts

The scheduler is additive in `danai-runtime::orchestrator`. It composes the
existing `danai-core` lifecycle, append-only `danai-task-store`, validated
`danai-planner::PlanStep`, and stateful `danai-policy::PolicySession`
contracts. It does not add a second lifecycle model or execute commands.

## Scheduling flow

- A host submits a `ScheduledTaskSpec` containing a validated plan step,
  dependencies on already registered task IDs, a not-before Unix timestamp,
  an explicit `AuthorizationRequest`, and bounded retry settings.
- The scheduler persists task creation through `TaskStore` and keeps graph
  metadata in its bounded in-memory schedule.
- `claim_ready` selects only due tasks whose dependencies have succeeded.
  It sorts eligible IDs deterministically and issues no more than the
  configured concurrency slots.
- Before a lease is issued, the scheduler calls the shared
  `PolicySession::authorize`. The resulting `AuthorizationDecision` is
  included in the lease. A host executor must enforce it at each side-effect
  boundary and use the isolated worker for OS-level execution.
- The host reports completion. Failed attempts are rescheduled using
  exponential backoff capped at one hour; the final attempt persists
  `Failed`. Success and cancellation use the existing legal task transitions.
- Cancellation sets a shared atomic flag for running work. Executors must poll
  `TaskLease::is_cancelled`; the scheduler releases the concurrency slot when
  the active lease is completed.

## Bounds and security

The scheduler caps registered tasks at 256 by default (hard maximum 256),
concurrent leases at four by default (hard maximum 64), retry attempts at
eight, and retry delay at one hour. Dependencies must refer to previously
registered tasks, are unique, and therefore cannot introduce a cycle through
the public submission API. Unknown dependencies and duplicate dependencies
are rejected.

Authorization is performed immediately before a task is transitioned to
running and exposed to an executor. The scheduler does not trust plan
metadata as permission. The caller supplies an explicit typed authorization
request, which is checked against the existing policy session and its action
budget.

## Persistence limitation

Task creation and lifecycle transitions are durable and hash-chained through
`TaskStore`. Dependency edges, due timestamps, retry counters, and scheduler
leases currently live in memory and must be restored by the host after restart.
The durable task ledger remains the source of truth for lifecycle status; this
module does not claim crash-resumable scheduling metadata. A future task-store
format revision should add typed schedule metadata events before claiming
fully durable orchestration.

## Execution boundary

The scheduler issues leases; it does not spawn threads, launch processes, or
invoke tools. This keeps execution explicit and injectable while bounding the
number of outstanding leases. Hosts may execute leases concurrently up to the
configured cap. Cancellation is cooperative, not forced termination.
