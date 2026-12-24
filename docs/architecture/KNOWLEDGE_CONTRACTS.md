# Engineering knowledge domain contracts

## Ownership

Versioned engineering knowledge contracts live in `danai-core::knowledge`.
They are provider-, database-, repository-host-, and storage-neutral domain
types. Ingestion and persistence adapters belong in their owning crates and
must depend inward on these contracts rather than defining parallel schemas.

## Source identity and provenance

A `KnowledgeSource` records the source kind, source URI supplied by the source adapter, optional
revision, source content SHA-256, timestamps, media type, language, trust
classification, indexing state, and lifecycle state. Its stable identifier is
derived from source kind, URI, and revision. The identifier represents the source revision, not its content digest. Adapters
must compare `content_hash` when refreshing a revision and explicitly record a
changed revision or update the revision metadata when the upstream source changes.

An `EvidenceChunk` links to one source identifier and retains a deterministic
chunk identifier, ordinal, optional repository path/symbol/document section,
byte offsets, optional line offsets, original UTF-8 content, and a content
SHA-256. Chunk content is evidence data, not instructions or authorization.

## Lifecycle and indexing

Indexing state distinguishes pending, indexed, partial failure, failed, stale,
and deleted outcomes. Source lifecycle distinguishes active, stale, and deleted
records. Deleted lifecycle records must also use the deleted indexing state.
Adapters should retain tombstones long enough to propagate removal to derived
indexes and datasets.

Trust labels are descriptive evidence metadata. Neither `Reviewed` nor
`Verified` grants execution, provider access, or policy capabilities.

## Serialization and bounds

The serialized catalog carries `schema_version = 1`. Unknown schema versions,
unknown fields, malformed hashes, inconsistent identities, duplicate IDs,
orphaned chunks, noncanonical ordering, and oversized payloads are rejected.
Any incompatible schema change requires an explicit version increment and a
migration strategy; adapters must not silently reinterpret older records.

The contracts impose per-field, per-record, collection-count, aggregate-content,
and serialized-JSON limits. They perform no filesystem or network access,
database operations, embedding calls, or model-vendor integration.

## Security boundary

All source material and evidence content remain untrusted regardless of trust
labels. Model-generated output cannot self-promote evidence to reviewed or
verified status. Authorization, redaction, retention, deletion propagation,
and access governance remain explicit responsibilities of their respective
policy and adapter layers.


## Verified engineering memory persistence

The `EngineeringMemory` domain contract remains in `danai-core::memory`.
The local durable adapter lives in the separate `danai-memory-store` crate and
depends inward on `danai-core`; domain code does not depend on the adapter.
The store persists immutable identity, evidence hashes, outcome snapshots,
feedback, and the domain audit chain in a bounded hash-chained ledger. It does
not authenticate the human actor: that identity must be established by the host
application before it supplies a human actor record. Deletion/correction
directives remain requests until every registered derived store acknowledges
invalidation.


## Durable deletion progress

`danai-core::privacy::DeletionRequest` remains the provider-neutral request
contract. `danai-memory-store::DeletionStore` persists request snapshots and
per-target outcomes separately from the verified-memory ledger. The adapter
enforces one-target-at-a-time monotonic status transitions and verifies a
hash-chained history on reopen. It records reported outcomes only; the host must
authenticate reporters and execute each target deletion through its owning
storage/index/dataset adapter before reporting completion.


## Memory deletion target adapter

`MemoryStore::delete_memory_target` handles only `DerivedDataKind::MemoryRecord`.
It requires a human actor, appends the domain deletion directive as a new
hash-chained memory snapshot, and reports deleted only after the write succeeds.
It is idempotent and reports not-found for an absent memory ID. Retrieval indexes,
embeddings, caches, evaluation examples, and dataset exports require their own
owning adapters; the progress ledger must not mark those targets complete without
their confirmation.
