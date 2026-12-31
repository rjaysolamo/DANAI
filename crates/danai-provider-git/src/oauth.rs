//! OAuth 2.0 authorization-code flow with PKCE for Git providers.
//!
//! The browser receives only an authorization URL and non-secret state. The
//! code, verifier, client secret, and issued tokens remain inside the native
//! host process. Transactions are bounded, expire, and are consumed once.

#![forbid(unsafe_code)]

use crate::credentials::{
    CredentialError, CredentialKey, CredentialPurpose, CredentialStore, SecretString,
};
use danai_core::git::{ProviderId, RemoteId};
use reqwest::blocking::{Client, Response};
use reqwest::redirect::Policy;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt::{Debug, Display, Formatter};
use std::io::Read;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use url::Url;
use uuid::Uuid;

const MAX_PENDING_AUTHORIZATIONS: usize = 32;
const AUTHORIZATION_TTL_SECONDS: u64 = 600;
const MAX_OAUTH_CODE_BYTES: usize = 4 * 1024;
const MAX_OAUTH_RESPONSE_BYTES: usize = 64 * 1024;
const MAX_SCOPES: usize = 32;
const MAX_SCOPE_BYTES: usize = 128;
const TOKEN_REQUEST_TIMEOUT_SECONDS: u64 = 10;

/// Validated provider-specific OAuth configuration. The secret is never
/// serialized and its Debug representation is redacted.
pub struct OAuthProviderConfig {
    provider: ProviderId,
    client_id: String,
    client_secret: SecretString,
    authorization_endpoint: Url,
    token_endpoint: Url,
    redirect_uri: Url,
    scopes: Vec<String>,
}

impl OAuthProviderConfig {
    pub fn new(
        provider: ProviderId,
        client_id: String,
        client_secret: SecretString,
        authorization_endpoint: &str,
        token_endpoint: &str,
        redirect_uri: &str,
        scopes: Vec<String>,
    ) -> Result<Self, OAuthError> {
        validate_client_id(&client_id)?;
        let authorization_endpoint = parse_https_endpoint(authorization_endpoint)?;
        let token_endpoint = parse_https_endpoint(token_endpoint)?;
        if authorization_endpoint.host_str() != token_endpoint.host_str()
            || authorization_endpoint.port_or_known_default()
                != token_endpoint.port_or_known_default()
        {
            return Err(OAuthError::new(OAuthErrorKind::InvalidConfiguration));
        }

        if provider.as_str() == "github" && authorization_endpoint.host_str() != Some("github.com")
        {
            return Err(OAuthError::new(OAuthErrorKind::InvalidConfiguration));
        }

        let redirect_uri = parse_redirect_uri(redirect_uri)?;
        validate_scopes(&scopes)?;

        Ok(Self {
            provider,
            client_id,
            client_secret,
            authorization_endpoint,
            token_endpoint,
            redirect_uri,
            scopes,
        })
    }

    /// Standard GitHub OAuth App endpoints.
    pub fn github(
        client_id: String,
        client_secret: SecretString,
        redirect_uri: &str,
    ) -> Result<Self, OAuthError> {
        Self::new(
            ProviderId::new("github")
                .map_err(|_| OAuthError::new(OAuthErrorKind::InvalidConfiguration))?,
            client_id,
            client_secret,
            "https://github.com/login/oauth/authorize",
            "https://github.com/login/oauth/access_token",
            redirect_uri,
            vec!["read:user".to_owned(), "repo".to_owned()],
        )
    }

    /// GitLab.com or a self-managed HTTPS GitLab instance. Both endpoints
    /// must resolve to the same explicitly configured instance host.
    pub fn gitlab(
        instance_base_url: &str,
        client_id: String,
        client_secret: SecretString,
        redirect_uri: &str,
        scopes: Vec<String>,
    ) -> Result<Self, OAuthError> {
        let base = parse_https_endpoint(instance_base_url)?;
        let base = base.as_str().trim_end_matches('/');
        let authorization_endpoint = format!("{base}/oauth/authorize");
        let token_endpoint = format!("{base}/oauth/token");
        Self::new(
            ProviderId::new("gitlab")
                .map_err(|_| OAuthError::new(OAuthErrorKind::InvalidConfiguration))?,
            client_id,
            client_secret,
            &authorization_endpoint,
            &token_endpoint,
            redirect_uri,
            scopes,
        )
    }

