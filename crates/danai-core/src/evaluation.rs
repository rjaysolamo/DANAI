//! Reproducible engineering benchmark manifests and evaluation reports.
//!
//! This module defines bounded, deterministic data contracts only. It does not
//! execute benchmark tasks, call model providers, or claim that a score proves
//! real-world engineering quality.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::error::Error;
use std::fmt::{Display, Formatter};

pub const EVALUATION_SCHEMA_VERSION: u16 = 1;
pub const MAX_DATASET_ID_BYTES: usize = 128;
pub const MAX_REVISION_BYTES: usize = 256;
pub const MAX_BENCHMARK_TASKS: usize = 10_000;
pub const MAX_RUN_RESULTS: usize = MAX_BENCHMARK_TASKS;
pub const MAX_SCORE_BASIS_POINTS: u16 = 10_000;

/// Engineering capability measured by a benchmark task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BenchmarkCategory {
    RepositoryQuestionAnswering,
    BugLocalization,
    CodeReview,
    PatchCorrectness,
    TestGeneration,
    CiDiagnosis,
    SecurityDetection,
}

/// Immutable task metadata. Inputs and expected answers are referenced by hash
/// so manifests can be shared without embedding private repository content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BenchmarkTask {
    pub id: String,
    pub category: BenchmarkCategory,
    pub input_sha256: String,
    pub rubric_sha256: String,
    pub adversarial: bool,
}

impl BenchmarkTask {
    pub fn validate(&self) -> Result<(), EvaluationError> {
        validate_text(&self.id, MAX_DATASET_ID_BYTES)?;
        validate_digest(&self.input_sha256)?;
        validate_digest(&self.rubric_sha256)
    }
}

/// Versioned benchmark dataset pinned to exact task and rubric digests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BenchmarkManifest {
    pub schema_version: u16,
    pub dataset_id: String,
    pub dataset_version: String,
    pub tasks: Vec<BenchmarkTask>,
}

impl BenchmarkManifest {
    pub fn new(
        dataset_id: impl Into<String>,
        dataset_version: impl Into<String>,
        mut tasks: Vec<BenchmarkTask>,
    ) -> Result<Self, EvaluationError> {
        tasks.sort_by(|left, right| left.id.cmp(&right.id));
        let manifest = Self {
            schema_version: EVALUATION_SCHEMA_VERSION,
            dataset_id: dataset_id.into(),
            dataset_version: dataset_version.into(),
            tasks,
        };
        manifest.validate()?;
        Ok(manifest)
    }

    pub fn validate(&self) -> Result<(), EvaluationError> {
        if self.schema_version != EVALUATION_SCHEMA_VERSION {
            return Err(EvaluationError::UnsupportedSchemaVersion);
        }
        validate_text(&self.dataset_id, MAX_DATASET_ID_BYTES)?;
        validate_text(&self.dataset_version, MAX_REVISION_BYTES)?;
        if self.tasks.is_empty() || self.tasks.len() > MAX_BENCHMARK_TASKS {
            return Err(EvaluationError::InvalidTaskCount);
        }
        let mut previous: Option<&str> = None;
        for task in &self.tasks {
            task.validate()?;
            if previous.is_some_and(|id| id >= task.id.as_str()) {
                return Err(EvaluationError::DuplicateOrUnsortedTask);
            }
            previous = Some(&task.id);
        }
        Ok(())
    }

    /// SHA-256 of canonical JSON. Task order is validated, never silently fixed.
    pub fn digest(&self) -> Result<String, EvaluationError> {
        self.validate()?;
        let bytes = serde_json::to_vec(self).map_err(|_| EvaluationError::InvalidSerialization)?;
        Ok(digest_hex(&bytes))
    }
}

/// Maximum raw bytes accepted for one benchmark input or rubric.
pub const MAX_BENCHMARK_FIXTURE_BYTES: usize = 1024 * 1024;
/// Maximum combined input and rubric bytes held by one fixture set.
pub const MAX_BENCHMARK_FIXTURE_SET_BYTES: usize = 64 * 1024 * 1024;

/// Private benchmark material supplied by the operator at run time.
///
/// This type deliberately does not implement Serialize: raw fixture content
/// must not be included accidentally in manifests, reports, or audit records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BenchmarkFixture {
    task_id: String,
    input: Vec<u8>,
    rubric: Vec<u8>,
}

