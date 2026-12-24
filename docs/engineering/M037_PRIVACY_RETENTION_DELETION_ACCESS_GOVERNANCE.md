# M037 Privacy, retention, deletion, and access governance

## Status

This change introduces provider-neutral domain contracts in `danai-core::privacy`.
The `danai-memory-store::DeletionStore` adapter now persists bounded deletion
requests and per-target status snapshots in a separate private, hash-chained
ledger. It does **not** provide a general durable governance store, automatic
retention worker, universal provider egress interceptor, deletion executor, or
backup/third-party deletion integration. The OpenAI provider adapters now enforce a provider-scoped
policy capability before each request. The repository-backed patch proposal path
now requires a trusted operator classification and denies every classification
except public before constructing an external model request. Other model request
paths, per-source classification, revision-bound approvals, and remaining lifecycle
enforcement points still require integration.

## Classification and access rules

Classifications are assigned by a trusted operator or source adapter. Unknown
or missing classification must never be treated as public. The domain model now
represents this state explicitly as `DataClassification::Unknown`, and
`decide_data_access` returns `DeniedUnclassifiedData` for every operation,
even when approval claims are set. The `danai patch propose` command accepts
`--source-classification` (default: `unknown`) as an operator assertion applying
to the entire repository context. In this flow, only `public` is eligible for
external processing; private data remains denied until a repository-scoped private
authorization is bound to the outbound request.

| Classification | Default behavior |
|---|---|
| Unknown | Denied for every operation until a trusted operator or source adapter assigns a classification. |
| Public | May be used locally; training, export, and external processing each require their own explicit approval. |
| Private | Requires the existing policy-issued private repository read capability. Training, export, and external processing remain separately gated. |
| Sensitive | Requires explicit approval for local use; external processing is denied. |
| Restricted | Denied by the domain rules regardless of caller-supplied approvals. |

`decide_data_access` is a deterministic domain-rule helper, **not** an authorization
boundary. Its boolean fields are claims. A caller must validate them against trusted
configuration and policy, obtain the existing `PrivateSourceAuthorization` capability
scoped to the exact repository URI for private reads, and enforce the result before
any file, storage, model, or network operation. Do not let model output or repository content set approval fields.

The policy layer now issues non-`Copy`, scope-bound capabilities for private
repository reads, sensitive local processing, external model processing by
provider ID, and training use/export by dataset ID. It also defines an
`ExternalSourceAuthorization` capability bound to provider ID, source URI,
SHA-256 content hash, and `public` classification. The capability rejects changed
content, changed paths, other providers, and non-public classifications. The repository-backed patch proposal path now issues and validates a
capability for each included file using its provider ID, repository-relative source URI,
SHA-256 hash of original bytes, and the current trusted repository-wide classification.
This remains a coarse classification assertion, not independent per-file classification.
Enforcement at every provider boundary remains follow-up work. All corresponding policy
switches default to disabled. A private-read grant for one repository cannot be
reused for another repository. These capabilities are currently minted by the
policy crate; each consumer must still require and validate the matching token
before acting. Both OpenAI Chat Completions and Responses adapters now require
`ExternalModelProcessingAuthorization` scoped to `openai` when they are
constructed and check that capability again before each outbound request. The CLI
mints this capability only after the explicit `--allow-external-provider`
consent flag is supplied. Training/export consumers and any future provider adapters
must enforce their corresponding capabilities too.

## Repository-backed model requests

The patch proposal API carries a trusted caller's `DataClassification` alongside
the repository context. It evaluates `ExternalProcess` access before constructing
the provider-neutral model request. The CLI defaults this classification to
`unknown`, so omitting `--source-classification public` fails closed. Private,
sensitive, and restricted classifications are rejected in this path; the provider's
separate `--allow-external-provider` capability is still required.

This remains a coarse repository-wide operator assertion, not independent per-file
classification. Repository-backed patch proposals bind each included file to a
revision-specific capability before constructing the model request. Non-empty caller-added
context is also bound to a separate capability using its source hash and a reserved
repository-scoped URI. The goal and generated task/developer instructions are also bound to
separate provider/source/hash/classification capabilities before request construction. Their
source namespace is derived from the repository-context snapshot hash. Provider adapters still
enforce only their separate provider-scoped capability and do not consume per-source
authorizations at the outbound boundary. Do not infer that a repository is public from its
visibility or from successful secret redaction.

## Secret handling

The existing `danai-context` redactor removes common credential assignment patterns
before repository context is returned. This is heuristic detection, not a guarantee:
unknown formats, encoded values, split secrets, binary content, and novel credential
types may not be detected. Never use a successful redaction pass as proof that data
contains no secrets. Exclude known credential paths, use scoped credentials, and
keep secrets out of prompts, persistent records, logs, and exports.

## Retention

`RetentionPolicy` requires at least one finite age or absolute deadline. Expiry is
deterministic against caller-supplied timestamps. Storage adapters must apply the
policy to raw source, evidence chunks, embeddings, indexes, caches, memory, evaluation
examples, and dataset exports. A policy definition alone does not schedule or perform
deletion. Retention schedules and legal/contractual holds must be configured by the
operator for each deployment.

## Deletion propagation

