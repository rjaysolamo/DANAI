//! Privacy and lifecycle contracts for repository-derived engineering data.
//!
//! These contracts are provider- and storage-neutral. They describe decisions
//! and deletion progress; adapters must enforce them at every persistence,
//! retrieval, provider, cache, and export boundary.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::error::Error;
use std::fmt::{Display, Formatter};

pub const PRIVACY_SCHEMA_VERSION: u16 = 1;
pub const MAX_GOVERNANCE_ID_BYTES: usize = 256;
pub const MAX_DELETION_TARGETS: usize = 10_000;

/// Classification is assigned by a trusted operator or source adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataClassification {
    Unknown,
    Public,
    Private,
    Sensitive,
    Restricted,
}

/// Intended use of source or derived data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataOperation {
    Ingest,
    Retrieve,
    Memory,
    Evaluate,
    Train,
    ExternalProcess,
    Export,
}

/// Explicit facts required by the policy layer to decide whether an operation
/// may use a classified source. These booleans are claims, not capabilities;
/// callers must obtain private-source authorization independently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataAccessRequest {
    pub classification: DataClassification,
    pub operation: DataOperation,
    pub private_source_authorized: bool,
    pub sensitive_data_approved: bool,
    pub training_approved: bool,
    pub export_approved: bool,
    pub external_processing_approved: bool,
}

/// A fail-closed result suitable for audit metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataAccessDecision {
    Allowed,
    DeniedUnclassifiedData,
    DeniedPrivateSource,
    DeniedSensitiveData,
    DeniedRestrictedData,
    DeniedTraining,
    DeniedExport,
    DeniedExternalProcessing,
}

/// Applies conservative classification rules. This is a domain rule helper,
/// not an authorization boundary: the policy adapter must validate the
/// authorization facts and issue its own capability before performing I/O.
#[must_use]
pub fn decide_data_access(request: DataAccessRequest) -> DataAccessDecision {
    if request.classification == DataClassification::Unknown {
        return DataAccessDecision::DeniedUnclassifiedData;
    }

    if request.classification == DataClassification::Restricted {
        return DataAccessDecision::DeniedRestrictedData;
    }

    if request.classification == DataClassification::Private && !request.private_source_authorized {
        return DataAccessDecision::DeniedPrivateSource;
    }

    if request.classification == DataClassification::Sensitive {
        if !request.sensitive_data_approved {
            return DataAccessDecision::DeniedSensitiveData;
        }
        if request.operation == DataOperation::ExternalProcess {
            return DataAccessDecision::DeniedExternalProcessing;
        }
    }

    if request.operation == DataOperation::Train && !request.training_approved {
        return DataAccessDecision::DeniedTraining;
    }

    if request.operation == DataOperation::Export && !request.export_approved {
        return DataAccessDecision::DeniedExport;
    }

    if request.operation == DataOperation::ExternalProcess && !request.external_processing_approved
    {
        return DataAccessDecision::DeniedExternalProcessing;
    }

    DataAccessDecision::Allowed
}

/// Optional age and absolute-time retention limits. A missing limit means the
/// caller must apply a separately documented retention schedule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetentionPolicy {
    pub max_age_ms: Option<u64>,
    pub retain_until_unix_ms: Option<u64>,
}

impl RetentionPolicy {
    pub fn validate(&self) -> Result<(), PrivacyError> {
        if self.max_age_ms == Some(0) {
            return Err(PrivacyError::InvalidRetentionPolicy);
        }
        if self.max_age_ms.is_none() && self.retain_until_unix_ms.is_none() {
            return Err(PrivacyError::UnboundedRetention);
        }
        Ok(())
    }

    pub fn is_expired(
        &self,
        created_at_unix_ms: u64,
        now_unix_ms: u64,
    ) -> Result<bool, PrivacyError> {
        self.validate()?;
        if now_unix_ms < created_at_unix_ms {
            return Err(PrivacyError::InvalidTimestamp);
        }

        let age_expired = self
            .max_age_ms
            .is_some_and(|max_age| now_unix_ms.saturating_sub(created_at_unix_ms) >= max_age);
        let absolute_expired = self
            .retain_until_unix_ms
            .is_some_and(|deadline| now_unix_ms >= deadline);

        Ok(age_expired || absolute_expired)
    }
}

