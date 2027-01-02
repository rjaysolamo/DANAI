//! Native-host orchestration for Git OAuth sessions and repository discovery.

#![forbid(unsafe_code)]

use anyhow::{Context, Result, bail};
use danai_core::git::{
    AccountIdentity, GitProvider, Page, PageRequest, RemoteId, RepositoryFile, RepositorySummary,
};
use danai_provider_git::{
    CredentialKey, CredentialPurpose, CredentialStore, GitHubProvider, GitLabProvider,
    OAuthAuthorizationRequest, OAuthCodeGrant, OAuthProviderConfig, OAuthTokenClient,
    OAuthTransactionStore, OsCredentialStore, SecretString, disconnect_account,
};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

enum ProviderAdapter {
    GitHub(GitHubProvider),
    GitLab(GitLabProvider),
}

impl ProviderAdapter {
    fn account(&self) -> AccountIdentity {
        match self {
            Self::GitHub(provider) => provider.account_identity().clone(),
            Self::GitLab(provider) => provider.account_identity().clone(),
        }
    }

    fn list_repositories(&self, request: &PageRequest) -> Result<Page<RepositorySummary>, String> {
        match self {
            Self::GitHub(provider) => {
                danai_core::git::GitProvider::list_repositories(provider, request)
            }
            Self::GitLab(provider) => {
                danai_core::git::GitProvider::list_repositories(provider, request)
            }
        }
        .map_err(|error| error.to_string())
    }

    fn read_file(
        &self,
        repository: &RemoteId,
        path: &str,
        revision: &str,
        max_bytes: usize,
    ) -> Result<RepositoryFile, String> {
        match self {
            Self::GitHub(provider) => {
                GitProvider::read_file(provider, repository, path, revision, max_bytes)
            }
            Self::GitLab(provider) => {
                GitProvider::read_file(provider, repository, path, revision, max_bytes)
            }
        }
        .map_err(|error| error.to_string())
    }
}

/// Host-only session manager. Access tokens never leave this struct or the
/// provider adapters; only public account and repository metadata is returned.
pub struct GitProviderHost {
    configs: HashMap<String, OAuthProviderConfig>,
    gitlab_instance_url: Option<String>,
    transactions: OAuthTransactionStore,
    token_client: OAuthTokenClient,
    credentials: Arc<dyn CredentialStore>,
    connected: HashMap<String, ProviderAdapter>,
}

impl GitProviderHost {
    pub fn from_env(bind: SocketAddr) -> Result<Self> {
        if !bind.ip().is_loopback() || !bind.ip().is_ipv4() {
            bail!("Git OAuth callback requires an IPv4 loopback host bind");
        }
        let redirect_uri = format!("http://127.0.0.1:{}/v1/git/oauth/callback", bind.port());

        let mut configs = HashMap::new();
        if let Some((client_id, client_secret)) =
            read_client_pair("DANAI_GITHUB_CLIENT_ID", "DANAI_GITHUB_CLIENT_SECRET")?
        {
            let config = OAuthProviderConfig::github(client_id, client_secret, &redirect_uri)
                .context("invalid GitHub OAuth configuration")?;
            configs.insert("github".to_owned(), config);
        }

        let mut gitlab_instance_url = None;
        if let Some((client_id, client_secret)) =
            read_client_pair("DANAI_GITLAB_CLIENT_ID", "DANAI_GITLAB_CLIENT_SECRET")?
        {
            let instance = std::env::var("DANAI_GITLAB_INSTANCE_URL")
                .unwrap_or_else(|_| "https://gitlab.com".to_owned());
            let config = OAuthProviderConfig::gitlab(
                &instance,
                client_id,
                client_secret,
                &redirect_uri,
                vec!["api".to_owned()],
            )
            .context("invalid GitLab OAuth configuration")?;
            configs.insert("gitlab".to_owned(), config);
            gitlab_instance_url = Some(instance);
        }

        Ok(Self {
            configs,
            gitlab_instance_url,
            transactions: OAuthTransactionStore::new(),
            token_client: OAuthTokenClient::new().context("create OAuth token client")?,
            credentials: Arc::new(OsCredentialStore::new()),
            connected: HashMap::new(),
        })
    }

