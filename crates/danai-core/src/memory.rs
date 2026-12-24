//! Verified engineering memory and human-feedback domain contracts.
//!
//! These types are data-only. They do not persist records, train models, or
//! authorize actions. Promotion requires explicit human approval and complete,
//! task-scoped evidence provenance.

#![forbid(unsafe_code)]

use crate::TaskId;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::error::Error;
use std::fmt::{Display, Formatter};

pub const MEMORY_SCHEMA_VERSION: u16 = 1;
pub const MAX_MEMORY_SUMMARY_BYTES: usize = 8 * 1024;
pub const MAX_MEMORY_RATIONALE_BYTES: usize = 4 * 1024;
pub const MAX_MEMORY_ACTOR_BYTES: usize = 128;
pub const MAX_MEMORY_ARTIFACTS: usize = 32;
pub const MAX_MEMORY_AUDIT_EVENTS: usize = 256;

/// A repository snapshot and task form an isolation boundary for memory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryScope {
    pub repository_uri: String,
    pub revision: String,
}

impl MemoryScope {
    pub fn new(
        repository_uri: impl Into<String>,
        revision: impl Into<String>,
    ) -> Result<Self, MemoryError> {
        let scope = Self {
            repository_uri: repository_uri.into(),
            revision: revision.into(),
        };
        scope.validate()?;
        Ok(scope)
    }

    pub fn validate(&self) -> Result<(), MemoryError> {
        validate_text(&self.repository_uri, 2 * 1024)?;
        validate_text(&self.revision, 256)
    }
}

/// Immutable provenance for a task artifact used to justify an outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceArtifact {
    pub kind: EvidenceArtifactKind,
    pub repository_uri: String,
    pub revision: String,
    pub task_id: TaskId,
    pub content_hash: String,
    pub recorded_at_unix_ms: u64,
}

impl EvidenceArtifact {
    pub fn validate_for(&self, scope: &MemoryScope, task_id: TaskId) -> Result<(), MemoryError> {
        if self.repository_uri != scope.repository_uri
            || self.revision != scope.revision
            || self.task_id != task_id
        {
            return Err(MemoryError::EvidenceScopeMismatch);
        }
        validate_hash(&self.content_hash)
    }
}

/// Artifact classes required to verify a promoted engineering lesson.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceArtifactKind {
    Plan,
    Patch,
    TestResult,
    CiRun,
    Review,
}

/// Lifecycle states distinguish generated claims from verified outcomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryOutcome {
    Proposed,
    Applied,
    TestPassed,
    ReviewApproved,
    Rejected,
    Reverted,
    Uncertain,
}

impl MemoryOutcome {
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Rejected | Self::Reverted | Self::Uncertain)
    }
}

/// Identity and authority class of the actor recording an event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryActor {
    pub kind: MemoryActorKind,
    pub id: String,
}

impl MemoryActor {
    pub fn new(kind: MemoryActorKind, id: impl Into<String>) -> Result<Self, MemoryError> {
        let actor = Self {
            kind,
            id: id.into(),
        };
        actor.validate()?;
        Ok(actor)
    }

    pub fn validate(&self) -> Result<(), MemoryError> {
        validate_text(&self.id, MAX_MEMORY_ACTOR_BYTES)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryActorKind {
    Human,
    Agent,
    System,
}

/// Human feedback is separate from machine-generated task outcomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackDecision {
    Approve,
    Reject,
    RequestCorrection,
    MarkUncertain,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HumanFeedback {
    pub decision: FeedbackDecision,
    pub actor: MemoryActor,
    pub rationale: String,
    pub occurred_at_unix_ms: u64,
}

/// Auditable status transition. The hash chain detects accidental mutation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryAuditEvent {
    pub sequence: u32,
    pub from: MemoryOutcome,
    pub to: MemoryOutcome,
    pub actor: MemoryActor,
    pub occurred_at_unix_ms: u64,
    pub rationale_hash: String,
    pub previous_hash: String,
    pub event_hash: String,
}

/// One engineering lesson and its task-scoped evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineeringMemory {
    pub schema_version: u16,
    pub id: String,
    pub scope: MemoryScope,
    pub task_id: TaskId,
    pub summary: String,
    pub outcome: MemoryOutcome,
    pub artifacts: Vec<EvidenceArtifact>,
    pub feedback: Vec<HumanFeedback>,
    pub audit: Vec<MemoryAuditEvent>,
    pub supersedes: Option<String>,
    pub superseded_by: Option<String>,
    pub correction_targets: Vec<String>,
    pub deletion_targets: Vec<String>,
    pub deleted: bool,
    pub created_at_unix_ms: u64,
    pub updated_at_unix_ms: u64,
}

