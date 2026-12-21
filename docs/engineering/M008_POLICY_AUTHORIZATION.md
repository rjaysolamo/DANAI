# M008 - Policy authorization boundary

## Objective

Introduce an explicit policy decision layer between future planning and worker execution.

## Initial implementation

The danai-policy crate authorizes typed actions against a plan step and policy:
- repository reads, patch proposals, patch application, and typed Cargo verification;
- repository-relative path scope matching with path-boundary checks;
- default-deny patch application;
- explicit approval for high-risk steps;
- hard-denied secret, credential, VCS metadata, build-output, and DANAI state paths;
- configurable denied path prefixes;
- patch byte limits and per-step action budgets;
- verification restricted to checks declared on the plan step.

## Safety boundaries

- The policy crate makes authorization decisions only; it does not execute an action.
- Authorization decisions are opaque, non-Clone values and workers consume them by value to reduce accidental replay.
- It does not resolve symlinks or establish filesystem containment. A future isolated worker must enforce paths against the actual repository root.
- A successful decision is not an OS capability and must not be treated as a substitute for sandboxing.
- Patch application remains disabled by default.
- Policy session counters are in-memory and are not durable audit records yet.

## Known limitations

This is an in-process policy evaluator, not a complete permission system. Policy configuration loading, signed approvals, user identity, durable audit logging, time-bound grants, worker sandbox enforcement, and resource isolation are future work.

## Verification

Tests cover scoped access, prefix-boundary confusion, denied paths, high-risk approvals, patch limits, action budgets, typed verification, and invalid policy configuration.
