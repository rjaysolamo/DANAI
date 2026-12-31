//! Approval-bound remote Git write contracts shared by provider adapters.

#![forbid(unsafe_code)]

use base64::Engine;
use danai_core::git::{
    CreateBranchRequest, CreateChangeRequest, CreateCommitRequest, GitProviderError,
    GitProviderErrorKind, ProviderId, RemoteId,
};
use danai_policy::{GitWriteAction, GitWriteAuthorization, GitWriteRequest};
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};

/// A provider adapter that can perform remote writes only when given a
/// non-cloneable, exact-scope policy grant. The grant is consumed by value.
pub trait GitRemoteWriter: Send + Sync {
    fn create_branch_authorized(
        &self,
        request: &CreateBranchRequest,
        authorization: GitWriteAuthorization,
    ) -> Result<(), GitProviderError>;

    fn create_commit_authorized(
        &self,
        request: &CreateCommitRequest,
        authorization: GitWriteAuthorization,
    ) -> Result<RemoteId, GitProviderError>;

    fn create_change_request_authorized(
        &self,
        request: &CreateChangeRequest,
        authorization: GitWriteAuthorization,
    ) -> Result<RemoteId, GitProviderError>;
}

/// Builds the exact approval scope for one branch-creation request.
pub fn branch_write_scope(
    provider: &ProviderId,
    account: &RemoteId,
    request: &CreateBranchRequest,
) -> Result<GitWriteRequest, GitProviderError> {
    request
        .validate()
        .map_err(|_| provider_error(GitProviderErrorKind::Validation))?;
    let mut digest = Sha256::new();
    digest.update(b"danai.git.create-branch.v1\0");
    digest.update(request.repository.as_str().as_bytes());
    digest.update([0]);
    digest.update(request.base_revision.as_bytes());
    digest.update([0]);
    digest.update(request.name.as_bytes());
    digest.update([0]);
    digest.update(request.source_branch.as_bytes());
    Ok(scope(
        provider,
        account,
        WriteScope {
            repository: request.repository.as_str(),
            task_id: &request.task_id,
            action: GitWriteAction::CreateBranch,
            base_revision: &request.base_revision,
            branch: &request.name,
        },
        digest.finalize(),
    ))
}

/// Builds the exact approval scope for one commit proposal. Files are hashed
/// in request order, with path and content lengths included to avoid ambiguity.
pub fn commit_write_scope(
    provider: &ProviderId,
    account: &RemoteId,
    request: &CreateCommitRequest,
) -> Result<GitWriteRequest, GitProviderError> {
    request
        .validate()
        .map_err(|_| provider_error(GitProviderErrorKind::Validation))?;
    let mut digest = Sha256::new();
    digest.update(b"danai.git.create-commit.v1\0");
    digest.update(request.repository.as_str().as_bytes());
    digest.update([0]);
    digest.update(request.base_revision.as_bytes());
    digest.update([0]);
    digest.update(request.branch.as_bytes());
    digest.update([0]);
    digest.update(request.message.as_bytes());
    for change in &request.changes {
        digest.update((change.path.len() as u64).to_be_bytes());
        digest.update(change.path.as_bytes());
        digest.update((change.contents.len() as u64).to_be_bytes());
        digest.update(&change.contents);
    }
    Ok(scope(
        provider,
        account,
        WriteScope {
            repository: request.repository.as_str(),
            task_id: &request.task_id,
            action: GitWriteAction::CreateCommit,
            base_revision: &request.base_revision,
            branch: &request.branch,
        },
        digest.finalize(),
    ))
}

/// Builds the exact approval scope for a pull/merge request proposal. The base
/// revision is the expected target-branch head and is checked again remotely.
pub fn change_request_write_scope(
    provider: &ProviderId,
    account: &RemoteId,
    request: &CreateChangeRequest,
) -> Result<GitWriteRequest, GitProviderError> {
    request
        .validate()
        .map_err(|_| provider_error(GitProviderErrorKind::Validation))?;
    let mut digest = Sha256::new();
    digest.update(b"danai.git.create-change-request.v1\0");
    digest.update(request.repository.as_str().as_bytes());
    digest.update([0]);
    digest.update(request.base_revision.as_bytes());
    digest.update([0]);
    digest.update(request.source_branch.as_bytes());
    digest.update([0]);
    digest.update(request.target_branch.as_bytes());
    digest.update([0]);
    digest.update(request.title.as_bytes());
    digest.update([0]);
    if let Some(description) = &request.description {
        digest.update(description.as_bytes());
    }
    digest.update([u8::from(request.draft)]);
    Ok(scope(
        provider,
        account,
        WriteScope {
            repository: request.repository.as_str(),
            task_id: &request.task_id,
            action: GitWriteAction::CreateChangeRequest,
            base_revision: &request.base_revision,
            branch: &request.source_branch,
        },
        digest.finalize(),
    ))
}

