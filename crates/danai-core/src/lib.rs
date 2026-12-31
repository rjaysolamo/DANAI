//! Stable domain types shared across DANAI.

#![forbid(unsafe_code)]

pub mod diagnostics;
pub mod evaluation;
pub mod git;
pub mod knowledge;
pub mod memory;
pub mod privacy;
pub mod retrieval;

use serde::{Deserialize, Serialize};
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::str::FromStr;
use uuid::Uuid;

/// Stable identifier for one DANAI task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TaskId(Uuid);

impl TaskId {
    /// Creates a new, globally unique task identifier.
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    /// Returns the underlying UUID.
    #[must_use]
    pub const fn as_uuid(&self) -> &Uuid {
        &self.0
    }
}

impl Default for TaskId {
    fn default() -> Self {
        Self::new()
    }
}

impl Display for TaskId {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        Display::fmt(&self.0, formatter)
    }
}

impl FromStr for TaskId {
    type Err = uuid::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(value).map(Self)
    }
}

/// Lifecycle state of an engineering task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Queued,
    Running,
    AwaitingApproval,
    Succeeded,
    Failed,
    Cancelled,
}

/// A compact, provider-neutral view of a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskSummary {
    pub id: TaskId,
    pub status: TaskStatus,
    pub description: String,
}

/// Events that may be used to request a task lifecycle transition.
///
/// These events are deliberately data-only. They do not authorize shell
/// execution, filesystem writes, network access, or remote repository changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskEvent {
    Start,
    RequireApproval,
    Approve,
    Reject,
    Succeed,
    Fail,
    Cancel,
}

/// The only legal lifecycle transition outcomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskTransition {
    pub from: TaskStatus,
    pub event: TaskEvent,
    pub to: TaskStatus,
}

/// Reason a transition request was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransitionErrorKind {
    InvalidTransition,
    TerminalState,
}

/// Typed lifecycle transition error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransitionError {
    pub kind: TransitionErrorKind,
    from: TaskStatus,
    event: TaskEvent,
}

impl Display for TransitionError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "task event {:?} is not allowed from state {:?}",
            self.event, self.from
        )
    }
}

impl Error for TransitionError {}

impl TaskStatus {
    /// Calculates the next state without performing any side effects.
    pub fn transition(self, event: TaskEvent) -> Result<Self, TransitionError> {
        let next = match (self, event) {
            (Self::Queued, TaskEvent::Start) => Self::Running,
            (Self::Queued, TaskEvent::Cancel) => Self::Cancelled,
            (Self::Running, TaskEvent::RequireApproval) => Self::AwaitingApproval,
            (Self::Running, TaskEvent::Succeed) => Self::Succeeded,
            (Self::Running, TaskEvent::Fail) => Self::Failed,
            (Self::Running, TaskEvent::Cancel) => Self::Cancelled,
            (Self::AwaitingApproval, TaskEvent::Approve) => Self::Running,
            (Self::AwaitingApproval, TaskEvent::Reject) => Self::Cancelled,
            (Self::AwaitingApproval, TaskEvent::Cancel) => Self::Cancelled,
            (Self::Succeeded | Self::Failed | Self::Cancelled, _) => {
                return Err(TransitionError {
                    kind: TransitionErrorKind::TerminalState,
                    from: self,
                    event,
                });
            }
            _ => {
                return Err(TransitionError {
                    kind: TransitionErrorKind::InvalidTransition,
                    from: self,
                    event,
                });
            }
        };
        Ok(next)
    }

    /// Returns true once no further lifecycle transition is possible.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }
}

/// Stable identifier for one audit event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AuditEventId(Uuid);

impl AuditEventId {
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for AuditEventId {
    fn default() -> Self {
        Self::new()
    }
}

/// Bounded, redaction-friendly audit metadata for one lifecycle transition.
///
/// This record intentionally excludes prompt contents, tool arguments, file
/// contents, credentials, and raw provider output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskAuditEvent {
    pub id: AuditEventId,
    pub task_id: TaskId,
    pub from: TaskStatus,
    pub event: TaskEvent,
    pub to: TaskStatus,
    pub actor: String,
    pub occurred_at_unix_ms: u64,
    pub correlation_id: Option<String>,
}

impl TaskAuditEvent {
    pub const MAX_ACTOR_BYTES: usize = 128;
    pub const MAX_CORRELATION_ID_BYTES: usize = 128;

    /// Builds an audit event only when metadata is safe to retain.
    pub fn new(
        task_id: TaskId,
        from: TaskStatus,
        event: TaskEvent,
        actor: String,
        occurred_at_unix_ms: u64,
        correlation_id: Option<String>,
    ) -> Result<Self, AuditEventError> {
        if actor.trim().is_empty()
            || actor.len() > Self::MAX_ACTOR_BYTES
            || actor.chars().any(char::is_control)
        {
            return Err(AuditEventError::InvalidActor);
        }
        if correlation_id.as_ref().is_some_and(|value| {
            value.trim().is_empty()
                || value.len() > Self::MAX_CORRELATION_ID_BYTES
                || value.chars().any(char::is_control)
        }) {
            return Err(AuditEventError::InvalidCorrelationId);
        }
        let to = from
            .transition(event)
            .map_err(AuditEventError::InvalidTransition)?;
        Ok(Self {
            id: AuditEventId::new(),
            task_id,
            from,
            event,
            to,
            actor,
            occurred_at_unix_ms,
            correlation_id,
        })
    }
}

