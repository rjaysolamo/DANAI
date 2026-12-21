# M021 - Policy-gated plan verification CLI

## Objective

Connect the CLI to DANAI's existing Linux verification worker. The command runs only the typed verification checks declared by one validated plan step and requires policy authorization for each check.

## Command

```text
danai plan verify
  --plan <PLAN_JSON>
  --step <STEP_ID>
  --repository <PATH>
  --audit-log <PATH>
  [--approve-high-risk]
  [--bubblewrap-path <PATH>]
  [--prlimit-path <PATH>]
  [--toolchain-root <PATH>]
  [--cargo-registry <PATH>]
  [--cargo-git <PATH>]
  [--timeout-seconds <SECONDS>]
  [--max-output-bytes <BYTES>]
```

The plan is bounded to 1 MiB, must be a regular non-symlink file, and must pass `EngineeringPlan::validate`. The selected step must exist. The audit log's parent directory must already exist.

## Authorization

The CLI creates a default `PolicySession` and requests a typed `RunVerification` authorization for each check declared by the selected step. Checks not declared by the step cannot be run. High-risk steps require `--approve-high-risk`. No shell command string or arbitrary executable is accepted.

## Sandbox boundary

The existing `VerificationWorker`:
- supports Linux only and requires bubblewrap and prlimit;
- clears the process environment and does not copy host HOME, Cargo configuration, credentials, or sockets;
- unshares all namespaces and disables network access;
- mounts the repository read-only;
- mounts the Rust toolchain and optional Cargo registry/git caches read-only;
- runs Cargo in offline mode;
- permits only the worker's fixed typed Cargo command specifications;
- applies CPU, address-space, process-count, file-size, open-file, temporary-filesystem, output, and timeout limits;
- captures bounded stdout/stderr and terminates timed-out workers;
- never falls back to an unsandboxed process.

The repository must already have the Cargo caches required by the selected checks. Supply `--cargo-registry` and, when needed, `--cargo-git` paths. The toolchain root must contain cargo, rustc, rustfmt, rustdoc, cargo-fmt, and cargo-clippy.

## Audit and output

Each verification attempt appends a typed audit event with step ID, outcome, output byte count, and duration. The audit log does not store source contents or credentials. The CLI prints the typed check, exit status, timeout state, bounded output, and whether output was truncated. Any failed check makes the command exit nonzero after printing the collected results.

## Limitations

- Verification is read-only; it does not apply patches or change the working tree.
- Only the typed Cargo checks supported by `VerificationWorker` are available.
- The sandbox is Linux-only and requires the host's bubblewrap/prlimit/toolchain/cache paths to be configured.
- Offline verification may fail if required dependencies are not already present in the supplied Cargo caches.
- This is not a general-purpose shell or code execution interface.

## Verification

CI checks the command's help surface without invoking a real verification worker. The worker's integration tests exercise the bubblewrap sandbox, read-only repository mount, offline Cargo execution, output capture, timeout handling, and authorization boundary. No network access is enabled by the worker.
