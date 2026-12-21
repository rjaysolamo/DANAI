# M009 - Sandboxed verification worker

## Objective

Provide a narrowly scoped execution boundary for fixed Rust verification commands.

## Initial implementation

The danai-worker crate accepts only a successful policy decision for a typed Cargo verification check. It maps the four supported checks to fixed argument vectors:
- cargo fmt --all -- --check;
- cargo check --workspace --all-targets --offline;
- cargo clippy --workspace --all-targets --offline -- -D warnings;
- cargo test --workspace --all-targets --offline.

On Linux, it constructs a bubblewrap command with:
- an unshared network namespace and cleared environment;
- a read-only repository mount;
- read-only Rust toolchain and optional Cargo registry/git cache mounts;
- a temporary writable HOME, Cargo home, and target directory;
- no host HOME or Cargo config mount;
- 300 seconds of CPU time, address-space, process-count (512), file-size, and open-file limits via prlimit;
- Cargo verification parallelism limited to two jobs;
- a 4 GiB cap on the writable tmpfs used for HOME, Cargo state, and build artifacts;
- an overall wall-clock timeout and bounded stdout/stderr capture.

The worker refuses to run when bubblewrap, prlimit, or the configured toolchain is missing. It has no unsandboxed fallback.

On wall-clock timeout or a child wait error, the worker attempts to terminate the direct `prlimit` child and polls for reaping for at most five seconds. If termination fails or the child does not exit within that bounded cleanup window, it returns a typed cleanup error with the child PID rather than blocking indefinitely; the error retains the original wait failure when applicable. In that rare cleanup-failure case, the host must treat the worker process as potentially still running and reconcile the reported PID through its process supervisor. The worker does not claim process-group cleanup.

## Configuration

Configure absolute paths for bubblewrap, prlimit, and a trusted Rust toolchain directory containing bin/cargo, bin/rustc, bin/rustfmt, bin/rustdoc, bin/cargo-fmt, and bin/cargo-clippy. Optional registry and git caches are mounted read-only for offline dependency resolution. The defaults are intentionally placeholders and must be set by the host application before constructing a worker.

## Safety boundaries

- Only typed Cargo checks are accepted; no shell or arbitrary command string is exposed.
- The repository is read-only inside the sandbox; build output is redirected to a fresh tmpfs target directory.
- Networking is disabled and Cargo is forced offline.
- Host credentials, HOME, environment variables, and Cargo configuration are not passed through.
- A policy decision is required, but the worker independently checks its action and typed verification payload.
- Bubblewrap and prlimit are required. Failure to start them is an error, never a reason to execute without isolation.

## Known limitations

This initial runner is Linux-only and requires a host-provisioned toolchain and offline dependency cache. It does not apply patches, write to the repository, provide a persistent worker pool, or support macOS/Windows sandbox backends. The OS sandbox still needs deployment-specific integration tests on supported Linux distributions and careful review of host mount configuration.

## Verification

Unit tests validate authorization gating, fixed command argument mapping, sandbox namespace/mount/environment construction, resource bounds, and output truncation. CI runs formatting, Clippy, workspace tests, and CLI smoke checks. CI installs bubblewrap and runs an integration test that executes a locked, offline workspace Cargo check inside the sandbox.