/// Errors creating redacted lifecycle audit metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuditEventError {
    InvalidActor,
    InvalidCorrelationId,
    InvalidTransition(TransitionError),
}

impl Display for AuditEventError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidActor => write!(formatter, "audit actor is empty, oversized, or invalid"),
            Self::InvalidCorrelationId => {
                write!(
                    formatter,
                    "audit correlation ID is empty, oversized, or invalid"
                )
            }
            Self::InvalidTransition(error) => Display::fmt(error, formatter),
        }
    }
}

impl Error for AuditEventError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_ids_are_unique() {
        assert_ne!(TaskId::new(), TaskId::new());
    }

    #[test]
    fn task_status_has_expected_lifecycle_variants() {
        assert_ne!(TaskStatus::Queued, TaskStatus::Running);
        assert_ne!(TaskStatus::AwaitingApproval, TaskStatus::Succeeded);
    }

    #[test]
    fn permits_only_explicit_task_lifecycle_transitions() {
        assert_eq!(
            TaskStatus::Queued.transition(TaskEvent::Start),
            Ok(TaskStatus::Running)
        );
        assert_eq!(
            TaskStatus::Running.transition(TaskEvent::RequireApproval),
            Ok(TaskStatus::AwaitingApproval)
        );
        assert_eq!(
            TaskStatus::AwaitingApproval.transition(TaskEvent::Approve),
            Ok(TaskStatus::Running)
        );
        assert_eq!(
            TaskStatus::AwaitingApproval.transition(TaskEvent::Reject),
            Ok(TaskStatus::Cancelled)
        );
        assert_eq!(
            TaskStatus::Running.transition(TaskEvent::Succeed),
            Ok(TaskStatus::Succeeded)
        );
    }

    #[test]
    fn rejects_skipping_approval_and_invalid_terminal_transitions() {
        assert_eq!(
            TaskStatus::Queued
                .transition(TaskEvent::Succeed)
                .unwrap_err()
                .kind,
            TransitionErrorKind::InvalidTransition
        );
        assert_eq!(
            TaskStatus::AwaitingApproval
                .transition(TaskEvent::Succeed)
                .unwrap_err()
                .kind,
            TransitionErrorKind::InvalidTransition
        );
        assert_eq!(
            TaskStatus::Succeeded
                .transition(TaskEvent::Start)
                .unwrap_err()
                .kind,
            TransitionErrorKind::TerminalState
        );
        assert_eq!(
            TaskStatus::Failed
                .transition(TaskEvent::Cancel)
                .unwrap_err()
                .kind,
            TransitionErrorKind::TerminalState
        );
    }

    #[test]
    fn terminal_states_have_no_outgoing_transitions() {
        for state in [
            TaskStatus::Succeeded,
            TaskStatus::Failed,
            TaskStatus::Cancelled,
        ] {
            assert!(state.is_terminal());
            for event in [
                TaskEvent::Start,
                TaskEvent::RequireApproval,
                TaskEvent::Approve,
                TaskEvent::Reject,
                TaskEvent::Succeed,
                TaskEvent::Fail,
                TaskEvent::Cancel,
            ] {
                assert!(state.transition(event).is_err());
            }
        }
    }

    #[test]
    fn creates_audit_event_only_for_valid_transitions_and_bounded_metadata() {
        let task_id = TaskId::new();
        let event = TaskAuditEvent::new(
            task_id,
            TaskStatus::Queued,
            TaskEvent::Start,
            "operator:local".to_owned(),
            1_800_000_000_000,
            Some("trace-123".to_owned()),
        )
        .expect("valid audit event");
        assert_eq!(event.task_id, task_id);
        assert_eq!(event.to, TaskStatus::Running);
        assert_eq!(event.from, TaskStatus::Queued);
        assert_eq!(event.actor, "operator:local");
        assert_eq!(event.correlation_id.as_deref(), Some("trace-123"));
    }

    #[test]
    fn rejects_invalid_audit_metadata_and_unapproved_events() {
        assert_eq!(
            TaskAuditEvent::new(
                TaskId::new(),
                TaskStatus::Queued,
                TaskEvent::Start,
                " ".to_owned(),
                1,
                None
            )
            .unwrap_err(),
            AuditEventError::InvalidActor
        );
        assert_eq!(
            TaskAuditEvent::new(
                TaskId::new(),
                TaskStatus::Queued,
                TaskEvent::Start,
                "operator".to_owned(),
                1,
                Some("bad\ntrace".to_owned())
            )
            .unwrap_err(),
            AuditEventError::InvalidCorrelationId
        );
        assert!(matches!(
            TaskAuditEvent::new(
                TaskId::new(),
                TaskStatus::Queued,
                TaskEvent::Succeed,
                "operator".to_owned(),
                1,
                None
            ),
            Err(AuditEventError::InvalidTransition(_))
        ));
    }
}