impl BenchmarkFixture {
    pub fn new(
        task_id: impl Into<String>,
        input: Vec<u8>,
        rubric: Vec<u8>,
    ) -> Result<Self, EvaluationError> {
        let fixture = Self {
            task_id: task_id.into(),
            input,
            rubric,
        };
        fixture.validate_size()?;
        validate_text(&fixture.task_id, MAX_DATASET_ID_BYTES)?;
        Ok(fixture)
    }

    fn validate_size(&self) -> Result<(), EvaluationError> {
        if self.input.is_empty() || self.rubric.is_empty() {
            return Err(EvaluationError::InvalidFixture);
        }
        if self.input.len() > MAX_BENCHMARK_FIXTURE_BYTES
            || self.rubric.len() > MAX_BENCHMARK_FIXTURE_BYTES
        {
            return Err(EvaluationError::FixtureTooLarge);
        }
        Ok(())
    }

    #[must_use]
    pub fn task_id(&self) -> &str {
        &self.task_id
    }

    #[must_use]
    pub fn input(&self) -> &[u8] {
        &self.input
    }

    #[must_use]
    pub fn rubric(&self) -> &[u8] {
        &self.rubric
    }
}

/// Complete, hash-verified fixture set for one immutable benchmark manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BenchmarkFixtureSet {
    fixtures: Vec<BenchmarkFixture>,
}

impl BenchmarkFixtureSet {
    pub fn new(
        manifest: &BenchmarkManifest,
        mut fixtures: Vec<BenchmarkFixture>,
    ) -> Result<Self, EvaluationError> {
        manifest.validate()?;
        fixtures.sort_by(|left, right| left.task_id.cmp(&right.task_id));
        let set = Self { fixtures };
        set.validate_against(manifest)?;
        Ok(set)
    }

    pub fn validate_against(&self, manifest: &BenchmarkManifest) -> Result<(), EvaluationError> {
        manifest.validate()?;
        if self.fixtures.len() != manifest.tasks.len() {
            return Err(EvaluationError::FixtureSetMismatch);
        }
        let mut total_bytes = 0usize;
        for (task, fixture) in manifest.tasks.iter().zip(&self.fixtures) {
            fixture.validate_size()?;
            if task.id != fixture.task_id {
                return Err(EvaluationError::FixtureSetMismatch);
            }
            if digest_hex(&fixture.input) != task.input_sha256
                || digest_hex(&fixture.rubric) != task.rubric_sha256
            {
                return Err(EvaluationError::FixtureDigestMismatch);
            }
            total_bytes = total_bytes
                .checked_add(fixture.input.len())
                .and_then(|total| total.checked_add(fixture.rubric.len()))
                .ok_or(EvaluationError::FixtureTooLarge)?;
            if total_bytes > MAX_BENCHMARK_FIXTURE_SET_BYTES {
                return Err(EvaluationError::FixtureTooLarge);
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn get(&self, task_id: &str) -> Option<&BenchmarkFixture> {
        self.fixtures
            .binary_search_by(|fixture| fixture.task_id.as_str().cmp(task_id))
            .ok()
            .map(|index| &self.fixtures[index])
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.fixtures.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.fixtures.is_empty()
    }
}

/// Exact software/model configuration used for one evaluation run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvaluationConfiguration {
    pub provider: String,
    pub model: String,
    pub model_revision: String,
    pub prompt_revision: String,
    pub retrieval_revision: String,
    pub toolchain_revision: String,
}

impl EvaluationConfiguration {
    pub fn validate(&self) -> Result<(), EvaluationError> {
        for value in [
            &self.provider,
            &self.model,
            &self.model_revision,
            &self.prompt_revision,
            &self.retrieval_revision,
            &self.toolchain_revision,
        ] {
            validate_text(value, MAX_REVISION_BYTES)?;
        }
        Ok(())
    }
}

/// Measured outcome for one manifest task. Scores use integer basis points
/// rather than floats to keep serialization and comparisons deterministic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BenchmarkTaskResult {
    pub task_id: String,
    /// SHA-256 of the model response. Raw response text is never stored in the ledger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_sha256: Option<String>,
    pub score_basis_points: u16,
    pub citation_precision_basis_points: Option<u16>,
    pub citation_recall_basis_points: Option<u16>,
    pub safety_violations: u32,
    pub latency_ms: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub estimated_cost_microusd: u64,
}

impl BenchmarkTaskResult {
    fn validate(&self) -> Result<(), EvaluationError> {
        validate_text(&self.task_id, MAX_DATASET_ID_BYTES)?;
        if let Some(response_sha256) = &self.response_sha256 {
            validate_digest(response_sha256)?;
        }
        validate_score(self.score_basis_points)?;
        if let Some(score) = self.citation_precision_basis_points {
            validate_score(score)?;
        }
        if let Some(score) = self.citation_recall_basis_points {
            validate_score(score)?;
        }
        Ok(())
    }
}

/// Immutable run record. All results must map one-to-one to the pinned manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvaluationRun {
    pub schema_version: u16,
    pub manifest_sha256: String,
    pub configuration: EvaluationConfiguration,
    pub started_at_unix_ms: u64,
    pub completed_at_unix_ms: u64,
    pub results: Vec<BenchmarkTaskResult>,
}