impl EngineeringMemory {
    pub fn proposed(
        scope: MemoryScope,
        task_id: TaskId,
        summary: impl Into<String>,
        artifacts: Vec<EvidenceArtifact>,
        created_at_unix_ms: u64,
    ) -> Result<Self, MemoryError> {
        let summary = summary.into();
        validate_text(&summary, MAX_MEMORY_SUMMARY_BYTES)?;
        validate_artifacts(&scope, task_id, &artifacts, created_at_unix_ms)?;
        let id = memory_identity(&scope, task_id, &summary, created_at_unix_ms);
        let mut memory = Self {
            schema_version: MEMORY_SCHEMA_VERSION,
            id,
            scope,
            task_id,
            summary,
            outcome: MemoryOutcome::Proposed,
            artifacts,
            feedback: Vec::new(),
            audit: Vec::new(),
            supersedes: None,
            superseded_by: None,
            correction_targets: Vec::new(),
            deletion_targets: Vec::new(),
            deleted: false,
            created_at_unix_ms,
            updated_at_unix_ms: created_at_unix_ms,
        };
        memory.append_audit(
            MemoryOutcome::Proposed,
            MemoryOutcome::Proposed,
            MemoryActor::new(MemoryActorKind::System, "danai-memory")?,
            created_at_unix_ms,
            "",
        )?;
        memory.validate()?;
        Ok(memory)
    }

    /// Records an outcome that does not require human approval.
    ///
    /// ReviewApproved is intentionally impossible through this method.
    pub fn transition(
        &mut self,
        target: MemoryOutcome,
        actor: MemoryActor,
        occurred_at_unix_ms: u64,
        rationale: impl Into<String>,
    ) -> Result<(), MemoryError> {
        let rationale = rationale.into();
        validate_text(&rationale, MAX_MEMORY_RATIONALE_BYTES)?;
        actor.validate()?;
        self.ensure_mutable(occurred_at_unix_ms)?;
        if target == MemoryOutcome::ReviewApproved {
            return Err(MemoryError::HumanApprovalRequired);
        }
        let allowed = match (self.outcome, target, actor.kind) {
            (MemoryOutcome::Proposed, MemoryOutcome::Applied, _) => true,
            (MemoryOutcome::Applied, MemoryOutcome::TestPassed, MemoryActorKind::System) => {
                self.has_artifact(EvidenceArtifactKind::TestResult)
                    && self.has_artifact(EvidenceArtifactKind::CiRun)
            }
            (
                MemoryOutcome::Applied | MemoryOutcome::TestPassed | MemoryOutcome::ReviewApproved,
                MemoryOutcome::Reverted,
                MemoryActorKind::Human | MemoryActorKind::System,
            ) => true,
            (
                MemoryOutcome::Proposed | MemoryOutcome::Applied | MemoryOutcome::TestPassed,
                MemoryOutcome::Uncertain,
                _,
            ) => true,
            _ => false,
        };
        if !allowed {
            return Err(MemoryError::InvalidTransition);
        }
        let previous = self.outcome;
        self.outcome = target;
        self.updated_at_unix_ms = occurred_at_unix_ms;
        self.append_audit(previous, target, actor, occurred_at_unix_ms, &rationale)?;
        self.validate()
    }

    /// Human feedback is the only path to ReviewApproved or Rejected.
    pub fn record_human_feedback(
        &mut self,
        actor: MemoryActor,
        decision: FeedbackDecision,
        rationale: impl Into<String>,
        occurred_at_unix_ms: u64,
    ) -> Result<(), MemoryError> {
        actor.validate()?;
        if actor.kind != MemoryActorKind::Human {
            return Err(MemoryError::HumanFeedbackRequired);
        }
        let rationale = rationale.into();
        validate_text(&rationale, MAX_MEMORY_RATIONALE_BYTES)?;
        self.ensure_mutable(occurred_at_unix_ms)?;

        let target = match decision {
            FeedbackDecision::Approve => {
                if self.outcome != MemoryOutcome::TestPassed {
                    return Err(MemoryError::VerificationEvidenceIncomplete);
                }
                self.require_promotion_evidence()?;
                MemoryOutcome::ReviewApproved
            }
            FeedbackDecision::Reject => MemoryOutcome::Rejected,
            FeedbackDecision::RequestCorrection | FeedbackDecision::MarkUncertain => {
                MemoryOutcome::Uncertain
            }
        };
        if self.outcome.is_terminal() {
            return Err(MemoryError::InvalidTransition);
        }
        self.feedback.push(HumanFeedback {
            decision,
            actor: actor.clone(),
            rationale: rationale.clone(),
            occurred_at_unix_ms,
        });
        let previous = self.outcome;
        self.outcome = target;
        self.updated_at_unix_ms = occurred_at_unix_ms;
        self.append_audit(previous, target, actor, occurred_at_unix_ms, &rationale)?;
        self.validate()
    }

