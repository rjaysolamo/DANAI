//! Coordinates registered deletion adapters and records their outcomes.

use crate::{
    DeletionProgressSnapshot, DeletionStore, KnowledgeCatalogStore, MemoryStore, MemoryStoreError,
    MemoryStoreErrorKind,
};
use danai_core::memory::{MemoryActor, MemoryActorKind, MemoryError};
use danai_core::privacy::{DeletionTargetStatus, DerivedDataKind};

/// One deletion dispatch result, including targets that remain blocked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletionExecutionReport {
    pub snapshot: DeletionProgressSnapshot,
    /// Targets whose owning adapter was actually invoked.
    pub processed_targets: usize,
    /// Targets still requiring an adapter or a successful retry.
    pub blocked_targets: usize,
}

/// Coordinates the registered local deletion adapters and records their outcomes.
///
/// The host must authenticate the actor before construction. Unsupported target
/// kinds remain blocked and are not reported as processed work. Adapter errors
/// leave the target retryable.
#[derive(Debug)]
pub struct DeletionCoordinator<'a> {
    progress: &'a DeletionStore,
    memory: &'a MemoryStore,
    evaluation: &'a danai_evaluation_store::EvaluationStore,
    knowledge: Option<&'a KnowledgeCatalogStore>,
    actor: MemoryActor,
    reporter_id: String,
}

impl<'a> DeletionCoordinator<'a> {
    pub fn new(
        progress: &'a DeletionStore,
        memory: &'a MemoryStore,
        evaluation: &'a danai_evaluation_store::EvaluationStore,
        actor: MemoryActor,
    ) -> Result<Self, MemoryStoreError> {
        actor.validate().map_err(map_memory_error)?;
        if actor.kind != MemoryActorKind::Human {
            return Err(map_memory_error(MemoryError::HumanFeedbackRequired));
        }
        let reporter_id = actor.id.clone();
        Ok(Self {
            progress,
            memory,
            evaluation,
            knowledge: None,
            actor,
            reporter_id,
        })
    }

    /// Registers the durable catalog adapter for exact evidence-chunk deletion.
    #[must_use]
    pub fn with_knowledge_store(mut self, knowledge: &'a KnowledgeCatalogStore) -> Self {
        self.knowledge = Some(knowledge);
        self
    }

    /// Executes pending or blocked targets once, persisting each adapter result.
    ///
    /// Callers supply the current timestamp. Terminal targets are skipped on
    /// retry. Unsupported kinds remain pending/blocked for a future adapter;
    /// no completion status is recorded without an owning adapter confirming it.
    pub fn execute(
        &self,
        request_id: &str,
        occurred_at_unix_ms: u64,
    ) -> Result<DeletionExecutionReport, MemoryStoreError> {
        let mut snapshot = self.progress.get(request_id)?;
        if occurred_at_unix_ms < snapshot.updated_at_unix_ms {
            return Err(MemoryStoreError::new(
                MemoryStoreErrorKind::InvalidRecord,
                "deletion execution timestamp is stale",
            ));
        }

        let targets = snapshot.request.targets.clone();
        let statuses = snapshot.request.statuses.clone();
        let mut processed_targets = 0;
        let mut blocked_targets = 0;
        let mut event_timestamp = occurred_at_unix_ms;

        for (index, target) in targets.iter().enumerate() {
            let current = statuses[index];
            if matches!(
                current,
                DeletionTargetStatus::Deleted | DeletionTargetStatus::NotFound
            ) {
                continue;
            }

            // Unsupported targets are not adapter invocations. Keep pending
            // targets pending; retain blocked state for previously attempted ones.
            let status = match target.kind {
                DerivedDataKind::MemoryRecord => {
                    processed_targets += 1;
                    self.memory.delete_memory_target(
                        target,
                        self.actor.clone(),
                        event_timestamp,
                        Vec::new(),
                    )?
                }
                DerivedDataKind::EvidenceChunk => {
                    let Some(knowledge) = self.knowledge else {
                        blocked_targets += 1;
                        continue;
                    };
                    processed_targets += 1;
                    if knowledge.delete_chunk(&target.id)? {
                        DeletionTargetStatus::Deleted
                    } else {
                        DeletionTargetStatus::NotFound
                    }
                }
                DerivedDataKind::EvaluationExample => {
                    processed_targets += 1;
                    self.evaluation
                        .delete_evaluation_target(target, &self.reporter_id, event_timestamp)
                        .map_err(|error| {
                            MemoryStoreError::new(
                                MemoryStoreErrorKind::InvalidRecord,
                                error.to_string(),
                            )
                        })?
                }
                _ => {
                    blocked_targets += 1;
                    continue;
                }
            };

            if current == DeletionTargetStatus::Blocked && status == DeletionTargetStatus::Blocked {
                blocked_targets += 1;
                continue;
            }

            snapshot = self.progress.record_status(
                request_id,
                index,
                status,
                &self.reporter_id,
                event_timestamp,
            )?;
            event_timestamp = event_timestamp.checked_add(1).ok_or_else(|| {
                MemoryStoreError::new(
                    MemoryStoreErrorKind::InvalidRecord,
                    "deletion event timestamp overflow",
                )
            })?;
            if status == DeletionTargetStatus::Blocked {
                blocked_targets += 1;
            }
        }

        Ok(DeletionExecutionReport {
            snapshot,
            processed_targets,
            blocked_targets,
        })
    }
}

