//! GitHub REST adapter. OAuth tokens are read only from host credential storage.

#![forbid(unsafe_code)]

use crate::credentials::{
    CredentialKey, CredentialPurpose, CredentialStore,
};
use crate::http::{
    http_client, map_http_status, parse_json, provider_error, validate_https_resource_url,
    validate_safe_text,
};
use crate::oauth::{OAuthTokenBundle, OAuthTokenMetadata};
use danai_core::git::{
    AccountIdentity, GitCapabilities, GitProvider, GitProviderError, GitProviderErrorKind,
    Page, PageRequest, ProviderId, RemoteId, RepositorySummary, RepositoryVisibility,
};
use reqwest::blocking::Client;
use serde::Deserialize;
use std::sync::Arc;

const API_BASE: &str = "https://api.github.com";
const API_HOST: &str = "api.github.com";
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
        if bundle.provider_id().as_str() != "github" {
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
            display_name: user
                .name
                .filter(|name| validate_safe_text(name, 512)),
        };
        let access_key = CredentialKey::new(
            provider,
            remote_id,
            CredentialPurpose::AccessToken,
        );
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
            page.checked_add(1)
                .map(|next_page| next_page.to_string())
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
            || repository.clone_url.trim_end_matches(".git").trim_end_matches('/')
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
            create_branch: false,
            create_commit: false,
            create_change_request: false,
        }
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
}