    /// Creates a new proposed record; the previous lesson remains unchanged.
    pub fn corrected(
        &self,
        summary: impl Into<String>,
        artifacts: Vec<EvidenceArtifact>,
        actor: MemoryActor,
        occurred_at_unix_ms: u64,
        rationale: impl Into<String>,
    ) -> Result<Self, MemoryError> {
        actor.validate()?;
        if actor.kind != MemoryActorKind::Human {
            return Err(MemoryError::HumanFeedbackRequired);
        }
        let rationale = rationale.into();
        validate_text(&rationale, MAX_MEMORY_RATIONALE_BYTES)?;
        if self.deleted
            || self.superseded_by.is_some()
            || occurred_at_unix_ms < self.updated_at_unix_ms
        {
            return Err(MemoryError::StaleEvidence);
        }
        let mut corrected = Self::proposed(
            self.scope.clone(),
            self.task_id,
            summary,
            artifacts,
            occurred_at_unix_ms,
        )?;
        corrected.supersedes = Some(self.id.clone());
        corrected.feedback.push(HumanFeedback {
            decision: FeedbackDecision::RequestCorrection,
            actor: actor.clone(),
            rationale: rationale.clone(),
            occurred_at_unix_ms,
        });
        corrected.append_audit(
            MemoryOutcome::Proposed,
            MemoryOutcome::Proposed,
            actor,
            occurred_at_unix_ms,
            &rationale,
        )?;
        corrected.validate()?;
        Ok(corrected)
    }

    /// Marks an old record as superseded and returns derived data to refresh.
    pub fn mark_superseded(
        &mut self,
        replacement: &EngineeringMemory,
        actor: MemoryActor,
        occurred_at_unix_ms: u64,
        derived_artifact_ids: Vec<String>,
    ) -> Result<MemoryCorrectionDirective, MemoryError> {
        actor.validate()?;
        if actor.kind != MemoryActorKind::Human {
            return Err(MemoryError::HumanFeedbackRequired);
        }
        self.ensure_mutable(occurred_at_unix_ms)?;
        replacement.validate()?;
        if replacement.scope != self.scope
            || replacement.task_id != self.task_id
            || replacement.supersedes.as_deref() != Some(self.id.as_str())
        {
            return Err(MemoryError::EvidenceScopeMismatch);
        }
        let replacement_id = replacement.id.clone();
        if derived_artifact_ids.len() > MAX_MEMORY_ARTIFACTS {
            return Err(MemoryError::TooManyArtifacts);
        }
        let mut unique = BTreeSet::new();
        for id in &derived_artifact_ids {
            validate_text(id, 256)?;
            if !unique.insert(id.as_str()) {
                return Err(MemoryError::DuplicateDerivedArtifact);
            }
        }
        let rationale = format!(
            "memory superseded:{replacement_id}:{}",
            derived_artifact_ids.join(",")
        );
        let outcome = self.outcome;
        self.superseded_by = Some(replacement_id.clone());
        self.correction_targets = derived_artifact_ids.clone();
        self.updated_at_unix_ms = occurred_at_unix_ms;
        self.append_audit(outcome, outcome, actor, occurred_at_unix_ms, &rationale)?;
        self.validate()?;
        Ok(MemoryCorrectionDirective {
            superseded_memory_id: self.id.clone(),
            replacement_memory_id: replacement_id,
            repository_uri: self.scope.repository_uri.clone(),
            revision: self.scope.revision.clone(),
            task_id: self.task_id,
            derived_artifact_ids,
            requested_at_unix_ms: occurred_at_unix_ms,
        })
    }

    /// Marks the record deleted and returns all derived artifacts to invalidate.
    pub fn deletion_directive(
        &mut self,
        actor: MemoryActor,
        occurred_at_unix_ms: u64,
        derived_artifact_ids: Vec<String>,
    ) -> Result<MemoryDeletionDirective, MemoryError> {
        actor.validate()?;
        if actor.kind != MemoryActorKind::Human {
            return Err(MemoryError::HumanFeedbackRequired);
        }
        self.ensure_mutable(occurred_at_unix_ms)?;
        if derived_artifact_ids.len() > MAX_MEMORY_ARTIFACTS {
            return Err(MemoryError::TooManyArtifacts);
        }
        let mut unique = BTreeSet::new();
        for id in &derived_artifact_ids {
            validate_text(id, 256)?;
            if !unique.insert(id.as_str()) {
                return Err(MemoryError::DuplicateDerivedArtifact);
            }
        }
        let previous = self.outcome;
        let deletion_rationale = format!(
            "memory deletion requested:{}",
            derived_artifact_ids.join(",")
        );
        self.deleted = true;
        self.deletion_targets = derived_artifact_ids.clone();
        self.updated_at_unix_ms = occurred_at_unix_ms;
        self.append_audit(
            previous,
            previous,
            actor,
            occurred_at_unix_ms,
            &deletion_rationale,
        )?;
        self.validate()?;
        Ok(MemoryDeletionDirective {
            memory_id: self.id.clone(),
            repository_uri: self.scope.repository_uri.clone(),
            revision: self.scope.revision.clone(),
            task_id: self.task_id,
            derived_artifact_ids,
            requested_at_unix_ms: occurred_at_unix_ms,
        })
    }

    /// Returns a qualitative confidence label derived from status and provenance.
    #[must_use]
    pub fn confidence(&self) -> MemoryConfidence {
        match self.outcome {
            MemoryOutcome::Proposed => MemoryConfidence::Unverified,
            MemoryOutcome::Applied => MemoryConfidence::Applied,
            MemoryOutcome::TestPassed => MemoryConfidence::Tested,
            MemoryOutcome::ReviewApproved if self.is_promoted() => MemoryConfidence::HumanVerified,
            MemoryOutcome::ReviewApproved
            | MemoryOutcome::Rejected
            | MemoryOutcome::Reverted
            | MemoryOutcome::Uncertain => MemoryConfidence::Diagnostic,
        }
    }

