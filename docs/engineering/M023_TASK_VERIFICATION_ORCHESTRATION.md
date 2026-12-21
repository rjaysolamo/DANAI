# M023 - Task-scoped verification orchestration

## Objective

Connect the persistent task lifecycle to the existing validated-plan and sandboxed-verification boundaries. This milestone executes only the typed verification checks already declared by one validated plan step. It is not a general-purpose agent scheduler or shell interface.

## Command

```text
danai task run-verification
  --store <TASK_LEDGER>
  --task-id <UUID>
  --plan <PLAN_JSON>
  --step <STEP_ID>
  --repository <PATH>
  --actor <ACTOR>
  --audit-log <PATH>
  [--correlation-id <ID>]
  [--approve-high-risk]
  [--bubblewrap-path <PATH>]
  [--prlimit-path <PATH>]
  [--toolchain-root <PATH>]
  [--cargo-registry <PATH>]
  [--cargo-git <PATH>]
  [--timeout-seconds <SECONDS>]
  [--max-output-bytes <BYTES>]
```

The task must already be in the running state for low- or medium-risk verification. The plan file is bounded to 1 MiB, must be a regular non-symlink file, and must pass full plan validation. The requested step must exist, contain at least one declared verification check, and have no dependencies; dependency scheduling and completion tracking are not implemented, so dependent steps are rejected rather than run out of order.

## High-risk approval flow

1. Start the task with `danai task transition --event start`.
2. Invoke `task run-verification` without `--approve-high-risk`. The command hashes the exact plan bytes, step ID, and canonical repository root using a domain-separated SHA-256 binding, stores that digest in the `RequireApproval` event's correlation field, moves the task to `awaiting_approval`, and returns without constructing the worker or opening the verification audit log. High-risk invocations reserve the correlation field for this binding; do not pass `--correlation-id`.
3. Review the exact plan and step, then invoke the same command with `--approve-high-risk`. The command verifies that the latest durable task event is the matching `RequireApproval` binding before appending `Approve`. A changed plan, step, or repository root cannot reuse the pending approval.
4. The worker executes only after the approval event is durable and policy authorization succeeds.

An approval flag supplied while the task is merely running is rejected. The approval transition is recorded in the task ledger. The binding is tamper-evident through the ledger hash chain, but the actor label remains caller-supplied metadata and is not an authenticated identity. Actor values are caller-supplied audit metadata and are not authenticated identities; deployments requiring authenticated reviewers must add an identity/signature layer before treating these records as legally or organizationally authoritative.

## Execution and completion

- The command requires the task to be running before execution.
- It authorizes every declared verification check before executing the first check, preventing partial execution caused by a later policy denial.
- It uses the existing Linux `VerificationWorker` and fixed typed Cargo commands only.
- The repository is mounted read-only, networking is disabled, the environment is cleared, Cargo runs offline, and worker resource/output/time limits apply.
- Every check appends typed audit metadata to the separate verification audit log.
- If all checks pass, the task transitions to `succeeded`.
- If a check returns failure or the worker reports an execution error, the task transitions to `failed`.
- Worker setup or policy-authorization failures occur before checks execute and leave the task running so the operator can correct configuration or request approval.

## Failure and retry semantics

A task that reaches `failed` is terminal under the current lifecycle state machine. Create a new task to retry a failed verification. A policy or worker-configuration error before execution does not mark the task failed; the task remains running or awaiting approval as appropriate.

The task ledger and verification audit log are separate append-only stores. A failure to append the final task transition is reported even if worker results were collected; operators must verify both logs before treating the task as complete.

## Limitations

- Only one dependency-free plan step is handled per invocation; dependency scheduling and multi-step scheduling are not automated.
- Only the worker's fixed typed Cargo checks are supported.
- No patch is applied and no repository file is modified.
- No remote push, pull request, deployment, or external side effect is performed.
- Caller-supplied actor labels do not authenticate a person or service.
- The task ledger is tamper-evident, not cryptographically signed.
- Linux bubblewrap, prlimit, a compatible Rust toolchain, and offline Cargo caches must be configured.

## Verification

CI tests that a high-risk request moves a running task to `awaiting_approval`, does not create the worker audit log, and leaves the ledger verifiable. The task CLI help smoke test checks the command interface. Existing worker tests exercise sandbox isolation, typed command execution, timeouts, output bounds, and audit behavior.
