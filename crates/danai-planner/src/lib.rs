//! Validated, bounded engineering plans.
//!
//! Plans are data only. This crate does not execute commands, modify files,
//! invoke a model, or grant permissions to the steps it validates.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::path::{Component, Path};

pub const MAX_PLAN_STEPS: usize = 64;
pub const MAX_PARALLEL_STEPS: usize = 8;
pub const MAX_GOAL_BYTES: usize = 4_096;
pub const MAX_STEP_DESCRIPTION_BYTES: usize = 4_096;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineeringPlan {
    pub goal: String,
    pub max_parallel_steps: usize,
    pub steps: Vec<PlanStep>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanStep {
    /// Stable kebab-case identifier unique within the plan.
    pub id: String,
    pub title: String,
    pub description: String,
    pub dependencies: Vec<String>,
    /// Empty means the step is read-only and may not propose file changes.
    pub path_scopes: Vec<PathScope>,
    pub verification: Vec<VerificationCheck>,
    pub risk: RiskLevel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PathScope {
    /// Repository-relative exact path or directory.
    pub path: String,
    pub include_descendants: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationCheck {
    CargoFmt,
    CargoCheck,
    CargoClippy,
    CargoTest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskLevel {
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanErrorKind {
    InvalidPlan,
    InvalidPath,
    UnknownDependency,
    DependencyCycle,
    UnknownCompletedStep,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanError {
    pub kind: PlanErrorKind,
    message: String,
}

impl PlanError {
    fn new(kind: PlanErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl Display for PlanError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{:?}: {}", self.kind, self.message)
    }
}

impl Error for PlanError {}

impl EngineeringPlan {
    /// Validates shape, references, path scopes, and dependency acyclicity.
    pub fn validate(&self) -> Result<(), PlanError> {
        if self.goal.trim().is_empty() || self.goal.len() > MAX_GOAL_BYTES {
            return Err(PlanError::new(
                PlanErrorKind::InvalidPlan,
                "plan goal must be non-empty and within the byte limit",
            ));
        }
        if self.steps.is_empty() || self.steps.len() > MAX_PLAN_STEPS {
            return Err(PlanError::new(
                PlanErrorKind::InvalidPlan,
                "step count is outside the supported range",
            ));
        }
        if self.max_parallel_steps == 0 || self.max_parallel_steps > MAX_PARALLEL_STEPS {
            return Err(PlanError::new(
                PlanErrorKind::InvalidPlan,
                "max_parallel_steps is outside the supported range",
            ));
        }

        let mut identifiers = BTreeSet::new();
        for step in &self.steps {
            if !valid_step_id(&step.id) || !identifiers.insert(step.id.as_str()) {
                return Err(PlanError::new(
                    PlanErrorKind::InvalidPlan,
                    "step identifiers must be unique kebab-case values",
                ));
            }
            if step.title.trim().is_empty()
                || step.title.len() > 160
                || step.description.trim().is_empty()
                || step.description.len() > MAX_STEP_DESCRIPTION_BYTES
            {
                return Err(PlanError::new(
                    PlanErrorKind::InvalidPlan,
                    "step title or description is empty or exceeds its byte limit",
                ));
            }
            if step.verification.is_empty() {
                return Err(PlanError::new(
                    PlanErrorKind::InvalidPlan,
                    "every step must declare at least one verification check",
                ));
            }
            for (index, check) in step.verification.iter().enumerate() {
                if step.verification[..index].contains(check) {
                    return Err(PlanError::new(
                        PlanErrorKind::InvalidPlan,
                        "verification checks must not be duplicated",
                    ));
                }
            }
            let mut unique_scopes = BTreeSet::new();
            for scope in &step.path_scopes {
                validate_path_scope(scope)?;
                if !unique_scopes.insert((&scope.path, scope.include_descendants)) {
                    return Err(PlanError::new(
                        PlanErrorKind::InvalidPlan,
                        "path scopes must not be duplicated",
                    ));
                }
            }
        }

        for step in &self.steps {
            let mut dependencies = BTreeSet::new();
            for dependency in &step.dependencies {
                if dependency == &step.id || !dependencies.insert(dependency) {
                    return Err(PlanError::new(
                        PlanErrorKind::InvalidPlan,
                        "dependencies must be unique and cannot reference the same step",
                    ));
                }
                if !identifiers.contains(dependency.as_str()) {
                    return Err(PlanError::new(
                        PlanErrorKind::UnknownDependency,
                        format!(
                            "step {} references unknown dependency {dependency}",
                            step.id
                        ),
                    ));
                }
            }
        }

        if self.topological_order_unchecked().len() != self.steps.len() {
            return Err(PlanError::new(
                PlanErrorKind::DependencyCycle,
                "plan dependencies contain a cycle",
            ));
        }

        Ok(())
    }

    /// Returns a deterministic topological order, using step IDs to break ties.
    pub fn topological_order(&self) -> Result<Vec<String>, PlanError> {
        self.validate()?;
        Ok(self.topological_order_unchecked())
    }

    /// Returns pending steps whose dependencies are all completed.
    pub fn ready_steps<'a>(
        &'a self,
        completed: &BTreeSet<String>,
    ) -> Result<Vec<&'a PlanStep>, PlanError> {
        self.validate()?;
        let known: BTreeSet<&str> = self.steps.iter().map(|step| step.id.as_str()).collect();

        if completed.iter().any(|step| !known.contains(step.as_str())) {
            return Err(PlanError::new(
                PlanErrorKind::UnknownCompletedStep,
                "completed step set contains an unknown step",
            ));
        }

        let mut ready: Vec<&PlanStep> = self
            .steps
            .iter()
            .filter(|step| {
                !completed.contains(&step.id)
                    && step
                        .dependencies
                        .iter()
                        .all(|dependency| completed.contains(dependency))
            })
            .collect();
        ready.sort_by(|left, right| left.id.cmp(&right.id));
        Ok(ready.into_iter().take(self.max_parallel_steps).collect())
    }

    fn topological_order_unchecked(&self) -> Vec<String> {
        let mut indegree: BTreeMap<String, usize> = self
            .steps
            .iter()
            .map(|step| (step.id.clone(), step.dependencies.len()))
            .collect();
        let mut dependents: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

        for step in &self.steps {
            for dependency in &step.dependencies {
                dependents
                    .entry(dependency.clone())
                    .or_default()
                    .insert(step.id.clone());
            }
        }

        let mut ready: BTreeSet<String> = indegree
            .iter()
            .filter(|(_, degree)| **degree == 0)
            .map(|(id, _)| id.clone())
            .collect();
        let mut order = Vec::with_capacity(self.steps.len());

        while let Some(id) = ready.pop_first() {
            order.push(id.clone());
            if let Some(children) = dependents.get(&id) {
                for child in children {
                    if let Some(degree) = indegree.get_mut(child) {
                        *degree -= 1;
                        if *degree == 0 {
                            ready.insert(child.clone());
                        }
                    }
                }
            }
        }

        order
    }
}

fn valid_step_id(value: &str) -> bool {
    if value.is_empty() || value.len() > 64 {
        return false;
    }
    let mut previous_hyphen = true;
    for character in value.chars() {
        match character {
            'a'..='z' | '0'..='9' => previous_hyphen = false,
            '-' if !previous_hyphen => previous_hyphen = true,
            _ => return false,
        }
    }
    !previous_hyphen
}

fn validate_path_scope(scope: &PathScope) -> Result<(), PlanError> {
    let path = Path::new(&scope.path);
    if scope.path.trim().is_empty()
        || scope.path.contains('\\')
        || scope.path.contains(':')
        || scope
            .path
            .chars()
            .any(|character| matches!(character, '*' | '?' | '[' | ']'))
        || path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                Component::CurDir
                    | Component::ParentDir
                    | Component::RootDir
                    | Component::Prefix(_)
            )
        })
    {
        return Err(PlanError::new(
            PlanErrorKind::InvalidPath,
            "path scopes must be repository-relative and cannot traverse parents",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(id: &str, dependencies: &[&str]) -> PlanStep {
        PlanStep {
            id: id.to_owned(),
            title: format!("Implement {id}"),
            description: format!("Complete the {id} work."),
            dependencies: dependencies
                .iter()
                .map(|value| (*value).to_owned())
                .collect(),
            path_scopes: vec![PathScope {
                path: "crates/danai-core".to_owned(),
                include_descendants: true,
            }],
            verification: vec![VerificationCheck::CargoFmt, VerificationCheck::CargoTest],
            risk: RiskLevel::Low,
        }
    }

    fn plan() -> EngineeringPlan {
        EngineeringPlan {
            goal: "Add a validated feature".to_owned(),
            max_parallel_steps: 2,
            steps: vec![
                step("tests", &["implementation"]),
                step("implementation", &[]),
                step("docs", &["implementation"]),
            ],
        }
    }

    #[test]
    fn computes_deterministic_topological_order() {
        let order = plan().topological_order().expect("valid plan");
        assert_eq!(order, vec!["implementation", "docs", "tests"]);
    }

    #[test]
    fn returns_only_steps_with_completed_dependencies() {
        let plan = plan();
        let completed = BTreeSet::new();
        let ready = plan.ready_steps(&completed).expect("valid plan");
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].id, "implementation");

        let completed = BTreeSet::from(["implementation".to_owned()]);
        let ready = plan.ready_steps(&completed).expect("valid plan");
        assert_eq!(
            ready
                .iter()
                .map(|step| step.id.as_str())
                .collect::<Vec<_>>(),
            vec!["docs", "tests"]
        );
    }

    #[test]
    fn limits_ready_steps_to_configured_parallelism() {
        let mut plan = plan();
        plan.max_parallel_steps = 1;
        let completed = BTreeSet::from(["implementation".to_owned()]);
        let ready = plan.ready_steps(&completed).expect("valid plan");

        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].id, "docs");
    }

    #[test]
    fn rejects_unknown_dependencies() {
        let mut plan = plan();
        plan.steps[0].dependencies = vec!["missing".to_owned()];

        let error = plan.validate().expect_err("unknown dependency");
        assert_eq!(error.kind, PlanErrorKind::UnknownDependency);
    }

    #[test]
    fn rejects_dependency_cycles() {
        let mut plan = plan();
        plan.steps[1].dependencies = vec!["tests".to_owned()];

        let error = plan.validate().expect_err("dependency cycle");
        assert_eq!(error.kind, PlanErrorKind::DependencyCycle);
    }

    #[test]
    fn rejects_parent_traversal_and_absolute_paths() {
        let mut plan = plan();
        plan.steps[0].path_scopes[0].path = "../outside".to_owned();
        assert_eq!(
            plan.validate().expect_err("parent traversal").kind,
            PlanErrorKind::InvalidPath
        );

        plan.steps[0].path_scopes[0].path = "/etc".to_owned();
        assert_eq!(
            plan.validate().expect_err("absolute path").kind,
            PlanErrorKind::InvalidPath
        );
    }

    #[test]
    fn rejects_repository_root_and_wildcard_scopes() {
        let mut plan = plan();
        plan.steps[0].path_scopes[0].path = ".".to_owned();
        assert_eq!(
            plan.validate().expect_err("repository root").kind,
            PlanErrorKind::InvalidPath
        );

        plan.steps[0].path_scopes[0].path = "src/**".to_owned();
        assert_eq!(
            plan.validate().expect_err("wildcard path").kind,
            PlanErrorKind::InvalidPath
        );
    }

    #[test]
    fn rejects_arbitrary_step_ids_and_missing_verification() {
        let mut invalid_id_plan = plan();
        invalid_id_plan.steps[0].id = "Run arbitrary command".to_owned();
        assert_eq!(
            invalid_id_plan.validate().expect_err("invalid ID").kind,
            PlanErrorKind::InvalidPlan
        );

        let mut missing_verification = plan();
        missing_verification.steps[0].verification.clear();
        assert_eq!(
            missing_verification
                .validate()
                .expect_err("missing verification")
                .kind,
            PlanErrorKind::InvalidPlan
        );
    }

    #[test]
    fn rejects_unknown_completed_step_ids() {
        let completed = BTreeSet::from(["not-in-plan".to_owned()]);
        let error = plan()
            .ready_steps(&completed)
            .expect_err("unknown completed step");
        assert_eq!(error.kind, PlanErrorKind::UnknownCompletedStep);
    }
}
