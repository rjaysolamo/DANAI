//! Provider-neutral contracts for authenticated Git hosting integrations.
//!
//! Implementations are adapters. They own transport and credential access; the
//! domain contract never accepts or returns provider access-token material.

#![forbid(unsafe_code)]

use serde::{Deserialize, Deserializer, Serialize};
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::path::{Component, Path};

/// Stable provider identifier, represented as a bounded lowercase slug.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct ProviderId(String);

impl ProviderId {
    pub const MAX_BYTES: usize = 64;

    pub fn new(value: impl Into<String>) -> Result<Self, GitContractError> {
        let value = value.into();
        if value.is_empty()
            || value.len() > Self::MAX_BYTES
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
            || value.starts_with('-')
            || value.ends_with('-')
        {
            return Err(GitContractError::InvalidProviderId);
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for ProviderId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::new(value).map_err(serde::de::Error::custom)
    }
}

/// Opaque identifier assigned by one Git provider.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct RemoteId(String);

impl RemoteId {
    pub const MAX_BYTES: usize = 256;

    pub fn new(value: impl Into<String>) -> Result<Self, GitContractError> {
        let value = value.into();
        validate_text(&value, Self::MAX_BYTES).map_err(|_| GitContractError::InvalidRemoteId)?;
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for RemoteId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::new(value).map_err(serde::de::Error::custom)
    }
}

/// Identity of the authenticated account, without credential material.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountIdentity {
    pub provider: ProviderId,
    pub remote_id: RemoteId,
    pub username: String,
    pub display_name: Option<String>,
}

/// Repository visibility reported by the provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepositoryVisibility {
    Public,
    Private,
    Internal,
    Unknown,
}

/// Provider-neutral repository metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositorySummary {
    pub provider: ProviderId,
    pub remote_id: RemoteId,
    pub namespace: String,
    pub name: String,
    pub default_branch: Option<String>,
    pub clone_url: String,
    pub web_url: String,
    pub visibility: RepositoryVisibility,
    pub archived: bool,
}

/// Bounded pagination request. Cursors are opaque provider data.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PageRequest {
    pub page_size: usize,
    pub cursor: Option<String>,
}

impl PageRequest {
    pub const DEFAULT_PAGE_SIZE: usize = 30;
    pub const MAX_PAGE_SIZE: usize = 100;
    pub const MAX_CURSOR_BYTES: usize = 1024;

    pub fn validate(&self) -> Result<(), GitContractError> {
        if self.page_size == 0 || self.page_size > Self::MAX_PAGE_SIZE {
            return Err(GitContractError::InvalidPageSize);
        }
        if self.cursor.as_ref().is_some_and(|cursor| {
            cursor.is_empty()
                || cursor.len() > Self::MAX_CURSOR_BYTES
                || cursor.chars().any(char::is_control)
        }) {
            return Err(GitContractError::InvalidCursor);
        }
        Ok(())
    }
}

/// One page of provider results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
}

/// A validated request to create a branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateBranchRequest {
    pub task_id: String,
    pub repository: RemoteId,
    pub base_revision: String,
    pub name: String,
    pub source_branch: String,
}

impl CreateBranchRequest {
    pub fn validate(&self) -> Result<(), GitContractError> {
        validate_task_id(&self.task_id)?;
        validate_revision(&self.base_revision)?;
        validate_git_ref(&self.name)?;
        validate_git_ref(&self.source_branch)
    }
}

/// One file update included in a remote commit proposal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitFileChange {
    /// Repository-relative POSIX path.
    pub path: String,
    pub contents: Vec<u8>,
}

/// A bounded commit request. It does not itself authorize a remote write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateCommitRequest {
    pub task_id: String,
    pub repository: RemoteId,
    pub base_revision: String,
    pub branch: String,
    pub message: String,
    pub changes: Vec<CommitFileChange>,
}

impl CreateCommitRequest {
    pub const MAX_FILES: usize = 128;
    pub const MAX_FILE_BYTES: usize = 1_048_576;
    pub const MAX_TOTAL_BYTES: usize = 8_388_608;
    pub const MAX_MESSAGE_BYTES: usize = 16_384;

    pub fn validate(&self) -> Result<(), GitContractError> {
        validate_task_id(&self.task_id)?;
        validate_revision(&self.base_revision)?;
        validate_git_ref(&self.branch)?;
        validate_text(&self.message, Self::MAX_MESSAGE_BYTES)
            .map_err(|_| GitContractError::InvalidCommitMessage)?;
        if self.changes.is_empty() || self.changes.len() > Self::MAX_FILES {
            return Err(GitContractError::InvalidCommitChanges);
        }

        let mut total_bytes = 0_usize;
        let mut seen_paths = std::collections::BTreeSet::new();
        for change in &self.changes {
            if !seen_paths.insert(change.path.as_str()) {
                return Err(GitContractError::InvalidRepositoryPath);
            }
            validate_repository_path(&change.path)?;
            if change.contents.len() > Self::MAX_FILE_BYTES {
                return Err(GitContractError::CommitTooLarge);
            }
            total_bytes = total_bytes
                .checked_add(change.contents.len())
                .ok_or(GitContractError::CommitTooLarge)?;
            if total_bytes > Self::MAX_TOTAL_BYTES {
                return Err(GitContractError::CommitTooLarge);
            }
        }
        Ok(())
    }
}