    pub fn begin_authorization(&self, provider: &str) -> Result<OAuthAuthorizationRequest, String> {
        let config = self
            .configs
            .get(provider)
            .ok_or_else(|| "Git provider is not configured on this host".to_owned())?;
        self.transactions
            .begin(config)
            .map_err(|error| error.to_string())
    }

    pub fn complete_callback(&mut self, state: &str, code: &str) -> Result<String, String> {
        let now = current_unix_seconds()?;
        let grant = self
            .transactions
            .consume_callback_any(state, code, now)
            .map_err(|error| error.to_string())?;
        self.complete_grant(grant)
    }

    pub fn cancel_callback(&self, state: &str) -> Result<bool, String> {
        self.transactions
            .cancel_callback_state(state)
            .map_err(|error| error.to_string())
    }

    fn complete_grant(&mut self, grant: OAuthCodeGrant) -> Result<String, String> {
        let provider = grant.provider().as_str().to_owned();
        let config = self
            .configs
            .get(&provider)
            .ok_or_else(|| "Git provider is not configured on this host".to_owned())?;
        let bundle = self
            .token_client
            .exchange_code(config, grant)
            .map_err(|error| error.to_string())?;

        let adapter = match provider.as_str() {
            "github" => {
                let (adapter, _metadata) =
                    GitHubProvider::authenticate(bundle, self.credentials.clone())
                        .map_err(|error| error.to_string())?;
                ProviderAdapter::GitHub(adapter)
            }
            "gitlab" => {
                let instance = self
                    .gitlab_instance_url
                    .as_deref()
                    .ok_or_else(|| "GitLab instance is not configured".to_owned())?;
                let (adapter, _metadata) =
                    GitLabProvider::authenticate(instance, bundle, self.credentials.clone())
                        .map_err(|error| error.to_string())?;
                ProviderAdapter::GitLab(adapter)
            }
            _ => return Err("Unsupported Git provider".to_owned()),
        };
        self.connected.insert(provider.clone(), adapter);
        Ok(provider)
    }

    pub fn accounts(&self) -> Vec<AccountIdentity> {
        let mut accounts = self
            .connected
            .values()
            .map(ProviderAdapter::account)
            .collect::<Vec<_>>();
        accounts.sort_by(|left, right| left.provider.as_str().cmp(right.provider.as_str()));
        accounts
    }

    pub fn list_repositories(
        &self,
        provider: &str,
        page_size: usize,
        cursor: Option<String>,
    ) -> Result<Page<RepositorySummary>, String> {
        let adapter = self
            .connected
            .get(provider)
            .ok_or_else(|| "Git provider account is not connected".to_owned())?;
        let request = PageRequest { page_size, cursor };
        adapter.list_repositories(&request)
    }

    pub fn read_file(
        &self,
        provider: &str,
        repository_id: &str,
        path: &str,
        revision: &str,
        max_bytes: usize,
    ) -> Result<RepositoryFile, String> {
        let adapter = self
            .connected
            .get(provider)
            .ok_or_else(|| "Git provider account is not connected".to_owned())?;
        let repository = RemoteId::new(repository_id.to_owned())
            .map_err(|_| "Invalid repository identifier".to_owned())?;
        adapter.read_file(&repository, path, revision, max_bytes)
    }