    fn has_human_approval(&self) -> bool {
        self.feedback.iter().any(|feedback| {
            feedback.decision == FeedbackDecision::Approve
                && feedback.actor.kind == MemoryActorKind::Human
                && self.audit.iter().any(|event| {
                    event.to == MemoryOutcome::ReviewApproved
                        && event.actor == feedback.actor
                        && event.occurred_at_unix_ms == feedback.occurred_at_unix_ms
                })
        })
    }

    /// Promotion is a queryable fact, not a side effect or training operation.
    #[must_use]
    pub fn is_promoted(&self) -> bool {
        !self.deleted
            && self.superseded_by.is_none()
            && self.outcome == MemoryOutcome::ReviewApproved
            && self.has_human_approval()
            && self.require_promotion_evidence().is_ok()
    }

    fn require_promotion_evidence(&self) -> Result<(), MemoryError> {
        for required in [
            EvidenceArtifactKind::Plan,
            EvidenceArtifactKind::Patch,
            EvidenceArtifactKind::TestResult,
            EvidenceArtifactKind::CiRun,
            EvidenceArtifactKind::Review,
        ] {
            if !self.has_artifact(required) {
                return Err(MemoryError::VerificationEvidenceIncomplete);
            }
        }
        Ok(())
    }

    fn has_artifact(&self, kind: EvidenceArtifactKind) -> bool {
        self.artifacts.iter().any(|artifact| artifact.kind == kind)
    }

    fn ensure_mutable(&self, timestamp: u64) -> Result<(), MemoryError> {
        if self.deleted {
            return Err(MemoryError::Deleted);
        }
        if self.superseded_by.is_some() {
            return Err(MemoryError::Superseded);
        }
        if timestamp < self.updated_at_unix_ms {
            return Err(MemoryError::StaleEvidence);
        }
        if self.audit.len() >= MAX_MEMORY_AUDIT_EVENTS {
            return Err(MemoryError::AuditLimitReached);
        }
        Ok(())
    }

    fn append_audit(
        &mut self,
        from: MemoryOutcome,
        to: MemoryOutcome,
        actor: MemoryActor,
        occurred_at_unix_ms: u64,
        rationale: &str,
    ) -> Result<(), MemoryError> {
        if self.audit.len() >= MAX_MEMORY_AUDIT_EVENTS {
            return Err(MemoryError::AuditLimitReached);
        }
        actor.validate()?;
        let previous_hash = self
            .audit
            .last()
            .map_or_else(|| "0".repeat(64), |event| event.event_hash.clone());
        let sequence =
            u32::try_from(self.audit.len()).map_err(|_| MemoryError::AuditLimitReached)?;
        let rationale_hash = digest_hex(rationale.as_bytes());
        let event_hash = audit_identity(
            sequence,
            from,
            to,
            &actor,
            occurred_at_unix_ms,
            &rationale_hash,
            &previous_hash,
        );
        self.audit.push(MemoryAuditEvent {
            sequence,
            from,
            to,
            actor,
            occurred_at_unix_ms,
            rationale_hash,
            previous_hash,
            event_hash,
        });
        Ok(())
    }

