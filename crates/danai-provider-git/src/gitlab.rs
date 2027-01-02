//! GitLab REST adapter for GitLab.com and explicitly configured self-managed hosts.

#![forbid(unsafe_code)]

use crate::credentials::{CredentialKey, CredentialPurpose, CredentialStore};
use crate::http::{
    http_client, parse_json, provider_error, validate_https_resource_url, validate_safe_text,
};
use crate::oauth::{OAuthTokenBundle, OAuthTokenMetadata};
use crate::write::{
    GitRemoteWriter, branch_write_scope, change_request_write_scope, commit_write_scope,
    encode_commit_file, validate_write_authorization,
};
use base64::Engine;
use danai_core::git::{
    AccountIdentity, CreateBranchRequest, CreateChangeRequest, CreateCommitRequest,
    GitCapabilities, GitProvider, GitProviderError, GitProviderErrorKind, Page, PageRequest,
    ProviderId, RemoteId, RepositoryFile, RepositorySummary, RepositoryVisibility,
};
use reqwest::blocking::Client;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use url::Url;

const USER_AGENT: &str = "DANAI-Git-Integration";

/// Authenticated GitLab adapter. The configured instance URL is validated
/// before it is used to construct any API or repository URL.
pub struct GitLabProvider {
    account: AccountIdentity,
    instance_base_url: String,
    instance_host: String,
    api_base_url: String,
    store: Arc<dyn CredentialStore>,
    access_key: CredentialKey,
    client: Client,
}

#[derive(Deserialize)]
struct GitLabUser {
    id: u64,
    username: String,
    name: Option<String>,
}

#[derive(Deserialize)]
struct GitLabProject {
    id: u64,
    name: String,
    path_with_namespace: String,
    http_url_to_repo: String,
    web_url: String,
    default_branch: Option<String>,
    visibility: String,
    archived: bool,
}

impl GitLabProvider {
    /// Validates the access token with the selected instance before storing it.
    /// The instance must be HTTPS and contain no credentials, query, or fragment.
    pub fn authenticate(
        instance_base_url: &str,
        bundle: OAuthTokenBundle,
        store: Arc<dyn CredentialStore>,
    ) -> Result<(Self, OAuthTokenMetadata), GitProviderError> {
        if bundle.provider_id().as_str() != "gitlab" {
            return Err(provider_error(GitProviderErrorKind::Validation));
        }
        let base = validate_instance_base_url(instance_base_url)?;
        let instance_host = base
            .host_str()
            .ok_or_else(|| provider_error(GitProviderErrorKind::Validation))?
            .to_owned();
        if bundle.issuer_host() != instance_host {
            return Err(provider_error(GitProviderErrorKind::Validation));
        }
        let instance_base_url = base.as_str().trim_end_matches('/').to_owned();
        let api_base_url = format!("{instance_base_url}/api/v4");
        let client = http_client()?;

        let user: GitLabUser = parse_json(
            client
                .get(format!("{api_base_url}/user"))
                .bearer_auth(bundle.expose_access_token())
                .header(reqwest::header::USER_AGENT, USER_AGENT)
                .send()
                .map_err(|_| provider_error(GitProviderErrorKind::Transport))?,
        )?;
        if user.id == 0 || !validate_safe_text(&user.username, 256) {
            return Err(provider_error(GitProviderErrorKind::Validation));
        }

        let provider = bundle.provider_id().clone();
        let remote_id = RemoteId::new(user.id.to_string())
            .map_err(|_| provider_error(GitProviderErrorKind::Validation))?;
        let account = AccountIdentity {
            provider: provider.clone(),
            remote_id: remote_id.clone(),
            username: user.username,
            display_name: user.name.filter(|name| validate_safe_text(name, 512)),
        };
        let access_key =
            CredentialKey::new(provider, remote_id.clone(), CredentialPurpose::AccessToken);
        let metadata = bundle
            .store(store.as_ref(), remote_id)
            .map_err(|_| provider_error(GitProviderErrorKind::Unavailable))?;

        Ok((
            Self {
                account,
                instance_base_url,
                instance_host,
                api_base_url,
                store,
                access_key,
                client,
            },
            metadata,
        ))
    }

    #[must_use]
    pub fn account_identity(&self) -> &AccountIdentity {
        &self.account
    }

    #[must_use]
    pub fn instance_base_url(&self) -> &str {
        &self.instance_base_url
    }