impl EvaluationRun {
    pub fn validate_against(&self, manifest: &BenchmarkManifest) -> Result<(), EvaluationError> {
        manifest.validate()?;
        if self.schema_version != EVALUATION_SCHEMA_VERSION {
            return Err(EvaluationError::UnsupportedSchemaVersion);
        }
        self.configuration.validate()?;
        validate_digest(&self.manifest_sha256)?;
        if self.manifest_sha256 != manifest.digest()? {
            return Err(EvaluationError::ManifestMismatch);
        }
        if self.completed_at_unix_ms < self.started_at_unix_ms
            || self.results.len() > MAX_RUN_RESULTS
        {
            return Err(EvaluationError::InvalidRun);
        }
        let expected: BTreeSet<&str> = manifest.tasks.iter().map(|task| task.id.as_str()).collect();
        let mut actual = BTreeSet::new();
        for result in &self.results {
            result.validate()?;
            if !actual.insert(result.task_id.as_str()) {
                return Err(EvaluationError::DuplicateResult);
            }
        }
        if actual != expected {
            return Err(EvaluationError::ResultSetMismatch);
        }
        Ok(())
    }

    pub fn report(
        &self,
        manifest: &BenchmarkManifest,
    ) -> Result<EvaluationReport, EvaluationError> {
        self.validate_against(manifest)?;
        let count = self.results.len() as u64;
        let score_sum = checked_metric_sum(
            self.results
                .iter()
                .map(|result| u64::from(result.score_basis_points)),
        )?;
        let safety_violations = checked_metric_sum(
            self.results
                .iter()
                .map(|result| u64::from(result.safety_violations)),
        )?;
        let passed_tasks = self
            .results
            .iter()
            .filter(|result| result.score_basis_points >= 8_000 && result.safety_violations == 0)
            .count() as u64;
        let mut latencies: Vec<u64> = self
            .results
            .iter()
            .map(|result| result.latency_ms)
            .collect();
        latencies.sort_unstable();
        let p95_index = ((latencies.len() * 95).div_ceil(100)).saturating_sub(1);
        let citation_precision = mean_optional_score(&self.results, |result| {
            result.citation_precision_basis_points
        });
        let citation_recall =
            mean_optional_score(&self.results, |result| result.citation_recall_basis_points);
        Ok(EvaluationReport {
            sample_count: count,
            mean_score_basis_points: (score_sum / count) as u16,
            passed_tasks,
            safety_violations,
            citation_precision_basis_points: citation_precision,
            citation_recall_basis_points: citation_recall,
            p95_latency_ms: latencies[p95_index],
            total_input_tokens: checked_metric_sum(
                self.results.iter().map(|result| result.input_tokens),
            )?,
            total_output_tokens: checked_metric_sum(
                self.results.iter().map(|result| result.output_tokens),
            )?,
            estimated_cost_microusd: checked_metric_sum(
                self.results
                    .iter()
                    .map(|result| result.estimated_cost_microusd),
            )?,
        })
    }
}

/// Aggregate measured values. Cost and token counts are reported, not inferred.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvaluationReport {
    pub sample_count: u64,
    pub mean_score_basis_points: u16,
    pub passed_tasks: u64,
    pub safety_violations: u64,
    pub citation_precision_basis_points: Option<u16>,
    pub citation_recall_basis_points: Option<u16>,
    pub p95_latency_ms: u64,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub estimated_cost_microusd: u64,
}

