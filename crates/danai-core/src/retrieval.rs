//! Deterministic, bounded retrieval over provenance-bearing engineering evidence.
//!
//! Keyword retrieval is always available. Semantic retrieval is an optional,
//! provider-neutral adapter and never changes policy or permissions.

#![forbid(unsafe_code)]

use crate::knowledge::{
    EvidenceChunk, IndexingState, KnowledgeCatalog, KnowledgeError, KnowledgeSource,
    SourceLifecycle,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt::{Display, Formatter};

pub const MAX_QUERY_BYTES: usize = 4 * 1024;
pub const MAX_RESULTS: usize = 100;
pub const MAX_CANDIDATES: usize = 10_000;
pub const MAX_TOKEN_BUDGET: usize = 100_000;
pub const MAX_QUERY_TERMS: usize = 64;
const MAX_SEMANTIC_SCORE: u64 = 1_000_000;

/// Exact source constraints. Repository URI and revision are matched together
/// when supplied, preventing accidental cross-revision retrieval.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetrievalFilters {
    pub repository_uri: Option<String>,
    pub revision: Option<String>,
    pub path_prefix: Option<String>,
    pub language: Option<String>,
    pub symbol: Option<String>,
}

/// Caller-controlled query and deterministic work/output budgets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetrievalQuery {
    pub text: String,
    #[serde(default)]
    pub filters: RetrievalFilters,
    pub max_results: usize,
    pub max_candidates: usize,
    pub max_tokens: usize,
}

impl RetrievalQuery {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            filters: RetrievalFilters::default(),
            max_results: 10,
            max_candidates: 2_000,
            max_tokens: 8_000,
        }
    }

    fn validate(&self) -> Result<Vec<String>, RetrievalError> {
        if self.text.trim().is_empty() || self.text.len() > MAX_QUERY_BYTES {
            return Err(RetrievalError::InvalidQuery);
        }
        if self.max_results == 0
            || self.max_results > MAX_RESULTS
            || self.max_candidates == 0
            || self.max_candidates > MAX_CANDIDATES
            || self.max_tokens == 0
            || self.max_tokens > MAX_TOKEN_BUDGET
        {
            return Err(RetrievalError::InvalidBudget);
        }
        validate_filter(self.filters.repository_uri.as_deref(), false)?;
        validate_filter(self.filters.revision.as_deref(), false)?;
        validate_filter(self.filters.path_prefix.as_deref(), true)?;
        validate_filter(self.filters.language.as_deref(), false)?;
        validate_filter(self.filters.symbol.as_deref(), false)?;

        let mut terms = tokenize(&self.text);
        terms.sort();
        terms.dedup();
        if terms.is_empty() {
            return Err(RetrievalError::InvalidQuery);
        }
        if terms.len() > MAX_QUERY_TERMS {
            return Err(RetrievalError::TooManyQueryTerms);
        }
        Ok(terms)
    }
}

/// Citation data required to trace a result back to its exact source revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceCitation {
    pub source_id: String,
    pub source_uri: String,
    pub revision: Option<String>,
    pub path: Option<String>,
    pub section: Option<String>,
    pub content_hash: String,
    pub byte_start: u64,
    pub byte_end: u64,
    pub line_start: Option<u32>,
    pub line_end: Option<u32>,
}

impl EvidenceCitation {
    fn from_source(source: &KnowledgeSource, chunk: &EvidenceChunk) -> Self {
        Self {
            source_id: source.id.clone(),
            source_uri: source.uri.clone(),
            revision: source.revision.clone(),
            path: chunk.path.clone(),
            section: chunk.section.clone(),
            content_hash: chunk.content_hash.clone(),
            byte_start: chunk.byte_start,
            byte_end: chunk.byte_end,
            line_start: chunk.line_start,
            line_end: chunk.line_end,
        }
    }
}

/// A bounded retrieval result. Scores are fixed-point integers for stable ordering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetrievalHit {
    pub chunk: EvidenceChunk,
    pub citation: EvidenceCitation,
    pub lexical_score: u64,
    pub semantic_score: u64,
    pub score: u64,
}

/// Search metadata makes candidate and token budget exhaustion explicit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetrievalResponse {
    pub hits: Vec<RetrievalHit>,
    pub candidates_considered: usize,
    pub tokens_returned: usize,
    pub candidate_budget_exhausted: bool,
    pub token_budget_exhausted: bool,
}