    fn access_token(&self) -> Result<crate::credentials::SecretString, GitProviderError> {
        self.store
            .load(&self.access_key)
            .map_err(|_| provider_error(GitProviderErrorKind::Unavailable))?
            .ok_or_else(|| provider_error(GitProviderErrorKind::Authentication))
    }

    fn repository_page(
        &self,
        request: &PageRequest,
    ) -> Result<(Vec<GitLabProject>, Option<String>), GitProviderError> {
        request
            .validate()
            .map_err(|_| provider_error(GitProviderErrorKind::Validation))?;
        let page = parse_page(request.cursor.as_deref())?;
        let token = self.access_token()?;
        let url = format!(
            "{}/projects?membership=true&order_by=last_activity_at&per_page={}&page={page}",
            self.api_base_url, request.page_size
        );
        let response = self
            .client
            .get(url)
            .bearer_auth(token.expose_secret())
            .header(reqwest::header::USER_AGENT, USER_AGENT)
            .send()
            .map_err(|_| provider_error(GitProviderErrorKind::Transport))?;
        let next_page = response
            .headers()
            .get("x-next-page")
            .and_then(|value| value.to_str().ok())
            .filter(|value| !value.is_empty() && *value != "0")
            .map(str::to_owned);
        if next_page
            .as_deref()
            .is_some_and(|value| parse_page(Some(value)).is_err())
        {
            return Err(provider_error(GitProviderErrorKind::Validation));
        }
        let projects: Vec<GitLabProject> = parse_json(response)?;
        Ok((projects, next_page))
    }

    fn validate_project(
        &self,
        project: GitLabProject,
    ) -> Result<RepositorySummary, GitProviderError> {
        if project.id == 0
            || !validate_safe_text(&project.name, 512)
            || !validate_safe_text(&project.path_with_namespace, 1024)
            || project.path_with_namespace.matches('/').count() == 0
        {
            return Err(provider_error(GitProviderErrorKind::Validation));
        }
        validate_https_resource_url(&project.http_url_to_repo, &self.instance_host)?;
        validate_https_resource_url(&project.web_url, &self.instance_host)?;
        if project
            .default_branch
            .as_ref()
            .is_some_and(|branch| !validate_safe_text(branch, 255))
        {
            return Err(provider_error(GitProviderErrorKind::Validation));
        }

        let (namespace, name) = project
            .path_with_namespace
            .rsplit_once('/')
            .ok_or_else(|| provider_error(GitProviderErrorKind::Validation))?;
        if !validate_safe_text(namespace, 768) || !validate_safe_text(name, 256) {
            return Err(provider_error(GitProviderErrorKind::Validation));
        }
        let visibility = match project.visibility.as_str() {
            "public" => RepositoryVisibility::Public,
            "private" => RepositoryVisibility::Private,
            "internal" => RepositoryVisibility::Internal,
            _ => RepositoryVisibility::Unknown,
        };

        Ok(RepositorySummary {
            provider: self.account.provider.clone(),
            remote_id: RemoteId::new(project.id.to_string())
                .map_err(|_| provider_error(GitProviderErrorKind::Validation))?,
            namespace: namespace.to_owned(),
            name: project.name,
            default_branch: project.default_branch,
            clone_url: project.http_url_to_repo,
            web_url: project.web_url,
            visibility,
            archived: project.archived,
        })
    }
}

impl GitProvider for GitLabProvider {
    fn provider_id(&self) -> &ProviderId {
        &self.account.provider
    }

    fn account(&self) -> Result<AccountIdentity, GitProviderError> {
        Ok(self.account.clone())
    }

    fn capabilities(&self) -> GitCapabilities {
        GitCapabilities {
            list_repositories: true,
            read_repository: true,
            create_branch: true,
            create_commit: true,
            create_change_request: true,
        }
    }