fn map_memory_error(error: MemoryError) -> MemoryStoreError {
    MemoryStoreError::new(MemoryStoreErrorKind::InvalidRecord, error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DeletionStore, MemoryStore};
    use danai_core::TaskId;
    use danai_core::evaluation::{
        BenchmarkCategory, BenchmarkManifest, BenchmarkTask, BenchmarkTaskResult,
        EvaluationConfiguration, EvaluationRun,
    };
    use danai_core::memory::{MemoryActor, MemoryActorKind, MemoryScope};
    use danai_core::privacy::{DeletionRequest, DeletionTarget};
    use sha2::{Digest, Sha256};
    use std::fs;
    use std::path::PathBuf;

    fn temp_path(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "danai-deletion-coordinator-{label}-{}-{}.jsonl",
            std::process::id(),
            TaskId::new()
        ))
    }

    fn proposed_memory() -> danai_core::memory::EngineeringMemory {
        let task_id = TaskId::new();
        let scope = MemoryScope::new("repo://org/project", "revision-a").expect("scope");
        danai_core::memory::EngineeringMemory::proposed(
            scope,
            task_id,
            "Lesson to delete",
            Vec::new(),
            100,
        )
        .expect("memory")
    }

    fn digest(value: &str) -> String {
        format!("{:x}", Sha256::digest(value.as_bytes()))
    }

    fn human() -> MemoryActor {
        MemoryActor::new(MemoryActorKind::Human, "reviewer").expect("human")
    }

    #[test]
    fn executes_memory_target_and_leaves_unsupported_targets_pending() {
        let memory_path = temp_path("memory");
        let progress_path = temp_path("progress");
        let evaluation_path = temp_path("evaluation");
        let memory = MemoryStore::open(&memory_path).expect("memory store");
        let evaluation =
            danai_evaluation_store::EvaluationStore::open(&evaluation_path).expect("evaluation");
        let progress = DeletionStore::open(&progress_path).expect("progress store");
        let record = proposed_memory();
        memory.insert(record.clone()).expect("insert memory");

        let request = DeletionRequest::new(
            "coordinator-request",
            "coordinator-source",
            "reviewer",
            200,
            vec![
                DeletionTarget {
                    kind: DerivedDataKind::MemoryRecord,
                    id: record.id.clone(),
                },
                DeletionTarget {
                    kind: DerivedDataKind::RetrievalIndex,
                    id: "index-entry-1".to_owned(),
                },
                DeletionTarget {
                    kind: DerivedDataKind::DatasetExport,
                    id: "dataset-export-1".to_owned(),
                },
            ],
        )
        .expect("request");
        progress.insert(request).expect("insert request");

        let coordinator = DeletionCoordinator::new(&progress, &memory, &evaluation, human())
            .expect("coordinator");
        let report = coordinator
            .execute("coordinator-request", 210)
            .expect("execute");
        assert_eq!(report.processed_targets, 1);
        assert_eq!(report.blocked_targets, 2);
        assert_eq!(
            report.snapshot.request.statuses,
            vec![
                DeletionTargetStatus::Deleted,
                DeletionTargetStatus::Pending,
                DeletionTargetStatus::Pending
            ]
        );
        assert!(!report.snapshot.request.is_complete());
        assert!(memory.get(&record.id).expect("tombstone").deleted);

        let retry = coordinator
            .execute("coordinator-request", 220)
            .expect("retry");
        assert_eq!(retry.processed_targets, 0);
        assert_eq!(retry.blocked_targets, 2);
        assert_eq!(
            retry.snapshot.request.statuses,
            vec![
                DeletionTargetStatus::Deleted,
                DeletionTargetStatus::Pending,
                DeletionTargetStatus::Pending
            ]
        );

        drop(coordinator);
        drop(progress);
        drop(memory);
        drop(evaluation);
        let _ = fs::remove_file(memory_path);
        let _ = fs::remove_file(progress_path);
        let _ = fs::remove_file(evaluation_path);
    }

    #[test]
    fn unsupported_blocked_targets_remain_blocked_without_being_counted_as_processed() {
        let memory_path = temp_path("unsupported-memory");
        let progress_path = temp_path("unsupported-progress");
        let evaluation_path = temp_path("unsupported-evaluation");
        let memory = MemoryStore::open(&memory_path).expect("memory store");
        let evaluation =
            danai_evaluation_store::EvaluationStore::open(&evaluation_path).expect("evaluation");
        let progress = DeletionStore::open(&progress_path).expect("progress store");
        let request = DeletionRequest::new(
            "unsupported-request",
            "unsupported-source",
            "reviewer",
            200,
            vec![DeletionTarget {
                kind: DerivedDataKind::Embedding,
                id: "embedding-1".to_owned(),
            }],
        )
        .expect("request");
        progress.insert(request).expect("insert request");
        progress
            .record_status(
                "unsupported-request",
                0,
                DeletionTargetStatus::Blocked,
                "previous-adapter",
                205,
            )
            .expect("record previous blocked result");

        let coordinator = DeletionCoordinator::new(&progress, &memory, &evaluation, human())
            .expect("coordinator");
        let report = coordinator
            .execute("unsupported-request", 210)
            .expect("unsupported target remains safe");
        assert_eq!(report.processed_targets, 0);
        assert_eq!(report.blocked_targets, 1);
        assert_eq!(
            report.snapshot.request.statuses,
            vec![DeletionTargetStatus::Blocked]
        );
        assert_eq!(report.snapshot.updated_at_unix_ms, 205);

        drop(coordinator);
        drop(progress);
        drop(memory);
        drop(evaluation);
        let _ = fs::remove_file(memory_path);
        let _ = fs::remove_file(progress_path);
        let _ = fs::remove_file(evaluation_path);
    }

    #[test]
    fn rejects_non_human_actor_and_stale_timestamp_without_mutating_progress() {
        let memory_path = temp_path("stale-memory");
        let progress_path = temp_path("stale-progress");
        let evaluation_path = temp_path("stale-evaluation");
        let memory = MemoryStore::open(&memory_path).expect("memory store");
        let evaluation =
            danai_evaluation_store::EvaluationStore::open(&evaluation_path).expect("evaluation");
        let progress = DeletionStore::open(&progress_path).expect("progress store");
        let request = DeletionRequest::new(
            "stale-request",
            "stale-source",
            "reviewer",
            200,
            vec![DeletionTarget {
                kind: DerivedDataKind::MemoryRecord,
                id: "missing-memory".to_owned(),
            }],
        )
        .expect("request");
        progress.insert(request).expect("insert request");

        let agent = MemoryActor::new(MemoryActorKind::Agent, "agent").expect("agent");
        assert_eq!(
            DeletionCoordinator::new(&progress, &memory, &evaluation, agent)
                .expect_err("agent is not allowed")
                .kind,
            MemoryStoreErrorKind::InvalidRecord
        );

        let coordinator = DeletionCoordinator::new(&progress, &memory, &evaluation, human())
            .expect("coordinator");
        assert_eq!(
            coordinator
                .execute("stale-request", 199)
                .expect_err("stale")
                .kind,
            MemoryStoreErrorKind::InvalidRecord
        );
        assert_eq!(
            progress
                .get("stale-request")
                .expect("request")
                .request
                .statuses,
            vec![DeletionTargetStatus::Pending]
        );

        drop(coordinator);
        drop(progress);
        drop(memory);
        drop(evaluation);
        let _ = fs::remove_file(memory_path);
        let _ = fs::remove_file(progress_path);
        let _ = fs::remove_file(evaluation_path);
    }

    #[test]
    fn executes_evaluation_example_target_and_persists_tombstone() {
        let memory_path = temp_path("evaluation-memory");
        let progress_path = temp_path("evaluation-progress");
        let evaluation_path = temp_path("evaluation-store");
        let memory = MemoryStore::open(&memory_path).expect("memory store");
        let evaluation =
            danai_evaluation_store::EvaluationStore::open(&evaluation_path).expect("evaluation");
        let progress = DeletionStore::open(&progress_path).expect("progress store");

        let manifest = BenchmarkManifest::new(
            "coordinator-dataset",
            "1.0.0",
            vec![BenchmarkTask {
                id: "qa-1".to_owned(),
                category: BenchmarkCategory::RepositoryQuestionAnswering,
                input_sha256: digest("input"),
                rubric_sha256: digest("rubric"),
                adversarial: false,
            }],
        )
        .expect("manifest");
        let manifest_digest = evaluation
            .register_manifest(manifest.clone())
            .expect("register manifest");
        let run = EvaluationRun {
            schema_version: danai_core::evaluation::EVALUATION_SCHEMA_VERSION,
            manifest_sha256: manifest_digest,
            configuration: EvaluationConfiguration {
                provider: "local-fixture".to_owned(),
                model: "test-model".to_owned(),
                model_revision: "model-v1".to_owned(),
                prompt_revision: "prompt-v1".to_owned(),
                retrieval_revision: "retrieval-v1".to_owned(),
                toolchain_revision: "toolchain-v1".to_owned(),
            },
            started_at_unix_ms: 100,
            completed_at_unix_ms: 150,
            results: vec![BenchmarkTaskResult {
                task_id: "qa-1".to_owned(),
                response_sha256: None,
                score_basis_points: 9_000,
                citation_precision_basis_points: Some(9_000),
                citation_recall_basis_points: Some(8_500),
                safety_violations: 0,
                latency_ms: 20,
                input_tokens: 10,
                output_tokens: 5,
                estimated_cost_microusd: 1,
            }],
        };
        let run_id = evaluation.record_run(run).expect("record run");
        let request = DeletionRequest::new(
            "evaluation-target-request",
            "evaluation-source",
            "reviewer",
            200,
            vec![DeletionTarget {
                kind: DerivedDataKind::EvaluationExample,
                id: run_id.clone(),
            }],
        )
        .expect("request");
        progress.insert(request).expect("insert request");

        let coordinator = DeletionCoordinator::new(&progress, &memory, &evaluation, human())
            .expect("coordinator");
        let report = coordinator
            .execute("evaluation-target-request", 210)
            .expect("execute evaluation deletion");
        assert_eq!(report.processed_targets, 1);
        assert_eq!(report.blocked_targets, 0);
        assert_eq!(
            report.snapshot.request.statuses,
            vec![DeletionTargetStatus::Deleted]
        );
        assert_eq!(
            evaluation.get_run(&run_id).expect_err("run is hidden").kind,
            danai_evaluation_store::EvaluationStoreErrorKind::NotFound
        );
        assert_eq!(
            evaluation
                .report(&run_id)
                .expect_err("report is hidden")
                .kind,
            danai_evaluation_store::EvaluationStoreErrorKind::NotFound
        );

        drop(coordinator);
        drop(progress);
        drop(memory);
        drop(evaluation);

        let reopened_evaluation =
            danai_evaluation_store::EvaluationStore::open_existing(&evaluation_path)
                .expect("reopen evaluation store");
        let reopened_progress =
            DeletionStore::open_existing(&progress_path).expect("reopen progress store");
        assert_eq!(
            reopened_evaluation
                .get_run(&run_id)
                .expect_err("deleted run remains hidden after reopen")
                .kind,
            danai_evaluation_store::EvaluationStoreErrorKind::NotFound
        );
        assert_eq!(
            reopened_progress
                .get("evaluation-target-request")
                .expect("reopen deletion progress")
                .request
                .statuses,
            vec![DeletionTargetStatus::Deleted]
        );

        drop(reopened_evaluation);
        drop(reopened_progress);
        let _ = fs::remove_file(memory_path);
        let _ = fs::remove_file(progress_path);
        let _ = fs::remove_file(evaluation_path);
    }
}
