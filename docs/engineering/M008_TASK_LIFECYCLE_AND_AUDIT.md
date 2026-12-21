# M008 - Task lifecycle and audit contracts

## Objective

Define deterministic task lifecycle transitions and bounded audit metadata before DANAI adds orchestration, approvals, or tool execution.

## Initial implementation

The `danai-core` crate defines:
- typed task events and allowed state transitions;
- explicit approval checkpoints (`running -> awaiting_approval -> running` or cancellation);
- terminal-state enforcement;
- bounded actor and correlation metadata for audit events;
- transition audit records that exclude prompts, source contents, tool arguments, provider output, and credentials.

## Security boundaries

- A lifecycle transition is data-only and does not grant a capability.
- Approval is represented as an explicit event; it is not inferred from plan content or model output.
- Terminal tasks cannot be restarted or mutated through these transitions.
- Audit metadata is bounded and rejects control characters.
- No persistence, tool gateway, shell execution, repository writes, or networking is added.

## Verification

Tests cover allowed transitions, invalid/skipped transitions, terminal-state behavior, audit metadata bounds, and audit creation only for valid transitions.
