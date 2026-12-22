# Typed Tool Gateway

## Scope

The typed tool gateway lives in `danai-runtime::tools`. It is an invocation
boundary for explicitly registered, host-supplied capabilities. It does not
load plugins, discover executables, run shell commands, or grant ambient
operating-system access.

## Contracts and flow

- `ToolId` is a bounded, validated identifier. `CapabilityRegistry` stores
  unique IDs behind a thread-safe read/write lock.
- `ToolDescriptor` declares the capability's description, existing
  `danai_policy::ActionKind`, and hard-bounded input/output byte limits.
  Verification capabilities must bind a declared
  `danai_planner::VerificationCheck`.
- `TypedTool` defines concrete Serde input/output types. JSON is the transport
  boundary only; the implementation receives its deserialized input and the
  policy-issued `AuthorizationDecision`.
- `ToolGateway` resolves only registered IDs, checks the descriptor's byte
  limit, acquires a bounded registry-wide invocation permit, asks the existing
  `PolicySession` to authorize the operation, and appends the authorization
  audit event before invoking the implementation. The default concurrency cap
  is eight and hosts can choose a smaller or larger non-zero limit.
- Successful and failed executions append outcome metadata through the existing
  hash-chained `AuditLog`. Input payloads and tool output contents are never
  written to the audit log.

## Security properties and limits

- Unknown IDs, duplicate registrations, invalid typed inputs, oversized inputs
  and outputs, out-of-scope paths, denied paths, and missing approvals fail
  closed.
- Tool implementations are injected by trusted host code and must still enforce
  the supplied authorization decision at downstream side-effect boundaries.
- The gateway does not provide process isolation, filesystem sandboxing,
  network restrictions, or cancellation/timeouts for arbitrary host handlers.
  Such capabilities must use a dedicated isolated worker, not be inferred from
  registration metadata.
- A failure to append the pre-execution authorization event prevents the tool
  from running. A failure to append the post-execution outcome is returned to
  the caller; the host must treat the side effect as potentially completed.

## Compatibility

The gateway is additive. Existing planner, policy, worker, and audit contracts
remain unchanged. Existing plan proposal behavior remains non-executing unless a
host explicitly constructs a registry and gateway and injects tool
implementations.
