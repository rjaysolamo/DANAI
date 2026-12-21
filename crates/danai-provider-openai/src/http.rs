//! Bounded blocking HTTPS transport for OpenAI provider adapters.
//!
//! The client uses reqwest with rustls certificate verification, HTTPS-only
//! requests, redirects disabled, and finite connection/request timeouts.
//! Request and response payload limits are enforced by the provider adapters.

use crate::{
    HttpResponse, MAX_REQUEST_BYTES, OPENAI_CHAT_COMPLETIONS_URL, OpenAiTransport,
    responses::OPENAI_RESPONSES_URL,
};
use danai_model::{ModelError, ModelErrorKind};
use reqwest::blocking::{Client, Response};
use reqwest::redirect::Policy;
use std::fmt::{Debug, Formatter};
use std::time::Duration;

pub const OPENAI_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const OPENAI_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
pub const OPENAI_USER_AGENT: &str = "DANAI/0.1";

/// Production blocking HTTP transport for the fixed OpenAI API endpoints.
#[derive(Clone)]
pub struct OpenAiHttpTransport {
    client: Client,
}

impl Debug for OpenAiHttpTransport {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAiHttpTransport")
            .field("connect_timeout", &OPENAI_CONNECT_TIMEOUT)
            .field("request_timeout", &OPENAI_REQUEST_TIMEOUT)
            .field("redirects", &"disabled")
            .field("tls", &"rustls")
            .finish()
    }
}

impl OpenAiHttpTransport {
    /// Builds an HTTPS-only client with certificate validation and bounded timeouts.
    pub fn new() -> Result<Self, ModelError> {
        let client = Client::builder()
            .https_only(true)
            .redirect(Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .referer(false)
            .connect_timeout(OPENAI_CONNECT_TIMEOUT)
            .timeout(OPENAI_REQUEST_TIMEOUT)
            .user_agent(OPENAI_USER_AGENT)
            .build()
            .map_err(|_| {
                ModelError::new(
                    ModelErrorKind::Transport,
                    "failed to initialize OpenAI HTTPS transport",
                    false,
                )
            })?;

        Ok(Self { client })
    }

    fn validate_request(url: &str, bearer_token: &str, body: &[u8]) -> Result<(), ModelError> {
        if url != OPENAI_CHAT_COMPLETIONS_URL && url != OPENAI_RESPONSES_URL {
            return Err(ModelError::new(
                ModelErrorKind::Transport,
                "OpenAI transport refused an unapproved endpoint",
                false,
            ));
        }
        if bearer_token.is_empty()
            || !bearer_token
                .bytes()
                .all(|byte| (0x21..=0x7e).contains(&byte))
        {
            return Err(ModelError::new(
                ModelErrorKind::Authentication,
                "OpenAI bearer credential is missing or malformed",
                false,
            ));
        }
        if body.len() > MAX_REQUEST_BYTES {
            return Err(ModelError::new(
                ModelErrorKind::InvalidRequest,
                "OpenAI request body exceeds the byte limit",
                false,
            ));
        }
        Ok(())
    }

    fn map_send_error(error: reqwest::Error) -> ModelError {
        if error.is_timeout() {
            ModelError::new(
                ModelErrorKind::Timeout,
                "OpenAI HTTPS request timed out",
                true,
            )
        } else {
            ModelError::new(
                ModelErrorKind::Transport,
                "OpenAI HTTPS request failed",
                true,
            )
        }
    }

    fn into_http_response(response: Response) -> HttpResponse {
        HttpResponse {
            status: response.status().as_u16(),
            body: Box::new(response),
        }
    }
}

impl OpenAiTransport for OpenAiHttpTransport {
    fn post_json(
        &self,
        url: &str,
        bearer_token: &str,
        body: &[u8],
    ) -> Result<HttpResponse, ModelError> {
        Self::validate_request(url, bearer_token, body)?;

        let response = self
            .client
            .post(url)
            .bearer_auth(bearer_token)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_vec())
            .send()
            .map_err(Self::map_send_error)?;

        Ok(Self::into_http_response(response))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constructs_https_transport() {
        let transport = OpenAiHttpTransport::new().expect("transport");
        let debug = format!("{transport:?}");
        assert!(debug.contains("disabled"));
        assert!(debug.contains("rustls"));
        assert!(!debug.contains("api_key"));
    }

    #[test]
    fn rejects_unapproved_endpoint_before_network_access() {
        let transport = OpenAiHttpTransport::new().expect("transport");
        let error = transport
            .post_json("https://example.com/collect", "test-token", b"{}")
            .err()
            .expect("unapproved endpoint");
        assert_eq!(error.kind, ModelErrorKind::Transport);
    }

    #[test]
    fn rejects_plain_http_endpoint_before_network_access() {
        let transport = OpenAiHttpTransport::new().expect("transport");
        let error = transport
            .post_json("http://api.openai.com/v1/responses", "test-token", b"{}")
            .err()
            .expect("plain HTTP endpoint");
        assert_eq!(error.kind, ModelErrorKind::Transport);
    }

    #[test]
    fn rejects_invalid_bearer_token_before_network_access() {
        let transport = OpenAiHttpTransport::new().expect("transport");
        let error = transport
            .post_json(OPENAI_RESPONSES_URL, "bad\ntoken", b"{}")
            .err()
            .expect("invalid bearer token");
        assert_eq!(error.kind, ModelErrorKind::Authentication);
    }

    #[test]
    fn rejects_oversized_request_before_network_access() {
        let transport = OpenAiHttpTransport::new().expect("transport");
        let body = vec![b'x'; MAX_REQUEST_BYTES + 1];
        let error = transport
            .post_json(OPENAI_RESPONSES_URL, "test-token", &body)
            .err()
            .expect("oversized request");
        assert_eq!(error.kind, ModelErrorKind::InvalidRequest);
    }
}
