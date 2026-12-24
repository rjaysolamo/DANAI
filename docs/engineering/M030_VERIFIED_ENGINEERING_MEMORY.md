# M030 — Verified engineering memory and human feedback

## Purpose and trust model

M030 defines provider-neutral contracts and a local durable adapter for retaining
engineering lessons without treating generated output as verified truth. The
core module remains data-only; `danai-memory-store` persists validated snapshots
in a private, append-only, hash-chained JSONL ledger. It does not train or update
model weights or authorize repository/tool actions.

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

The durable adapter exposes `MemoryStore::persist_correction`, which stores the
superseded snapshot, replacement, and `MemoryCorrectionDirective` in one
hash-chained ledger event. Replay validates the pair and restores both records
together; scoped retrieval excludes the superseded record. The ordinary `put`
path cannot independently mark an existing record superseded. Derived index and
dataset refresh still requires separate execution by each owning adapter.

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

## Durable memory ledger

The `danai-memory-store` crate provides a local JSONL persistence adapter. It
uses an OS file lock for each read/write operation, private file permissions,
symlink and hard-link rejection, bounded record/file sizes, canonical JSON,
and a SHA-256 hash chain. Opening the ledger replays and validates every record.
Updates append complete snapshots and must preserve the record's immutable
identity fields while extending its existing domain audit history.

Scoped reads require the exact repository URI, revision, and task ID. Promoted
reads return only records that satisfy the domain promotion predicate. Deleted
or superseded records remain as auditable tombstones and are excluded from
retrieval. The adapter does not claim to remove external indexes or datasets;
those systems must process the persisted deletion/correction directives and
report their own completion status.

## Deletion progress persistence

The `DeletionCoordinator` dispatches registered `MemoryRecord` and
`EvaluationExample` targets to their owning stores and persists each confirmed
outcome in `DeletionStore`. It requires a human actor supplied by the trusted
host and skips terminal targets on retry.

A target kind without a registered owning adapter is not executed. Such a
target remains pending on its first attempt, or remains blocked after a prior
adapter attempt. It is counted as blocked and is not counted as processed work;
the coordinator does not append a status event or claim deletion. Adapter errors
are returned without recording completion. The target list must be supplied by
the caller; discovery of all derived copies is not automatic.

The `danai-memory-store::DeletionStore` adapter persists the provider-neutral
`danai-core::privacy::DeletionRequest` contract in a separate local JSONL ledger.
It records each target status transition with a timestamp, rejects requests that
start with pre-completed targets, and exposes incomplete requests for a worker or
operator to resume. Blocked targets can be resolved after a retry; deleted and
not-found results cannot be reverted. Each status event persists a reporter ID
claim and timestamp, but the adapter does not authenticate the reporter.

This is a progress ledger, not a deletion executor. It does not discover every
copy of a source, invoke external adapters, stop re-ingestion, or prove backup and
third-party deletion. A trusted host must authenticate the actor/adapter before
calling the status update API and only record deleted/not-found after the owning
system confirms that outcome.

The `danai-evaluation-store` adapter accepts `EvaluationExample` deletion
targets identified by the deterministic evaluation-run digest. It appends an
audited tombstone and excludes that run from direct reads, reports, and
manifest-scoped run lists; replay restores the exclusion, and the same run cannot
be re-ingested. This is logical invalidation only: the append-only ledger retains
historical bytes. It does not erase raw benchmark fixtures (which are not stored
in this ledger), manifests, external dataset exports, or backups. Physical
purging/compaction and dataset-export adapters remain separate work, and the
host must authenticate the reporter before invoking the adapter.

The memory ledger implements the `MemoryRecord` deletion target.
`MemoryStore::delete_memory_target` requires a human actor supplied by the
trusted host, writes the existing domain deletion directive into the append-only
memory ledger, and returns `deleted` only after persistence succeeds. Repeated
deletion is idempotent; an absent memory record returns `not_found`. This adapter
does not process retrieval-index, embedding, cache, raw-source, or dataset targets.

## Correction propagation queue

`register_correction_propagation` binds a persisted
`MemoryCorrectionDirective` to an ordered list of explicitly typed
`DeletionTarget` values in the durable deletion-progress ledger. The caller
must provide target kinds from the owning adapters; opaque artifact IDs are
never guessed or reclassified by string prefix. The registration requires a
human actor, exact target-ID correspondence, and a non-empty scoped directive.
Identical registration is idempotent, while each distinct directive produces
its own request identity.

The queued targets begin as pending. The `DeletionCoordinator` can then
dispatch supported target kinds and record adapter-reported outcomes. Unsupported
targets remain incomplete: the coordinator leaves them pending until an adapter
is implemented and registered, or preserves their blocked status if an adapter
previously attempted them. Queue persistence is not external invalidation.
Retrieval-index, embedding, cache, raw-source, and dataset-export adapters still
need implementation and registration by their owning systems. The append-only
progress ledger records outcomes but does not authenticate adapter identities;
the host remains responsible for that trust boundary.

## Scope and remaining work

Implemented adapters currently cover memory records and evaluation examples.
Actual retrieval-index, embedding, cache, raw-source, and dataset-export deletion,
automatic discovery of all derived copies, physical ledger compaction, and
authenticated adapter identity remain outstanding. Do not report a deletion
request complete while any such target remains pending or blocked.
