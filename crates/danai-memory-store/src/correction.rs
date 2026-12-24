//! Registers correction invalidation work in the durable deletion queue.
//!
//! This module does not execute external invalidation. It binds a persisted
//! correction directive to explicitly typed adapter targets so the existing
//! coordinator can execute and audit each target independently.

use crate::{
    DeletionProgressSnapshot, DeletionStore, MemoryStoreError, MemoryStoreErrorKind,
};
use danai_core::memory::{MemoryActor, MemoryActorKind, MemoryCorrectionDirective};
use danai_core::privacy::{DeletionRequest, DeletionTarget};
use sha2::{Digest, Sha256};

/// Registers derived artifacts from a human-approved correction for propagation.
///
/// The target IDs must match the directive's artifact IDs in order. Callers
/// must supply the correct target kind for each owning adapter; this function
/// deliberately does not infer a storage type from an opaque artifact ID.
/// Re-registering the same directive and targets is idempotent.
///
/// The returned request remains pending until the owning adapters report their
/// outcomes through `DeletionCoordinator`. A queued correction is not proof
/// that any external index, cache, embedding, or dataset has been invalidated.
pub fn register_correction_propagation(
    store: &DeletionStore,
    directive: &MemoryCorrectionDirective,
    targets: Vec<DeletionTarget>,
    actor: &MemoryActor,
) -> Result<DeletionProgressSnapshot, MemoryStoreError> {
    actor.validate().map_err(|error| {
        MemoryStoreError::new(MemoryStoreErrorKind::InvalidRecord, error.to_string())
    })?;
    if actor.kind != MemoryActorKind::Human {
        return Err(MemoryStoreError::new(
            MemoryStoreErrorKind::InvalidRecord,
            "correction propagation requires a human actor",
        ));
    }
    if directive.superseded_memory_id.trim().is_empty()
        || directive.replacement_memory_id.trim().is_empty()
        || directive.repository_uri.trim().is_empty()
        || directive.revision.trim().is_empty()
        || directive.requested_at_unix_ms == 0
        || targets.is_empty()
        || targets.len() != directive.derived_artifact_ids.len()
        || targets
            .iter()
            .map(|target| target.id.as_str())
            .ne(directive.derived_artifact_ids.iter().map(String::as_str))
    {
        return Err(MemoryStoreError::new(
            MemoryStoreErrorKind::InvalidRecord,
            "correction targets must exactly match the directive artifact IDs",
        ));
    }

    let fingerprint = serde_json::to_vec(&(directive, &targets)).map_err(|error| {
        MemoryStoreError::new(MemoryStoreErrorKind::Serialization, error.to_string())
    })?;
    let request_id = format!(
        "correction-{:x}",
        Sha256::digest(fingerprint)
    );
    let request = DeletionRequest::new(
        request_id.clone(),
        directive.superseded_memory_id.clone(),
        actor.id.clone(),
        directive.requested_at_unix_ms,
        targets,
    )
    .map_err(|error| {
        MemoryStoreError::new(MemoryStoreErrorKind::InvalidRecord, error.to_string())
    })?;

    match store.get(&request_id) {
        Ok(existing) if existing.request == request => return Ok(existing),
        Ok(_) => {
            return Err(MemoryStoreError::new(
                MemoryStoreErrorKind::InvalidRecord,
                "correction propagation request ID conflicts with existing work",
            ));
        }
        Err(error) if error.kind == MemoryStoreErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    match store.insert(request.clone()) {
        Ok(()) => store.get(&request_id),
        Err(insert_error) => match store.get(&request_id) {
            Ok(existing) if existing.request == request => Ok(existing),
            Ok(_) => Err(MemoryStoreError::new(
                MemoryStoreErrorKind::InvalidRecord,
                "correction propagation request ID conflicts with existing work",
            )),
            Err(_) => Err(insert_error),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use danai_core::TaskId;
    use danai_core::memory::MemoryScope;
    use danai_core::privacy::{DeletionTargetStatus, DerivedDataKind};
    use std::fs;
    use std::path::PathBuf;

    fn temp_path(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "danai-correction-propagation-{label}-{}-{}.jsonl",
            std::process::id(),
            TaskId::new()
        ))
    }

    fn directive() -> MemoryCorrectionDirective {
        MemoryCorrectionDirective {
            superseded_memory_id: "old-memory".to_owned(),
            replacement_memory_id: "new-memory".to_owned(),
            repository_uri: "repo://org/project".to_owned(),
            revision: "revision-a".to_owned(),
            task_id: TaskId::new(),
            derived_artifact_ids: vec![
                "index:old-memory".to_owned(),
                "dataset:old-memory".to_owned(),
            ],
            requested_at_unix_ms: 200,
        }
    }

    fn targets() -> Vec<DeletionTarget> {
        vec![
            DeletionTarget {
                kind: DerivedDataKind::RetrievalIndex,
                id: "index:old-memory".to_owned(),
            },
            DeletionTarget {
                kind: DerivedDataKind::DatasetExport,
                id: "dataset:old-memory".to_owned(),
            },
        ]
    }

    fn human() -> MemoryActor {
        MemoryActor::new(MemoryActorKind::Human, "reviewer").expect("human")
    }

    #[test]
    fn registers_correction_targets_pending_and_reopens_durably() {
        let path = temp_path("reopen");
        let store = DeletionStore::open(&path).expect("open");
        let directive = directive();
        let first = register_correction_propagation(&store, &directive, targets(), &human())
            .expect("register correction");
        assert_eq!(first.request.source_id, "old-memory");
        assert_eq!(
            first.request.statuses,
            vec![DeletionTargetStatus::Pending, DeletionTargetStatus::Pending]
        );
        assert!(!first.request.is_complete());

        let repeated =
            register_correction_propagation(&store, &directive, targets(), &human())
                .expect("idempotent registration");
        assert_eq!(repeated.request, first.request);
        assert_eq!(store.verify().expect("verify").record_count, 1);
        drop(store);

        let reopened = DeletionStore::open_existing(&path).expect("reopen");
        let persisted = reopened.get(&first.request.request_id).expect("queued work");
        assert_eq!(persisted.request, first.request);
        assert!(!persisted.request.is_complete());
        drop(reopened);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_target_mismatch_and_non_human_actor_without_queueing() {
        let path = temp_path("reject");
        let store = DeletionStore::open(&path).expect("open");
        let directive = directive();
        let mut mismatched = targets();
        mismatched[1].id = "other-dataset".to_owned();
        assert_eq!(
            register_correction_propagation(&store, &directive, mismatched, &human())
                .expect_err("mismatched targets")
                .kind,
            MemoryStoreErrorKind::InvalidRecord
        );

        let agent = MemoryActor::new(MemoryActorKind::Agent, "agent").expect("agent");
        assert_eq!(
            register_correction_propagation(&store, &directive, targets(), &agent)
                .expect_err("agent cannot queue correction propagation")
                .kind,
            MemoryStoreErrorKind::InvalidRecord
        );
        assert_eq!(store.verify().expect("verify").record_count, 0);
        drop(store);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_cross_scope_empty_and_incomplete_target_lists() {
        let path = temp_path("incomplete");
        let store = DeletionStore::open(&path).expect("open");
        let mut invalid = directive();
        invalid.repository_uri.clear();
        assert!(
            register_correction_propagation(&store, &invalid, targets(), &human()).is_err()
        );
        assert!(
            register_correction_propagation(&store, &directive(), Vec::new(), &human()).is_err()
        );
        let mut partial = targets();
        partial.pop();
        assert!(
            register_correction_propagation(&store, &directive(), partial, &human()).is_err()
        );
        assert_eq!(store.verify().expect("verify").record_count, 0);
        drop(store);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn correction_work_remains_incomplete_until_adapters_confirm_each_target() {
        let path = temp_path("progress");
        let store = DeletionStore::open(&path).expect("open");
        let queued = register_correction_propagation(&store, &directive(), targets(), &human())
            .expect("queue");
        let first = store
            .record_status(
                &queued.request.request_id,
                0,
                DeletionTargetStatus::Deleted,
                "retrieval-index-adapter",
                210,
            )
            .expect("first adapter result");
        assert!(!first.request.is_complete());
        let second = store
            .record_status(
                &queued.request.request_id,
                1,
                DeletionTargetStatus::Blocked,
                "dataset-adapter",
                220,
            )
            .expect("blocked dataset result");
        assert!(!second.request.is_complete());
        let completed = store
            .record_status(
                &queued.request.request_id,
                1,
                DeletionTargetStatus::NotFound,
                "dataset-adapter",
                230,
            )
            .expect("confirmed absent");
        assert!(completed.request.is_complete());
        drop(store);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_reuse_of_a_correction_id_with_conflicting_targets() {
        let path = temp_path("conflict");
        let store = DeletionStore::open(&path).expect("open");
        let directive = directive();
        let queued = register_correction_propagation(&store, &directive, targets(), &human())
            .expect("queue");
        let mut changed = directive.clone();
        changed.revision = "revision-b".to_owned();
        let result = register_correction_propagation(&store, &changed, targets(), &human());
        assert!(result.is_ok());
        assert_ne!(
            result.expect("new revision gets a separate request").request.request_id,
            queued.request.request_id
        );
        drop(store);
        let _ = fs::remove_file(path);
    }
}