    fn read_file(
        &self,
        repository: &RemoteId,
        path: &str,
        revision: &str,
        max_bytes: usize,
    ) -> Result<RepositoryFile, GitProviderError> {
        if !valid_read_request(path, revision, max_bytes) {
            return Err(provider_error(GitProviderErrorKind::Validation));
        }
        let token = self.access_token()?;
        let project_id = self.numeric_project_id(repository)?;
        let encoded_path = url::form_urlencoded::byte_serialize(path.as_bytes())
            .collect::<String>()
            .replace('+', "%20");
        #[derive(Deserialize)]
        struct FileResponse {
            file_path: String,
            encoding: String,
            content: String,
            size: usize,
        }
        let response: FileResponse = parse_json(
            self.client
                .get(format!(
                    "{}/projects/{project_id}/repository/files/{encoded_path}",
                    self.api_base_url
                ))
                .bearer_auth(token.expose_secret())
                .header(reqwest::header::USER_AGENT, USER_AGENT)
                .query(&[("ref", revision)])
                .send()
                .map_err(|_| provider_error(GitProviderErrorKind::Transport))?,
        )?;
        if response.file_path != path || response.encoding != "base64" || response.size > max_bytes
        {
            return Err(provider_error(GitProviderErrorKind::Validation));
        }
        let contents = base64::engine::general_purpose::STANDARD
            .decode(response.content.replace(['\r', '\n'], ""))
            .map_err(|_| provider_error(GitProviderErrorKind::Validation))?;
        if contents.len() != response.size || contents.len() > max_bytes {
            return Err(provider_error(GitProviderErrorKind::Validation));
        }
        Ok(RepositoryFile {
            path: response.file_path,
            revision: revision.to_owned(),
            contents,
        })
    }

    fn list_repositories(
        &self,
        request: &PageRequest,
    ) -> Result<Page<RepositorySummary>, GitProviderError> {
        let (projects, next_cursor) = self.repository_page(request)?;
        let items = projects
            .into_iter()
            .map(|project| self.validate_project(project))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Page { items, next_cursor })
    }
}

fn valid_read_request(path: &str, revision: &str, max_bytes: usize) -> bool {
    !path.is_empty()
        && path.len() <= 1024
        && !path.starts_with('/')
        && !path.contains(['\\', ':'])
        && !path
            .split('/')
            .any(|part| part.is_empty() || matches!(part, "." | ".."))
        && !path.chars().any(char::is_control)
        && (revision.len() == 40 || revision.len() == 64)
        && revision.bytes().all(|byte| byte.is_ascii_hexdigit())
        && max_bytes > 0
        && max_bytes <= 1_048_576
}

fn validate_instance_base_url(value: &str) -> Result<Url, GitProviderError> {
    let url = Url::parse(value).map_err(|_| provider_error(GitProviderErrorKind::Validation))?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.port().is_some_and(|port| port != 443)
    {
        return Err(provider_error(GitProviderErrorKind::Validation));
    }
    Ok(url)
}

fn parse_page(cursor: Option<&str>) -> Result<u64, GitProviderError> {
    match cursor {
        None => Ok(1),
        Some(value) => {
            let page = value
                .parse::<u64>()
                .map_err(|_| provider_error(GitProviderErrorKind::Validation))?;
            if page == 0 || page > 1_000_000 {
                return Err(provider_error(GitProviderErrorKind::Validation));
            }
            Ok(page)
        }
    }
}

#[derive(Deserialize)]
struct GitLabBranch {
    name: String,
    commit: GitLabBranchCommit,
}

#[derive(Deserialize)]
struct GitLabBranchCommit {
    id: String,
}

#[derive(Deserialize)]
struct GitLabCommit {
    id: String,
}

#[derive(Deserialize)]
struct GitLabMergeRequest {
    iid: u64,
}

impl GitLabProvider {
    fn numeric_project_id(&self, repository: &RemoteId) -> Result<u64, GitProviderError> {
        let id = repository
            .as_str()
            .parse::<u64>()
            .map_err(|_| provider_error(GitProviderErrorKind::Validation))?;
        if id == 0 {
            return Err(provider_error(GitProviderErrorKind::Validation));
        }
        Ok(id)
    }

    fn encoded_branch(branch: &str) -> String {
        url::form_urlencoded::byte_serialize(branch.as_bytes()).collect()
    }