    #[must_use]
    pub fn provider(&self) -> &ProviderId {
        &self.provider
    }

    #[must_use]
    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    #[must_use]
    pub fn redirect_uri(&self) -> &str {
        self.redirect_uri.as_str()
    }

    #[must_use]
    pub fn scopes(&self) -> &[String] {
        &self.scopes
    }
}

impl Debug for OAuthProviderConfig {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OAuthProviderConfig")
            .field("provider", &self.provider)
            .field("client_id", &self.client_id)
            .field("client_secret", &"[REDACTED]")
            .field("authorization_endpoint", &self.authorization_endpoint)
            .field("token_endpoint", &self.token_endpoint)
            .field("redirect_uri", &self.redirect_uri)
            .field("scopes", &self.scopes)
            .finish()
    }
}

fn validate_client_id(value: &str) -> Result<(), OAuthError> {
    if value.trim().is_empty() || value.len() > 512 || value.chars().any(char::is_control) {
        return Err(OAuthError::new(OAuthErrorKind::InvalidConfiguration));
    }
    Ok(())
}

fn validate_scopes(scopes: &[String]) -> Result<(), OAuthError> {
    if scopes.is_empty() || scopes.len() > MAX_SCOPES {
        return Err(OAuthError::new(OAuthErrorKind::InvalidConfiguration));
    }
    for scope in scopes {
        if scope.trim().is_empty()
            || scope.len() > MAX_SCOPE_BYTES
            || scope.chars().any(char::is_control)
        {
            return Err(OAuthError::new(OAuthErrorKind::InvalidConfiguration));
        }
    }
    Ok(())
}

fn parse_https_endpoint(value: &str) -> Result<Url, OAuthError> {
    let url =
        Url::parse(value).map_err(|_| OAuthError::new(OAuthErrorKind::InvalidConfiguration))?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.port().is_some_and(|port| port != 443)
    {
        return Err(OAuthError::new(OAuthErrorKind::InvalidConfiguration));
    }
    Ok(url)
}

fn parse_redirect_uri(value: &str) -> Result<Url, OAuthError> {
    let url =
        Url::parse(value).map_err(|_| OAuthError::new(OAuthErrorKind::InvalidConfiguration))?;
    let host = url
        .host_str()
        .ok_or_else(|| OAuthError::new(OAuthErrorKind::InvalidConfiguration))?;
    let loopback_http = url.scheme() == "http" && matches!(host, "127.0.0.1" | "localhost");
    if !(url.scheme() == "https" || loopback_http)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_none()
        || url.port() == Some(0)
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/v1/git/oauth/callback"
    {
        return Err(OAuthError::new(OAuthErrorKind::InvalidConfiguration));
    }
    Ok(url)
}

/// Safe information returned to the browser to start the authorization
/// redirect. The state value is a CSRF correlation value, not a bearer token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthAuthorizationRequest {
    pub authorization_url: String,
    pub state: String,
    pub expires_at_unix_seconds: u64,
}

struct PendingAuthorization {
    provider: ProviderId,
    client_id: String,
    redirect_uri: String,
    verifier: String,
    expires_at_unix_seconds: u64,
}

/// Bounded, in-memory, single-use OAuth transaction registry.
#[derive(Default)]
pub struct OAuthTransactionStore {
    pending: Mutex<HashMap<String, PendingAuthorization>>,
}