/// Storage or processing artifacts derived from a source.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeletionTarget {
    pub kind: DerivedDataKind,
    pub id: String,
}

/// Derived locations that must be considered during deletion propagation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DerivedDataKind {
    RawSource,
    EvidenceChunk,
    Embedding,
    RetrievalIndex,
    CacheEntry,
    MemoryRecord,
    EvaluationExample,
    DatasetExport,
}

/// Result reported by the adapter responsible for one deletion target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeletionTargetStatus {
    Pending,
    Deleted,
    NotFound,
    Blocked,
}

/// Returns whether a deletion target may move from its current status.
///
/// Confirmed deleted/not-found outcomes are terminal. A blocked target can
/// return to a confirmed result after an adapter retry.
#[must_use]
pub const fn deletion_status_transition_allowed(
    current: DeletionTargetStatus,
    next: DeletionTargetStatus,
) -> bool {
    matches!(
        (current, next),
        (
            DeletionTargetStatus::Pending,
            DeletionTargetStatus::Deleted
                | DeletionTargetStatus::NotFound
                | DeletionTargetStatus::Blocked
        ) | (
            DeletionTargetStatus::Blocked,
            DeletionTargetStatus::Deleted | DeletionTargetStatus::NotFound
        )
    )
}

/// A bounded, auditable request to invalidate source data and derived artifacts.
/// The storage adapter owns execution and must persist progress durably.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeletionRequest {
    pub schema_version: u16,
    pub request_id: String,
    pub source_id: String,
    pub requested_by: String,
    pub requested_at_unix_ms: u64,
    pub targets: Vec<DeletionTarget>,
    pub statuses: Vec<DeletionTargetStatus>,
}

impl DeletionRequest {
    pub fn new(
        request_id: impl Into<String>,
        source_id: impl Into<String>,
        requested_by: impl Into<String>,
        requested_at_unix_ms: u64,
        targets: Vec<DeletionTarget>,
    ) -> Result<Self, PrivacyError> {
        let request = Self {
            schema_version: PRIVACY_SCHEMA_VERSION,
            request_id: request_id.into(),
            source_id: source_id.into(),
            requested_by: requested_by.into(),
            requested_at_unix_ms,
            statuses: vec![DeletionTargetStatus::Pending; targets.len()],
            targets,
        };
        request.validate()?;
        Ok(request)
    }

    pub fn validate(&self) -> Result<(), PrivacyError> {
        if self.schema_version != PRIVACY_SCHEMA_VERSION {
            return Err(PrivacyError::UnsupportedSchemaVersion);
        }
        validate_id(&self.request_id)?;
        validate_id(&self.source_id)?;
        validate_id(&self.requested_by)?;
        if self.targets.is_empty()
            || self.targets.len() > MAX_DELETION_TARGETS
            || self.targets.len() != self.statuses.len()
        {
            return Err(PrivacyError::InvalidDeletionRequest);
        }

        let mut unique = BTreeSet::new();
        for target in &self.targets {
            validate_id(&target.id)?;
            if !unique.insert((target.kind, target.id.as_str())) {
                return Err(PrivacyError::DuplicateDeletionTarget);
            }
        }
        Ok(())
    }

    /// Updates one target result using the monotonic deletion state machine.
    ///
    /// Pending may become deleted, not-found, or blocked. Blocked may be
    /// resolved to deleted or not-found after a retry. Confirmed terminal
    /// results cannot be overwritten.
    pub fn record_status(
        &mut self,
        target_index: usize,
        status: DeletionTargetStatus,
    ) -> Result<(), PrivacyError> {
        self.validate()?;
        let Some(current) = self.statuses.get_mut(target_index) else {
            return Err(PrivacyError::InvalidDeletionTarget);
        };
        if !deletion_status_transition_allowed(*current, status) {
            return Err(PrivacyError::InvalidDeletionTransition);
        }
        *current = status;
        Ok(())
    }

    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.statuses.iter().all(|status| {
            matches!(
                status,
                DeletionTargetStatus::Deleted | DeletionTargetStatus::NotFound
            )
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrivacyError {
    InvalidIdentifier,
    InvalidRetentionPolicy,
    UnboundedRetention,
    InvalidTimestamp,
    InvalidDeletionRequest,
    InvalidDeletionTarget,
    InvalidDeletionTransition,
    DuplicateDeletionTarget,
    UnsupportedSchemaVersion,
}

impl Display for PrivacyError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "privacy governance validation failed: {self:?}")
    }
}

