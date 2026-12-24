# M047 — Skill intake provenance and review record

## Implemented slice

The `danai-repository::skill_intake` module adds a bounded, serializable record tied to the exact immutable skill manifest digest. It captures:

- Publisher identifier and optional license identifier.
- Source and revision copied from the pinned manifest.
- Scan status, scanner identifier, and optional report digest.
- Review state, reviewer identifier, and the exact manifest digest reviewed.

Records are validated against the manifest before use. A review decision for a different digest is rejected. Scanner evidence and human review are separate fields.

## Security boundary

A scanner `passed` result does not change review state, grant capabilities, or authorize execution. A `reviewed` state records a review decision only; runtime policy and explicit approval remain independent requirements. Metadata is evidence, not proof that content is benign or that a publisher is authentic.

This module performs no network or filesystem access, scanning, instruction parsing, activation, or execution. General skill execution remains disabled until isolation, secret/network controls, and adversarial runtime checks are complete.

## Verification

Tests cover valid provenance capture, mismatched reviewed digests, inconsistent scan/review evidence, changed manifests, and the rule that a scanner pass leaves review pending.