impl OAuthTransactionStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn begin(
        &self,
        config: &OAuthProviderConfig,
    ) -> Result<OAuthAuthorizationRequest, OAuthError> {
        self.begin_at(config, current_unix_seconds()?)
    }

    pub fn begin_at(
        &self,
        config: &OAuthProviderConfig,
        now_unix_seconds: u64,
    ) -> Result<OAuthAuthorizationRequest, OAuthError> {
        let expires_at_unix_seconds = now_unix_seconds
            .checked_add(AUTHORIZATION_TTL_SECONDS)
            .ok_or_else(|| OAuthError::new(OAuthErrorKind::InvalidConfiguration))?;
        let state = Uuid::new_v4().simple().to_string();
        let verifier = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let challenge_digest = Sha256::digest(verifier.as_bytes());
        let challenge = base64_url_no_padding(&challenge_digest);

        let mut authorization_endpoint = config.authorization_endpoint.clone();
        {
            let mut pairs = authorization_endpoint.query_pairs_mut();
            pairs
                .append_pair("response_type", "code")
                .append_pair("client_id", &config.client_id)
                .append_pair("redirect_uri", config.redirect_uri.as_str())
                .append_pair("scope", &config.scopes.join(" "))
                .append_pair("state", &state)
                .append_pair("code_challenge", &challenge)
                .append_pair("code_challenge_method", "S256");
        }

        let mut pending = self
            .pending
            .lock()
            .map_err(|_| OAuthError::new(OAuthErrorKind::Unavailable))?;
        pending.retain(|_, transaction| transaction.expires_at_unix_seconds > now_unix_seconds);
        if pending.len() >= MAX_PENDING_AUTHORIZATIONS {
            return Err(OAuthError::new(
                OAuthErrorKind::TooManyPendingAuthorizations,
            ));
        }
        pending.insert(
            state.clone(),
            PendingAuthorization {
                provider: config.provider.clone(),
                client_id: config.client_id.clone(),
                redirect_uri: config.redirect_uri.to_string(),
                verifier,
                expires_at_unix_seconds,
            },
        );

        Ok(OAuthAuthorizationRequest {
            authorization_url: authorization_endpoint.to_string(),
            state,
            expires_at_unix_seconds,
        })
    }

    /// Validates and consumes one callback state. A successful or failed
    /// callback cannot be replayed because the transaction is removed first.
    pub fn consume_callback(
        &self,
        provider: &ProviderId,
        state: &str,
        code: &str,
        now_unix_seconds: u64,
    ) -> Result<OAuthCodeGrant, OAuthError> {
        let grant = self.consume_callback_any(state, code, now_unix_seconds)?;
        if grant.provider != *provider {
            return Err(OAuthError::new(OAuthErrorKind::InvalidState));
        }
        Ok(grant)
    }

    /// Consumes a callback whose provider is identified by its pending state.
    /// This is the safe native-host callback entry point because the OAuth
    /// callback itself does not include a trusted provider identifier.
    pub fn consume_callback_any(
        &self,
        state: &str,
        code: &str,
        now_unix_seconds: u64,
    ) -> Result<OAuthCodeGrant, OAuthError> {
        if state.len() != 32
            || !state.bytes().all(|byte| byte.is_ascii_hexdigit())
            || code.trim().is_empty()
            || code.len() > MAX_OAUTH_CODE_BYTES
            || code.chars().any(char::is_control)
        {
            return Err(OAuthError::new(OAuthErrorKind::InvalidCallback));
        }

        let transaction = self
            .pending
            .lock()
            .map_err(|_| OAuthError::new(OAuthErrorKind::Unavailable))?
            .remove(state)
            .ok_or_else(|| OAuthError::new(OAuthErrorKind::InvalidState))?;

        if transaction.expires_at_unix_seconds <= now_unix_seconds {
            return Err(OAuthError::new(OAuthErrorKind::Expired));
        }

        Ok(OAuthCodeGrant {
            provider: transaction.provider,
            client_id: transaction.client_id,
            redirect_uri: transaction.redirect_uri,
            code: SecretString::new(code.to_owned())
                .map_err(|_| OAuthError::new(OAuthErrorKind::InvalidCallback))?,
            verifier: SecretString::new(transaction.verifier)
                .map_err(|_| OAuthError::new(OAuthErrorKind::InvalidCallback))?,
        })
    }
    /// Removes a pending transaction after a provider-side access_denied or
    /// malformed callback. It never consumes another transaction.
    pub fn cancel_callback_state(&self, state: &str) -> Result<bool, OAuthError> {
        if state.len() != 32 || !state.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(OAuthError::new(OAuthErrorKind::InvalidCallback));
        }
        let mut pending = self
            .pending
            .lock()
            .map_err(|_| OAuthError::new(OAuthErrorKind::Unavailable))?;
        Ok(pending.remove(state).is_some())
    }

    #[must_use]
    pub fn pending_count(&self) -> Result<usize, OAuthError> {
        let pending = self
            .pending
            .lock()
            .map_err(|_| OAuthError::new(OAuthErrorKind::Unavailable))?;
        Ok(pending.len())
    }
}

/// One callback grant. Both the authorization code and PKCE verifier are
/// redacted and zeroized when dropped.
pub struct OAuthCodeGrant {
    provider: ProviderId,
    client_id: String,
    redirect_uri: String,
    code: SecretString,
    verifier: SecretString,
}

