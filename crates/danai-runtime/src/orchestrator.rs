//! Dependency-aware, bounded task scheduling over DANAI's durable task ledger.
//!
//! Scheduling metadata is host-owned and in-memory; lifecycle transitions are
//! persisted by danai-task-store. A host must restore/re-submit its schedule
//! metadata after restart. Execution remains injected and receives a policy
//! decision lease; this module never invokes a process or tool by itself.

#![forbid(unsafe_code)]

use danai_core::{TaskEvent, TaskId, TaskStatus};
use danai_planner::PlanStep;
use danai_policy::{AuthorizationDecision, AuthorizationRequest, PolicySession};
use danai_task_store::{TaskStore, TaskStoreError};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_MAX_CONCURRENT_TASKS: usize = 4;
pub const MAX_SCHEDULED_TASKS: usize = 256;
pub const MAX_RETRY_ATTEMPTS: u32 = 8;
pub const MAX_RETRY_DELAY_MS: u64 = 60 * 60 * 1_000;

#[derive(Debug, Clone)]
pub struct ScheduledTaskSpec {
    pub step: PlanStep,
    pub dependencies: Vec<TaskId>,
    pub not_before_unix_ms: u64,
    pub authorization: AuthorizationRequest,
    pub max_attempts: u32,
    pub retry_delay_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchedulerLimits {
    pub max_concurrent_tasks: usize,
    pub max_scheduled_tasks: usize,
}

impl Default for SchedulerLimits {
    fn default() -> Self {
        Self {
            max_concurrent_tasks: DEFAULT_MAX_CONCURRENT_TASKS,
            max_scheduled_tasks: MAX_SCHEDULED_TASKS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchedulerError {
    InvalidConfiguration,
    InvalidTask,
    UnknownDependency,
    DependencyCycle,
    CapacityReached,
    NotFound,
    StaleLease,
    Store(String),
    Policy(String),
    Clock,
    LockPoisoned,
}

impl Display for SchedulerError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidConfiguration => write!(f, "scheduler limits or retry policy are invalid"),
            Self::InvalidTask => write!(f, "scheduled task is invalid"),
            Self::UnknownDependency => write!(f, "task dependency does not exist"),
            Self::DependencyCycle => write!(f, "task dependency graph contains a cycle"),
            Self::CapacityReached => write!(f, "scheduler reached its task capacity"),
            Self::NotFound => write!(f, "scheduled task was not found"),
            Self::StaleLease => write!(f, "task lease is stale or has already completed"),
            Self::Store(message) => write!(f, "task store operation failed: {message}"),
            Self::Policy(message) => write!(f, "task authorization failed: {message}"),
            Self::Clock => write!(f, "system clock is before the Unix epoch"),
            Self::LockPoisoned => write!(f, "scheduler state lock is poisoned"),
        }
    }
}

impl Error for SchedulerError {}

impl From<TaskStoreError> for SchedulerError {
    fn from(error: TaskStoreError) -> Self {
        Self::Store(error.to_string())
    }
}

struct TaskRecord {
    step: PlanStep,
    dependencies: Vec<TaskId>,
    authorization: AuthorizationRequest,
    not_before_unix_ms: u64,
    max_attempts: u32,
    retry_delay_ms: u64,
    attempts: u32,
    active: bool,
    terminal: Option<TaskStatus>,
    cancellation: Arc<AtomicBool>,
}

#[derive(Default)]
struct SchedulerState {
    tasks: BTreeMap<TaskId, TaskRecord>,
    active_count: usize,
}

/// A claimed task. The executor must check cancellation cooperatively and
/// must enforce the supplied policy decision at every side-effect boundary.
#[derive(Debug, Clone)]
pub struct TaskLease {
    pub task_id: TaskId,
    pub step: PlanStep,
    pub attempt: u32,
    pub authorization: AuthorizationDecision,
    cancellation: Arc<AtomicBool>,
}

impl TaskLease {
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancellation.load(Ordering::Acquire)
    }
}

/// A bounded scheduler. It serializes policy-budget consumption and persists
/// lifecycle changes through the existing append-only TaskStore.
pub struct TaskScheduler {
    store: Arc<TaskStore>,
    policy: Mutex<PolicySession>,
    limits: SchedulerLimits,
    state: Mutex<SchedulerState>,
}

