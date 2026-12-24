# M030 — Verified engineering memory and human feedback

## Purpose and trust model

M030 introduces provider-neutral domain contracts for retaining engineering
lessons without treating generated output as verified truth. The module is
data-only: it does not persist records, train or update model weights, or
authorize repository/tool actions.

Each record is scoped to one exact repository URI, revision, and task ID.
Every evidence artifact repeats that scope and carries a SHA-256 content hash.
A mismatched repository, revision, or task is rejected. Retrieval requires the
caller to provide the exact scope and task, so this contract does not expose
cross-repository or cross-task memory.

## Outcome lifecycle

The supported outcomes are proposed, applied, test-passed, review-approved,
rejected, reverted, and uncertain. Transitions are validated and appended to a
hash-linked audit sequence.

- Agents may report that a patch was applied, but cannot self-approve it.
- Test-passed requires test-result and CI-run artifacts and a system actor.
- Review-approved is reachable only through explicit human feedback after the
  plan, patch, test result, CI run, and review artifacts are all present.
- Rejected, reverted, and uncertain evidence is not returned by promoted
  memory retrieval.
- Corrections create a new proposed record linked to the prior record rather
  than silently rewriting historical evidence. The prior record can be marked
  superseded, excluded from retrieval, and paired with a correction directive
  that names derived indexes/datasets to refresh.

The actor identity and actor kind are supplied by the trusted application
boundary. This crate validates their shape and authority class; authentication
and authorization of the human reviewer belong to the host application.

## Provenance and audit

Evidence references include artifact kind, repository URI, revision, task ID,
content hash, and timestamp. The memory identity is deterministic for its
scope, task, summary, and creation timestamp. Audit events chain each event to
the preceding event hash and include the actor, transition, timestamp, and
rationale hash. Validation detects malformed, stale, mismatched, or modified
records.

## Deletion and derived data

A human deletion request marks the memory record deleted and returns a
`MemoryDeletionDirective` listing the exact derived index/dataset artifact IDs
the persistence adapter must invalidate. Corrections use a separate
`MemoryCorrectionDirective` to invalidate derived representations of the
superseded record. This is an adapter contract, not a
claim that external indexes have already been deleted. The host must execute
and verify invalidation across every registered derived store before reporting
deletion complete.

## Boundaries

This issue does not implement durable storage, authenticated identity, a
vector database, online learning, or model-weight updates. Unreviewed output
remains evidence with an explicit status and must never be silently promoted
into trusted memory.