impl OAuthCodeGrant {
    #[must_use]
    pub fn provider(&self) -> &ProviderId {
        &self.provider
    }
}

impl Debug for OAuthCodeGrant {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OAuthCodeGrant")
            .field("provider", &self.provider)
            .field("client_id", &self.client_id)
            .field("redirect_uri", &self.redirect_uri)
            .field("code", &"[REDACTED]")
            .field("verifier", &"[REDACTED]")
            .finish()
    }
}

/// OAuth token metadata is safe to display; token values are not included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthTokenMetadata {
    pub token_type: String,
    pub scopes: Vec<String>,
    pub expires_at_unix_seconds: Option<u64>,
    pub has_refresh_token: bool,
}

/// OAuth token response. Secret fields are zeroized and never serialized.
pub struct OAuthTokenBundle {
    provider: ProviderId,
    issuer_host: String,
    access_token: SecretString,
    refresh_token: Option<SecretString>,
    metadata: OAuthTokenMetadata,
}

impl OAuthTokenBundle {
    #[must_use]
    pub fn metadata(&self) -> &OAuthTokenMetadata {
        &self.metadata
    }

    pub(crate) fn provider_id(&self) -> &ProviderId {
        &self.provider
    }

    pub(crate) fn issuer_host(&self) -> &str {
        &self.issuer_host
    }

    pub(crate) fn expose_access_token(&self) -> &str {
        self.access_token.expose_secret()
    }

    /// Stores credentials under a provider/account key. If writing a refresh
    /// token fails, the newly written access token is removed as rollback.
    pub fn store(
        self,
        store: &dyn CredentialStore,
        account: RemoteId,
    ) -> Result<OAuthTokenMetadata, OAuthError> {
        let access_key = CredentialKey::new(
            self.provider.clone(),
            account.clone(),
            CredentialPurpose::AccessToken,
        );
        let refresh_key =
            CredentialKey::new(self.provider, account, CredentialPurpose::RefreshToken);
        store
            .store(access_key.clone(), self.access_token)
            .map_err(|_| OAuthError::new(OAuthErrorKind::CredentialStore))?;
        if let Some(refresh_token) = self.refresh_token {
            if store.store(refresh_key.clone(), refresh_token).is_err() {
                let _ = store.remove(&access_key);
                return Err(OAuthError::new(OAuthErrorKind::CredentialStore));
            }
        } else if store.remove(&refresh_key).is_err() {
            let _ = store.remove(&access_key);
            return Err(OAuthError::new(OAuthErrorKind::CredentialStore));
        }
        Ok(self.metadata)
    }
}

#[derive(Deserialize)]
struct OAuthTokenResponse {
    access_token: String,
    #[serde(default = "default_token_type")]
    token_type: String,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    scope: Option<String>,
}

fn default_token_type() -> String {
    "Bearer".to_owned()
}

/// Bounded blocking HTTP client for the OAuth token endpoint.
pub struct OAuthTokenClient {
    client: Client,
}

impl OAuthTokenClient {
    pub fn new() -> Result<Self, OAuthError> {
        let client = Client::builder()
            .https_only(true)
            .redirect(Policy::none())
            .timeout(std::time::Duration::from_secs(
                TOKEN_REQUEST_TIMEOUT_SECONDS,
            ))
            .build()
            .map_err(|_| OAuthError::new(OAuthErrorKind::Unavailable))?;
        Ok(Self { client })
    }

    pub fn exchange_code(
        &self,
        config: &OAuthProviderConfig,
        grant: OAuthCodeGrant,
    ) -> Result<OAuthTokenBundle, OAuthError> {
        if grant.provider != config.provider
            || grant.client_id != config.client_id
            || grant.redirect_uri != config.redirect_uri.as_str()
        {
            return Err(OAuthError::new(OAuthErrorKind::InvalidState));
        }

        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("client_id", config.client_id.as_str()),
            ("code", grant.code.expose_secret()),
            ("redirect_uri", grant.redirect_uri.as_str()),
            ("code_verifier", grant.verifier.expose_secret()),
        ];
        form.push(("client_secret", config.client_secret.expose_secret()));

