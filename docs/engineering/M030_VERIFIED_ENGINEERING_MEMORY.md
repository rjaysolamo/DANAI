[object Object]

## Deletion progress persistence

The `danai-memory-store::DeletionStore` adapter persists the provider-neutral
`danai-core::privacy::DeletionRequest` contract in a separate local JSONL ledger.
It records each target status transition with a timestamp, rejects requests that
start with pre-completed targets, and exposes incomplete requests for a worker or
operator to resume. Blocked targets can be resolved after a retry; deleted and
not-found results cannot be reverted.

This is a progress ledger, not a deletion executor. It does not discover every
copy of a source, invoke external adapters, stop re-ingestion, or prove backup and
third-party deletion. A trusted host must authenticate the actor/adapter that
reports each result and only record deleted/not-found after the owning system
confirms that outcome.
