//! GitHub REST adapter. OAuth tokens are read only from host credential storage.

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
use serde_json::{Value, json};
use std::sync::Arc;

const API_BASE: &str = "https://api.github.com";
const WEB_HOST: &str = "github.com";
const USER_AGENT: &str = "DANAI-Git-Integration";

/// Authenticated GitHub account adapter. It stores no token value; each
/// operation resolves the current host-owned credential by opaque reference.
pub struct GitHubProvider {
    account: AccountIdentity,
    store: Arc<dyn CredentialStore>,
    access_key: CredentialKey,
    client: Client,
}

#[derive(Deserialize)]
struct GitHubUser {
    id: u64,
    login: String,
    name: Option<String>,
}

#[derive(Deserialize)]
struct GitHubRepository {
    id: u64,
    name: String,
    full_name: String,
    owner: GitHubRepositoryOwner,
    clone_url: String,
    html_url: String,
    default_branch: Option<String>,
    visibility: Option<String>,
    private: bool,
    archived: bool,
}

#[derive(Deserialize)]
struct GitHubRepositoryOwner {
    login: String,
}

impl GitHubProvider {
    /// Validates the token with GitHub's identity endpoint and stores it only
    /// after the provider account ID has been resolved.
    pub fn authenticate(
        bundle: OAuthTokenBundle,
        store: Arc<dyn CredentialStore>,
    ) -> Result<(Self, OAuthTokenMetadata), GitProviderError> {
        if bundle.provider_id().as_str() != "github" || bundle.issuer_host() != WEB_HOST {
            return Err(provider_error(GitProviderErrorKind::Validation));
        }
        let client = http_client()?;
        let user: GitHubUser = parse_json(
            client
                .get(format!("{API_BASE}/user"))
                .bearer_auth(bundle.expose_access_token())
                .header(reqwest::header::USER_AGENT, USER_AGENT)
                .header("X-GitHub-Api-Version", "2022-11-28")
                .send()
                .map_err(|_| provider_error(GitProviderErrorKind::Transport))?,
        )?;
        if user.id == 0 || !validate_safe_text(&user.login, 256) {
            return Err(provider_error(GitProviderErrorKind::Validation));
        }

        let provider = bundle.provider_id().clone();
        let remote_id = RemoteId::new(user.id.to_string())
            .map_err(|_| provider_error(GitProviderErrorKind::Validation))?;
        let account = AccountIdentity {
            provider: provider.clone(),
            remote_id: remote_id.clone(),
            username: user.login,
            display_name: user.name.filter(|name| validate_safe_text(name, 512)),
        };
        let access_key = CredentialKey::new(provider, remote_id, CredentialPurpose::AccessToken);
        let metadata = bundle
            .store(store.as_ref(), account.remote_id.clone())
            .map_err(|_| provider_error(GitProviderErrorKind::Transport))?;

        Ok((
            Self {
                account,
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

    fn access_token(&self) -> Result<crate::credentials::SecretString, GitProviderError> {
        self.store
            .load(&self.access_key)
            .map_err(|_| provider_error(GitProviderErrorKind::Unavailable))?
            .ok_or_else(|| provider_error(GitProviderErrorKind::Authentication))
    }

    fn repository_page(
        &self,
        request: &PageRequest,
    ) -> Result<(Vec<GitHubRepository>, Option<String>), GitProviderError> {
        request
            .validate()
            .map_err(|_| provider_error(GitProviderErrorKind::Validation))?;
        let page = parse_page(request.cursor.as_deref())?;
        let token = self.access_token()?;
        let url = format!(
            "{API_BASE}/user/repos?visibility=all&affiliation=owner%2Ccollaborator%2Corganization_member&sort=updated&per_page={}&page={page}",
            request.page_size
        );
        let response = self
            .client
            .get(url)
            .bearer_auth(token.expose_secret())
            .header(reqwest::header::USER_AGENT, USER_AGENT)
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send()
            .map_err(|_| provider_error(GitProviderErrorKind::Transport))?;
        let has_next = response
            .headers()
            .get(reqwest::header::LINK)
            .and_then(|value| value.to_str().ok())
            .is_some_and(link_has_next);
        let repositories: Vec<GitHubRepository> = parse_json(response)?;
        let next = if has_next {
            page.checked_add(1).map(|next_page| next_page.to_string())
        } else {
            None
        };
        Ok((repositories, next))
    }

    fn validate_repository(
        &self,
        repository: GitHubRepository,
    ) -> Result<RepositorySummary, GitProviderError> {
        if repository.id == 0
            || !validate_safe_text(&repository.name, 512)
            || !validate_safe_text(&repository.full_name, 1024)
            || !validate_safe_text(&repository.owner.login, 256)
        {
            return Err(provider_error(GitProviderErrorKind::Validation));
        }
        validate_https_resource_url(&repository.clone_url, WEB_HOST)?;
        validate_https_resource_url(&repository.html_url, WEB_HOST)?;
        let expected_prefix = format!("{}/", repository.owner.login);
        if !repository.full_name.starts_with(&expected_prefix)
            || repository
                .clone_url
                .trim_end_matches(".git")
                .trim_end_matches('/')
                != repository.html_url.trim_end_matches('/')
        {
            return Err(provider_error(GitProviderErrorKind::Validation));
        }
        if repository
            .default_branch
            .as_ref()
            .is_some_and(|branch| !validate_safe_text(branch, 255))
        {
            return Err(provider_error(GitProviderErrorKind::Validation));
        }

        let visibility = match repository.visibility.as_deref() {
            Some("public") => RepositoryVisibility::Public,
            Some("private") => RepositoryVisibility::Private,
            Some("internal") => RepositoryVisibility::Internal,
            _ if repository.private => RepositoryVisibility::Private,
            _ => RepositoryVisibility::Unknown,
        };

        Ok(RepositorySummary {
            provider: self.account.provider.clone(),
            remote_id: RemoteId::new(repository.id.to_string())
                .map_err(|_| provider_error(GitProviderErrorKind::Validation))?,
            namespace: repository.owner.login,
            name: repository.name,
            default_branch: repository.default_branch,
            clone_url: repository.clone_url,
            web_url: repository.html_url,
            visibility,
            archived: repository.archived,
        })
    }
}

impl GitProvider for GitHubProvider {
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
        let location = self.repository_location(token.expose_secret(), repository)?;
        Self::validate_repository_location(&location)?;
        let encoded_path = path
            .split('/')
            .map(|part| {
                url::form_urlencoded::byte_serialize(part.as_bytes())
                    .collect::<String>()
                    .replace('+', "%20")
            })
            .collect::<Vec<_>>()
            .join("/");
        #[derive(Deserialize)]
        struct ContentResponse {
            path: String,
            encoding: String,
            content: String,
            size: usize,
        }
        let response: ContentResponse = parse_json(
            self.client
                .get(format!(
                    "{API_BASE}/repos/{}/{}/contents/{encoded_path}",
                    location.owner.login, location.name
                ))
                .bearer_auth(token.expose_secret())
                .header(reqwest::header::USER_AGENT, USER_AGENT)
                .header("X-GitHub-Api-Version", "2022-11-28")
                .query(&[("ref", revision)])
                .send()
                .map_err(|_| provider_error(GitProviderErrorKind::Transport))?,
        )?;
        if response.path != path || response.encoding != "base64" || response.size > max_bytes {
            return Err(provider_error(GitProviderErrorKind::Validation));
        }
        let contents = base64::engine::general_purpose::STANDARD
            .decode(response.content.replace(['\r', '\n'], ""))
            .map_err(|_| provider_error(GitProviderErrorKind::Validation))?;
        if contents.len() != response.size || contents.len() > max_bytes {
            return Err(provider_error(GitProviderErrorKind::Validation));
        }
        Ok(RepositoryFile {
            path: response.path,
            revision: revision.to_owned(),
            contents,
        })
    }

    fn list_repositories(
        &self,
        request: &PageRequest,
    ) -> Result<Page<RepositorySummary>, GitProviderError> {
        let (repositories, next_cursor) = self.repository_page(request)?;
        let items = repositories
            .into_iter()
            .map(|repository| self.validate_repository(repository))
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

fn link_has_next(value: &str) -> bool {
    value.split(',').any(|part| {
        part.split(';')
            .skip(1)
            .any(|attribute| attribute.trim().eq_ignore_ascii_case("rel=\"next\""))
    })
}

#[derive(Deserialize)]
struct GitHubRepositoryLocation {
    name: String,
    owner: GitHubRepositoryOwner,
}

#[derive(Deserialize)]
struct GitHubReference {
    object: GitHubReferenceObject,
}

#[derive(Deserialize)]
struct GitHubReferenceObject {
    sha: String,
}

#[derive(Deserialize)]
struct GitHubCommitTree {
    tree: GitHubTreeObject,
}

#[derive(Deserialize)]
struct GitHubTreeObject {
    sha: String,
}

#[derive(Deserialize)]
struct GitHubCreatedObject {
    sha: String,
}

#[derive(Deserialize)]
struct GitHubPullRequest {
    number: u64,
}

impl GitHubProvider {
    fn repository_location(
        &self,
        token: &str,
        repository_id: &RemoteId,
    ) -> Result<GitHubRepositoryLocation, GitProviderError> {
        let id = repository_id
            .as_str()
            .parse::<u64>()
            .map_err(|_| provider_error(GitProviderErrorKind::Validation))?;
        if id == 0 {
            return Err(provider_error(GitProviderErrorKind::Validation));
        }
        parse_json(
            self.client
                .get(format!("{API_BASE}/repositories/{id}"))
                .bearer_auth(token)
                .header(reqwest::header::USER_AGENT, USER_AGENT)
                .header("X-GitHub-Api-Version", "2022-11-28")
                .send()
                .map_err(|_| provider_error(GitProviderErrorKind::Transport))?,
        )
    }

    fn validate_repository_location(
        location: &GitHubRepositoryLocation,
    ) -> Result<(), GitProviderError> {
        if !validate_safe_text(&location.name, 256)
            || location.name.contains('/')
            || !validate_safe_text(&location.owner.login, 256)
            || location.owner.login.contains('/')
        {
            return Err(provider_error(GitProviderErrorKind::Validation));
        }
        Ok(())
    }

    fn reference_sha(
        &self,
        token: &str,
        owner: &str,
        repository: &str,
        branch: &str,
    ) -> Result<String, GitProviderError> {
        let reference: GitHubReference = parse_json(
            self.client
                .get(format!(
                    "{API_BASE}/repos/{owner}/{repository}/git/ref/heads/{branch}"
                ))
                .bearer_auth(token)
                .header(reqwest::header::USER_AGENT, USER_AGENT)
                .header("X-GitHub-Api-Version", "2022-11-28")
                .send()
                .map_err(|_| provider_error(GitProviderErrorKind::Transport))?,
        )?;
        if !(reference.object.sha.len() == 40 || reference.object.sha.len() == 64)
            || !reference
                .object
                .sha
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(provider_error(GitProviderErrorKind::Validation));
        }
        Ok(reference.object.sha)
    }

    fn send_write_json(
        &self,
        token: &str,
        method: reqwest::Method,
        url: String,
        body: Value,
    ) -> Result<Value, GitProviderError> {
        parse_json(
            self.client
                .request(method, url)
                .bearer_auth(token)
                .header(reqwest::header::USER_AGENT, USER_AGENT)
                .header("X-GitHub-Api-Version", "2022-11-28")
                .json(&body)
                .send()
                .map_err(|_| provider_error(GitProviderErrorKind::Transport))?,
        )
    }
}

impl GitRemoteWriter for GitHubProvider {
    fn create_branch_authorized(
        &self,
        request: &CreateBranchRequest,
        authorization: danai_policy::GitWriteAuthorization,
    ) -> Result<(), GitProviderError> {
        let scope = branch_write_scope(&self.account.provider, &self.account.remote_id, request)?;
        validate_write_authorization(authorization, scope)?;
        let token = self.access_token()?;
        let location = self.repository_location(token.expose_secret(), &request.repository)?;
        Self::validate_repository_location(&location)?;
        let source_sha = self.reference_sha(
            token.expose_secret(),
            &location.owner.login,
            &location.name,
            &request.source_branch,
        )?;
        if !source_sha.eq_ignore_ascii_case(&request.base_revision) {
            return Err(provider_error(GitProviderErrorKind::Conflict));
        }
        let response = self.send_write_json(
            token.expose_secret(),
            reqwest::Method::POST,
            format!(
                "{API_BASE}/repos/{}/{}/git/refs",
                location.owner.login, location.name
            ),
            json!({
                "ref": format!("refs/heads/{}", request.name),
                "sha": request.base_revision,
            }),
        )?;
        if response.get("ref").and_then(Value::as_str)
            != Some(format!("refs/heads/{}", request.name).as_str())
        {
            return Err(provider_error(GitProviderErrorKind::Validation));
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
        let location = self.repository_location(token.expose_secret(), &request.repository)?;
        Self::validate_repository_location(&location)?;

        let branch_sha = self.reference_sha(
            token.expose_secret(),
            &location.owner.login,
            &location.name,
            &request.branch,
        )?;
        if !branch_sha.eq_ignore_ascii_case(&request.base_revision) {
            return Err(provider_error(GitProviderErrorKind::Conflict));
        }

        let base_commit: GitHubCommitTree = parse_json(
            self.client
                .get(format!(
                    "{API_BASE}/repos/{}/{}/git/commits/{}",
                    location.owner.login, location.name, request.base_revision
                ))
                .bearer_auth(token.expose_secret())
                .header(reqwest::header::USER_AGENT, USER_AGENT)
                .header("X-GitHub-Api-Version", "2022-11-28")
                .send()
                .map_err(|_| provider_error(GitProviderErrorKind::Transport))?,
        )?;

        let mut tree_entries = Vec::with_capacity(request.changes.len());
        for change in &request.changes {
            let blob: GitHubCreatedObject = parse_json(
                self.client
                    .post(format!(
                        "{API_BASE}/repos/{}/{}/git/blobs",
                        location.owner.login, location.name
                    ))
                    .bearer_auth(token.expose_secret())
                    .header(reqwest::header::USER_AGENT, USER_AGENT)
                    .header("X-GitHub-Api-Version", "2022-11-28")
                    .json(&json!({
                        "content": encode_commit_file(&change.contents),
                        "encoding": "base64",
                    }))
                    .send()
                    .map_err(|_| provider_error(GitProviderErrorKind::Transport))?,
            )?;
            tree_entries.push(json!({
                "path": change.path,
                "mode": "100644",
                "type": "blob",
                "sha": blob.sha,
            }));
        }

        let tree: GitHubCreatedObject = parse_json(
            self.client
                .post(format!(
                    "{API_BASE}/repos/{}/{}/git/trees",
                    location.owner.login, location.name
                ))
                .bearer_auth(token.expose_secret())
                .header(reqwest::header::USER_AGENT, USER_AGENT)
                .header("X-GitHub-Api-Version", "2022-11-28")
                .json(&json!({
                    "base_tree": base_commit.tree.sha,
                    "tree": tree_entries,
                }))
                .send()
                .map_err(|_| provider_error(GitProviderErrorKind::Transport))?,
        )?;

        let commit: GitHubCreatedObject = parse_json(
            self.client
                .post(format!(
                    "{API_BASE}/repos/{}/{}/git/commits",
                    location.owner.login, location.name
                ))
                .bearer_auth(token.expose_secret())
                .header(reqwest::header::USER_AGENT, USER_AGENT)
                .header("X-GitHub-Api-Version", "2022-11-28")
                .json(&json!({
                    "message": request.message,
                    "tree": tree.sha,
                    "parents": [request.base_revision],
                }))
                .send()
                .map_err(|_| provider_error(GitProviderErrorKind::Transport))?,
        )?;

        let updated: GitHubReference = serde_json::from_value(self.send_write_json(
            token.expose_secret(),
            reqwest::Method::PATCH,
            format!(
                "{API_BASE}/repos/{}/{}/git/refs/heads/{}",
                location.owner.login, location.name, request.branch
            ),
            json!({
                "sha": commit.sha,
                "force": false,
            }),
        )?)
        .map_err(|_| provider_error(GitProviderErrorKind::Validation))?;
        if updated.object.sha != commit.sha {
            return Err(provider_error(GitProviderErrorKind::Conflict));
        }
        RemoteId::new(commit.sha).map_err(|_| provider_error(GitProviderErrorKind::Validation))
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
        let location = self.repository_location(token.expose_secret(), &request.repository)?;
        Self::validate_repository_location(&location)?;
        let target_sha = self.reference_sha(
            token.expose_secret(),
            &location.owner.login,
            &location.name,
            &request.target_branch,
        )?;
        if !target_sha.eq_ignore_ascii_case(&request.base_revision) {
            return Err(provider_error(GitProviderErrorKind::Conflict));
        }
        let source_sha = self.reference_sha(
            token.expose_secret(),
            &location.owner.login,
            &location.name,
            &request.source_branch,
        )?;
        if source_sha.eq_ignore_ascii_case(&target_sha) {
            return Err(provider_error(GitProviderErrorKind::Validation));
        }

        let created: GitHubPullRequest = parse_json(
            self.client
                .post(format!(
                    "{API_BASE}/repos/{}/{}/pulls",
                    location.owner.login, location.name
                ))
                .bearer_auth(token.expose_secret())
                .header(reqwest::header::USER_AGENT, USER_AGENT)
                .header("X-GitHub-Api-Version", "2022-11-28")
                .json(&json!({
                    "title": request.title,
                    "body": request.description,
                    "head": request.source_branch,
                    "base": request.target_branch,
                    "draft": request.draft,
                }))
                .send()
                .map_err(|_| provider_error(GitProviderErrorKind::Transport))?,
        )?;
        if created.number == 0 {
            return Err(provider_error(GitProviderErrorKind::Validation));
        }
        RemoteId::new(created.number.to_string())
            .map_err(|_| provider_error(GitProviderErrorKind::Validation))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_only_bounded_numeric_page_cursors() {
        assert_eq!(parse_page(None), Ok(1));
        assert_eq!(parse_page(Some("3")), Ok(3));
        assert!(parse_page(Some("0")).is_err());
        assert!(parse_page(Some("-1")).is_err());
        assert!(parse_page(Some("1;admin=true")).is_err());
    }

    #[test]
    fn recognizes_next_link_without_accepting_other_relations() {
        assert!(link_has_next("</user/repos?page=2>; rel=\"next\""));
        assert!(!link_has_next("</user/repos?page=1>; rel=\"last\""));
        assert!(!link_has_next("not a link header"));
    }

    #[test]
    fn repository_file_requests_are_path_and_size_bounded() {
        let revision = "a".repeat(40);
        assert!(valid_read_request("src/lib.rs", &revision, 1024));
        assert!(!valid_read_request("../secrets", &revision, 1024));
        assert!(!valid_read_request("/etc/passwd", &revision, 1024));
        assert!(!valid_read_request("src\\\\lib.rs", &revision, 1024));
        assert!(!valid_read_request("src/lib.rs", "main", 1024));
        assert!(!valid_read_request("src/lib.rs", &revision, 0));
        assert!(!valid_read_request("src/lib.rs", &revision, 1_048_577));
    }
}