    pub fn validate(&self) -> Result<(), MemoryError> {
        if self.schema_version != MEMORY_SCHEMA_VERSION {
            return Err(MemoryError::UnsupportedSchemaVersion);
        }
        self.scope.validate()?;
        validate_text(&self.summary, MAX_MEMORY_SUMMARY_BYTES)?;
        validate_artifacts(
            &self.scope,
            self.task_id,
            &self.artifacts,
            self.created_at_unix_ms,
        )?;
        if self.id
            != memory_identity(
                &self.scope,
                self.task_id,
                &self.summary,
                self.created_at_unix_ms,
            )
        {
            return Err(MemoryError::IdentityMismatch);
        }
        if self.updated_at_unix_ms < self.created_at_unix_ms
            || self.audit.is_empty()
            || self.audit.len() > MAX_MEMORY_AUDIT_EVENTS
            || self.feedback.len() > MAX_MEMORY_AUDIT_EVENTS
        {
            return Err(MemoryError::InvalidRecord);
        }
        if let Some(supersedes) = self.supersedes.as_deref() {
            validate_hash(supersedes)?;
        }
        if let Some(superseded_by) = self.superseded_by.as_deref() {
            validate_hash(superseded_by)?;
        }
        if self.correction_targets.len() > MAX_MEMORY_ARTIFACTS {
            return Err(MemoryError::TooManyArtifacts);
        }
        let mut correction_targets = BTreeSet::new();
        for target in &self.correction_targets {
            validate_text(target, 256)?;
            if !correction_targets.insert(target.as_str()) {
                return Err(MemoryError::DuplicateDerivedArtifact);
            }
        }
        if self.superseded_by.is_none() && !self.correction_targets.is_empty() {
            return Err(MemoryError::InvalidRecord);
        }
        if self.deletion_targets.len() > MAX_MEMORY_ARTIFACTS {
            return Err(MemoryError::TooManyArtifacts);
        }
        let mut deletion_targets = BTreeSet::new();
        for target in &self.deletion_targets {
            validate_text(target, 256)?;
            if !deletion_targets.insert(target.as_str()) {
                return Err(MemoryError::DuplicateDerivedArtifact);
            }
        }
        if !self.deleted && !self.deletion_targets.is_empty() {
            return Err(MemoryError::InvalidRecord);
        }
        let mut previous_hash = "0".repeat(64);
        let mut previous_outcome = None;
        let mut previous_timestamp = self.created_at_unix_ms;
        for (index, event) in self.audit.iter().enumerate() {
            event.actor.validate()?;
            validate_hash(&event.rationale_hash)?;
            if event.occurred_at_unix_ms < previous_timestamp
                || event.occurred_at_unix_ms > self.updated_at_unix_ms
                || previous_outcome.is_some_and(|outcome| outcome != event.from)
                || event.sequence != index as u32
                || event.previous_hash != previous_hash
                || event.event_hash
                    != audit_identity(
                        event.sequence,
                        event.from,
                        event.to,
                        &event.actor,
                        event.occurred_at_unix_ms,
                        &event.rationale_hash,
                        &event.previous_hash,
                    )
            {
                return Err(MemoryError::AuditChainInvalid);
            }
            previous_hash.clone_from(&event.event_hash);
            previous_outcome = Some(event.to);
            previous_timestamp = event.occurred_at_unix_ms;
        }
        if self
            .audit
            .last()
            .is_some_and(|event| event.occurred_at_unix_ms != self.updated_at_unix_ms)
        {
            return Err(MemoryError::AuditChainInvalid);
        }
        for feedback in &self.feedback {
            feedback.actor.validate()?;
            validate_text(&feedback.rationale, MAX_MEMORY_RATIONALE_BYTES)?;
            if feedback.actor.kind != MemoryActorKind::Human
                || feedback.occurred_at_unix_ms < self.created_at_unix_ms
                || feedback.occurred_at_unix_ms > self.updated_at_unix_ms
            {
                return Err(MemoryError::HumanFeedbackRequired);
            }
        }
        if self
            .audit
            .last()
            .is_some_and(|event| event.to != self.outcome)
        {
            return Err(MemoryError::AuditChainInvalid);
        }
        if self.outcome == MemoryOutcome::ReviewApproved
            && (!self.has_human_approval() || self.require_promotion_evidence().is_err())
        {
            return Err(MemoryError::HumanApprovalRequired);
        }
        Ok(())
    }
}

/// Explicit instruction to refresh derived indexes/datasets after correction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryCorrectionDirective {
    pub superseded_memory_id: String,
    pub replacement_memory_id: String,
    pub repository_uri: String,
    pub revision: String,
    pub task_id: TaskId,
    pub derived_artifact_ids: Vec<String>,
    pub requested_at_unix_ms: u64,
}

/// Explicit instruction for persistence/index adapters to invalidate derived data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryDeletionDirective {
    pub memory_id: String,
    pub repository_uri: String,
    pub revision: String,
    pub task_id: TaskId,
    pub derived_artifact_ids: Vec<String>,
    pub requested_at_unix_ms: u64,
}

/// Qualitative confidence derived from the verified outcome state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryConfidence {
    Unverified,
    Applied,
    Tested,
    HumanVerified,
    Diagnostic,
}

/// Only records from the exact repository snapshot and task are returned.
/// Returns non-deleted records from one exact repository snapshot and task.
/// Each returned record exposes its outcome, confidence, and artifact provenance.
pub fn retrieve_scoped<'a>(
    records: &'a [EngineeringMemory],
    scope: &MemoryScope,
    task_id: TaskId,
) -> Result<Vec<&'a EngineeringMemory>, MemoryError> {
    scope.validate()?;
    let mut matches = Vec::new();
    for record in records {
        record.validate()?;
        if record.scope == *scope
            && record.task_id == task_id
            && !record.deleted
            && record.superseded_by.is_none()
        {
            matches.push(record);
        }
    }
    Ok(matches)
}

pub fn retrieve_promoted<'a>(
    records: &'a [EngineeringMemory],
    scope: &MemoryScope,
    task_id: TaskId,
) -> Result<Vec<&'a EngineeringMemory>, MemoryError> {
    scope.validate()?;
    let mut matches = Vec::new();
    for record in records {
        record.validate()?;
        if record.scope == *scope
            && record.task_id == task_id
            && record.superseded_by.is_none()
            && record.is_promoted()
        {
            matches.push(record);
        }
    }
    Ok(matches)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryError {
    InvalidText,
    TextTooLarge,
    InvalidHash,
    InvalidArtifact,
    EvidenceScopeMismatch,
    TooManyArtifacts,
    DuplicateArtifact,
    DuplicateDerivedArtifact,
    UnsupportedSchemaVersion,
    IdentityMismatch,
    InvalidRecord,
    AuditChainInvalid,
    AuditLimitReached,
    InvalidTransition,
    HumanApprovalRequired,
    HumanFeedbackRequired,
    VerificationEvidenceIncomplete,
    StaleEvidence,
    Deleted,
    Superseded,
}