        self.request_token(config, &form)
    }

    pub fn refresh(
        &self,
        config: &OAuthProviderConfig,
        refresh_token: &SecretString,
    ) -> Result<OAuthTokenBundle, OAuthError> {
        let form = vec![
            ("grant_type", "refresh_token"),
            ("client_id", config.client_id.as_str()),
            ("client_secret", config.client_secret.expose_secret()),
            ("refresh_token", refresh_token.expose_secret()),
        ];
        self.request_token(config, &form)
    }

    /// Revokes one access token with the provider before the host deletes
    /// its local access/refresh token entries.
    pub fn revoke_access_token(
        &self,
        config: &OAuthProviderConfig,
        access_token: &SecretString,
    ) -> Result<(), OAuthError> {
        match config.provider.as_str() {
            "github" => {
                let response = self
                    .client
                    .delete(format!(
                        "https://api.github.com/applications/{}/token",
                        config.client_id
                    ))
                    .basic_auth(
                        config.client_id.as_str(),
                        Some(config.client_secret.expose_secret()),
                    )
                    .header(reqwest::header::ACCEPT, "application/vnd.github+json")
                    .header("X-GitHub-Api-Version", "2022-11-28")
                    .json(&serde_json::json!({
                        "access_token": access_token.expose_secret(),
                    }))
                    .send()
                    .map_err(|_| OAuthError::new(OAuthErrorKind::Network))?;
                if response.status().is_success() || response.status().as_u16() == 404 {
                    Ok(())
                } else {
                    Err(OAuthError::with_status(
                        OAuthErrorKind::ProviderRejected,
                        response.status().as_u16(),
                    ))
                }
            }
            "gitlab" => {
                let revoke_endpoint = config
                    .token_endpoint
                    .join("revoke")
                    .map_err(|_| OAuthError::new(OAuthErrorKind::InvalidConfiguration))?;
                let response = self
                    .client
                    .post(revoke_endpoint)
                    .form(&[
                        ("client_id", config.client_id.as_str()),
                        ("client_secret", config.client_secret.expose_secret()),
                        ("token", access_token.expose_secret()),
                    ])
                    .send()
                    .map_err(|_| OAuthError::new(OAuthErrorKind::Network))?;
                if response.status().is_success() || response.status().as_u16() == 404 {
                    Ok(())
                } else {
                    Err(OAuthError::with_status(
                        OAuthErrorKind::ProviderRejected,
                        response.status().as_u16(),
                    ))
                }
            }
            _ => Err(OAuthError::new(OAuthErrorKind::InvalidConfiguration)),
        }
    }

    fn request_token(
        &self,
        config: &OAuthProviderConfig,
        form: &[(&str, &str)],
    ) -> Result<OAuthTokenBundle, OAuthError> {
        let response = self
            .client
            .post(config.token_endpoint.as_str())
            .header(reqwest::header::ACCEPT, "application/json")
            .form(form)
            .send()
            .map_err(|_| OAuthError::new(OAuthErrorKind::Network))?;

        let issuer_host = config
            .token_endpoint
            .host_str()
            .ok_or_else(|| OAuthError::new(OAuthErrorKind::InvalidConfiguration))?
            .to_owned();
        parse_token_response(response, config.provider.clone(), issuer_host)
    }
}

