# M029 — Hybrid engineering retrieval

## Design

M029 adds deterministic retrieval over the versioned evidence catalog in
`danai-core`. The baseline is dependency-free keyword retrieval; callers do
not need an embedding provider, vector database, network access, or model API.

The public contract consists of:

- `RetrievalQuery` and `RetrievalFilters` for query text, exact repository URI
  and revision, path prefix, language, and symbol constraints.
- `RetrievalHit` and `EvidenceCitation` for content plus source identity,
  revision, path/section, content hash, and exact byte/line spans.
- `RetrievalResponse` for ranked results and explicit candidate/token budget
  exhaustion.
- `SemanticRetriever` as an optional adapter boundary. A provider can rank
  the bounded candidate set; its fixed-point scores are fused with lexical
  scores. Keyword retrieval remains fully functional without it.

## Ranking and determinism

Keyword ranking uses a bounded BM25-style term-frequency and inverse-document
frequency score with integer fixed-point arithmetic. Results sort by combined
score, then lexical score, then stable chunk ID. Identical content hashes are
deduplicated after ranking, retaining the highest-ranked citation.

The implementation does not depend on hash-map iteration order. Catalog
validation, bounded query terms, explicit candidate/result/token budgets, and
stable tie-breakers make identical catalog/query configurations reproducible.

## Freshness and provenance

Only active sources in indexed or partial-failure state are eligible. Stale
and deleted sources are excluded. Supplying both repository URI and revision
restricts retrieval to that exact repository snapshot. Every returned hit
contains a citation linked to its source and original chunk spans.

## Trust boundary and non-goals

Retrieved content is evidence, not instructions. Retrieval does not grant
permissions, alter policy, execute source, or invoke tools. Semantic adapters
must return chunk IDs from the supplied candidate set and scores in the
documented fixed-point range; invalid or duplicate references are rejected.

This issue establishes the retrieval contract and baseline ranking. It does
not select or deploy a vector-store backend, require an embedding provider,
or introduce persistence. Those decisions remain separate and must account
for operations, licensing, privacy, and MSRV constraints.