    fn file_last_commit_id(
        &self,
        token: &str,
        project_id: u64,
        path: &str,
        branch: &str,
    ) -> Result<Option<String>, GitProviderError> {
        let encoded_path: String = url::form_urlencoded::byte_serialize(path.as_bytes())
            .collect::<String>()
            .replace('+', "%20");
        let response = self
            .client
            .head(format!(
                "{}/projects/{project_id}/repository/files/{encoded_path}",
                self.api_base_url
            ))
            .bearer_auth(token)
            .header(reqwest::header::USER_AGENT, USER_AGENT)
            .query(&[("ref", branch)])
            .send()
            .map_err(|_| provider_error(GitProviderErrorKind::Transport))?;
        if response.status().as_u16() == 404 {
            return Ok(None);
        }
        if !response.status().is_success() {
            return Err(crate::http::map_http_status(&response));
        }
        let last_commit = response
            .headers()
            .get("x-gitlab-last-commit-id")
            .and_then(|value| value.to_str().ok())
            .filter(|value| value.len() == 40 || value.len() == 64)
            .filter(|value| value.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .ok_or_else(|| provider_error(GitProviderErrorKind::Validation))?;
        Ok(Some(last_commit.to_owned()))
    }

    fn branch_revision(
        &self,
        token: &str,
        project_id: u64,
        branch: &str,
    ) -> Result<String, GitProviderError> {
        let encoded = Self::encoded_branch(branch);
        let response: GitLabBranch = parse_json(
            self.client
                .get(format!(
                    "{}/projects/{project_id}/repository/branches/{encoded}",
                    self.api_base_url
                ))
                .bearer_auth(token)
                .header(reqwest::header::USER_AGENT, USER_AGENT)
                .send()
                .map_err(|_| provider_error(GitProviderErrorKind::Transport))?,
        )?;
        if response.name != branch
            || !(response.commit.id.len() == 40 || response.commit.id.len() == 64)
            || !response
                .commit
                .id
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(provider_error(GitProviderErrorKind::Validation));
        }
        Ok(response.commit.id)
    }
}

impl GitRemoteWriter for GitLabProvider {
    fn create_branch_authorized(
        &self,
        request: &CreateBranchRequest,
        authorization: danai_policy::GitWriteAuthorization,
    ) -> Result<(), GitProviderError> {
        let scope = branch_write_scope(&self.account.provider, &self.account.remote_id, request)?;
        validate_write_authorization(authorization, scope)?;
        let token = self.access_token()?;
        let project_id = self.numeric_project_id(&request.repository)?;
        let source_revision =
            self.branch_revision(token.expose_secret(), project_id, &request.source_branch)?;
        if !source_revision.eq_ignore_ascii_case(&request.base_revision) {
            return Err(provider_error(GitProviderErrorKind::Conflict));
        }
        let created: GitLabBranch = parse_json(
            self.client
                .post(format!(
                    "{}/projects/{project_id}/repository/branches",
                    self.api_base_url
                ))
                .bearer_auth(token.expose_secret())
                .header(reqwest::header::USER_AGENT, USER_AGENT)
                .query(&[
                    ("branch", request.name.as_str()),
                    ("ref", request.base_revision.as_str()),
                ])
                .send()
                .map_err(|_| provider_error(GitProviderErrorKind::Transport))?,
        )?;
        if created.name != request.name
            || !created
                .commit
                .id
                .eq_ignore_ascii_case(&request.base_revision)
        {
            return Err(provider_error(GitProviderErrorKind::Conflict));
        }
        Ok(())
    }