fn parse_token_response(
    mut response: Response,
    provider: ProviderId,
    issuer_host: String,
) -> Result<OAuthTokenBundle, OAuthError> {
    let status = response.status();
    if response
        .content_length()
        .is_some_and(|length| length > MAX_OAUTH_RESPONSE_BYTES as u64)
    {
        return Err(OAuthError::new(OAuthErrorKind::ResponseTooLarge));
    }

    let mut body = Vec::new();
    response
        .by_ref()
        .take((MAX_OAUTH_RESPONSE_BYTES + 1) as u64)
        .read_to_end(&mut body)
        .map_err(|_| OAuthError::new(OAuthErrorKind::Network))?;
    if body.len() > MAX_OAUTH_RESPONSE_BYTES {
        return Err(OAuthError::new(OAuthErrorKind::ResponseTooLarge));
    }
    if !status.is_success() {
        return Err(provider_rejection(status.as_u16(), &body));
    }

    let mut token: OAuthTokenResponse = serde_json::from_slice(&body)
        .map_err(|_| OAuthError::new(OAuthErrorKind::InvalidTokenResponse))?;
    if token.token_type.to_ascii_lowercase() != "bearer"
        || token.access_token.is_empty()
        || token.access_token.len() > SecretString::MAX_BYTES
        || token.access_token.chars().any(char::is_control)
        || token.refresh_token.as_ref().is_some_and(|value| {
            value.is_empty()
                || value.len() > SecretString::MAX_BYTES
                || value.chars().any(char::is_control)
        })
    {
        return Err(OAuthError::new(OAuthErrorKind::InvalidTokenResponse));
    }

    let now = current_unix_seconds()?;
    let expires_at_unix_seconds = token
        .expires_in
        .map(|lifetime| now.saturating_add(lifetime));
    let scopes = token
        .scope
        .take()
        .unwrap_or_default()
        .split(|character: char| character.is_ascii_whitespace() || character == ',')
        .filter(|scope| !scope.is_empty())
        .take(MAX_SCOPES)
        .map(str::to_owned)
        .collect();

    let metadata = OAuthTokenMetadata {
        token_type: "Bearer".to_owned(),
        scopes,
        expires_at_unix_seconds,
        has_refresh_token: token.refresh_token.is_some(),
    };
    let access_token = SecretString::new(std::mem::take(&mut token.access_token))
        .map_err(|_| OAuthError::new(OAuthErrorKind::InvalidTokenResponse))?;
    let refresh_token = token
        .refresh_token
        .take()
        .map(SecretString::new)
        .transpose()
        .map_err(|_| OAuthError::new(OAuthErrorKind::InvalidTokenResponse))?;

    Ok(OAuthTokenBundle {
        provider,
        issuer_host,
        access_token,
        refresh_token,
        metadata,
    })
}

/// Removes both access and refresh credentials for one provider account.
pub fn disconnect_account(
    store: &dyn CredentialStore,
    provider: &ProviderId,
    account: &RemoteId,
) -> Result<(), OAuthError> {
    for purpose in [
        CredentialPurpose::AccessToken,
        CredentialPurpose::RefreshToken,
    ] {
        let key = CredentialKey::new(provider.clone(), account.clone(), purpose);
        store
            .remove(&key)
            .map_err(|_| OAuthError::new(OAuthErrorKind::CredentialStore))?;
    }
    Ok(())
}

fn current_unix_seconds() -> Result<u64, OAuthError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .map_err(|_| OAuthError::new(OAuthErrorKind::Unavailable))
}

fn base64_url_no_padding(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut output = String::with_capacity((input.len() * 4).div_ceil(3));
    for chunk in input.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or_default();
        let third = chunk.get(2).copied().unwrap_or_default();
        let indexes = [
            first >> 2,
            ((first & 0x03) << 4) | (second >> 4),
            ((second & 0x0f) << 2) | (third >> 6),
            third & 0x3f,
        ];
        output.push(char::from(TABLE[usize::from(indexes[0])]));
        output.push(char::from(TABLE[usize::from(indexes[1])]));
        if chunk.len() > 1 {
            output.push(char::from(TABLE[usize::from(indexes[2])]));
        }
        if chunk.len() > 2 {
            output.push(char::from(TABLE[usize::from(indexes[3])]));
        }
    }
    output
}

#[derive(Deserialize)]
struct OAuthTokenErrorResponse {
    error: Option<String>,
}

fn provider_rejection(status: u16, body: &[u8]) -> OAuthError {
    let error = serde_json::from_slice::<OAuthTokenErrorResponse>(body)
        .ok()
        .and_then(|response| response.error);
    if matches!(error.as_deref(), Some("invalid_grant" | "invalid_token")) {
        OAuthError::with_status(OAuthErrorKind::InvalidGrant, status)
    } else {
        OAuthError::with_status(OAuthErrorKind::ProviderRejected, status)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OAuthErrorKind {
    InvalidConfiguration,
    InvalidCallback,
    InvalidState,
    Expired,
    TooManyPendingAuthorizations,
    Network,
    ProviderRejected,
    InvalidGrant,
    InvalidTokenResponse,
    ResponseTooLarge,
    CredentialStore,
    Unavailable,
}

/// Typed OAuth error. It intentionally excludes provider bodies, codes,
/// tokens, endpoint query values, and transport diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OAuthError {
    pub kind: OAuthErrorKind,
    pub http_status: Option<u16>,
}

impl OAuthError {
    const fn new(kind: OAuthErrorKind) -> Self {
        Self {
            kind,
            http_status: None,
        }
    }

    const fn with_status(kind: OAuthErrorKind, status: u16) -> Self {
        Self {
            kind,
            http_status: Some(status),
        }
    }
}

impl Display for OAuthError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Git OAuth operation failed: {:?}", self.kind)
    }
}