/// Optional semantic ranking adapter. Implementations may call an embedding
/// service or vector store; keyword retrieval has no provider dependency.
pub trait SemanticRetriever {
    fn rank(
        &self,
        query: &str,
        candidates: &[EvidenceChunk],
    ) -> Result<Vec<SemanticMatch>, RetrievalError>;
}

/// A semantic score associated with an indexed chunk ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticMatch {
    pub chunk_id: String,
    /// Fixed-point score in the inclusive range 0..=1,000,000.
    pub score_micros: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetrievalError {
    InvalidQuery,
    TooManyQueryTerms,
    InvalidFilter,
    InvalidBudget,
    InvalidCatalog,
    InvalidSemanticResult,
    SemanticProviderFailed,
}

impl Display for RetrievalError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "retrieval failed: {self:?}")
    }
}

impl Error for RetrievalError {}

impl From<KnowledgeError> for RetrievalError {
    fn from(_: KnowledgeError) -> Self {
        Self::InvalidCatalog
    }
}

/// Runs lexical retrieval, optionally fusing scores from a semantic adapter.
pub fn retrieve(
    catalog: &KnowledgeCatalog,
    query: &RetrievalQuery,
    semantic: Option<&dyn SemanticRetriever>,
) -> Result<RetrievalResponse, RetrievalError> {
    catalog.validate()?;
    let terms = query.validate()?;

    let sources: BTreeMap<&str, &KnowledgeSource> = catalog
        .sources
        .iter()
        .map(|source| (source.id.as_str(), source))
        .collect();

    let mut candidates = Vec::new();
    let mut candidate_budget_exhausted = false;
    for chunk in &catalog.chunks {
        let Some(source) = sources.get(chunk.source_id.as_str()).copied() else {
            return Err(RetrievalError::InvalidCatalog);
        };
        if !matches_source(source, &query.filters) || !matches_chunk(chunk, &query.filters) {
            continue;
        }
        if candidates.len() == query.max_candidates {
            candidate_budget_exhausted = true;
            break;
        }
        candidates.push(chunk.clone());
    }

    let document_frequency = document_frequencies(&candidates, &terms);
    let average_length = average_document_length(&candidates);
    let mut ranked = Vec::new();
    for chunk in &candidates {
        let score = lexical_score(\n            chunk,\n            &terms,\n            &document_frequency,\n            candidates.len(),\n            average_length,\n        );
        let source = sources
            .get(chunk.source_id.as_str())
            .copied()
            .ok_or(RetrievalError::InvalidCatalog)?;
        ranked.push(RetrievalHit {
            chunk: chunk.clone(),
            citation: EvidenceCitation::from_source(source, chunk),
            lexical_score: score,
            semantic_score: 0,
            score,
        });
    }

    if let Some(provider) = semantic {
        let matches = provider
            .rank(&query.text, &candidates)
            .map_err(|_| RetrievalError::SemanticProviderFailed)?;
        let candidate_ids: BTreeSet<&str> =
            candidates.iter().map(|chunk| chunk.id.as_str()).collect();
        let mut semantic_scores = BTreeMap::new();
        for item in matches {
            if item.score_micros > MAX_SEMANTIC_SCORE
                || !candidate_ids.contains(item.chunk_id.as_str())
                || semantic_scores
                    .insert(item.chunk_id, item.score_micros)
                    .is_some()
            {
                return Err(RetrievalError::InvalidSemanticResult);
            }
        }
        for hit in &mut ranked {
            hit.semantic_score = semantic_scores
                .get(&hit.chunk.id)
                .copied()
                .unwrap_or_default();
            hit.score = hit.lexical_score.saturating_add(hit.semantic_score);
        }
    }

    ranked.retain(|hit| hit.lexical_score > 0 || hit.semantic_score > 0);

    ranked.sort_by(|left, right| {
        right
            .score
            .cmp(&left.score)
            .then(right.lexical_score.cmp(&left.lexical_score))
            .then(left.chunk.id.cmp(&right.chunk.id))
    });

    let mut seen_hashes = BTreeSet::new();
    let mut hits = Vec::new();
    let mut tokens_returned = 0usize;
    let mut token_budget_exhausted = false;
    for hit in ranked {
        if hits.len() == query.max_results {
            break;
        }
        if !seen_hashes.insert(hit.chunk.content_hash.clone()) {
            continue;
        }
        let token_count = estimate_tokens(&hit.chunk.content);
        if tokens_returned.saturating_add(token_count) > query.max_tokens {
            token_budget_exhausted = true;
            continue;
        }
        tokens_returned = tokens_returned.saturating_add(token_count);
        hits.push(hit);
    }

    Ok(RetrievalResponse {
        hits,
        candidates_considered: candidates.len(),
        tokens_returned,
        candidate_budget_exhausted,
        token_budget_exhausted,
    })
}

