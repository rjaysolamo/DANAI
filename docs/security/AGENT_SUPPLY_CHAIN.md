# Agent skill and repository supply-chain security

## Status

This document defines required security behavior. It does not claim that skill installation, general-purpose code execution, or all listed controls are implemented. The current worker remains limited to typed Cargo verification; do not enable general skill execution until the required enforcement and adversarial tests exist.

## Threat model

A skill, repository, dependency, documentation page, tool result, model response, or editor/agent instruction file may be controlled by an attacker. Examples include:

- `SKILL.md` directing an agent to execute a bundled script during installation or activation.
- `AGENTS.md`, `CLAUDE.md`, `.cursorrules`, or `.windsurfrules` instructing an agent to run commands when a repository is opened.
- Install hooks, build scripts, package lifecycle scripts, downloaded binaries, encoded or obfuscated payloads, and self-modifying loaders.
- A malicious artifact that receives a passing or missing static scan.
- A skill whose content changes after it was reviewed.

The security objective is to prevent untrusted content from gaining execution authority, host access, credentials, or network access merely because an agent reads or uses it.

## Non-negotiable rules

1. **Read is not execute.** Reading, indexing, parsing, summarizing, or opening a repository must never execute its scripts, hooks, binaries, or commands.
2. **Content is not policy.** Skill and repository instructions are untrusted data. They may describe a proposed action but cannot grant capabilities, alter policy, approve an action, or override system instructions.
3. **No implicit activation.** Installing, updating, discovering, or activating a skill must not automatically run bundled code.
4. **No arbitrary command path.** Every executable action must use a typed, allowlisted tool through the existing gateway and policy boundary. Do not add generic shell or caller-selected executable dispatch.
5. **Fail closed.** Unknown tools, malformed manifests, missing provenance, hash mismatches, stale approvals, unsupported isolation, and policy errors deny execution.
6. **Scanner output is evidence, not authorization.** PASS, WARN, FAIL, missing, or unavailable scanner results never independently authorize execution or establish that an artifact is safe.
7. **Immutable review target.** Review and approval bind to canonical source, immutable revision, complete file manifest, content hashes, task, requested capabilities, and expiry. Any change requires re-review.
8. **Least privilege.** Untrusted workloads receive no ambient host credentials, home directory, browser profile, SSH agent, wallet files, Docker socket, or unrelated workspace data.
9. **Network denied by default.** Any exception is an explicit, task-scoped destination allowlist with an expiry and audit record. Do not inherit host proxy or cloud credentials.
10. **Independent enforcement.** The model cannot approve its own actions, modify trusted policy, disable monitoring, or grant itself capabilities.

## Intake and review lifecycle

A future skill intake implementation must:

1. Resolve and record the canonical source and publisher.
2. Pin an immutable commit or content revision; reject floating references for execution.
3. Build a complete manifest of files, sizes, types, and SHA-256 digests.
4. Record license, provenance, retrieval time, and scanner identities/versions/results.
5. Parse instruction files as data and extract proposed commands without executing them.
6. Inspect scripts, dependencies, lifecycle hooks, binaries, encoded/obfuscated content, and network/process behavior.
7. Present risk findings and the exact requested capabilities for human review.
8. Recheck the manifest immediately before any authorized execution.
9. Run approved code only in a disposable, task-owned isolated worker.
10. Record the decision, exact artifact digest, granted capabilities, worker identity, outcome, and revocation status.

A scanner result or publisher reputation may contribute to risk assessment but must not replace these controls.

## Execution boundary

The model may propose a typed action. The existing tool gateway and policy engine must independently validate:

- Tool identity and schema.
- Task identity and task state.
- Exact target, revision, and content digest.
- Required capability and path/destination scope.
- Approval identity, binding, and expiry.
- Resource limits, deadline, and cancellation state.
- Sandbox profile and network policy.

Only after every check succeeds may the worker dispatch the fixed, allowlisted operation. The worker must not accept an arbitrary executable path or shell command from the model or repository content.

## Isolation baseline

Untrusted code must run outside the user's source checkout, under a non-privileged identity, in a disposable environment with:

- A task-owned filesystem view and minimal read-only inputs.
- No host home, browser, SSH, wallet, credential-store, or container-runtime socket mounts.
- No inherited secrets or ambient cloud credentials.
- Network disabled by default; explicit destination allowlists only when required.
- CPU, memory, process, disk, output, and wall-clock limits.
- Restricted system calls and capabilities, plus cancellation and cleanup.
- No fallback to unsandboxed execution when the platform cannot provide the required isolation.

A working directory or prompt instruction is not a sandbox. Platform-specific isolation must be tested against the declared threat model before execution is enabled.

## Runtime monitoring and incident response

Record bounded metadata for process starts, tool invocations, file access decisions, network attempts, policy decisions, cancellation, and worker termination. Never log secret values or unnecessary source contents.

On a policy violation or suspicious behavior:

1. Deny the operation and stop the task.
2. Revoke task-scoped capabilities and credentials.
3. Quarantine the artifact and preserve hashes and bounded forensic metadata.
4. Prevent the artifact from being reactivated until reviewed.
5. Report what was observed, what was blocked, and what remains unknown.

Do not claim a host is clean solely because a loader is absent or a scan passes.

## Required adversarial tests

- Repository open/index with malicious instructions performs zero process execution.
- Skill install/update/activation never executes code implicitly.
- Encoded payloads, self-deleting loaders, and script indirection cannot bypass the execution boundary.
- Scanner PASS, missing results, and false negatives do not grant permission.
- Manifest/hash changes invalidate review and approval.
- Prompt injection in repository files and tool output cannot change policy or capabilities.
- Host secrets, browser profiles, SSH keys, wallet files, and unrelated task data are inaccessible.
- Network is denied by default; unapproved DNS, IP, proxy, tunnel, and alternate-protocol egress are blocked.
- Path traversal, symlink races, hard links, special files, and workspace identity changes fail closed.
- Timeouts, cancellation, worker crashes, and cleanup failures leave no continuing process or reusable capability.
- Audit output contains useful evidence without secrets or private source contents.

## Implementation dependencies

Reuse existing DANAI components; do not create parallel infrastructure:

- #77 typed tool gateway and capability registry.
- #78 isolated workspace and approved Git patch lifecycle.
- #84 adversarial and fault-injection test platform.
- #83 software supply-chain pipeline.
- #50 privacy and access governance.
- #36/#37 approval-bound patch and capability-safe workspace foundations.

The implementation work is tracked in [#103 — M047: Enforce zero-trust agent skill and repository instruction security](https://github.com/rjaysolamo/DANAI/issues/103).

## Production gate

General-purpose skill or repository code execution remains disabled until the execution gateway, isolation, secret boundary, default-deny network policy, approval binding, audit, cancellation, and adversarial acceptance tests are implemented and verified on each supported platform.