/// Provider-neutral pull/merge request creation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateChangeRequest {
    pub task_id: String,
    pub repository: RemoteId,
    pub base_revision: String,
    pub title: String,
    pub description: Option<String>,
    pub source_branch: String,
    pub target_branch: String,
    pub draft: bool,
}

impl CreateChangeRequest {
    pub const MAX_TITLE_BYTES: usize = 512;
    pub const MAX_DESCRIPTION_BYTES: usize = 65_536;

    pub fn validate(&self) -> Result<(), GitContractError> {
        validate_task_id(&self.task_id)?;
        validate_revision(&self.base_revision)?;
        validate_text(&self.title, Self::MAX_TITLE_BYTES)
            .map_err(|_| GitContractError::InvalidChangeRequest)?;
        validate_git_ref(&self.source_branch)?;
        validate_git_ref(&self.target_branch)?;
        if self.source_branch == self.target_branch {
            return Err(GitContractError::InvalidChangeRequest);
        }
        if self.description.as_ref().is_some_and(|description| {
            description.len() > Self::MAX_DESCRIPTION_BYTES
                || description.chars().any(char::is_control)
        }) {
            return Err(GitContractError::InvalidChangeRequest);
        }
        Ok(())
    }
}

/// A bounded repository file returned by an authenticated provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryFile {
    pub path: String,
    pub revision: String,
    pub contents: Vec<u8>,
}

/// Explicit capabilities advertised by an authenticated provider adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitCapabilities {
    pub list_repositories: bool,
    pub read_repository: bool,
    pub create_branch: bool,
    pub create_commit: bool,
    pub create_change_request: bool,
}

/// Authenticated provider adapter contract.
///
/// Implementations must obtain credentials from the host-side secret broker.
/// Credentials are deliberately absent from method arguments and return values.
/// Mutating methods are capability declarations, not authorization grants; the
/// application policy layer must authorize each exact remote write separately.
pub trait GitProvider: Send + Sync {
    fn provider_id(&self) -> &ProviderId;

    fn account(&self) -> Result<AccountIdentity, GitProviderError>;

    fn capabilities(&self) -> GitCapabilities;

    fn list_repositories(
        &self,
        request: &PageRequest,
    ) -> Result<Page<RepositorySummary>, GitProviderError>;

    /// Reads one repository-relative file at an immutable commit revision.
    /// Implementations must enforce the supplied byte limit before returning data.
    fn read_file(
        &self,
        _repository: &RemoteId,
        _path: &str,
        _revision: &str,
        _max_bytes: usize,
    ) -> Result<RepositoryFile, GitProviderError> {
        Err(GitProviderError {
            kind: GitProviderErrorKind::Unavailable,
            retry_after_seconds: None,
        })
    }
}

/// Stable provider failure categories. Raw provider responses must not be
/// copied into this type or logged without explicit redaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitProviderErrorKind {
    Authentication,
    Authorization,
    NotFound,
    RateLimited,
    Conflict,
    Validation,
    Unavailable,
    Transport,
}

/// Typed provider error with a safe, bounded diagnostic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitProviderError {
    pub kind: GitProviderErrorKind,
    pub retry_after_seconds: Option<u64>,
}

impl Display for GitProviderError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Git provider operation failed: {:?}", self.kind)
    }
}

impl Error for GitProviderError {}

/// Errors validating provider-neutral Git contracts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitContractError {
    InvalidProviderId,
    InvalidRemoteId,
    InvalidPageSize,
    InvalidCursor,
    InvalidGitRef,
    InvalidRepositoryPath,
    InvalidCommitMessage,
    InvalidCommitChanges,
    InvalidChangeRequest,
    InvalidTaskId,
    InvalidBaseRevision,
    CommitTooLarge,
}

impl Display for GitContractError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "invalid Git integration contract: {:?}", self)
    }
}

impl Error for GitContractError {}

fn validate_task_id(value: &str) -> Result<(), GitContractError> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        || value.starts_with('-')
        || value.ends_with('-')
    {
        return Err(GitContractError::InvalidTaskId);
    }
    Ok(())
}

fn validate_revision(value: &str) -> Result<(), GitContractError> {
    if !(value.len() == 40 || value.len() == 64)
        || !value.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(GitContractError::InvalidBaseRevision);
    }
    Ok(())
}

fn validate_text(value: &str, max_bytes: usize) -> Result<(), ()> {
    if value.trim().is_empty() || value.len() > max_bytes || value.chars().any(char::is_control) {
        return Err(());
    }
    Ok(())
}