fn validate_filter(value: Option<&str>, allow_path: bool) -> Result<(), RetrievalError> {
    if let Some(value) = value {
        if value.trim().is_empty()
            || value.len() > 4 * 1024
            || value.chars().any(char::is_control)
            || (allow_path
                && (value.starts_with('/')
                    || value.contains('\\')
                    || value.split('/').any(|part| matches!(part, "." | ".."))))
        {
            return Err(RetrievalError::InvalidFilter);
        }
    }
    Ok(())
}

fn matches_source(source: &KnowledgeSource, filters: &RetrievalFilters) -> bool {
    if source.lifecycle != SourceLifecycle::Active
        || !matches!(
            source.indexing_state,
            IndexingState::Indexed | IndexingState::PartialFailure
        )
    {
        return false;
    }
    if filters
        .repository_uri
        .as_deref()
        .is_some_and(|uri| source.uri != uri)
    {
        return false;
    }
    if filters
        .revision
        .as_deref()
        .is_some_and(|revision| source.revision.as_deref() != Some(revision))
    {
        return false;
    }
    if filters
        .language
        .as_deref()
        .is_some_and(|language| source.language.as_deref() != Some(language))
    {
        return false;
    }
    true
}

fn matches_chunk(chunk: &EvidenceChunk, filters: &RetrievalFilters) -> bool {
    if filters.path_prefix.as_deref().is_some_and(|prefix| {
        !chunk
            .path
            .as_deref()
            .is_some_and(|path| path.starts_with(prefix))
    }) {
        return false;
    }
    if filters.symbol.as_deref().is_some_and(|symbol| {
        !chunk
            .symbol
            .as_deref()
            .is_some_and(|value| value.eq_ignore_ascii_case(symbol))
    }) {
        return false;
    }
    true
}

