//! Validated, deterministic task scopes for least-privilege agent execution.
//!
//! This crate defines the scope contract and its stable digest. Enforcement
//! belongs at filesystem, worker, provider, and side-effect boundaries; a
//! validated scope is not itself an operating-system sandbox.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::path::{Component, Path};

pub const SCOPE_SCHEMA_VERSION: u16 = 1;
pub const MAX_SCOPE_ID_BYTES: usize = 256;
pub const MAX_SCOPE_PATHS: usize = 256;
pub const MAX_SCOPE_PATH_BYTES: usize = 4_096;
pub const MAX_SCOPE_REVISION_BYTES: usize = 256;
pub const MAX_SCOPE_OBJECTIVE_BYTES: usize = 4_096;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskScope {
    pub schema_version: u16,
    pub task_id: String,
    pub plan_digest: String,
    pub repository_revision: String,
    pub repository_root_digest: String,
    pub objective: String,
    pub allowed_paths: Vec<PathRule>,
    pub denied_paths: Vec<PathRule>,
    pub capabilities: BTreeSet<Capability>,
    pub limits: ResourceLimits,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PathRule {
    /// Repository-relative path. Empty paths and repository-root grants are forbidden.
    pub path: String,
    /// When false, the rule grants or denies only the exact path.
    pub include_descendants: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    ReadRepository,
    ProposePatch,
    ApplyPatch,
    RunVerification,
    NetworkAccess,
    ExternalModelProcessing,
    RemoteGitWrite,
    Publish,
    Deploy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceLimits {
    pub wall_time_seconds: u64,
    pub tool_calls: u32,
    pub model_calls: u32,
    pub model_tokens: u64,
    pub files: u32,
    pub context_bytes: u64,
    pub patch_bytes: u64,
    pub workers: u16,
    pub output_bytes: u64,
    pub disk_bytes: u64,
    pub memory_bytes: u64,
    pub processes: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeErrorKind {
    UnsupportedVersion,
    InvalidIdentity,
    InvalidDigest,
    InvalidRevision,
    InvalidObjective,
    InvalidPath,
    TooManyPaths,
    NonCanonicalPaths,
    ConflictingPaths,
    InvalidLimits,
    Serialization,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeError {
    pub kind: ScopeErrorKind,
    message: String,
}

impl ScopeError {
    fn new(kind: ScopeErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl Display for ScopeError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{:?}: {}", self.kind, self.message)
    }
}

impl Error for ScopeError {}

impl TaskScope {
    /// Validates scope identity, canonical path rules, capabilities, and finite limits.
    pub fn validate(&self) -> Result<(), ScopeError> {
        if self.schema_version != SCOPE_SCHEMA_VERSION {
            return Err(ScopeError::new(
                ScopeErrorKind::UnsupportedVersion,
                "task scope schema version is not supported",
            ));
        }
        validate_identifier(&self.task_id)?;
        validate_digest(&self.plan_digest)?;
        validate_digest(&self.repository_root_digest)?;
        if self.repository_revision.trim().is_empty()
            || self.repository_revision.len() > MAX_SCOPE_REVISION_BYTES
            || self.repository_revision.chars().any(char::is_control)
        {
            return Err(ScopeError::new(
                ScopeErrorKind::InvalidRevision,
                "repository revision is empty or invalid",
            ));
        }
        if self.objective.trim().is_empty()
            || self.objective.len() > MAX_SCOPE_OBJECTIVE_BYTES
            || self.objective.chars().any(|character| character == '\0')
        {
            return Err(ScopeError::new(
                ScopeErrorKind::InvalidObjective,
                "task objective is empty or exceeds its byte limit",
            ));
        }
        if self.allowed_paths.len() > MAX_SCOPE_PATHS || self.denied_paths.len() > MAX_SCOPE_PATHS {
            return Err(ScopeError::new(
                ScopeErrorKind::TooManyPaths,
                "path rule count exceeds the supported limit",
            ));
        }
        validate_canonical_rules(&self.allowed_paths)?;
        validate_canonical_rules(&self.denied_paths)?;
        for allowed in &self.allowed_paths {
            for denied in &self.denied_paths {
                // A narrower denied rule is a supported exclusion and takes
                // precedence over a broader allowed rule. A denied ancestor
                // makes the allowed rule unreachable and is rejected.
                if denied.matches(&allowed.path) {
                    return Err(ScopeError::new(
                        ScopeErrorKind::ConflictingPaths,
                        "a denied path cannot contain an allowed path",
                    ));
                }
            }
        }
        self.limits.validate()?;
        Ok(())
    }

    /// Returns a deterministic SHA-256 digest after validating canonical representation.
    pub fn digest(&self) -> Result<String, ScopeError> {
        self.validate()?;
        let bytes = serde_json::to_vec(self)
            .map_err(|error| ScopeError::new(ScopeErrorKind::Serialization, error.to_string()))?;
        Ok(format!("{:x}", Sha256::digest(bytes)))
    }

    /// Checks lexical repository-relative path membership. Callers must still
    /// enforce the result with no-follow, race-resistant filesystem operations.
    pub fn allows_path(&self, candidate: &str) -> Result<bool, ScopeError> {
        self.validate()?;
        validate_relative_path(candidate)?;
        if self.denied_paths.iter().any(|rule| rule.matches(candidate)) {
            return Ok(false);
        }
        Ok(self
            .allowed_paths
            .iter()
            .any(|rule| rule.matches(candidate)))
    }

    #[must_use]
    pub fn allows(&self, capability: Capability) -> bool {
        self.capabilities.contains(&capability)
    }
}

impl PathRule {
    #[must_use]
    pub fn matches(&self, candidate: &str) -> bool {
        candidate == self.path
            || (self.include_descendants
                && candidate
                    .strip_prefix(&self.path)
                    .is_some_and(|suffix| suffix.starts_with('/')))
    }
}

impl ResourceLimits {
    pub fn validate(&self) -> Result<(), ScopeError> {
        let valid = self.wall_time_seconds > 0
            && self.wall_time_seconds <= 86_400
            && self.tool_calls > 0
            && self.tool_calls <= 10_000
            && self.model_calls <= 10_000
            && self.model_tokens <= 100_000_000
            && self.files <= 100_000
            && self.context_bytes <= 1_073_741_824
            && self.patch_bytes <= 1_073_741_824
            && self.workers > 0
            && self.workers <= 64
            && self.output_bytes <= 1_073_741_824
            && self.disk_bytes <= 10_737_418_240
            && self.memory_bytes > 0
            && self.memory_bytes <= 68_719_476_736
            && self.processes > 0
            && self.processes <= 4_096;
        if !valid {
            return Err(ScopeError::new(
                ScopeErrorKind::InvalidLimits,
                "resource limits must be finite, positive where required, and within hard ceilings",
            ));
        }
        Ok(())
    }
}

fn validate_identifier(value: &str) -> Result<(), ScopeError> {
    if value.trim().is_empty()
        || value.len() > MAX_SCOPE_ID_BYTES
        || value.chars().any(char::is_control)
    {
        return Err(ScopeError::new(
            ScopeErrorKind::InvalidIdentity,
            "task identity is empty or invalid",
        ));
    }
    Ok(())
}

fn validate_digest(value: &str) -> Result<(), ScopeError> {
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(ScopeError::new(
            ScopeErrorKind::InvalidDigest,
            "scope binding digests must be 64 hexadecimal characters",
        ));
    }
    Ok(())
}

fn validate_relative_path(value: &str) -> Result<(), ScopeError> {
    let path = Path::new(value);
    if value.trim().is_empty()
        || value.len() > MAX_SCOPE_PATH_BYTES
        || value.contains('\\')
        || value.contains(':')
        || value.chars().any(char::is_control)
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
        || value.split('/').any(str::is_empty)
    {
        return Err(ScopeError::new(
            ScopeErrorKind::InvalidPath,
            "path must be a normalized repository-relative path without traversal or alternate separators",
        ));
    }
    Ok(())
}

fn validate_canonical_rules(rules: &[PathRule]) -> Result<(), ScopeError> {
    let mut previous: Option<&PathRule> = None;
    for rule in rules {
        validate_relative_path(&rule.path)?;
        if previous.is_some_and(|prior| prior >= rule) {
            return Err(ScopeError::new(
                ScopeErrorKind::NonCanonicalPaths,
                "path rules must be sorted and unique for deterministic scope digests",
            ));
        }
        previous = Some(rule);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> ResourceLimits {
        ResourceLimits {
            wall_time_seconds: 600,
            tool_calls: 100,
            model_calls: 20,
            model_tokens: 100_000,
            files: 2_000,
            context_bytes: 8 * 1024 * 1024,
            patch_bytes: 256 * 1024,
            workers: 2,
            output_bytes: 1024 * 1024,
            disk_bytes: 1024 * 1024 * 1024,
            memory_bytes: 2 * 1024 * 1024 * 1024,
            processes: 128,
        }
    }

    fn scope() -> TaskScope {
        TaskScope {
            schema_version: SCOPE_SCHEMA_VERSION,
            task_id: "task-001".to_owned(),
            plan_digest: "a".repeat(64),
            repository_revision: "0123456789abcdef".to_owned(),
            repository_root_digest: "b".repeat(64),
            objective: "Fix the scoped worker behavior".to_owned(),
            allowed_paths: vec![
                PathRule {
                    path: "crates/danai-worker".to_owned(),
                    include_descendants: true,
                },
                PathRule {
                    path: "docs".to_owned(),
                    include_descendants: true,
                },
            ],
            denied_paths: vec![PathRule {
                path: "crates/danai-worker/fixtures/secrets".to_owned(),
                include_descendants: true,
            }],
            capabilities: [Capability::ReadRepository, Capability::RunVerification]
                .into_iter()
                .collect(),
            limits: limits(),
        }
    }

    #[test]
    fn validates_least_privilege_scope_and_path_membership() {
        let value = scope();
        assert!(value.validate().is_ok());
        assert!(
            value
                .allows_path("crates/danai-worker/src/lib.rs")
                .unwrap_or(false)
        );
        assert!(value.allows_path("docs/M048.md").unwrap_or(false));
        assert!(
            !value
                .allows_path("crates/danai-worker/fixtures/secrets/key.pem")
                .unwrap_or(true)
        );
        assert!(
            !value
                .allows_path("crates/danai-policy/src/lib.rs")
                .unwrap_or(true)
        );
        assert!(!value.allows(Capability::ApplyPatch));
    }

    #[test]
    fn rejects_traversal_and_absolute_paths() {
        for path in [
            "../Cargo.toml",
            "/etc/passwd",
            "crates/../Cargo.toml",
            "C:\\temp\\x",
            "crates//worker",
        ] {
            assert_eq!(
                validate_relative_path(path).map_err(|error| error.kind),
                Err(ScopeErrorKind::InvalidPath)
            );
        }
    }

    #[test]
    fn rejects_unsorted_or_duplicate_rules() {
        let mut value = scope();
        value.allowed_paths.swap(0, 1);
        assert_eq!(
            value.validate().map_err(|error| error.kind),
            Err(ScopeErrorKind::NonCanonicalPaths)
        );
        let mut value = scope();
        value.allowed_paths.push(value.allowed_paths[0].clone());
        assert_eq!(
            value.validate().map_err(|error| error.kind),
            Err(ScopeErrorKind::NonCanonicalPaths)
        );
    }

    #[test]
    fn rejects_overlapping_allow_and_deny_rules() {
        let mut value = scope();
        value.denied_paths = vec![PathRule {
            path: "crates/danai-worker".to_owned(),
            include_descendants: true,
        }];
        assert_eq!(
            value.validate().map_err(|error| error.kind),
            Err(ScopeErrorKind::ConflictingPaths)
        );
    }

    #[test]
    fn digest_is_stable_for_the_same_canonical_scope() {
        let value = scope();
        assert_eq!(value.digest(), value.digest());
        assert_eq!(value.digest().map(|digest| digest.len()), Ok(64));
    }

    #[test]
    fn rejects_unbounded_and_zero_required_limits() {
        let mut value = scope();
        value.limits.wall_time_seconds = 0;
        assert_eq!(
            value.validate().map_err(|error| error.kind),
            Err(ScopeErrorKind::InvalidLimits)
        );
        let mut value = scope();
        value.limits.output_bytes = u64::MAX;
        assert_eq!(
            value.validate().map_err(|error| error.kind),
            Err(ScopeErrorKind::InvalidLimits)
        );
    }

    #[test]
    fn rejects_unknown_scope_fields_during_deserialization() {
        let serialized = serde_json::json!({
            "schema_version": 1,
            "task_id": "task-001",
            "plan_digest": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "repository_revision": "abc",
            "repository_root_digest": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "objective": "bounded",
            "allowed_paths": [],
            "denied_paths": [],
            "capabilities": [],
            "limits": limits(),
            "untrusted_extra": true
        });
        assert!(serde_json::from_value::<TaskScope>(serialized).is_err());
    }
}