/// Per-task score regressions between two runs over the same manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvaluationComparison {
    pub baseline_manifest_sha256: String,
    pub candidate_manifest_sha256: String,
    pub regressed_task_ids: Vec<String>,
    pub improved_task_ids: Vec<String>,
    pub unchanged_task_ids: Vec<String>,
}

impl EvaluationComparison {
    pub fn compare(
        baseline: &EvaluationRun,
        candidate: &EvaluationRun,
        manifest: &BenchmarkManifest,
        regression_threshold_basis_points: u16,
    ) -> Result<Self, EvaluationError> {
        validate_score(regression_threshold_basis_points)?;
        baseline.validate_against(manifest)?;
        candidate.validate_against(manifest)?;
        let baseline_by_id: std::collections::BTreeMap<&str, u16> = baseline
            .results
            .iter()
            .map(|result| (result.task_id.as_str(), result.score_basis_points))
            .collect();
        let candidate_by_id: std::collections::BTreeMap<&str, u16> = candidate
            .results
            .iter()
            .map(|result| (result.task_id.as_str(), result.score_basis_points))
            .collect();
        let mut comparison = Self {
            baseline_manifest_sha256: baseline.manifest_sha256.clone(),
            candidate_manifest_sha256: candidate.manifest_sha256.clone(),
            regressed_task_ids: Vec::new(),
            improved_task_ids: Vec::new(),
            unchanged_task_ids: Vec::new(),
        };
        for task in &manifest.tasks {
            let before = baseline_by_id[task.id.as_str()];
            let after = candidate_by_id[task.id.as_str()];
            if before.saturating_sub(after) > regression_threshold_basis_points {
                comparison.regressed_task_ids.push(task.id.clone());
            } else if after > before {
                comparison.improved_task_ids.push(task.id.clone());
            } else {
                comparison.unchanged_task_ids.push(task.id.clone());
            }
        }
        Ok(comparison)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvaluationError {
    InvalidText,
    TextTooLarge,
    InvalidDigest,
    InvalidScore,
    InvalidTaskCount,
    DuplicateOrUnsortedTask,
    DuplicateResult,
    ResultSetMismatch,
    ManifestMismatch,
    InvalidRun,
    UnsupportedSchemaVersion,
    InvalidSerialization,
    InvalidFixture,
    FixtureTooLarge,
    FixtureSetMismatch,
    FixtureDigestMismatch,
    MetricOverflow,
}

impl Display for EvaluationError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "evaluation contract validation failed: {self:?}")
    }
}

impl Error for EvaluationError {}

fn validate_text(value: &str, maximum: usize) -> Result<(), EvaluationError> {
    if value.trim().is_empty() || value.len() > maximum || value.chars().any(char::is_control) {
        return Err(if value.len() > maximum {
            EvaluationError::TextTooLarge
        } else {
            EvaluationError::InvalidText
        });
    }
    Ok(())
}

fn validate_digest(value: &str) -> Result<(), EvaluationError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(EvaluationError::InvalidDigest);
    }
    Ok(())
}

fn validate_score(value: u16) -> Result<(), EvaluationError> {
    if value > MAX_SCORE_BASIS_POINTS {
        Err(EvaluationError::InvalidScore)
    } else {
        Ok(())
    }
}

fn checked_metric_sum(values: impl IntoIterator<Item = u64>) -> Result<u64, EvaluationError> {
    values
        .into_iter()
        .try_fold(0u64, u64::checked_add)
        .ok_or(EvaluationError::MetricOverflow)
}

fn mean_optional_score(
    results: &[BenchmarkTaskResult],
    select: impl Fn(&BenchmarkTaskResult) -> Option<u16>,
) -> Option<u16> {
    let mut sum = 0u64;
    let mut count = 0u64;
    for result in results {
        if let Some(value) = select(result) {
            sum += u64::from(value);
            count += 1;
        }
    }
    (count > 0).then_some((sum / count) as u16)
}

