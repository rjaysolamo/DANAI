//! Coordinates registered deletion adapters and records their outcomes.

use crate::{
    DeletionProgressSnapshot, DeletionStore, MemoryStore, MemoryStoreError, MemoryStoreErrorKind,
};
use danai_core::memory::{MemoryActor, MemoryActorKind, MemoryError};
use danai_core::privacy::{DeletionTargetStatus, DerivedDataKind};

/// One deletion dispatch result, including targets that remain blocked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletionExecutionReport {
    pub snapshot: DeletionProgressSnapshot,
    pub processed_targets: usize,
    pub blocked_targets: usize,
}

/// Coordinates the registered local deletion adapters and records their outcomes.
///
/// The host must authenticate the actor before construction. Unsupported target
/// kinds remain blocked, and adapter errors leave the target retryable.
#[derive(Debug)]
pub struct DeletionCoordinator<'a> {
    progress: &'a DeletionStore,
    memory: &'a MemoryStore,
    evaluation: &'a danai_evaluation_store::EvaluationStore,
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
            actor,
            reporter_id,
        })
    }

    /// Executes pending or blocked targets once, persisting each adapter result.
    ///
    /// Callers supply the current timestamp. Terminal targets are skipped on
    /// retry. Unsupported kinds remain blocked instead of claiming completion.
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

        // Clone the immutable target list before updating snapshots to avoid
        // borrowing the snapshot across a replacement of its current state.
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

            let status = match target.kind {
                DerivedDataKind::MemoryRecord => self.memory.delete_memory_target(
                    target,
                    self.actor.clone(),
                    event_timestamp,
                    Vec::new(),
                )?,
                DerivedDataKind::EvaluationExample => self
                    .evaluation
                    .delete_evaluation_target(target, &self.reporter_id, event_timestamp)
                    .map_err(|error| {
                        MemoryStoreError::new(
                            MemoryStoreErrorKind::InvalidRecord,
                            error.to_string(),
                        )
                    })?,
                _ => DeletionTargetStatus::Blocked,
            };

            processed_targets += 1;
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
    use danai_core::memory::{MemoryActor, MemoryActorKind, MemoryScope};
    use danai_core::privacy::{DeletionRequest, DeletionTarget};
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

    fn human() -> MemoryActor {
        MemoryActor::new(MemoryActorKind::Human, "reviewer").expect("human")
    }

    #[test]
    fn executes_memory_target_and_blocks_unregistered_target_kinds() {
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
            ],
        )
        .expect("request");
        progress.insert(request).expect("insert request");

        let coordinator = DeletionCoordinator::new(&progress, &memory, &evaluation, human())
            .expect("coordinator");
        let report = coordinator
            .execute("coordinator-request", 210)
            .expect("execute");
        assert_eq!(report.processed_targets, 2);
        assert_eq!(report.blocked_targets, 1);
        assert_eq!(
            report.snapshot.request.statuses,
            vec![DeletionTargetStatus::Deleted, DeletionTargetStatus::Blocked]
        );
        assert!(!report.snapshot.request.is_complete());
        assert!(memory.get(&record.id).expect("tombstone").deleted);

        let retry = coordinator
            .execute("coordinator-request", 220)
            .expect("retry");
        assert_eq!(retry.processed_targets, 1);
        assert_eq!(retry.blocked_targets, 1);
        assert_eq!(
            retry.snapshot.request.statuses[0],
            DeletionTargetStatus::Deleted
        );
        assert_eq!(
            retry.snapshot.request.statuses[1],
            DeletionTargetStatus::Blocked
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
}