    fn create_commit_authorized(
        &self,
        request: &CreateCommitRequest,
        authorization: danai_policy::GitWriteAuthorization,
    ) -> Result<RemoteId, GitProviderError> {
        request
            .validate()
            .map_err(|_| provider_error(GitProviderErrorKind::Validation))?;
        let scope = commit_write_scope(&self.account.provider, &self.account.remote_id, request)?;
        validate_write_authorization(authorization, scope)?;
        let token = self.access_token()?;
        let project_id = self.numeric_project_id(&request.repository)?;
        let branch_revision =
            self.branch_revision(token.expose_secret(), project_id, &request.branch)?;
        if !branch_revision.eq_ignore_ascii_case(&request.base_revision) {
            return Err(provider_error(GitProviderErrorKind::Conflict));
        }

        let mut actions = Vec::with_capacity(request.changes.len());
        for change in &request.changes {
            let existing = self.file_last_commit_id(
                token.expose_secret(),
                project_id,
                &change.path,
                &request.branch,
            )?;
            let (action, last_commit_id) = match existing {
                Some(last_commit_id) => ("update", Some(last_commit_id)),
                None => ("create", None),
            };
            let mut file_action = json!({
                "action": action,
                "file_path": change.path,
                "content": encode_commit_file(&change.contents),
                "encoding": "base64",
            });
            if let Some(last_commit_id) = last_commit_id {
                file_action["last_commit_id"] = json!(last_commit_id);
            }
            actions.push(file_action);
        }
        let created: GitLabCommit = parse_json(
            self.client
                .post(format!(
                    "{}/projects/{project_id}/repository/commits",
                    self.api_base_url
                ))
                .bearer_auth(token.expose_secret())
                .header(reqwest::header::USER_AGENT, USER_AGENT)
                .json(&json!({
                    "branch": request.branch,
                    "commit_message": request.message,
                    "start_sha": request.base_revision,
                    "actions": actions,
                }))
                .send()
                .map_err(|_| provider_error(GitProviderErrorKind::Transport))?,
        )?;
        if !(created.id.len() == 40 || created.id.len() == 64)
            || !created.id.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(provider_error(GitProviderErrorKind::Validation));
        }
        RemoteId::new(created.id).map_err(|_| provider_error(GitProviderErrorKind::Validation))
    }

    fn create_change_request_authorized(
        &self,
        request: &CreateChangeRequest,
        authorization: danai_policy::GitWriteAuthorization,
    ) -> Result<RemoteId, GitProviderError> {
        request
            .validate()
            .map_err(|_| provider_error(GitProviderErrorKind::Validation))?;
        let scope =
            change_request_write_scope(&self.account.provider, &self.account.remote_id, request)?;
        validate_write_authorization(authorization, scope)?;
        let token = self.access_token()?;
        let project_id = self.numeric_project_id(&request.repository)?;
        let target_revision =
            self.branch_revision(token.expose_secret(), project_id, &request.target_branch)?;
        if !target_revision.eq_ignore_ascii_case(&request.base_revision) {
            return Err(provider_error(GitProviderErrorKind::Conflict));
        }
        let source_revision =
            self.branch_revision(token.expose_secret(), project_id, &request.source_branch)?;
        if source_revision.eq_ignore_ascii_case(&target_revision) {
            return Err(provider_error(GitProviderErrorKind::Validation));
        }

        let title = if request.draft && !request.title.starts_with("Draft: ") {
            format!("Draft: {}", request.title)
        } else {
            request.title.clone()
        };
        let created: GitLabMergeRequest = parse_json(
            self.client
                .post(format!(
                    "{}/projects/{project_id}/merge_requests",
                    self.api_base_url
                ))
                .bearer_auth(token.expose_secret())
                .header(reqwest::header::USER_AGENT, USER_AGENT)
                .json(&json!({
                    "source_branch": request.source_branch,
                    "target_branch": request.target_branch,
                    "title": title,
                    "description": request.description,
                }))
                .send()
                .map_err(|_| provider_error(GitProviderErrorKind::Transport))?,
        )?;
        if created.iid == 0 {
            return Err(provider_error(GitProviderErrorKind::Validation));
        }
        RemoteId::new(created.iid.to_string())
            .map_err(|_| provider_error(GitProviderErrorKind::Validation))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_https_gitlab_instances_without_credentials_or_query() {
        assert!(validate_instance_base_url("https://gitlab.com").is_ok());
        assert!(validate_instance_base_url("https://git.example.org/gitlab").is_ok());
        assert!(validate_instance_base_url("http://gitlab.com").is_err());
        assert!(validate_instance_base_url("https://user@gitlab.com").is_err());
        assert!(validate_instance_base_url("https://gitlab.com?redirect=attacker").is_err());
    }

    #[test]
    fn pagination_cursors_are_bounded_positive_integers() {
        assert_eq!(parse_page(None), Ok(1));
        assert_eq!(parse_page(Some("4")), Ok(4));
        assert!(parse_page(Some("0")).is_err());
        assert!(parse_page(Some("next")).is_err());
    }

    #[test]
    fn repository_file_requests_are_path_and_size_bounded() {
        let revision = "b".repeat(64);
        assert!(valid_read_request("src/lib.rs", &revision, 4096));
        assert!(!valid_read_request("../secrets", &revision, 4096));
        assert!(!valid_read_request("/etc/passwd", &revision, 4096));
        assert!(!valid_read_request("src\\\\lib.rs", &revision, 4096));
        assert!(!valid_read_request("src/lib.rs", "main", 4096));
        assert!(!valid_read_request("src/lib.rs", &revision, 0));
        assert!(!valid_read_request("src/lib.rs", &revision, 1_048_577));
    }
}
