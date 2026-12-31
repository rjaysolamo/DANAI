//! GitLab REST adapter for GitLab.com and explicitly configured self-managed hosts.

#![forbid(unsafe_code)]

use crate::credentials::{
    CredentialKey, CredentialPurpose, CredentialStore,
};
use crate::http::{
    http_client, parse_json, provider_error, validate_https_resource_url, validate_safe_text,
};
use crate::oauth::{OAuthTokenBundle, OAuthTokenMetadata};
use danai_core::git::{
    AccountIdentity, GitCapabilities, GitProvider, GitProviderError, GitProviderErrorKind,
    Page, PageRequest, ProviderId, RemoteId, RepositorySummary, RepositoryVisibility,
};
use reqwest::blocking::Client;
use serde::Deserialize;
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
            display_name: user
                .name
                .filter(|name| validate_safe_text(name, 512)),
        };
        let access_key = CredentialKey::new(
            provider,
            remote_id.clone(),
            CredentialPurpose::AccessToken,
        );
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
            create_branch: false,
            create_commit: false,
            create_change_request: false,
        }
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

    fn create_branch(
        &self,
        _request: &danai_core::git::CreateBranchRequest,
    ) -> Result<(), GitProviderError> {
        Err(provider_error(GitProviderErrorKind::Authorization))
    }

    fn create_commit(
        &self,
        _request: &danai_core::git::CreateCommitRequest,
    ) -> Result<RemoteId, GitProviderError> {
        Err(provider_error(GitProviderErrorKind::Authorization))
    }

    fn create_change_request(
        &self,
        _request: &danai_core::git::CreateChangeRequest,
    ) -> Result<RemoteId, GitProviderError> {
        Err(provider_error(GitProviderErrorKind::Authorization))
    }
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
}
