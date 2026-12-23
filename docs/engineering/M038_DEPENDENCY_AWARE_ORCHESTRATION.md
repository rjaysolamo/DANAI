# M038 - Dependency-aware task orchestration

## Current implementation slice

The runtime orchestration module provides a deterministic state machine over a validated `EngineeringPlan`. It is deliberately separate from execution: it returns ready `PlanStep` values, and the host must invoke the existing typed tool gateway and policy session for each consequential operation.

## Scheduling contract

- Validate the complete plan before creating a run.
- Dispatch only pending steps whose dependencies have succeeded.
- Sort ready work by stable step ID before applying the concurrency limit.
- Enforce the lower of the configured concurrency limit and the plan's declared parallelism.
- Bind every running attempt to a start time and a bounded step deadline.
- Enforce per-step retry limits, a total attempt budget, and an absolute run deadline.
- A failed, blocked, or cancelled dependency blocks its descendants; unrelated ready work may continue.
- Pause prevents new dispatch while allowing the host to reconcile already-running work.
- Cancellation prevents new dispatch and marks pending/running steps cancelled in the checkpoint.
- A late completion for a step that is no longer running is rejected.

## Checkpoint format

The runtime exports a bounded JSON checkpoint containing the validated plan, schema version, limits, run deadline, pause/cancellation/timeout flags, and every step state. Restore rejects unknown fields, unsupported versions, missing/extra step IDs, invalid limits, and malformed running-attempt metadata.

The checkpoint is a serialization boundary, not yet a durable storage implementation. The host must persist each state-changing checkpoint through the task-store integration before dispatching work or acknowledging a transition. That atomic persistence integration, task-ledger lifecycle coordination, audit correlation, idempotent dispatch/reconciliation after crashes, and end-to-end recovery tests remain outstanding.

## Security and execution boundaries

- A plan or model response never authorizes execution.
- This module does not invoke a shell, process, worker, tool, provider, or Git operation.
- Every dispatched step must be independently authorized by the existing policy engine and executed through the typed tool gateway.
- Tool outputs remain untrusted observations.
- Push, pull request creation, merge, release, and deployment remain separate capabilities.
- The host is responsible for recording task/step correlation and for not redispatching an in-flight side effect after restart until its outcome has been reconciled.

## Verification status

Unit tests cover dependency gating, bounded concurrency, failed-dependency propagation, retry limits, checkpoint round-trip restoration, pause/cancel behavior, and run deadlines. CI remains the authoritative formatting, Clippy, MSRV, and workspace-test gate.
