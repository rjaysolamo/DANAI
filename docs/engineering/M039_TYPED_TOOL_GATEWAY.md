# M039 — Typed Tool Gateway and Capability Registry

## Current implementation baseline

The runtime already contains a typed registry and invocation gateway in
`crates/danai-runtime/src/tools.rs`. It uses statically registered Rust
implementations, rejects duplicate identifiers, deserializes inputs into
concrete types with unknown-field rejection supplied by each input type,
bounds serialized outputs, applies the existing policy session, limits
concurrent invocations, and writes audit metadata before and after execution.
It deliberately has no shell or caller-selected executable interface.

This document tracks the remaining production requirements. The existing
gateway is a foundation, not evidence that M039 is complete.

## Required hardening

1. **Versioned descriptors**
   - Add an explicit descriptor schema version.
   - Declare side-effect class, risk class, required capability set, input and
     output budgets, and a bounded cooperative execution deadline.
   - Reject capability sets and side-effect metadata inconsistent with the
     typed action; unsupported network, credential, and remote-Git actions
     must not be disguised as repository-read capabilities.
   - Reject unsupported versions and inconsistent metadata at registration.

2. **Approval binding**
   - Replace caller-provided approval booleans with a non-cloneable, one-shot
     approval artifact issued by the host approval boundary. The current
     gateway binds it to step, tool, action, target, SHA-256 input digest, and
     expiry; invalid and missing approvals are audited as denied.
   - Bind approval to task and step identity, tool identity, canonical target,
     argument digest, requested capability, and expiry.
   - Consume approvals once; reject replay, mutation, and expired artifacts.
   - Do not treat a boolean or a field inside tool JSON as approval.

3. **Cooperative cancellation and deadlines**
   - The current typed adapter API carries a cancellation token and deadline
     context; adapters must check it before work and side effects. It cannot
     forcibly stop non-cooperative blocking code.
   - Pass a cancellation/deadline context into typed tool implementations.
   - Require adapters to check it before expensive or side-effecting operations.
   - Treat non-cooperative blocking implementations as unsupported for bounded
     execution; do not claim a synchronous timeout can forcibly stop them.

4. **Capability separation**
   - Keep repository reads, patch proposals, patch application, verification,
     network access, credential access, and remote Git operations distinct.
   - Do not infer capabilities from tool names or descriptions.
   - Require host-owned registration for every adapter.

5. **Untrusted observations and provenance**
   - Return structured output with tool identity, descriptor version, task/step
     correlation, and a stable observation identifier.
   - Keep tool output data separate from agent instructions. Downstream model
     prompts must explicitly label observations as untrusted evidence.
   - Bound and normalize error codes; never persist raw input, output, secrets,
     or transport response bodies in audit records.

6. **Adversarial verification**
   - Cover descriptor spoofing and unsupported versions, malformed and
     oversized schemas, capability mismatch, approval replay and expiry,
     cancellation, deadline handling, output exhaustion, concurrency races,
     audit failure, and attempts to bypass policy through alternate targets.

## Implementation boundaries

- The gateway is the only runtime entry point for registered tools.
- Tool implementations are injected by trusted host code; the registry never
  loads plugins or resolves executable names from untrusted input.
- Policy authorization and host approval are separate checks.
- Filesystem containment, symlink safety, workspace mutation, and patch
  application remain enforced by their dedicated worker boundaries.
- A successful registration or authorization does not imply that the tool
  result is trusted or safe to follow as instructions.

## Completion gate

M039 is complete only when the acceptance criteria in issue #77 are covered
by implementation and tests, the workspace and MSRV CI jobs pass, and the
host integration cannot bypass the gateway. This document is a gap map, not a
completion claim.