    pub fn disconnect(&mut self, provider: &str) -> Result<(), String> {
        let Some(adapter) = self.connected.get(provider) else {
            return Ok(());
        };
        let account = adapter.account();
        let access_key = CredentialKey::new(
            account.provider.clone(),
            account.remote_id.clone(),
            CredentialPurpose::AccessToken,
        );
        let access_token = self
            .credentials
            .load(&access_key)
            .map_err(|_| "Host credential store is unavailable".to_owned())?;

        if let Some(access_token) = access_token {
            let config = self
                .configs
                .get(provider)
                .ok_or_else(|| "Git provider is not configured on this host".to_owned())?;
            if let Err(error) = self.token_client.revoke_access_token(config, &access_token)
                && error.kind != danai_provider_git::OAuthErrorKind::InvalidGrant
            {
                return Err(error.to_string());
            }
        }

        self.connected.remove(provider);
        disconnect_account(
            self.credentials.as_ref(),
            &account.provider,
            &account.remote_id,
        )
        .map_err(|error| error.to_string())
    }

    pub fn refresh(&mut self, provider: &str) -> Result<AccountIdentity, String> {
        let Some(existing) = self.connected.get(provider) else {
            return Err("Git provider account is not connected".to_owned());
        };
        let account = existing.account();
        let refresh_key = CredentialKey::new(
            account.provider.clone(),
            account.remote_id.clone(),
            CredentialPurpose::RefreshToken,
        );
        let refresh_token = match self.credentials.load(&refresh_key) {
            Ok(Some(token)) => token,
            Ok(None) => {
                self.invalidate_account(provider, &account);
                return Err(
                    "Provider did not issue a refresh token; reconnect this account".to_owned(),
                );
            }
            Err(_) => return Err("Host credential store is unavailable".to_owned()),
        };
        let config = match self.configs.get(provider) {
            Some(config) => config,
            None => {
                self.invalidate_account(provider, &account);
                return Err("Git provider is not configured on this host".to_owned());
            }
        };
        let bundle = match self.token_client.refresh(config, &refresh_token) {
            Ok(bundle) => bundle,
            Err(error) => {
                if error.kind == danai_provider_git::OAuthErrorKind::InvalidGrant {
                    self.invalidate_account(provider, &account);
                    return Err(
                        "Provider rejected the refresh token; reconnect this account".to_owned(),
                    );
                }
                return Err(error.to_string());
            }
        };

        let refreshed = match provider {
            "github" => {
                let (adapter, _metadata) =
                    GitHubProvider::authenticate(bundle, self.credentials.clone())
                        .map_err(|error| error.to_string())?;
                ProviderAdapter::GitHub(adapter)
            }
            "gitlab" => {
                let instance = self
                    .gitlab_instance_url
                    .as_deref()
                    .ok_or_else(|| "GitLab instance is not configured".to_owned())?;
                let (adapter, _metadata) =
                    GitLabProvider::authenticate(instance, bundle, self.credentials.clone())
                        .map_err(|error| error.to_string())?;
                ProviderAdapter::GitLab(adapter)
            }
            _ => return Err("Unsupported Git provider".to_owned()),
        };
        let account = refreshed.account();
        self.connected.insert(provider.to_owned(), refreshed);
        Ok(account)
    }

    fn invalidate_account(&mut self, provider: &str, account: &AccountIdentity) {
        self.connected.remove(provider);
        let _ = disconnect_account(
            self.credentials.as_ref(),
            &account.provider,
            &account.remote_id,
        );
    }

    #[must_use]
    pub fn configured_providers(&self) -> Vec<&'static str> {
        ["github", "gitlab"]
            .into_iter()
            .filter(|provider| self.configs.contains_key(*provider))
            .collect()
    }
}

fn read_client_pair(id_name: &str, secret_name: &str) -> Result<Option<(String, SecretString)>> {
    match (std::env::var(id_name).ok(), std::env::var(secret_name).ok()) {
        (None, None) => Ok(None),
        (Some(client_id), Some(client_secret)) => Ok(Some((
            client_id,
            SecretString::new(client_secret).context("invalid OAuth client secret")?,
        ))),
        _ => bail!("set both {id_name} and {secret_name}, or neither"),
    }
}

fn current_unix_seconds() -> Result<u64, String> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .map_err(|_| "System clock is before the Unix epoch".to_owned())
}