fn validate_git_ref(value: &str) -> Result<(), GitContractError> {
    if value.is_empty()
        || value.len() > 255
        || value.starts_with('-')
        || value.ends_with(['.', '/'])
        || value.contains("..")
        || value.contains("@{")
        || value.chars().any(|character| {
            character.is_control()
                || character.is_whitespace()
                || matches!(character, '~' | '^' | ':' | '?' | '*' | '[' | '\\' | ']')
        })
        || value
            .split('/')
            .any(|part| part.is_empty() || part.starts_with('.') || part.ends_with(".lock"))
    {
        return Err(GitContractError::InvalidGitRef);
    }
    Ok(())
}

fn validate_repository_path(value: &str) -> Result<(), GitContractError> {
    let path = Path::new(value);
    if value.is_empty()
        || value.len() > 1024
        || value.contains(['\\', ':'])
        || path.is_absolute()
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
        || value
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        || value.chars().any(char::is_control)
    {
        return Err(GitContractError::InvalidRepositoryPath);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_and_remote_ids_are_bounded_and_unambiguous() {
        assert!(ProviderId::new("github").is_ok());
        assert!(ProviderId::new("git-lab").is_ok());
        assert!(ProviderId::new("../github").is_err());
        assert!(ProviderId::new("GitHub").is_err());
        assert!(serde_json::from_str::<ProviderId>("\"../bad\"").is_err());
        assert!(RemoteId::new("12345").is_ok());
        assert!(RemoteId::new("bad\nidentity").is_err());
        assert!(serde_json::from_str::<RemoteId>("\"bad\\nidentity\"").is_err());
    }

    #[test]
    fn pagination_rejects_unbounded_or_controlled_input() {
        assert!(
            PageRequest {
                page_size: 30,
                cursor: None
            }
            .validate()
            .is_ok()
        );
        assert!(
            PageRequest {
                page_size: 0,
                cursor: None
            }
            .validate()
            .is_err()
        );
        assert!(
            PageRequest {
                page_size: 101,
                cursor: None
            }
            .validate()
            .is_err()
        );
        assert!(
            PageRequest {
                page_size: 10,
                cursor: Some("bad\npage".to_owned())
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn branch_names_reject_git_ref_injection_and_ambiguous_paths() {
        let request = CreateBranchRequest {
            task_id: "task-1".to_owned(),
            repository: RemoteId::new("repo-1").expect("valid ID"),
            base_revision: "a".repeat(40),
            name: "feature/provider-connect".to_owned(),
            source_branch: "main".to_owned(),
        };
        assert!(request.validate().is_ok());
        for name in [
            "../main",
            "-force",
            "feature//x",
            "feature/.hidden",
            "main.lock",
            "a@{b}",
        ] {
            let invalid = CreateBranchRequest {
                name: name.to_owned(),
                ..request.clone()
            };
            assert_eq!(invalid.validate(), Err(GitContractError::InvalidGitRef));
        }
    }

    #[test]
    fn commit_requests_enforce_paths_and_resource_limits() {
        let request = CreateCommitRequest {
            task_id: "task-1".to_owned(),
            repository: RemoteId::new("repo-1").expect("valid ID"),
            base_revision: "a".repeat(40),
            branch: "feature/work".to_owned(),
            message: "Add provider integration".to_owned(),
            changes: vec![CommitFileChange {
                path: "src/lib.rs".to_owned(),
                contents: b"pub fn ready() {}".to_vec(),
            }],
        };
        assert!(request.validate().is_ok());

        let traversal = CreateCommitRequest {
            changes: vec![CommitFileChange {
                path: "../outside.rs".to_owned(),
                contents: Vec::new(),
            }],
            ..request.clone()
        };
        assert_eq!(
            traversal.validate(),
            Err(GitContractError::InvalidRepositoryPath)
        );

        let oversized = CreateCommitRequest {
            changes: vec![CommitFileChange {
                path: "large.bin".to_owned(),
                contents: vec![0; CreateCommitRequest::MAX_FILE_BYTES + 1],
            }],
            ..request
        };
        assert_eq!(oversized.validate(), Err(GitContractError::CommitTooLarge));
    }

    #[test]
    fn change_requests_require_distinct_valid_branches() {
        let request = CreateChangeRequest {
            task_id: "task-1".to_owned(),
            repository: RemoteId::new("repo-1").expect("valid ID"),
            base_revision: "a".repeat(40),
            title: "Add provider integration".to_owned(),
            description: None,
            source_branch: "feature/provider".to_owned(),
            target_branch: "main".to_owned(),
            draft: true,
        };
        assert!(request.validate().is_ok());
        let invalid = CreateChangeRequest {
            target_branch: request.source_branch.clone(),
            ..request
        };
        assert_eq!(
            invalid.validate(),
            Err(GitContractError::InvalidChangeRequest)
        );
    }

    #[test]
    fn provider_errors_do_not_retain_raw_remote_payloads() {
        let error = GitProviderError {
            kind: GitProviderErrorKind::Authorization,
            retry_after_seconds: None,
        };
        assert_eq!(
            error.to_string(),
            "Git provider operation failed: Authorization"
        );
    }
}