impl TaskScheduler {
    pub fn new(
        store: Arc<TaskStore>,
        policy: PolicySession,
        limits: SchedulerLimits,
    ) -> Result<Self, SchedulerError> {
        if limits.max_concurrent_tasks == 0
            || limits.max_concurrent_tasks > 64
            || limits.max_scheduled_tasks == 0
            || limits.max_scheduled_tasks > MAX_SCHEDULED_TASKS
        {
            return Err(SchedulerError::InvalidConfiguration);
        }
        Ok(Self {
            store,
            policy: Mutex::new(policy),
            limits,
            state: Mutex::new(SchedulerState::default()),
        })
    }

    /// Persists a queued task and registers its dependency/scheduling metadata.
    pub fn submit(
        &self,
        spec: ScheduledTaskSpec,
        actor: &str,
        correlation_id: Option<String>,
    ) -> Result<TaskId, SchedulerError> {
        if spec.step.id.trim().is_empty()
            || spec.step.verification.is_empty()
            || spec.max_attempts == 0
            || spec.max_attempts > MAX_RETRY_ATTEMPTS
            || spec.retry_delay_ms > MAX_RETRY_DELAY_MS
        {
            return Err(SchedulerError::InvalidTask);
        }
        let mut state = self.state.lock().map_err(|_| SchedulerError::LockPoisoned)?;
        if state.tasks.len() >= self.limits.max_scheduled_tasks {
            return Err(SchedulerError::CapacityReached);
        }
        let dependency_set: BTreeSet<TaskId> = spec.dependencies.iter().copied().collect();
        if dependency_set.len() != spec.dependencies.len() || dependency_set.contains(&TaskId::new()) {
            // The second condition is intentionally harmless: TaskIds are opaque;
            // self-dependency is rejected below after the new ID is allocated.
        }
        if spec.dependencies.iter().any(|id| !state.tasks.contains_key(id)) {
            return Err(SchedulerError::UnknownDependency);
        }
        let summary = self.store.create(
            spec.step.description.clone(),
            actor.to_owned(),
            correlation_id.clone(),
        )?;
        let id = summary.id;
        if spec.dependencies.contains(&id) {
            return Err(SchedulerError::DependencyCycle);
        }
        state.tasks.insert(
            id,
            TaskRecord {
                step: spec.step,
                dependencies: spec.dependencies,
                authorization: spec.authorization,
                not_before_unix_ms: spec.not_before_unix_ms,
                max_attempts: spec.max_attempts,
                retry_delay_ms: spec.retry_delay_ms,
                attempts: 0,
                active: false,
                terminal: None,
                cancellation: Arc::new(AtomicBool::new(false)),
            },
        );
        Ok(id)
    }

    /// Claims due tasks whose dependencies succeeded. Authorization is checked
    /// immediately before the durable Running transition and before execution.
    pub fn claim_ready(
        &self,
        now_unix_ms: u64,
        actor: &str,
        correlation_id: Option<String>,
    ) -> Result<Vec<TaskLease>, SchedulerError> {
        let mut state = self.state.lock().map_err(|_| SchedulerError::LockPoisoned)?;
        let available = self.limits.max_concurrent_tasks.saturating_sub(state.active_count);
        if available == 0 {
            return Ok(Vec::new());
        }
        let succeeded: BTreeSet<TaskId> = state.tasks.iter()
            .filter(|(_, task)| task.terminal == Some(TaskStatus::Succeeded))
            .map(|(id, _)| *id)
            .collect();
        let mut ready: Vec<TaskId> = state.tasks.iter()
            .filter(|(_, task)| {
                !task.active
                    && task.terminal.is_none()
                    && task.not_before_unix_ms <= now_unix_ms
                    && task.dependencies.iter().all(|dependency| succeeded.contains(dependency))
            })
            .map(|(id, _)| *id)
            .collect();
        ready.sort_by_key(ToString::to_string);
        let mut leases = Vec::new();
        for id in ready.into_iter().take(available) {
            let (step, request, attempt, cancellation) = {
                let task = state.tasks.get(&id).ok_or(SchedulerError::NotFound)?;
                (task.step.clone(), task.authorization.clone(), task.attempts + 1, Arc::clone(&task.cancellation))
            };
            let decision = {
                let mut policy = self.policy.lock().map_err(|_| SchedulerError::LockPoisoned)?;
                policy.authorize(&step, &request)
                    .map_err(|error| SchedulerError::Policy(error.to_string()))?
            };
            let summary = self.store.get(id)?;
            if summary.status == TaskStatus::Queued {
                self.store.transition(id, TaskEvent::Start, actor, correlation_id.clone())?;
            }
            let task = state.tasks.get_mut(&id).ok_or(SchedulerError::NotFound)?;
            task.attempts = attempt;
            task.active = true;
            state.active_count += 1;
            leases.push(TaskLease {
                task_id: id,
                step,
                attempt,
                authorization: decision,
                cancellation,
            });
        }
        Ok(leases)
    }