fn tokenize(value: &str) -> Vec<String> {
    value
        .split(|character: char| !character.is_alphanumeric() && character != '_')
        .filter(|term| !term.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn document_frequencies(chunks: &[EvidenceChunk], terms: &[String]) -> BTreeMap<String, usize> {
    let query_terms: BTreeSet<&str> = terms.iter().map(String::as_str).collect();
    let mut frequencies: BTreeMap<String, usize> =
        terms.iter().cloned().map(|term| (term, 0)).collect();

    for chunk in chunks {
        let present_terms: BTreeSet<String> = tokenize(&chunk.content)
            .into_iter()
            .filter(|token| query_terms.contains(token.as_str()))
            .collect();
        for term in present_terms {
            if let Some(frequency) = frequencies.get_mut(&term) {
                *frequency += 1;
            }
        }
    }
    frequencies
}

fn average_document_length(chunks: &[EvidenceChunk]) -> usize {
    if chunks.is_empty() {
        return 1;
    }
    let total = chunks
        .iter()
        .map(|chunk| tokenize(&chunk.content).len())
        .sum::<usize>();
    (total / chunks.len()).max(1)
}

fn lexical_score(
    chunk: &EvidenceChunk,
    terms: &[String],
    document_frequency: &BTreeMap<String, usize>,
    document_count: usize,
    average_length: usize,
) -> u64 {
    let tokens = tokenize(&chunk.content);
    let document_length = tokens.len().max(1);
    let mut score = 0u64;
    for term in terms {
        let frequency = tokens.iter().filter(|token| *token == term).count() as u64;
        if frequency == 0 {
            continue;
        }
        let frequency_in_corpus = document_frequency.get(term).copied().unwrap_or_default();
        let inverse_frequency = ((document_count.saturating_sub(frequency_in_corpus) + 1) as u64
            * 1_000_000)
            / (frequency_in_corpus as u64 + 1);
        let normalized_frequency = (frequency * 1_000_000)
            / (frequency + 1 + (document_length / average_length.max(1)) as u64);
        score = score
            .saturating_add(inverse_frequency.saturating_mul(normalized_frequency) / 1_000_000);
    }
    score
}

fn estimate_tokens(content: &str) -> usize {
    content.split_whitespace().count().max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knowledge::{EvidenceTrust, KnowledgeSource, KnowledgeSourceKind};

    fn catalog_with_chunks(entries: &[(&str, &str, &str)]) -> KnowledgeCatalog {
        let mut sources = Vec::new();
        let mut chunks = Vec::new();
        for (index, (uri, revision, content)) in entries.iter().enumerate() {
            let source = KnowledgeSource::new(
                KnowledgeSourceKind::RepositoryFile,
                *uri,
                Some((*revision).to_owned()),
                format!("{:064x}", index + 1),
                1,
                2,
                Some("text/plain".to_owned()),
                Some("rust".to_owned()),
                EvidenceTrust::Reviewed,
            )
            .expect("source metadata is valid");
            let chunk = EvidenceChunk::new(
                source.id.clone(),
                0,
                Some("src/lib.rs".to_owned()),
                Some("retrieve".to_owned()),
                None,
                0,
                content.len() as u64,
                Some(1),
                Some(1),
                *content,
            )
            .expect("chunk metadata is valid");
            let mut source = source;
            source.indexing_state = IndexingState::Indexed;
            sources.push(source);
            chunks.push(chunk);
        }
        KnowledgeCatalog::new(sources, chunks).expect("catalog is valid")
    }

    #[test]
    fn returns_citations_with_exact_source_revision_and_spans() {
        let catalog = catalog_with_chunks(&[
            ("repo://org/app", "rev-a", "Rust retrieval implementation"),
            ("repo://org/app", "rev-b", "Rust retrieval implementation"),
        ]);
        let mut query = RetrievalQuery::new("retrieval");
        query.filters.repository_uri = Some("repo://org/app".to_owned());
        query.filters.revision = Some("rev-b".to_owned());

        let response = retrieve(&catalog, &query, None).expect("retrieval succeeds");
        assert_eq!(response.hits.len(), 1);
        assert_eq!(response.hits[0].citation.revision.as_deref(), Some("rev-b"));
        assert_eq!(
            response.hits[0].citation.path.as_deref(),
            Some("src/lib.rs")
        );
        assert_eq!(response.hits[0].citation.byte_start, 0);
        assert_eq!(response.hits[0].citation.line_start, Some(1));
    }

    #[test]
    fn query_term_count_is_bounded() {
        let catalog = KnowledgeCatalog::new(Vec::new(), Vec::new()).expect("empty catalog");
        let text = (0..MAX_QUERY_TERMS + 1)
            .map(|index| format!("term_{index}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(
            retrieve(&catalog, &RetrievalQuery::new(text), None).unwrap_err(),
            RetrievalError::TooManyQueryTerms
        );
    }

    #[test]
    fn repository_language_path_and_symbol_filters_are_applied() {
        let catalog = catalog_with_chunks(&[
            ("repo://org/app", "rev-a", "Rust retrieval implementation"),
        ]);
        let mut query = RetrievalQuery::new("retrieval");
        query.filters.repository_uri = Some("repo://org/app".to_owned());
        query.filters.revision = Some("rev-a".to_owned());
        query.filters.path_prefix = Some("src/".to_owned());
        query.filters.language = Some("rust".to_owned());
        query.filters.symbol = Some("RETRIEVE".to_owned());
        let response = retrieve(&catalog, &query, None).expect("filtered retrieval");
        assert_eq!(response.hits.len(), 1);

        query.filters.language = Some("go".to_owned());
        let response = retrieve(&catalog, &query, None).expect("unmatched language filter");
        assert!(response.hits.is_empty());
    }

    #[test]
    fn empty_indexes_return_no_results() {
        let catalog = KnowledgeCatalog::new(Vec::new(), Vec::new()).expect("empty catalog");
        let response =
            retrieve(&catalog, &RetrievalQuery::new("rust"), None).expect("empty search succeeds");
        assert!(response.hits.is_empty());
        assert_eq!(response.candidates_considered, 0);
    }

    #[test]
    fn stale_and_deleted_sources_are_not_retrieved() {
        let mut catalog =
            catalog_with_chunks(&[("repo://org/app", "rev-a", "Rust retrieval implementation")]);
        catalog.sources[0].lifecycle = SourceLifecycle::Stale;
        catalog.sources[0].indexing_state = IndexingState::Stale;
        let response = retrieve(&catalog, &RetrievalQuery::new("retrieval"), None)
            .expect("stale sources are skipped");
        assert!(response.hits.is_empty());
    }

    #[test]
    fn duplicate_content_is_deduplicated_deterministically() {
        let catalog = catalog_with_chunks(&[
            ("repo://org/a", "rev-a", "shared retrieval content"),
            ("repo://org/b", "rev-b", "shared retrieval content"),
        ]);
        let response = retrieve(&catalog, &RetrievalQuery::new("retrieval"), None)
            .expect("retrieval succeeds");
        assert_eq!(response.hits.len(), 1);
    }

    #[test]
    fn ranking_ties_use_stable_chunk_identity() {
        let catalog = catalog_with_chunks(&[
            ("repo://org/a", "rev-a", "retrieval alpha"),
            ("repo://org/b", "rev-b", "retrieval bravo"),
        ]);
        let query = RetrievalQuery::new("retrieval");
        let first = retrieve(&catalog, &query, None).expect("first search");
        let second = retrieve(&catalog, &query, None).expect("second search");
        assert_eq!(first.hits.len(), 2);
        assert_eq!(
            first
                .hits
                .iter()
                .map(|hit| hit.chunk.id.as_str())
                .collect::<Vec<_>>(),
            second
                .hits
                .iter()
                .map(|hit| hit.chunk.id.as_str())
                .collect::<Vec<_>>()
        );
        assert_eq!(first.hits[0].score, first.hits[1].score);
        assert!(first.hits[0].chunk.id < first.hits[1].chunk.id);
    }

    #[test]
    fn candidate_and_token_budgets_are_reported() {
        let catalog = catalog_with_chunks(&[
            ("repo://org/a", "rev-a", "retrieval one two three"),
            ("repo://org/b", "rev-b", "retrieval four five six"),
        ]);
        let mut query = RetrievalQuery::new("retrieval");
        query.max_candidates = 1;
        query.max_tokens = 1;
        let response = retrieve(&catalog, &query, None).expect("bounded search");
        assert!(response.candidate_budget_exhausted);
        assert!(response.token_budget_exhausted);
        assert!(response.hits.is_empty());
    }

    struct FixedSemantic;

    impl SemanticRetriever for FixedSemantic {
        fn rank(
            &self,
            _query: &str,
            candidates: &[EvidenceChunk],
        ) -> Result<Vec<SemanticMatch>, RetrievalError> {
            Ok(candidates
                .iter()
                .map(|chunk| SemanticMatch {
                    chunk_id: chunk.id.clone(),
                    score_micros: 500_000,
                })
                .collect())
        }
    }

    #[test]
    fn semantic_retrieval_is_optional_and_fuses_with_keyword_scores() {
        let catalog = catalog_with_chunks(&[("repo://org/app", "rev-a", "retrieval from Rust")]);
        let query = RetrievalQuery::new("retrieval");
        let lexical = retrieve(&catalog, &query, None).expect("keyword search");
        let hybrid = retrieve(&catalog, &query, Some(&FixedSemantic)).expect("hybrid search");
        assert_eq!(lexical.hits.len(), 1);
        assert_eq!(hybrid.hits.len(), 1);
        assert_eq!(hybrid.hits[0].semantic_score, 500_000);
        assert!(hybrid.hits[0].score > lexical.hits[0].score);

        let semantic_only = retrieve(
            &catalog,
            &RetrievalQuery::new("unmatched zebra"),
            Some(&FixedSemantic),
        )
        .expect("semantic-only search");
        assert_eq!(semantic_only.hits.len(), 1);
        assert_eq!(semantic_only.hits[0].lexical_score, 0);
        assert_eq!(semantic_only.hits[0].semantic_score, 500_000);
    }

    #[test]
    fn rejects_invalid_filters_and_provider_results() {
        let catalog = catalog_with_chunks(&[("repo://org/app", "rev-a", "retrieval from Rust")]);
        let mut query = RetrievalQuery::new("retrieval");
        query.filters.path_prefix = Some("../src".to_owned());
        assert_eq!(
            retrieve(&catalog, &query, None).unwrap_err(),
            RetrievalError::InvalidFilter
        );

        struct InvalidSemantic;
        impl SemanticRetriever for InvalidSemantic {
            fn rank(
                &self,
                _query: &str,
                _candidates: &[EvidenceChunk],
            ) -> Result<Vec<SemanticMatch>, RetrievalError> {
                Ok(vec![SemanticMatch {
                    chunk_id: "unknown".to_owned(),
                    score_micros: 1,
                }])
            }
        }
        let query = RetrievalQuery::new("retrieval");
        assert_eq!(
            retrieve(&catalog, &query, Some(&InvalidSemantic)).unwrap_err(),
            RetrievalError::InvalidSemanticResult
        );
    }
}