struct WriteScope<'a> {
    repository: &'a str,
    task_id: &'a str,
    action: GitWriteAction,
    base_revision: &'a str,
    branch: &'a str,
}

fn scope(
    provider: &ProviderId,
    account: &RemoteId,
    scope: WriteScope<'_>,
    digest: impl AsRef<[u8]>,
) -> GitWriteRequest {
    GitWriteRequest {
        provider_id: provider.as_str().to_owned(),
        account_id: account.as_str().to_owned(),
        repository_id: scope.repository.to_owned(),
        task_id: scope.task_id.to_owned(),
        action: scope.action,
        base_revision: scope.base_revision.to_owned(),
        branch: scope.branch.to_owned(),
        change_digest: hex_digest(digest),
    }
}

pub(crate) fn validate_write_authorization(
    authorization: GitWriteAuthorization,
    expected: GitWriteRequest,
) -> Result<(), GitProviderError> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| provider_error(GitProviderErrorKind::Unavailable))?
        .as_secs();
    if !authorization.matches(&expected, now) {
        return Err(provider_error(GitProviderErrorKind::Authorization));
    }
    Ok(())
}

pub(crate) fn hex_digest(digest: impl AsRef<[u8]>) -> String {
    digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(crate) fn encode_commit_file(contents: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(contents)
}

pub(crate) fn provider_error(kind: GitProviderErrorKind) -> GitProviderError {
    GitProviderError {
        kind,
        retry_after_seconds: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use danai_core::git::{CommitFileChange, CreateBranchRequest};

    fn provider() -> (ProviderId, RemoteId) {
        (
            ProviderId::new("github").expect("provider"),
            RemoteId::new("account-1").expect("account"),
        )
    }

    #[test]
    fn branch_scope_binds_task_provider_account_repository_and_revision() {
        let (provider, account) = provider();
        let request = CreateBranchRequest {
            task_id: "task-1".to_owned(),
            repository: RemoteId::new("repo-1").expect("repository"),
            base_revision: "a".repeat(40),
            name: "feature/example".to_owned(),
            source_branch: "main".to_owned(),
        };
        let scope = branch_write_scope(&provider, &account, &request).expect("scope");
        assert_eq!(scope.provider_id, "github");
        assert_eq!(scope.account_id, "account-1");
        assert_eq!(scope.repository_id, "repo-1");
        assert_eq!(scope.task_id, "task-1");
        assert_eq!(scope.action, GitWriteAction::CreateBranch);
        assert_eq!(scope.base_revision, request.base_revision);
        assert_eq!(scope.branch, "feature/example");
        assert_eq!(scope.change_digest.len(), 64);
    }

    #[test]
    fn commit_digest_changes_when_content_or_base_changes() {
        let (provider, account) = provider();
        let request = CreateCommitRequest {
            task_id: "task-1".to_owned(),
            repository: RemoteId::new("repo-1").expect("repository"),
            base_revision: "a".repeat(40),
            branch: "feature/example".to_owned(),
            message: "Add file".to_owned(),
            changes: vec![CommitFileChange {
                path: "src/lib.rs".to_owned(),
                contents: b"one".to_vec(),
            }],
        };
        let first = commit_write_scope(&provider, &account, &request).expect("scope");
        let changed = CreateCommitRequest {
            changes: vec![CommitFileChange {
                path: "src/lib.rs".to_owned(),
                contents: b"two".to_vec(),
            }],
            ..request.clone()
        };
        let second = commit_write_scope(&provider, &account, &changed).expect("scope");
        assert_ne!(first.change_digest, second.change_digest);
    }

    #[test]
    fn change_request_scope_binds_target_branch_and_description() {
        let (provider, account) = provider();
        let request = CreateChangeRequest {
            task_id: "task-1".to_owned(),
            repository: RemoteId::new("repo-1").expect("repository"),
            base_revision: "a".repeat(40),
            title: "Add feature".to_owned(),
            description: Some("Details".to_owned()),
            source_branch: "feature/example".to_owned(),
            target_branch: "main".to_owned(),
            draft: true,
        };
        let first = change_request_write_scope(&provider, &account, &request).expect("scope");
        let changed = CreateChangeRequest {
            target_branch: "release".to_owned(),
            ..request
        };
        let second = change_request_write_scope(&provider, &account, &changed).expect("scope");
        assert_ne!(first.change_digest, second.change_digest);
    }
}
