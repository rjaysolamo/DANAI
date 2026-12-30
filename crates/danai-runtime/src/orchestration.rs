//! Durable-checkpoint orchestration state machine for validated engineering plans.
//!
//! This module schedules data-only plan steps. Execution remains the responsibility
//! of the typed tool gateway and the host's task/approval services.

#![forbid(unsafe_code)]

use danai_core::{TaskId, TaskStatus, TaskSummary};
use danai_planner::{EngineeringPlan, PlanStep};
use danai_task_store::{TaskCheckpointStore, TaskStore};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt::{Display, Formatter};

pub const CHECKPOINT_SCHEMA_VERSION: u32 = 1;
pub const MAX_CHECKPOINT_BYTES: usize = 1024 * 1024;
pub const MAX_RETRY_ATTEMPTS: u32 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestrationLimits {
    pub max_concurrency: usize,
    pub max_attempts_per_step: u32,
    pub max_total_attempts: u32,
    pub max_step_duration_ms: u64,
    pub max_run_duration_ms: u64,
}

impl OrchestrationLimits {
    pub fn validate(self) -> Result<Self, OrchestrationError> {
        if self.max_concurrency == 0
            || self.max_concurrency > 8
            || self.max_attempts_per_step == 0
            || self.max_attempts_per_step > MAX_RETRY_ATTEMPTS
            || self.max_total_attempts == 0
            || self.max_total_attempts > 256
            || self.max_step_duration_ms == 0
            || self.max_run_duration_ms == 0
        {
            return Err(OrchestrationError::InvalidLimits);
        }
        Ok(self)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Ready,
    Running,
    Paused,
    Succeeded,
    Failed,
    Cancelled,
    TimedOut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockReason {
    DependencyFailed,
    RunDeadlineExceeded,
    AttemptBudgetExhausted,
    RunCancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureReason {
    ExecutionFailed,
    StepTimedOut,
    RetryExhausted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum StepState {
    Pending {
        attempts: u32,
    },
    Running {
        attempt: u32,
        started_at_unix_ms: u64,
        deadline_at_unix_ms: u64,
    },
    Succeeded {
        attempts: u32,
    },
    Failed {
        attempts: u32,
        reason: FailureReason,
    },
    Blocked {
        reason: BlockReason,
    },
    Cancelled,
}

impl StepState {
    fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Succeeded { .. } | Self::Failed { .. } | Self::Blocked { .. } | Self::Cancelled
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestrationCheckpoint {
    pub schema_version: u32,
    pub plan: EngineeringPlan,
    pub limits: OrchestrationLimits,
    pub created_at_unix_ms: u64,
    pub run_deadline_unix_ms: u64,
    pub paused: bool,
    pub cancelled: bool,
    pub timed_out: bool,
    pub steps: BTreeMap<String, StepState>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchBatch {
    pub steps: Vec<PlanStep>,
    pub status: RunStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrchestrationError {
    InvalidPlan(String),
    InvalidLimits,
    InvalidCheckpoint,
    CheckpointTooLarge,
    UnknownStep,
    StepNotRunning,
    InvalidTimestamp,
    AlreadyTerminal,
    TaskNotRunning,
    MissingCheckpoint,
    Persistence(String),
}

impl Display for OrchestrationError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidPlan(message) => write!(formatter, "invalid plan: {message}"),
            Self::InvalidLimits => write!(formatter, "orchestration limits are invalid"),
            Self::InvalidCheckpoint => write!(formatter, "orchestration checkpoint is invalid"),
            Self::CheckpointTooLarge => {
                write!(formatter, "orchestration checkpoint exceeds its size limit")
            }
            Self::UnknownStep => write!(formatter, "plan step does not exist"),
            Self::StepNotRunning => write!(formatter, "plan step is not currently running"),
            Self::InvalidTimestamp => write!(formatter, "timestamp is invalid or moved backwards"),
            Self::AlreadyTerminal => write!(formatter, "orchestration run is already terminal"),
            Self::TaskNotRunning => write!(
                formatter,
                "task must be running to persist or restore an orchestration checkpoint"
            ),
            Self::MissingCheckpoint => {
                write!(formatter, "task has no persisted orchestration checkpoint")
            }
            Self::Persistence(message) => {
                write!(
                    formatter,
                    "orchestration checkpoint persistence failed: {message}"
                )
            }
        }
    }
}

impl Error for OrchestrationError {}

/// Scheduler core. Persist `checkpoint_bytes()` through the existing task-store
/// persistence boundary after every state-changing operation; restore from those
/// bytes after restart. It never invokes tools or authorizes side effects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanOrchestrator {
    checkpoint: OrchestrationCheckpoint,
}

impl PlanOrchestrator {
    pub fn new(
        plan: EngineeringPlan,
        limits: OrchestrationLimits,
        now_unix_ms: u64,
    ) -> Result<Self, OrchestrationError> {
        plan.validate()
            .map_err(|error| OrchestrationError::InvalidPlan(error.to_string()))?;
        let limits = limits.validate()?;
        let run_deadline_unix_ms = now_unix_ms
            .checked_add(limits.max_run_duration_ms)
            .ok_or(OrchestrationError::InvalidTimestamp)?;
        let steps = plan
            .steps
            .iter()
            .map(|step| (step.id.clone(), StepState::Pending { attempts: 0 }))
            .collect();
        Ok(Self {
            checkpoint: OrchestrationCheckpoint {
                schema_version: CHECKPOINT_SCHEMA_VERSION,
                plan,
                limits,
                created_at_unix_ms: now_unix_ms,
                run_deadline_unix_ms,
                paused: false,
                cancelled: false,
                timed_out: false,
                steps,
            },
        })
    }

    pub fn restore(bytes: &[u8]) -> Result<Self, OrchestrationError> {
        if bytes.len() > MAX_CHECKPOINT_BYTES {
            return Err(OrchestrationError::CheckpointTooLarge);
        }
        let checkpoint: OrchestrationCheckpoint =
            serde_json::from_slice(bytes).map_err(|_| OrchestrationError::InvalidCheckpoint)?;
        checkpoint
            .plan
            .validate()
            .map_err(|_| OrchestrationError::InvalidCheckpoint)?;
        checkpoint.limits.validate()?;
        if checkpoint.schema_version != CHECKPOINT_SCHEMA_VERSION
            || checkpoint.run_deadline_unix_ms <= checkpoint.created_at_unix_ms
            || checkpoint.steps.len() != checkpoint.plan.steps.len()
            || checkpoint
                .plan
                .steps
                .iter()
                .any(|step| !checkpoint.steps.contains_key(&step.id))
            || checkpoint
                .steps
                .keys()
                .any(|id| !checkpoint.plan.steps.iter().any(|step| &step.id == id))
            || (checkpoint.paused && checkpoint.cancelled)
        {
            return Err(OrchestrationError::InvalidCheckpoint);
        }
        for (id, state) in &checkpoint.steps {
            if let StepState::Running {
                attempt,
                started_at_unix_ms,
                deadline_at_unix_ms,
            } = state
            {
                if *attempt == 0
                    || *attempt > checkpoint.limits.max_attempts_per_step
                    || started_at_unix_ms < &checkpoint.created_at_unix_ms
                    || deadline_at_unix_ms <= started_at_unix_ms
                    || !checkpoint.steps.contains_key(id)
                {
                    return Err(OrchestrationError::InvalidCheckpoint);
                }
            }
        }
        Ok(Self { checkpoint })
    }

    pub fn checkpoint_bytes(&self) -> Result<Vec<u8>, OrchestrationError> {
        let bytes = serde_json::to_vec(&self.checkpoint)
            .map_err(|_| OrchestrationError::InvalidCheckpoint)?;
        if bytes.len() > MAX_CHECKPOINT_BYTES {
            return Err(OrchestrationError::CheckpointTooLarge);
        }
        Ok(bytes)
    }

    /// Persists the current scheduler snapshot for an existing running task.
    ///
    /// The task lifecycle ledger is checked before writing. The checkpoint store
    /// uses a separate atomically replaced, checksummed file so large snapshots
    /// do not weaken the lifecycle ledger's per-record bounds.
    pub fn persist_for_task(
        &self,
        task_store: &TaskStore,
        checkpoint_store: &TaskCheckpointStore,
        task_id: TaskId,
    ) -> Result<(), OrchestrationError> {
        let task = task_store
            .get(task_id)
            .map_err(|error| OrchestrationError::Persistence(error.to_string()))?;
        if task.status != TaskStatus::Running {
            return Err(OrchestrationError::TaskNotRunning);
        }
        let bytes = self.checkpoint_bytes()?;
        checkpoint_store
            .save(task_id, &bytes)
            .map_err(|error| OrchestrationError::Persistence(error.to_string()))
    }

    /// Restores a scheduler snapshot only for an existing running task.
    ///
    /// A restored Running step remains in-flight and is not redispatched by
    /// this method; the host must reconcile its side-effect outcome first.
    pub fn restore_for_task(
        task_store: &TaskStore,
        checkpoint_store: &TaskCheckpointStore,
        task_id: TaskId,
    ) -> Result<Self, OrchestrationError> {
        let task = task_store
            .get(task_id)
            .map_err(|error| OrchestrationError::Persistence(error.to_string()))?;
        if task.status != TaskStatus::Running {
            return Err(OrchestrationError::TaskNotRunning);
        }
        let bytes = checkpoint_store
            .load(task_id)
            .map_err(|error| OrchestrationError::Persistence(error.to_string()))?
            .ok_or(OrchestrationError::MissingCheckpoint)?;
        Self::restore(&bytes)
    }

    /// Restores every running task in stable task-ID order.
    ///
    /// Queued and terminal tasks are ignored. A running task without a valid
    /// checkpoint fails the whole recovery operation; callers must not silently
    /// skip it and start dispatching other work as though recovery were complete.
    pub fn recover_running_tasks(
        task_store: &TaskStore,
        checkpoint_store: &TaskCheckpointStore,
    ) -> Result<Vec<(TaskSummary, Self)>, OrchestrationError> {
        let tasks = task_store
            .list()
            .map_err(|error| OrchestrationError::Persistence(error.to_string()))?;
        let mut recovered = Vec::new();
        for task in tasks {
            if task.status == TaskStatus::Running {
                let orchestrator = Self::restore_for_task(task_store, checkpoint_store, task.id)?;
                recovered.push((task, orchestrator));
            }
        }
        Ok(recovered)
    }

    #[must_use]
    pub fn status(&self) -> RunStatus {
        if self.checkpoint.cancelled {
            return RunStatus::Cancelled;
        }
        if self.checkpoint.timed_out {
            return RunStatus::TimedOut;
        }
        if self.checkpoint.paused {
            return RunStatus::Paused;
        }
        let states: Vec<&StepState> = self.checkpoint.steps.values().collect();
        if states.iter().any(|state| {
            matches!(
                state,
                StepState::Blocked {
                    reason: BlockReason::RunDeadlineExceeded
                }
            )
        }) {
            return RunStatus::TimedOut;
        }
        if states
            .iter()
            .all(|state| matches!(state, StepState::Succeeded { .. }))
        {
            return RunStatus::Succeeded;
        }
        if states
            .iter()
            .any(|state| matches!(state, StepState::Running { .. }))
        {
            return RunStatus::Running;
        }
        if states
            .iter()
            .any(|state| matches!(state, StepState::Pending { .. }))
        {
            return RunStatus::Ready;
        }
        if states
            .iter()
            .any(|state| matches!(state, StepState::Failed { .. } | StepState::Blocked { .. }))
        {
            return RunStatus::Failed;
        }
        RunStatus::Ready
    }

    #[must_use]
    pub fn step_states(&self) -> &BTreeMap<String, StepState> {
        &self.checkpoint.steps
    }

    pub fn pause(&mut self) -> Result<(), OrchestrationError> {
        self.ensure_active()?;
        self.checkpoint.paused = true;
        Ok(())
    }

    pub fn resume(&mut self) -> Result<(), OrchestrationError> {
        if self.checkpoint.cancelled || self.status().is_terminal() {
            return Err(OrchestrationError::AlreadyTerminal);
        }
        self.checkpoint.paused = false;
        Ok(())
    }

    pub fn cancel(&mut self) -> Result<(), OrchestrationError> {
        self.ensure_active()?;
        self.checkpoint.cancelled = true;
        for state in self.checkpoint.steps.values_mut() {
            if !state.is_terminal() {
                *state = StepState::Cancelled;
            }
        }
        Ok(())
    }

    /// Expires run/step deadlines and returns newly eligible work in stable ID order.
    pub fn dispatch_ready(
        &mut self,
        now_unix_ms: u64,
    ) -> Result<DispatchBatch, OrchestrationError> {
        self.advance_time(now_unix_ms)?;
        if self.checkpoint.paused || self.checkpoint.cancelled || self.status().is_terminal() {
            return Ok(DispatchBatch {
                steps: Vec::new(),
                status: self.status(),
            });
        }

        let running = self
            .checkpoint
            .steps
            .values()
            .filter(|state| matches!(state, StepState::Running { .. }))
            .count();
        let concurrency = self
            .checkpoint
            .limits
            .max_concurrency
            .min(self.checkpoint.plan.max_parallel_steps);
        let available = concurrency.saturating_sub(running);
        let total_attempts: u32 = self
            .checkpoint
            .steps
            .values()
            .map(|state| match state {
                StepState::Pending { attempts }
                | StepState::Succeeded { attempts }
                | StepState::Failed { attempts, .. } => *attempts,
                StepState::Running { attempt, .. } => *attempt,
                StepState::Blocked { .. } | StepState::Cancelled => 0,
            })
            .sum();

        if total_attempts >= self.checkpoint.limits.max_total_attempts {
            self.block_pending(BlockReason::AttemptBudgetExhausted);
            return Ok(DispatchBatch {
                steps: Vec::new(),
                status: self.status(),
            });
        }

        let completed: BTreeSet<String> = self
            .checkpoint
            .steps
            .iter()
            .filter_map(|(id, state)| {
                matches!(state, StepState::Succeeded { .. }).then_some(id.clone())
            })
            .collect();
        let mut ready: Vec<PlanStep> = self
            .checkpoint
            .plan
            .steps
            .iter()
            .filter(|step| {
                matches!(
                    self.checkpoint.steps.get(&step.id),
                    Some(StepState::Pending { .. })
                )
            })
            .filter(|step| {
                step.dependencies
                    .iter()
                    .all(|dependency| completed.contains(dependency))
            })
            .cloned()
            .collect();
        ready.sort_by(|left, right| left.id.cmp(&right.id));

        let remaining_budget = self
            .checkpoint
            .limits
            .max_total_attempts
            .saturating_sub(total_attempts);
        let count = available.min(ready.len()).min(remaining_budget as usize);
        let mut dispatched = Vec::with_capacity(count);
        for step in ready.into_iter().take(count) {
            let attempts = match self.checkpoint.steps.get(&step.id) {
                Some(StepState::Pending { attempts }) => *attempts,
                _ => return Err(OrchestrationError::InvalidCheckpoint),
            };
            let attempt = attempts
                .checked_add(1)
                .ok_or(OrchestrationError::InvalidCheckpoint)?;
            let deadline = now_unix_ms
                .checked_add(self.checkpoint.limits.max_step_duration_ms)
                .ok_or(OrchestrationError::InvalidTimestamp)?
                .min(self.checkpoint.run_deadline_unix_ms);
            self.checkpoint.steps.insert(
                step.id.clone(),
                StepState::Running {
                    attempt,
                    started_at_unix_ms: now_unix_ms,
                    deadline_at_unix_ms: deadline,
                },
            );
            dispatched.push(step);
        }
        self.block_failed_dependents();
        Ok(DispatchBatch {
            steps: dispatched,
            status: self.status(),
        })
    }

    pub fn complete_step(
        &mut self,
        step_id: &str,
        succeeded: bool,
        retryable: bool,
        now_unix_ms: u64,
    ) -> Result<RunStatus, OrchestrationError> {
        self.advance_time(now_unix_ms)?;
        let current = self
            .checkpoint
            .steps
            .get(step_id)
            .cloned()
            .ok_or(OrchestrationError::UnknownStep)?;
        let StepState::Running { attempt, .. } = current else {
            return Err(OrchestrationError::StepNotRunning);
        };
        if succeeded {
            self.checkpoint.steps.insert(
                step_id.to_owned(),
                StepState::Succeeded { attempts: attempt },
            );
        } else if retryable
            && attempt < self.checkpoint.limits.max_attempts_per_step
            && now_unix_ms < self.checkpoint.run_deadline_unix_ms
        {
            self.checkpoint
                .steps
                .insert(step_id.to_owned(), StepState::Pending { attempts: attempt });
        } else {
            self.checkpoint.steps.insert(
                step_id.to_owned(),
                StepState::Failed {
                    attempts: attempt,
                    reason: if retryable {
                        FailureReason::RetryExhausted
                    } else {
                        FailureReason::ExecutionFailed
                    },
                },
            );
        }
        self.block_failed_dependents();
        Ok(self.status())
    }

    fn advance_time(&mut self, now_unix_ms: u64) -> Result<(), OrchestrationError> {
        if now_unix_ms < self.checkpoint.created_at_unix_ms {
            return Err(OrchestrationError::InvalidTimestamp);
        }
        if self.checkpoint.cancelled || self.status().is_terminal() {
            return Ok(());
        }
        if now_unix_ms >= self.checkpoint.run_deadline_unix_ms {
            self.checkpoint.timed_out = true;
            for state in self.checkpoint.steps.values_mut() {
                let running_attempt = match state {
                    StepState::Running { attempt, .. } => Some(*attempt),
                    _ => None,
                };
                if let Some(attempt) = running_attempt {
                    *state = StepState::Failed {
                        attempts: attempt,
                        reason: FailureReason::StepTimedOut,
                    };
                } else if !state.is_terminal() {
                    *state = StepState::Blocked {
                        reason: BlockReason::RunDeadlineExceeded,
                    };
                }
            }
            return Ok(());
        }
        for state in self.checkpoint.steps.values_mut() {
            let expired = matches!(state, StepState::Running { deadline_at_unix_ms, .. } if now_unix_ms >= *deadline_at_unix_ms);
            if expired {
                let attempt = match state {
                    StepState::Running { attempt, .. } => *attempt,
                    _ => 0,
                };
                *state = if attempt < self.checkpoint.limits.max_attempts_per_step {
                    StepState::Pending { attempts: attempt }
                } else {
                    StepState::Failed {
                        attempts: attempt,
                        reason: FailureReason::RetryExhausted,
                    }
                };
            }
        }
        self.block_failed_dependents();
        Ok(())
    }

    fn block_failed_dependents(&mut self) {
        loop {
            let failed: BTreeSet<String> = self
                .checkpoint
                .steps
                .iter()
                .filter_map(|(id, state)| {
                    matches!(
                        state,
                        StepState::Failed { .. } | StepState::Blocked { .. } | StepState::Cancelled
                    )
                    .then_some(id.clone())
                })
                .collect();
            let mut changed = false;
            for step in &self.checkpoint.plan.steps {
                if matches!(
                    self.checkpoint.steps.get(&step.id),
                    Some(StepState::Pending { .. })
                ) && step
                    .dependencies
                    .iter()
                    .any(|dependency| failed.contains(dependency))
                {
                    self.checkpoint.steps.insert(
                        step.id.clone(),
                        StepState::Blocked {
                            reason: BlockReason::DependencyFailed,
                        },
                    );
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }

    fn block_pending(&mut self, reason: BlockReason) {
        for state in self.checkpoint.steps.values_mut() {
            if matches!(state, StepState::Pending { .. }) {
                *state = StepState::Blocked { reason };
            }
        }
    }

    fn ensure_active(&self) -> Result<(), OrchestrationError> {
        if self.checkpoint.cancelled || self.status().is_terminal() {
            Err(OrchestrationError::AlreadyTerminal)
        } else {
            Ok(())
        }
    }
}

impl RunStatus {
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Cancelled | Self::TimedOut
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use danai_planner::{PathScope, RiskLevel, VerificationCheck};

    fn plan() -> EngineeringPlan {
        EngineeringPlan {
            goal: "exercise scheduler".to_owned(),
            max_parallel_steps: 2,
            steps: vec![
                PlanStep {
                    id: "build".into(),
                    title: "Build".into(),
                    description: "Build the project".into(),
                    dependencies: vec![],
                    path_scopes: vec![PathScope {
                        path: "src".into(),
                        include_descendants: true,
                    }],
                    verification: vec![VerificationCheck::CargoCheck],
                    risk: RiskLevel::Low,
                },
                PlanStep {
                    id: "test".into(),
                    title: "Test".into(),
                    description: "Test the project".into(),
                    dependencies: vec!["build".into()],
                    path_scopes: vec![],
                    verification: vec![VerificationCheck::CargoTest],
                    risk: RiskLevel::Low,
                },
                PlanStep {
                    id: "lint".into(),
                    title: "Lint".into(),
                    description: "Lint the project".into(),
                    dependencies: vec![],
                    path_scopes: vec![],
                    verification: vec![VerificationCheck::CargoClippy],
                    risk: RiskLevel::Low,
                },
            ],
        }
    }

    fn limits() -> OrchestrationLimits {
        OrchestrationLimits {
            max_concurrency: 2,
            max_attempts_per_step: 2,
            max_total_attempts: 5,
            max_step_duration_ms: 100,
            max_run_duration_ms: 1_000,
        }
    }

    #[test]
    fn dispatches_only_dependency_ready_steps_with_bounded_concurrency() {
        let mut scheduler = PlanOrchestrator::new(plan(), limits(), 10).unwrap();
        let batch = scheduler.dispatch_ready(11).unwrap();
        assert_eq!(
            batch
                .steps
                .iter()
                .map(|step| step.id.as_str())
                .collect::<Vec<_>>(),
            vec!["build", "lint"]
        );
        assert!(scheduler.dispatch_ready(12).unwrap().steps.is_empty());
    }

    #[test]
    fn failed_dependency_blocks_descendants_and_does_not_dispatch_them() {
        let mut scheduler = PlanOrchestrator::new(plan(), limits(), 10).unwrap();
        scheduler.dispatch_ready(11).unwrap();
        scheduler.complete_step("build", false, false, 12).unwrap();
        assert!(matches!(
            scheduler.step_states()["test"],
            StepState::Blocked { .. }
        ));
        assert!(scheduler.dispatch_ready(13).unwrap().steps.is_empty());
    }

    #[test]
    fn retry_is_bounded_and_recovers_from_checkpoint() {
        let mut scheduler = PlanOrchestrator::new(plan(), limits(), 10).unwrap();
        scheduler.dispatch_ready(11).unwrap();
        scheduler.complete_step("build", false, true, 12).unwrap();
        let restored = PlanOrchestrator::restore(&scheduler.checkpoint_bytes().unwrap()).unwrap();
        assert_eq!(restored, scheduler);
        let batch = scheduler.dispatch_ready(13).unwrap();
        assert_eq!(
            batch
                .steps
                .iter()
                .map(|step| step.id.as_str())
                .collect::<Vec<_>>(),
            vec!["build"]
        );
        scheduler.complete_step("build", false, true, 14).unwrap();
        assert!(matches!(
            scheduler.step_states()["build"],
            StepState::Failed { .. }
        ));
    }

    #[test]
    fn pause_and_cancel_prevent_new_dispatch() {
        let mut scheduler = PlanOrchestrator::new(plan(), limits(), 10).unwrap();
        scheduler.pause().unwrap();
        assert!(scheduler.dispatch_ready(11).unwrap().steps.is_empty());
        scheduler.resume().unwrap();
        scheduler.cancel().unwrap();
        assert_eq!(scheduler.status(), RunStatus::Cancelled);
        assert!(scheduler.dispatch_ready(12).unwrap().steps.is_empty());
    }

    #[test]
    fn task_checkpoint_persists_and_restores_from_task_store() {
        use danai_core::TaskEvent;
        use danai_task_store::TaskStore;
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        let root = std::env::temp_dir().join(format!(
            "danai-orchestration-persistence-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let task_path = root.join("tasks.jsonl");
        let checkpoint_path = root.join("checkpoints.json");
        let task_store = TaskStore::open(&task_path).unwrap();
        let task = task_store
            .create("Run a validated plan", "operator", None)
            .unwrap();
        task_store
            .transition(task.id, TaskEvent::Start, "operator", None)
            .unwrap();

        let checkpoint_store = TaskCheckpointStore::open(&checkpoint_path).unwrap();
        let mut scheduler = PlanOrchestrator::new(plan(), limits(), 10).unwrap();
        scheduler.dispatch_ready(11).unwrap();
        scheduler
            .persist_for_task(&task_store, &checkpoint_store, task.id)
            .unwrap();

        let restored =
            PlanOrchestrator::restore_for_task(&task_store, &checkpoint_store, task.id).unwrap();
        assert_eq!(restored, scheduler);
        assert!(matches!(
            restored.step_states()["build"],
            StepState::Running { .. }
        ));

        drop(checkpoint_store);
        drop(task_store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recovers_all_running_tasks_and_ignores_queued_tasks_after_restart() {
        use danai_core::TaskEvent;
        use danai_task_store::TaskStore;
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        let root = std::env::temp_dir().join(format!(
            "danai-orchestration-recovery-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let task_path = root.join("tasks.jsonl");
        let checkpoint_path = root.join("checkpoints.json");
        let task_store = TaskStore::open(&task_path).unwrap();
        let first = task_store
            .create("First running task", "operator", None)
            .unwrap();
        let second = task_store
            .create("Second running task", "operator", None)
            .unwrap();
        let queued = task_store.create("Queued task", "operator", None).unwrap();
        for task in [&first, &second] {
            task_store
                .transition(task.id, TaskEvent::Start, "operator", None)
                .unwrap();
        }

        let checkpoint_store = TaskCheckpointStore::open(&checkpoint_path).unwrap();
        for (task, now) in [(&first, 10), (&second, 20)] {
            let mut scheduler = PlanOrchestrator::new(plan(), limits(), now).unwrap();
            scheduler.dispatch_ready(now + 1).unwrap();
            scheduler
                .persist_for_task(&task_store, &checkpoint_store, task.id)
                .unwrap();
        }

        drop(checkpoint_store);
        drop(task_store);

        let reopened_tasks = TaskStore::open_existing(&task_path).unwrap();
        let reopened_checkpoints = TaskCheckpointStore::open(&checkpoint_path).unwrap();
        let recovered =
            PlanOrchestrator::recover_running_tasks(&reopened_tasks, &reopened_checkpoints)
                .unwrap();

        assert_eq!(recovered.len(), 2);
        assert!(recovered.iter().all(|(task, scheduler)| {
            task.status == TaskStatus::Running
                && matches!(scheduler.step_states()["build"], StepState::Running { .. })
        }));
        assert!(recovered.iter().all(|(task, _)| task.id != queued.id));

        drop(reopened_checkpoints);
        drop(reopened_tasks);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn running_task_without_checkpoint_fails_recovery_closed() {
        use danai_core::TaskEvent;
        use danai_task_store::TaskStore;
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        let root = std::env::temp_dir().join(format!(
            "danai-orchestration-incomplete-recovery-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let task_store = TaskStore::open(root.join("tasks.jsonl")).unwrap();
        let task = task_store.create("Running task", "operator", None).unwrap();
        task_store
            .transition(task.id, TaskEvent::Start, "operator", None)
            .unwrap();
        let checkpoint_store = TaskCheckpointStore::open(root.join("checkpoints.json")).unwrap();

        assert_eq!(
            PlanOrchestrator::recover_running_tasks(&task_store, &checkpoint_store)
                .expect_err("missing checkpoint must stop recovery"),
            OrchestrationError::MissingCheckpoint
        );

        drop(checkpoint_store);
        drop(task_store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn refuses_checkpoint_persistence_for_non_running_task() {
        use danai_task_store::TaskStore;
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        let root = std::env::temp_dir().join(format!(
            "danai-orchestration-not-running-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let task_store = TaskStore::open(root.join("tasks.jsonl")).unwrap();
        let task = task_store.create("Queued task", "operator", None).unwrap();
        let checkpoint_store = TaskCheckpointStore::open(root.join("checkpoints.json")).unwrap();
        let scheduler = PlanOrchestrator::new(plan(), limits(), 10).unwrap();

        assert_eq!(
            scheduler.persist_for_task(&task_store, &checkpoint_store, task.id),
            Err(OrchestrationError::TaskNotRunning)
        );
        drop(checkpoint_store);
        drop(task_store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn run_deadline_blocks_pending_work() {
        let mut scheduler = PlanOrchestrator::new(plan(), limits(), 10).unwrap();
        let batch = scheduler.dispatch_ready(11).unwrap();
        scheduler.advance_time(1_010).unwrap();
        assert_eq!(scheduler.status(), RunStatus::TimedOut);
        assert!(matches!(
            scheduler.step_states()["test"],
            StepState::Blocked { .. }
        ));
        assert_eq!(batch.steps.len(), 2);
    }
}
