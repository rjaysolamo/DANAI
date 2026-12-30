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

The `danai-task-store` crate now exposes `TaskCheckpointStore`, a separate task-ID-keyed snapshot file with a 1 MiB per-checkpoint bound, a 64 MiB store bound, SHA-256 integrity checks, private file permissions, symlink/hard-link rejection, OS file locking, and atomic replacement. `PlanOrchestrator::persist_for_task` and `restore_for_task` coordinate snapshots with an existing task in the `running` lifecycle state. This keeps larger checkpoint payloads out of the lifecycle ledger's 64 KiB record format.

`PlanOrchestrator::recover_running_tasks` now enumerates the durable task ledger in stable task-ID order and restores every task whose lifecycle state is `running`. Queued and terminal tasks are ignored. Recovery fails closed if any running task has a missing, corrupt, or invalid checkpoint; callers must not silently skip that task and resume dispatch elsewhere. A restored `Running` step remains in-flight and is intentionally not redispatched. The host must reconcile its side-effect outcome before changing that step's state. Audit-event correlation, idempotent dispatch/reconciliation after crashes, lifecycle transitions for awaiting-approval/verifying steps, and end-to-end worker recovery remain outstanding; batch checkpoint recovery alone does not make execution crash-safe.

The CLI now exposes this recovery operation through `danai task recover --store <tasks.jsonl> --checkpoints <checkpoints.json>`. It prints each recovered task's run and step states, identifies in-flight steps that require side-effect reconciliation, and explicitly does not resume dispatch. Missing or invalid checkpoints stop the command rather than producing a partial recovery report.

## Security and execution boundaries

- A plan or model response never authorizes execution.
- This module does not invoke a shell, process, worker, tool, provider, or Git operation.
- Every dispatched step must be independently authorized by the existing policy engine and executed through the typed tool gateway.
- Tool outputs remain untrusted observations.
- Push, pull request creation, merge, release, and deployment remain separate capabilities.
- The host is responsible for recording task/step correlation and for not redispatching an in-flight side effect after restart until its outcome has been reconciled.

## Verification status

Unit tests cover dependency gating, bounded concurrency, failed-dependency propagation, retry limits, in-memory checkpoint round-trip restoration, durable task-scoped checkpoint save/reopen/restore, batch recovery of running tasks after reopening stores, fail-closed recovery when a running task has no checkpoint, rejection of persistence for non-running tasks, pause/cancel behavior, and run deadlines. CI remains the authoritative formatting, Clippy, MSRV, and workspace-test gate.