impl Display for MemoryError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "engineering memory validation failed: {self:?}")
    }
}

impl Error for MemoryError {}

fn validate_artifacts(
    scope: &MemoryScope,
    task_id: TaskId,
    artifacts: &[EvidenceArtifact],
    recorded_before_unix_ms: u64,
) -> Result<(), MemoryError> {
    if artifacts.len() > MAX_MEMORY_ARTIFACTS {
        return Err(MemoryError::TooManyArtifacts);
    }
    let mut kinds = BTreeSet::new();
    for artifact in artifacts {
        artifact.validate_for(scope, task_id)?;
        if artifact.recorded_at_unix_ms > recorded_before_unix_ms {
            return Err(MemoryError::StaleEvidence);
        }
        if !kinds.insert(artifact.kind) {
            return Err(MemoryError::DuplicateArtifact);
        }
    }
    Ok(())
}

fn validate_text(value: &str, maximum: usize) -> Result<(), MemoryError> {
    if value.trim().is_empty() {
        return Err(MemoryError::InvalidText);
    }
    if value.len() > maximum {
        return Err(MemoryError::TextTooLarge);
    }
    if value.chars().any(char::is_control) {
        return Err(MemoryError::InvalidText);
    }
    Ok(())
}

fn validate_hash(value: &str) -> Result<(), MemoryError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(MemoryError::InvalidHash);
    }
    Ok(())
}

fn memory_identity(scope: &MemoryScope, task_id: TaskId, summary: &str, timestamp: u64) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"DANAI-ENGINEERING-MEMORY-V1\0");
    hasher.update(scope.repository_uri.as_bytes());
    hasher.update([0]);
    hasher.update(scope.revision.as_bytes());
    hasher.update([0]);
    hasher.update(task_id.to_string().as_bytes());
    hasher.update(timestamp.to_be_bytes());
    hasher.update(summary.as_bytes());
    digest_hex(hasher.finalize())
}

fn audit_identity(
    sequence: u32,
    from: MemoryOutcome,
    to: MemoryOutcome,
    actor: &MemoryActor,
    timestamp: u64,
    rationale_hash: &str,
    previous_hash: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"DANAI-MEMORY-AUDIT-V1\0");
    hasher.update(sequence.to_be_bytes());
    hasher.update(format!("{from:?}:{to:?}").as_bytes());
    hasher.update(format!("{:?}:{}", actor.kind, actor.id).as_bytes());
    hasher.update(timestamp.to_be_bytes());
    hasher.update(rationale_hash.as_bytes());
    hasher.update(previous_hash.as_bytes());
    digest_hex(hasher.finalize())
}

