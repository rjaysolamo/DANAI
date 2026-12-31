# Diagnostic report flow

## Current verification adapter

The first S001 integration slice converts an existing, policy-authorized
`danai-worker::VerificationResult` into the provider-neutral
`danai-core::DiagnosticReport` contract.

The caller supplies the task ID, immutable repository revision, report
timestamp, and stable locator for the bounded worker evidence. The adapter:

- classifies the evidence as a build diagnostic or test result;
- records structured facts for the typed Cargo check, process exit code, timeout,
  and output truncation;
- hashes the captured stdout and stderr with SHA-256, without copying raw output
  into the diagnostic report;
- validates the resulting report against the core contract.

## Trust and limitations

The worker result is evidence of a verification outcome, not proof of a root
cause. This adapter intentionally emits no root-cause hypotheses. A failed
verification report directs the caller to inspect the separately retained,
bounded worker output before proposing a cause.

The evidence locator must refer to an artifact managed by the caller; the
adapter does not persist worker output or invent a durable artifact store.
Repository revision and timestamp are also caller-supplied and must come from
trusted task/source-control metadata. The report remains data only and does
not authorize execution, patching, or policy changes.

## Next integration work

S001 still needs evidence collection across repository inspection and CI/log
sources, evidence-backed hypothesis generation and ranking, explicit budget
and unsupported-source reporting, and end-to-end/adversarial coverage. The
adapter is a narrow bridge from the existing verification worker into the
diagnostic contract, not a claim that autonomous root-cause analysis is
complete.