impl std::error::Error for OAuthError {}

impl From<CredentialError> for OAuthError {
    fn from(_: CredentialError) -> Self {
        Self::new(OAuthErrorKind::CredentialStore)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn github_config() -> OAuthProviderConfig {
        OAuthProviderConfig::github(
            "synthetic-client-id".to_owned(),
            SecretString::new("synthetic-client-secret").expect("secret"),
            "http://127.0.0.1:8765/v1/git/oauth/callback",
        )
        .expect("config")
    }

    #[test]
    fn oauth_config_requires_https_provider_endpoints_and_loopback_callback() {
        assert!(
            OAuthProviderConfig::github(
                "client".to_owned(),
                SecretString::new("secret").expect("secret"),
                "http://example.com:8765/v1/git/oauth/callback",
            )
            .is_err()
        );
        assert!(
            OAuthProviderConfig::new(
                ProviderId::new("github").expect("provider"),
                "client".to_owned(),
                SecretString::new("secret").expect("secret"),
                "http://github.com/login/oauth/authorize",
                "https://github.com/login/oauth/access_token",
                "http://127.0.0.1:8765/v1/git/oauth/callback",
                vec!["repo".to_owned()],
            )
            .is_err()
        );
        assert!(github_config().redirect_uri().contains("127.0.0.1"));
    }

    #[test]
    fn authorization_uses_pkce_state_and_expires() {
        let transactions = OAuthTransactionStore::new();
        let config = github_config();
        let request = transactions.begin_at(&config, 1_000).expect("begin");
        let url = Url::parse(&request.authorization_url).expect("url");
        let pairs = url.query_pairs().collect::<HashMap<_, _>>();

        assert_eq!(
            pairs.get("state").map(|value| value.as_ref()),
            Some(request.state.as_str())
        );
        assert_eq!(
            pairs
                .get("code_challenge_method")
                .map(|value| value.as_ref()),
            Some("S256")
        );
        assert!(
            pairs
                .get("code_challenge")
                .is_some_and(|value| value.len() == 43)
        );
        assert_eq!(
            request.expires_at_unix_seconds,
            1_000 + AUTHORIZATION_TTL_SECONDS
        );

        assert_eq!(
            transactions
                .consume_callback(config.provider(), &request.state, "synthetic-code", 1_601)
                .expect_err("expired")
                .kind,
            OAuthErrorKind::Expired
        );
        assert!(
            transactions
                .consume_callback(config.provider(), &request.state, "synthetic-code", 1_100)
                .is_err()
        );
    }

    #[test]
    fn callback_state_is_bound_to_provider_and_consumed_once() {
        let transactions = OAuthTransactionStore::new();
        let config = github_config();
        let request = transactions.begin_at(&config, 100).expect("begin");
        let wrong_provider = ProviderId::new("gitlab").expect("provider");

        assert_eq!(
            transactions
                .consume_callback(&wrong_provider, &request.state, "code", 101)
                .expect_err("provider mismatch")
                .kind,
            OAuthErrorKind::InvalidState
        );
        assert_eq!(
            transactions
                .consume_callback(config.provider(), &request.state, "code", 101)
                .expect_err("single use")
                .kind,
            OAuthErrorKind::InvalidState
        );
    }

    #[test]
    fn pending_authorizations_are_bounded() {
        let transactions = OAuthTransactionStore::new();
        let config = github_config();
        for _ in 0..MAX_PENDING_AUTHORIZATIONS {
            transactions.begin_at(&config, 10).expect("begin");
        }
        assert_eq!(
            transactions
                .begin_at(&config, 10)
                .expect_err("bounded")
                .kind,
            OAuthErrorKind::TooManyPendingAuthorizations
        );
    }

    #[test]
    fn debug_output_redacts_client_secret_and_callback_grant() {
        let config = github_config();
        assert!(!format!("{config:?}").contains("synthetic-client-secret"));
        let store = OAuthTransactionStore::new();
        let request = store.begin_at(&config, 10).expect("begin");
        let grant = store
            .consume_callback(
                config.provider(),
                &request.state,
                "synthetic-oauth-code",
                11,
            )
            .expect("callback");
        let debug = format!("{grant:?}");
        assert!(!debug.contains("synthetic-oauth-code"));
        assert!(!debug.contains("synthetic-client-secret"));
    }
}