fn digest_hex(bytes: impl AsRef<[u8]>) -> String {
    let digest = Sha256::digest(bytes);
    let mut output = String::with_capacity(digest.len() * 2);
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

    fn scope() -> MemoryScope {
        MemoryScope::new("repo://org/project", "revision-a").expect("valid scope")
    }

    fn artifacts(task_id: TaskId, scope: &MemoryScope) -> Vec<EvidenceArtifact> {
        [
            EvidenceArtifactKind::Plan,
            EvidenceArtifactKind::Patch,
            EvidenceArtifactKind::TestResult,
            EvidenceArtifactKind::CiRun,
            EvidenceArtifactKind::Review,
        ]
        .into_iter()
        .enumerate()
        .map(|(index, kind)| EvidenceArtifact {
            kind,
            repository_uri: scope.repository_uri.clone(),
            revision: scope.revision.clone(),
            task_id,
            content_hash: format!("{:064x}", index + 1),
            recorded_at_unix_ms: 100 + index as u64,
        })
        .collect()
    }

    fn proposed() -> EngineeringMemory {
        let task_id = TaskId::new();
        let scope = scope();
        EngineeringMemory::proposed(
            scope.clone(),
            task_id,
            "Document the verified parser boundary",
            artifacts(task_id, &scope),
            110,
        )
        .expect("valid proposed memory")
    }

    fn human() -> MemoryActor {
        MemoryActor::new(MemoryActorKind::Human, "reviewer:local").expect("valid human actor")
    }

    #[test]
    fn generated_actor_cannot_self_certify_review_approval() {
        let mut memory = proposed();
        memory
            .transition(
                MemoryOutcome::Applied,
                MemoryActor::new(MemoryActorKind::Agent, "agent:danai").expect("actor"),
                110,
                "patch applied",
            )
            .expect("applied transition");
        memory
            .transition(
                MemoryOutcome::TestPassed,
                MemoryActor::new(MemoryActorKind::System, "ci:runner").expect("actor"),
                120,
                "tests and CI passed",
            )
            .expect("verified test transition");
        assert_eq!(
            memory.transition(
                MemoryOutcome::ReviewApproved,
                MemoryActor::new(MemoryActorKind::Agent, "agent:danai").expect("actor"),
                130,
                "self approval",
            ),
            Err(MemoryError::HumanApprovalRequired)
        );
        assert!(!memory.is_promoted());
    }

    #[test]
    fn human_approval_promotes_only_complete_verified_evidence() {
        let mut memory = proposed();
        memory
            .transition(
                MemoryOutcome::Applied,
                MemoryActor::new(MemoryActorKind::Agent, "agent:danai").expect("actor"),
                110,
                "patch applied",
            )
            .expect("applied");
        memory
            .transition(
                MemoryOutcome::TestPassed,
                MemoryActor::new(MemoryActorKind::System, "ci:runner").expect("actor"),
                120,
                "tests passed",
            )
            .expect("tests passed");
        memory
            .record_human_feedback(
                human(),
                FeedbackDecision::Approve,
                "reviewed and accepted",
                130,
            )
            .expect("human approval");
        assert!(memory.is_promoted());
        memory.validate().expect("valid promoted memory");
    }

    #[test]
    fn incomplete_or_conflicting_evidence_cannot_be_promoted() {
        let mut memory = proposed();
        memory
            .artifacts
            .retain(|artifact| artifact.kind != EvidenceArtifactKind::Review);
        memory
            .transition(
                MemoryOutcome::Applied,
                MemoryActor::new(MemoryActorKind::Agent, "agent:danai").expect("actor"),
                110,
                "patch applied",
            )
            .expect("applied");
        memory
            .transition(
                MemoryOutcome::TestPassed,
                MemoryActor::new(MemoryActorKind::System, "ci:runner").expect("actor"),
                120,
                "tests passed",
            )
            .expect("tests passed");
        assert_eq!(
            memory.record_human_feedback(human(), FeedbackDecision::Approve, "approve", 130),
            Err(MemoryError::VerificationEvidenceIncomplete)
        );
        assert!(!memory.is_promoted());
    }

    #[test]
    fn rejected_and_reverted_evidence_never_enters_promoted_retrieval() {
        let mut rejected = proposed();
        rejected
            .record_human_feedback(human(), FeedbackDecision::Reject, "incorrect result", 110)
            .expect("reject feedback");
        let mut reverted = proposed();
        reverted
            .transition(
                MemoryOutcome::Applied,
                MemoryActor::new(MemoryActorKind::Agent, "agent:danai").expect("actor"),
                110,
                "patch applied",
            )
            .expect("applied");
        reverted
            .transition(
                MemoryOutcome::Reverted,
                MemoryActor::new(MemoryActorKind::Human, "reviewer").expect("actor"),
                120,
                "regression found",
            )
            .expect("reverted");
        assert!(!rejected.is_promoted());
        assert!(!reverted.is_promoted());
    }

    #[test]
    fn feedback_requires_a_human_actor_and_audits_the_decision() {
        let mut memory = proposed();
        let agent = MemoryActor::new(MemoryActorKind::Agent, "agent:danai").expect("actor");
        assert_eq!(
            memory.record_human_feedback(agent, FeedbackDecision::Approve, "approve", 110),
            Err(MemoryError::HumanFeedbackRequired)
        );
        memory
            .record_human_feedback(human(), FeedbackDecision::Reject, "not acceptable", 120)
            .expect("human rejection");
        memory.validate().expect("audit chain valid");
        assert_eq!(memory.outcome, MemoryOutcome::Rejected);
    }

    #[test]
    fn rejects_cross_repository_and_cross_task_evidence() {
        let task_id = TaskId::new();
        let scope = scope();
        let mut evidence = artifacts(task_id, &scope);
        evidence[0].repository_uri = "repo://other/project".to_owned();
        assert_eq!(
            EngineeringMemory::proposed(scope.clone(), task_id, "lesson", evidence, 100),
            Err(MemoryError::EvidenceScopeMismatch)
        );

        let mut evidence = artifacts(task_id, &scope);
        evidence[0].task_id = TaskId::new();
        assert_eq!(
            EngineeringMemory::proposed(scope, task_id, "lesson", evidence, 100),
            Err(MemoryError::EvidenceScopeMismatch)
        );
    }

    #[test]
    fn rejects_artifacts_recorded_after_the_memory_snapshot() {
        let task_id = TaskId::new();
        let scope = scope();
        let mut evidence = artifacts(task_id, &scope);
        evidence[0].recorded_at_unix_ms = 111;
        assert_eq!(
            EngineeringMemory::proposed(scope, task_id, "lesson", evidence, 110),
            Err(MemoryError::StaleEvidence)
        );
    }

    #[test]
    fn correction_creates_a_new_proposed_record_linked_to_the_old_one() {
        let memory = proposed();
        let corrected = memory
            .corrected(
                "Corrected engineering lesson",
                memory.artifacts.clone(),
                human(),
                120,
                "clarified the reproduction steps",
            )
            .expect("corrected record");
        assert_eq!(corrected.outcome, MemoryOutcome::Proposed);
        assert_eq!(corrected.supersedes.as_deref(), Some(memory.id.as_str()));
        assert_ne!(corrected.id, memory.id);
    }

    #[test]
    fn deletion_returns_derived_index_and_dataset_invalidation_targets() {
        let mut memory = proposed();
        let directive = memory
            .deletion_directive(
                human(),
                120,
                vec![
                    "vector-index:entry-1".to_owned(),
                    "dataset:row-7".to_owned(),
                ],
            )
            .expect("deletion directive");
        assert!(memory.deleted);
        assert_eq!(directive.memory_id, memory.id);
        assert_eq!(directive.derived_artifact_ids.len(), 2);
        assert_eq!(
            memory.transition(
                MemoryOutcome::Applied,
                MemoryActor::new(MemoryActorKind::Agent, "agent").expect("actor"),
                130,
                "late update",
            ),
            Err(MemoryError::Deleted)
        );
    }

    #[test]
    fn audit_chain_detects_tampering_and_stale_events_are_rejected() {
        let mut memory = proposed();
        memory
            .transition(
                MemoryOutcome::Applied,
                MemoryActor::new(MemoryActorKind::Agent, "agent").expect("actor"),
                110,
                "applied",
            )
            .expect("transition");
        assert_eq!(
            memory.transition(
                MemoryOutcome::Uncertain,
                MemoryActor::new(MemoryActorKind::System, "system").expect("actor"),
                105,
                "stale event",
            ),
            Err(MemoryError::StaleEvidence)
        );
        memory.audit[0].event_hash = "f".repeat(64);
        assert_eq!(memory.validate(), Err(MemoryError::AuditChainInvalid));
    }

    #[test]
    fn scoped_retrieval_exposes_outcome_confidence_and_provenance() {
        let mut memory = proposed();
        memory
            .transition(
                MemoryOutcome::Applied,
                MemoryActor::new(MemoryActorKind::Agent, "agent").expect("actor"),
                120,
                "patch applied",
            )
            .expect("applied");
        let task_id = memory.task_id;
        let records = [memory.clone()];
        let matches = retrieve_scoped(&records, &memory.scope, task_id).expect("scoped retrieval");
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].outcome, MemoryOutcome::Applied);
        assert_eq!(matches[0].confidence(), MemoryConfidence::Applied);
        assert_eq!(matches[0].artifacts.len(), 5);
    }

    #[test]
    fn correction_marks_old_memory_and_returns_derived_invalidation_targets() {
        let mut original = proposed();
        original
            .transition(
                MemoryOutcome::Applied,
                MemoryActor::new(MemoryActorKind::Agent, "agent").expect("actor"),
                120,
                "patch applied",
            )
            .expect("applied");
        original
            .transition(
                MemoryOutcome::TestPassed,
                MemoryActor::new(MemoryActorKind::System, "ci").expect("actor"),
                130,
                "tests passed",
            )
            .expect("tests passed");
        original
            .record_human_feedback(human(), FeedbackDecision::Approve, "approved", 140)
            .expect("approval");
        assert!(original.is_promoted());
        let replacement = original
            .corrected(
                "Updated engineering lesson",
                original.artifacts.clone(),
                human(),
                150,
                "corrected the lesson",
            )
            .expect("replacement");
        let directive = original
            .mark_superseded(
                &replacement,
                human(),
                160,
                vec![
                    "vector-index:old-entry".to_owned(),
                    "dataset:old-row".to_owned(),
                ],
            )
            .expect("correction directive");
        assert_eq!(directive.superseded_memory_id, original.id);
        assert_eq!(directive.replacement_memory_id, replacement.id);
        assert!(original.superseded_by.is_some());
        assert!(
            retrieve_scoped(&[original.clone()], &original.scope, original.task_id)
                .expect("retrieval")
                .is_empty()
        );
        assert_eq!(
            original.transition(
                MemoryOutcome::Applied,
                MemoryActor::new(MemoryActorKind::Agent, "agent").expect("actor"),
                140,
                "late update",
            ),
            Err(MemoryError::Superseded)
        );
    }

    #[test]
    fn deletion_rejects_duplicate_derived_artifact_targets() {
        let mut memory = proposed();
        assert_eq!(
            memory.deletion_directive(
                human(),
                120,
                vec!["vector:one".to_owned(), "vector:one".to_owned()],
            ),
            Err(MemoryError::DuplicateDerivedArtifact)
        );
        assert!(!memory.deleted);
    }

    #[test]
    fn promoted_retrieval_requires_exact_repository_revision_and_task() {
        let mut memory = proposed();
        memory
            .transition(
                MemoryOutcome::Applied,
                MemoryActor::new(MemoryActorKind::Agent, "agent").expect("actor"),
                110,
                "applied",
            )
            .expect("applied");
        memory
            .transition(
                MemoryOutcome::TestPassed,
                MemoryActor::new(MemoryActorKind::System, "ci").expect("actor"),
                120,
                "tests passed",
            )
            .expect("tested");
        memory
            .record_human_feedback(human(), FeedbackDecision::Approve, "approved", 130)
            .expect("approved");
        let task_id = memory.task_id;
        assert_eq!(
            retrieve_promoted(&[memory.clone()], &memory.scope, task_id)
                .expect("retrieval")
                .len(),
            1
        );
        assert!(
            retrieve_promoted(
                &[memory.clone()],
                &MemoryScope::new("repo://org/project", "revision-b").expect("scope"),
                task_id,
            )
            .expect("different revision")
            .is_empty()
        );
        assert!(
            retrieve_promoted(&[memory.clone()], &memory.scope, TaskId::new(),)
                .expect("different task")
                .is_empty()
        );
    }
}