`DeletionRequest` records bounded targets for raw sources and derived data. An
adapter reports each target as `pending`, `deleted`, `not_found`, or `blocked`.
The request is complete only when every target is `deleted` or `not_found`.
Blocked or pending targets must remain visible and must not be reported as complete.

The `danai-memory-store::DeletionStore` adapter durably records each request and
each per-target status snapshot in its own private, append-only, hash-chained
ledger. Every status update records an event timestamp. A new request must begin
with all targets pending; updates change exactly one target at a time. A blocked
target may be retried and resolved, while deleted/not-found outcomes are terminal.
The ledger verifies canonical records, sequence continuity, the hash chain, and
valid status transitions when reopened. Each update stores the reporter ID claim
and timestamp. The host must authenticate that reporter before calling the store;
the store itself does not perform deletion or authenticate the adapter/operator.

The first concrete target adapter is `MemoryStore::delete_memory_target`
for `DerivedDataKind::MemoryRecord`. It requires a human actor from the trusted
host, persists an auditable tombstone in the memory ledger, is idempotent, and
returns `not_found` for an absent record. The host can then persist that reported
result in `DeletionStore`. The `EvaluationStore::delete_evaluation_target`
adapter now handles `DerivedDataKind::EvaluationExample` using the evaluation-run
digest as its target ID. It persists a reporter/timestamp tombstone and excludes
the run from reads, reports, and manifest-scoped listings, including after
reopen; deleted run IDs cannot be re-ingested. This is logical invalidation, not
physical erasure: historical run bytes remain in the append-only ledger. Physical
purging/compaction and dataset-export deletion are not implemented. Retrieval-index,
embedding, and cache targets must remain pending or blocked until their owning
stores provide adapters.

The target list should include all known copies: raw files, chunks, embeddings,
retrieval indexes, caches, memory records, evaluation examples, and dataset exports.
Deletion must also prevent re-ingestion and future dataset builds from the deleted
source or revision. Rebuild derived indexes and datasets from the remaining approved
sources when direct selective invalidation is not supported. The owning adapter
must execute these operations idempotently and report truthful per-target results.

This contract cannot prove removal from immutable backups, provider-side copies,
third-party systems, or snapshots outside DANAI's control. Operators must document
backup expiry, provider retention terms, legal holds, and any deletion limitations;
do not claim irreversible deletion where it cannot be verified.

## Audit and data residency

Audit records should contain actor and operation identifiers, classification,
policy decision, source/artifact identifiers or hashes, timestamp, and outcome.
Do not store source text, prompts, secret values, or unnecessary personal data in
audit records. The hash-chained `danai-audit` log now records repository-backed
patch proposal egress decisions: public-context authorization and denials by
unknown, public, private, sensitive, or restricted classification. These records
contain only the event kind, outcome, plan step, and byte counts. They do not yet
identify the actor, provider, or source revision, and an authorization event does
not prove that a provider received or processed the request. Other access, export,
and deletion decisions are not yet wired into the audit log.

DANAI's current local repository ingestion does not fetch remote sources. The OpenAI
provider adapters reject requests without a provider-scoped policy capability. The
CLI currently obtains that capability only after explicit
`--allow-external-provider` consent. The capability is scoped to the provider, not
to individual source classifications or revisions: callers must still apply
`decide_data_access` using trusted source classification and private-source
authorization before composing a request. Sensitive and restricted data must not
be sent externally. Deployment operators are responsible for
choosing data residency, reviewing provider processing and retention terms, securing
local storage and backups, and recording approved egress destinations.

## Verification and remaining work

The module includes deterministic tests for default-deny private/external use,
restricted and sensitive data, separate training/export approvals, retention expiry,
and deletion completion/blocked targets. Existing tests in `danai-context`,
`danai-policy`, and `danai-core::memory` cover heuristic redaction, private-read
capability issuance, and memory-derived artifact invalidation.

Before production use, the following remain necessary:

- Bind policy configuration changes and capability issuance to authenticated
  operator identity and an auditable approval record; the current capability
  scopes are repository URI, provider ID, or dataset ID and do not yet bind a
  specific revision or actor.
- Replace the coarse repository-wide patch classification assertion with trusted
  per-source classification metadata. The repository-backed patch path issues and
  validates a provider/source/hash/classification-scoped capability for every included
  file and for non-empty caller-added context. The goal and generated task/developer
  instructions now also receive separate source/hash/classification capabilities. All prompt
  sources still use the current
  trusted repository-wide classification; independent per-source classification metadata
  is missing, and provider adapters do not yet consume per-source capabilities at the
  outbound boundary.
- Enforce policy at every ingestion, retrieval, cache, memory, evaluation, and
  dataset export boundary, and require equivalent capabilities from future providers.
- Persist retention schedules and execute them with an automatic worker. Deletion
  requests and per-target progress are now durable in `danai-memory-store`; add
  an idempotent executor that processes them across every registered storage adapter.
- Extend audit integration to access, denied reads, training/export, retention,
  deletion outcomes, and provider transmission completion; bind events to
  authenticated actor and source revision metadata.
- Add provider-specific retention/residency configuration and backup lifecycle
  procedures.
- Add integration tests proving deletion propagation and preventing deleted sources
  from reappearing in future dataset builds.

Do not mark M037 complete until these runtime controls and operational procedures
are implemented and verified.
