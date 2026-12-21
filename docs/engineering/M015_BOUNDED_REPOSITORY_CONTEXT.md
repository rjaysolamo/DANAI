# M015 - Bounded repository context assembly

## Objective

Turn the repository inventory into bounded, deterministic, redacted source context that can be supplied to model-backed patch proposals.

## Implementation

The `danai-context` crate:
- starts from the existing read-only repository inventory, including ignore rules and sensitive-path exclusions;
- reads only inventoried regular files, rejects symlinks, excludes files with multiple hard links on Unix, and verifies canonical paths remain inside the repository root;
- bounds file count, directory depth, per-file bytes, and total context bytes;
- skips binary and oversized files rather than sending partial or undecodable content;
- redacts common credential assignments (including compound environment-variable names and credential-bearing connection-string variables), well-known token prefixes, and PEM private-key blocks;
- records a SHA-256 hash of the original file bytes as provenance metadata;
- returns files in deterministic inventory order.

The patch proposer exposes repository-backed and audited repository-backed entry points that build this context and pass it through the existing model-response validation, unified-diff parser, policy authorization, and audit path. The audited entry point records a metadata-only failure event if context assembly itself fails, before any model call. Absolute host repository paths are omitted from model context, and additional caller context is also passed through the credential redactor.

The CLI exposes `danai context build <PATH>` to inspect the resulting JSON context.

## Safety boundaries

- Repository files remain untrusted data, never instructions.
- No repository code is executed.
- Secret redaction is heuristic and cannot guarantee detection of every credential. Sensitive paths are excluded, but callers must still review context before sending private source to a model provider.
- The context builder is read-only; patch application remains a separate, disabled-by-default capability.
- Context hashes identify the original source bytes, while the returned text may be redacted.

## Verification

Tests cover deterministic ordering, provenance hashes, credential redaction, binary/oversized file omission, byte budgets, invalid limits, symlink and hard-link exclusion, rejection of oversized caller context before repository scanning, and metadata-only audit records for context assembly failures. CI smoke-tests the context CLI and runs all existing locked Rust, sandbox, and CLI checks.