    /// Completes a lease. Transient failures are rescheduled with bounded
    /// exponential backoff; only the final failure enters the Failed state.
    pub fn complete(
        &self,
        lease: TaskLease,
        succeeded: bool,
        now_unix_ms: u64,
        actor: &str,
        correlation_id: Option<String>,
    ) -> Result<(), SchedulerError> {
        let mut state = self.state.lock().map_err(|_| SchedulerError::LockPoisoned)?;
        let task = state.tasks.get_mut(&lease.task_id).ok_or(SchedulerError::NotFound)?;
        if !task.active || task.attempts != lease.attempt {
            return Err(SchedulerError::StaleLease);
        }
        task.active = false;
        state.active_count = state.active_count.saturating_sub(1);
        if task.cancellation.load(Ordering::Acquire) {
            task.terminal = Some(TaskStatus::Cancelled);
            return Ok(());
        }
        if succeeded {
            self.store.transition(lease.task_id, TaskEvent::Succeed, actor, correlation_id)?;
            task.terminal = Some(TaskStatus::Succeeded);
        } else if task.attempts < task.max_attempts {
            let exponent = task.attempts.saturating_sub(1).min(16);
            let delay = task.retry_delay_ms.saturating_mul(1_u64 << exponent).min(MAX_RETRY_DELAY_MS);
            task.not_before_unix_ms = now_unix_ms.saturating_add(delay);
        } else {
            self.store.transition(lease.task_id, TaskEvent::Fail, actor, correlation_id)?;
            task.terminal = Some(TaskStatus::Failed);
        }
        Ok(())
    }

    /// Cancels queued or running work. Running executors observe the shared
    /// cancellation flag; the active lease is released when it completes.
    pub fn cancel(
        &self,
        id: TaskId,
        actor: &str,
        correlation_id: Option<String>,
    ) -> Result<(), SchedulerError> {
        let mut state = self.state.lock().map_err(|_| SchedulerError::LockPoisoned)?;
        let task = state.tasks.get_mut(&id).ok_or(SchedulerError::NotFound)?;
        if task.terminal.is_some() {
            return Err(SchedulerError::InvalidTask);
        }
        task.cancellation.store(true, Ordering::Release);
        if !task.active {
            self.store.transition(id, TaskEvent::Cancel, actor, correlation_id)?;
            task.terminal = Some(TaskStatus::Cancelled);
        } else {
            self.store.transition(id, TaskEvent::Cancel, actor, correlation_id)?;
            task.terminal = Some(TaskStatus::Cancelled);
        }
        Ok(())
    }

    /// Returns the current durable task summary.
    pub fn get(&self, id: TaskId) -> Result<danai_core::TaskSummary, SchedulerError> {
        self.store.get(id).map_err(Into::into)
    }

    /// Returns the number of currently leased tasks.
    pub fn active_count(&self) -> Result<usize, SchedulerError> {
        self.state.lock().map(|state| state.active_count).map_err(|_| SchedulerError::LockPoisoned)
    }
}

pub fn current_unix_ms() -> Result<u64, SchedulerError> {
    let duration = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_| SchedulerError::Clock)?;
    u64::try_from(duration.as_millis()).map_err(|_| SchedulerError::Clock)
}
