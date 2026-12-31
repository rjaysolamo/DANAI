//! Shared bounded HTTP helpers for Git provider adapters.

#![forbid(unsafe_code)]

use danai_core::git::{GitProviderError, GitProviderErrorKind};
use reqwest::blocking::{Client, Response};
use reqwest::redirect::Policy;
use serde::de::DeserializeOwned;
use std::io::Read;
use std::time::Duration;
use url::Url;

pub(crate) const MAX_PROVIDER_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

pub(crate) fn http_client() -> Result<Client, GitProviderError> {
    Client::builder()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| provider_error(GitProviderErrorKind::Unavailable))
}

pub(crate) fn provider_error(kind: GitProviderErrorKind) -> GitProviderError {
    GitProviderError {
        kind,
        retry_after_seconds: None,
    }
}

pub(crate) fn map_http_status(response: &Response) -> GitProviderError {
    let status = response.status();
    let kind = match status.as_u16() {
        401 => GitProviderErrorKind::Authentication,
        403 | 404 => {
            if response
                .headers()
                .get("x-ratelimit-remaining")
                .and_then(|value| value.to_str().ok())
                == Some("0")
                || response.status().as_u16() == 429
            {
                GitProviderErrorKind::RateLimited
            } else {
                GitProviderErrorKind::Authorization
            }
        }
        404 => GitProviderErrorKind::NotFound,
        409 => GitProviderErrorKind::Conflict,
        422 => GitProviderErrorKind::Validation,
        429 => GitProviderErrorKind::RateLimited,
        500..=599 => GitProviderErrorKind::Unavailable,
        _ => GitProviderErrorKind::Transport,
    };
    let retry_after_seconds = response
        .headers()
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value <= 86_400);

    GitProviderError {
        kind,
        retry_after_seconds,
    }
}

pub(crate) fn parse_json<T: DeserializeOwned>(
    mut response: Response,
) -> Result<T, GitProviderError> {
    if !response.status().is_success() {
        return Err(map_http_status(&response));
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_PROVIDER_RESPONSE_BYTES as u64)
    {
        return Err(provider_error(GitProviderErrorKind::Validation));
    }

    let mut body = Vec::new();
    response
        .by_ref()
        .take((MAX_PROVIDER_RESPONSE_BYTES + 1) as u64)
        .read_to_end(&mut body)
        .map_err(|_| provider_error(GitProviderErrorKind::Transport))?;
    if body.len() > MAX_PROVIDER_RESPONSE_BYTES {
        return Err(provider_error(GitProviderErrorKind::Validation));
    }
    serde_json::from_slice(&body).map_err(|_| provider_error(GitProviderErrorKind::Validation))
}

pub(crate) fn validate_https_resource_url(
    value: &str,
    expected_host: &str,
) -> Result<(), GitProviderError> {
    let url = Url::parse(value).map_err(|_| provider_error(GitProviderErrorKind::Validation))?;
    if url.scheme() != "https"
        || url.host_str() != Some(expected_host)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(provider_error(GitProviderErrorKind::Validation));
    }
    Ok(())
}

pub(crate) fn validate_safe_text(value: &str, max_bytes: usize) -> bool {
    !value.trim().is_empty()
        && value.len() <= max_bytes
        && !value.chars().any(char::is_control)
}