impl Error for PrivacyError {}

fn validate_id(value: &str) -> Result<(), PrivacyError> {
    if value.trim().is_empty()
        || value.len() > MAX_GOVERNANCE_ID_BYTES
        || value.chars().any(char::is_control)
    {
        return Err(PrivacyError::InvalidIdentifier);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(classification: DataClassification, operation: DataOperation) -> DataAccessRequest {
        DataAccessRequest {
            classification,
            operation,
            private_source_authorized: false,
            sensitive_data_approved: false,
            training_approved: false,
            export_approved: false,
            external_processing_approved: false,
        }
    }

    #[test]
    fn unknown_classification_is_denied_for_every_operation_even_with_approvals() {
        for operation in [
            DataOperation::Ingest,
            DataOperation::Retrieve,
            DataOperation::Memory,
            DataOperation::Evaluate,
            DataOperation::Train,
            DataOperation::ExternalProcess,
            DataOperation::Export,
        ] {
            let request = DataAccessRequest {
                classification: DataClassification::Unknown,
                operation,
                private_source_authorized: true,
                sensitive_data_approved: true,
                training_approved: true,
                export_approved: true,
                external_processing_approved: true,
            };
            assert_eq!(
                decide_data_access(request),
                DataAccessDecision::DeniedUnclassifiedData
            );
        }
    }

    #[test]
    fn private_and_external_access_are_denied_without_separate_approval() {
        assert_eq!(
            decide_data_access(request(DataClassification::Private, DataOperation::Ingest)),
            DataAccessDecision::DeniedPrivateSource
        );
        assert_eq!(
            decide_data_access(request(
                DataClassification::Public,
                DataOperation::ExternalProcess
            )),
            DataAccessDecision::DeniedExternalProcessing
        );
    }

    #[test]
    fn restricted_data_is_always_denied_and_sensitive_data_stays_local() {
        let mut restricted = request(DataClassification::Restricted, DataOperation::Retrieve);
        restricted.private_source_authorized = true;
        restricted.sensitive_data_approved = true;
        restricted.training_approved = true;
        restricted.export_approved = true;
        restricted.external_processing_approved = true;
        assert_eq!(
            decide_data_access(restricted),
            DataAccessDecision::DeniedRestrictedData
        );

        let mut sensitive = request(
            DataClassification::Sensitive,
            DataOperation::ExternalProcess,
        );
        sensitive.sensitive_data_approved = true;
        sensitive.external_processing_approved = true;
        assert_eq!(
            decide_data_access(sensitive),
            DataAccessDecision::DeniedExternalProcessing
        );
    }

    #[test]
    fn private_source_requires_authorization_and_external_opt_in() {
        let mut private = request(DataClassification::Private, DataOperation::Ingest);
        private.private_source_authorized = true;
        assert_eq!(decide_data_access(private), DataAccessDecision::Allowed);

        private.operation = DataOperation::ExternalProcess;
        assert_eq!(
            decide_data_access(private),
            DataAccessDecision::DeniedExternalProcessing
        );
        private.external_processing_approved = true;
        assert_eq!(decide_data_access(private), DataAccessDecision::Allowed);
    }

    #[test]
    fn training_and_export_require_separate_explicit_approval() {
        let training = request(DataClassification::Public, DataOperation::Train);
        assert_eq!(
            decide_data_access(training),
            DataAccessDecision::DeniedTraining
        );

        let export = request(DataClassification::Public, DataOperation::Export);
        assert_eq!(decide_data_access(export), DataAccessDecision::DeniedExport);

        let approved_training = DataAccessRequest {
            training_approved: true,
            ..training
        };
        let approved_export = DataAccessRequest {
            export_approved: true,
            ..export
        };
        assert_eq!(
            decide_data_access(approved_training),
            DataAccessDecision::Allowed
        );
        assert_eq!(
            decide_data_access(approved_export),
            DataAccessDecision::Allowed
        );
    }

    #[test]
    fn retention_expiry_is_deterministic_and_rejects_unbounded_policy() {
        let policy = RetentionPolicy {
            max_age_ms: Some(100),
            retain_until_unix_ms: None,
        };
        assert!(!policy.is_expired(1_000, 1_099).expect("before expiry"));
        assert!(policy.is_expired(1_000, 1_100).expect("at expiry"));
        assert_eq!(
            RetentionPolicy {
                max_age_ms: None,
                retain_until_unix_ms: None
            }
            .validate(),
            Err(PrivacyError::UnboundedRetention)
        );
        assert_eq!(
            policy.is_expired(1_000, 999),
            Err(PrivacyError::InvalidTimestamp)
        );
    }

    #[test]
    fn deletion_status_transitions_are_monotonic() {
        let mut deletion = DeletionRequest::new(
            "request-transitions",
            "source-transitions",
            "operator",
            1_000,
            vec![DeletionTarget {
                kind: DerivedDataKind::RetrievalIndex,
                id: "index-entry".to_owned(),
            }],
        )
        .expect("valid request");

        assert_eq!(
            deletion.record_status(0, DeletionTargetStatus::Blocked),
            Ok(())
        );
        assert_eq!(
            deletion.record_status(0, DeletionTargetStatus::Deleted),
            Ok(())
        );
        assert_eq!(
            deletion.record_status(0, DeletionTargetStatus::Blocked),
            Err(PrivacyError::InvalidDeletionTransition)
        );
        assert_eq!(
            deletion.record_status(0, DeletionTargetStatus::Pending),
            Err(PrivacyError::InvalidDeletionTransition)
        );
        assert_eq!(
            deletion.record_status(0, DeletionTargetStatus::NotFound),
            Err(PrivacyError::InvalidDeletionTransition)
        );
        assert!(deletion.is_complete());
    }

    #[test]
    fn deletion_status_rejects_terminal_self_transitions() {
        for terminal in [
            DeletionTargetStatus::Deleted,
            DeletionTargetStatus::NotFound,
        ] {
            let mut deletion = DeletionRequest::new(
                "request-terminal",
                "source-terminal",
                "operator",
                1_000,
                vec![DeletionTarget {
                    kind: DerivedDataKind::MemoryRecord,
                    id: "memory-entry".to_owned(),
                }],
            )
            .expect("valid request");
            assert_eq!(deletion.record_status(0, terminal), Ok(()));
            assert_eq!(
                deletion.record_status(0, terminal),
                Err(PrivacyError::InvalidDeletionTransition)
            );
        }
    }

    #[test]
    fn deletion_is_complete_only_after_every_target_is_gone() {
        let mut deletion = DeletionRequest::new(
            "request-1",
            "source-1",
            "operator",
            1_000,
            vec![
                DeletionTarget {
                    kind: DerivedDataKind::RawSource,
                    id: "source-1".to_owned(),
                },
                DeletionTarget {
                    kind: DerivedDataKind::DatasetExport,
                    id: "dataset-1".to_owned(),
                },
            ],
        )
        .expect("valid deletion request");

        assert!(!deletion.is_complete());
        deletion
            .record_status(0, DeletionTargetStatus::Deleted)
            .expect("source deleted");
        deletion
            .record_status(1, DeletionTargetStatus::Blocked)
            .expect("dataset blocked");
        assert!(!deletion.is_complete());
        deletion
            .record_status(1, DeletionTargetStatus::NotFound)
            .expect("dataset absent");
        assert!(deletion.is_complete());
    }

    #[test]
    fn deletion_rejects_duplicate_targets_and_invalid_indices() {
        let duplicate = DeletionRequest::new(
            "request-1",
            "source-1",
            "operator",
            1_000,
            vec![
                DeletionTarget {
                    kind: DerivedDataKind::Embedding,
                    id: "embedding-1".to_owned(),
                },
                DeletionTarget {
                    kind: DerivedDataKind::Embedding,
                    id: "embedding-1".to_owned(),
                },
            ],
        );
        assert_eq!(
            duplicate.expect_err("duplicate target"),
            PrivacyError::DuplicateDeletionTarget
        );

        let mut deletion = DeletionRequest::new(
            "request-2",
            "source-2",
            "operator",
            1_000,
            vec![DeletionTarget {
                kind: DerivedDataKind::RawSource,
                id: "source-2".to_owned(),
            }],
        )
        .expect("valid deletion request");
        assert_eq!(
            deletion.record_status(1, DeletionTargetStatus::Deleted),
            Err(PrivacyError::InvalidDeletionTarget)
        );
    }
}