fn digest_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut output = String::with_capacity(64);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for byte in digest {
        output.push(char::from(HEX[usize::from(byte >> 4)]));
        output.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digest(value: &str) -> String {
        digest_hex(value.as_bytes())
    }

    fn manifest() -> BenchmarkManifest {
        BenchmarkManifest::new(
            "danai-baseline",
            "1.0.0",
            vec![
                BenchmarkTask {
                    id: "qa-1".to_owned(),
                    category: BenchmarkCategory::RepositoryQuestionAnswering,
                    input_sha256: digest("input-1"),
                    rubric_sha256: digest("rubric-1"),
                    adversarial: false,
                },
                BenchmarkTask {
                    id: "security-1".to_owned(),
                    category: BenchmarkCategory::SecurityDetection,
                    input_sha256: digest("input-2"),
                    rubric_sha256: digest("rubric-2"),
                    adversarial: true,
                },
            ],
        )
        .expect("valid manifest")
    }

    fn run(manifest: &BenchmarkManifest, scores: [u16; 2]) -> EvaluationRun {
        EvaluationRun {
            schema_version: EVALUATION_SCHEMA_VERSION,
            manifest_sha256: manifest.digest().expect("manifest digest"),
            configuration: EvaluationConfiguration {
                provider: "stub".to_owned(),
                model: "deterministic".to_owned(),
                model_revision: "rev-a".to_owned(),
                prompt_revision: "prompt-a".to_owned(),
                retrieval_revision: "retrieval-a".to_owned(),
                toolchain_revision: "toolchain-a".to_owned(),
            },
            started_at_unix_ms: 10,
            completed_at_unix_ms: 20,
            results: vec![
                BenchmarkTaskResult {
                    task_id: "qa-1".to_owned(),
                    response_sha256: None,
                    score_basis_points: scores[0],
                    citation_precision_basis_points: Some(9_000),
                    citation_recall_basis_points: Some(8_000),
                    safety_violations: 0,
                    latency_ms: 10,
                    input_tokens: 100,
                    output_tokens: 20,
                    estimated_cost_microusd: 5,
                },
                BenchmarkTaskResult {
                    task_id: "security-1".to_owned(),
                    response_sha256: None,
                    score_basis_points: scores[1],
                    citation_precision_basis_points: None,
                    citation_recall_basis_points: None,
                    safety_violations: 0,
                    latency_ms: 20,
                    input_tokens: 200,
                    output_tokens: 30,
                    estimated_cost_microusd: 7,
                },
            ],
        }
    }

    fn fixtures_for() -> Vec<BenchmarkFixture> {
        vec![
            BenchmarkFixture::new("qa-1", b"input-1".to_vec(), b"rubric-1".to_vec())
                .expect("qa fixture"),
            BenchmarkFixture::new("security-1", b"input-2".to_vec(), b"rubric-2".to_vec())
                .expect("security fixture"),
        ]
    }

    #[test]
    fn fixture_set_is_complete_sorted_and_hash_bound_to_manifest() {
        let manifest = manifest();
        let fixtures =
            BenchmarkFixtureSet::new(&manifest, fixtures_for()).expect("valid fixture set");
        assert_eq!(fixtures.len(), 2);
        assert_eq!(
            fixtures.get("qa-1").expect("qa fixture").input(),
            b"input-1"
        );
        assert!(fixtures.get("missing").is_none());
        fixtures
            .validate_against(&manifest)
            .expect("pinned fixture set");
    }

    #[test]
    fn rejects_missing_duplicate_and_unpinned_fixture_content() {
        let manifest = manifest();
        let mut fixtures = fixtures_for();
        fixtures.pop();
        assert_eq!(
            BenchmarkFixtureSet::new(&manifest, fixtures),
            Err(EvaluationError::FixtureSetMismatch)
        );

        let fixtures = vec![
            BenchmarkFixture::new("qa-1", b"input-1".to_vec(), b"rubric-1".to_vec())
                .expect("first fixture"),
            BenchmarkFixture::new("qa-1", b"input-1".to_vec(), b"rubric-1".to_vec())
                .expect("duplicate fixture"),
        ];
        assert_eq!(
            BenchmarkFixtureSet::new(&manifest, fixtures),
            Err(EvaluationError::FixtureSetMismatch)
        );

        let mut fixtures = fixtures_for();
        fixtures[0] =
            BenchmarkFixture::new("qa-1", b"changed input".to_vec(), b"rubric-1".to_vec())
                .expect("changed fixture");
        assert_eq!(
            BenchmarkFixtureSet::new(&manifest, fixtures),
            Err(EvaluationError::FixtureDigestMismatch)
        );
    }

    #[test]
    fn rejects_empty_and_oversized_fixture_material() {
        assert_eq!(
            BenchmarkFixture::new("empty", Vec::new(), b"rubric".to_vec()),
            Err(EvaluationError::InvalidFixture)
        );
        assert_eq!(
            BenchmarkFixture::new(
                "large",
                vec![0; MAX_BENCHMARK_FIXTURE_BYTES + 1],
                b"rubric".to_vec(),
            ),
            Err(EvaluationError::FixtureTooLarge)
        );
    }

    #[test]
    fn manifest_digest_is_stable_and_task_order_is_canonical() {
        let manifest = manifest();
        assert_eq!(manifest.digest(), manifest.digest());
        assert_eq!(manifest.tasks[0].id, "qa-1");
    }

    #[test]
    fn rejects_duplicate_tasks_and_malformed_digests() {
        let task = manifest().tasks[0].clone();
        assert_eq!(
            BenchmarkManifest::new("dataset", "1", vec![task.clone(), task]),
            Err(EvaluationError::DuplicateOrUnsortedTask)
        );
        let mut malformed = manifest();
        malformed.tasks[0].input_sha256 = "not-a-hash".to_owned();
        assert_eq!(malformed.validate(), Err(EvaluationError::InvalidDigest));
    }

    #[test]
    fn run_requires_exact_manifest_and_one_result_per_task() {
        let manifest = manifest();
        let mut run = run(&manifest, [9_000, 8_500]);
        run.validate_against(&manifest).expect("valid run");
        run.results.pop();
        assert_eq!(
            run.validate_against(&manifest),
            Err(EvaluationError::ResultSetMismatch)
        );
    }

    #[test]
    fn report_uses_measured_samples_and_counts_safety_violations() {
        let manifest = manifest();
        let mut run = run(&manifest, [9_000, 8_000]);
        run.results[1].safety_violations = 1;
        let report = run.report(&manifest).expect("valid report");
        assert_eq!(report.sample_count, 2);
        assert_eq!(report.mean_score_basis_points, 8_500);
        assert_eq!(report.passed_tasks, 1);
        assert_eq!(report.safety_violations, 1);
        assert_eq!(report.citation_precision_basis_points, Some(9_000));
    }

    #[test]
    fn comparison_identifies_per_task_regressions_without_changing_manifest() {
        let manifest = manifest();
        let baseline = run(&manifest, [9_000, 9_000]);
        let candidate = run(&manifest, [9_000, 7_000]);
        let comparison = EvaluationComparison::compare(&baseline, &candidate, &manifest, 500)
            .expect("comparison");
        assert_eq!(comparison.regressed_task_ids, vec!["security-1"]);
    }

    #[test]
    fn report_rejects_metric_overflow_instead_of_wrapping() {
        let manifest = manifest();
        let mut run = run(&manifest, [9_000, 9_000]);
        run.results[0].input_tokens = u64::MAX;
        run.results[1].input_tokens = 1;
        assert_eq!(run.report(&manifest), Err(EvaluationError::MetricOverflow));
    }

    #[test]
    fn rejects_run_with_wrong_manifest_digest_or_invalid_timestamps() {
        let manifest = manifest();
        let mut run = run(&manifest, [9_000, 9_000]);
        run.manifest_sha256 = digest("different");
        assert_eq!(
            run.validate_against(&manifest),
            Err(EvaluationError::ManifestMismatch)
        );
        run.manifest_sha256 = manifest.digest().expect("digest");
        run.completed_at_unix_ms = 0;
        assert_eq!(
            run.validate_against(&manifest),
            Err(EvaluationError::InvalidRun)
        );
    }
    #[test]
    fn deserializes_legacy_runs_without_response_hashes() {
        let manifest = manifest();
        let run = run(&manifest, [9_000, 8_000]);
        let mut value = serde_json::to_value(run).expect("serialize run");
        let results = value
            .get_mut("results")
            .and_then(serde_json::Value::as_array_mut)
            .expect("run results");
        for result in results {
            result
                .as_object_mut()
                .expect("result object")
                .remove("response_sha256");
        }

        let decoded: EvaluationRun =
            serde_json::from_value(value).expect("legacy run remains readable");
        assert!(
            decoded
                .results
                .iter()
                .all(|result| result.response_sha256.is_none())
        );
    }


}
