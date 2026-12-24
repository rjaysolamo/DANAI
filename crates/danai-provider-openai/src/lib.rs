//! OpenAI Chat Completions adapter for DANAI's provider-neutral model API.
//!
//! The crate includes a bounded reqwest/rustls HTTPS transport and retains an
//! injectable transport trait for deterministic tests and host integrations.
//! Transports must never log authorization headers or request/response bodies.

#![forbid(unsafe_code)]

use danai_model::{
    FinishReason, ModelDescriptor, ModelError, ModelErrorKind, ModelProvider, ModelRequest,
    ModelResponse, ModelRole, TokenUsage,
};
use danai_policy::ExternalModelProcessingAuthorization;
use serde_json::{Value, json};
use std::fmt::{Debug, Formatter};
use std::io::Read;
use std::sync::Arc;

pub mod http;
pub mod responses;

pub const OPENAI_CHAT_COMPLETIONS_URL: &str = "https://api.openai.com/v1/chat/completions";
pub const MAX_REQUEST_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

pub struct HttpResponse {
    pub status: u16,
    pub body: Box<dyn Read + Send>,
}

/// Injectable single-request transport. It must enforce TLS, timeouts and
/// redirect policy; this adapter separately bounds the response body.
pub trait OpenAiTransport: Send + Sync {
    fn post_json(
        &self,
        url: &str,
        bearer_token: &str,
        body: &[u8],
    ) -> Result<HttpResponse, ModelError>;
}

pub struct OpenAiProvider {
    api_key: String,
    descriptor: ModelDescriptor,
    transport: Arc<dyn OpenAiTransport>,
    authorization: ExternalModelProcessingAuthorization,
}

impl Debug for OpenAiProvider {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAiProvider")
            .field("api_key", &"[REDACTED]")
            .field("descriptor", &self.descriptor)
            .finish_non_exhaustive()
    }
}

impl OpenAiProvider {
    pub fn new(
        api_key: impl Into<String>,
        descriptor: ModelDescriptor,
        transport: Arc<dyn OpenAiTransport>,
        authorization: ExternalModelProcessingAuthorization,
    ) -> Result<Self, ModelError> {
        if !authorization.authorizes_provider("openai") {
            return Err(ModelError::invalid_request(
                "external processing authorization does not cover OpenAI",
            ));
        }
        let api_key = api_key.into();
        if api_key.trim().is_empty() || !api_key.bytes().all(|byte| (0x21..=0x7e).contains(&byte)) {
            return Err(ModelError::new(
                ModelErrorKind::Authentication,
                "OpenAI API key is missing or malformed",
                false,
            ));
        }
        if descriptor.id.trim().is_empty()
            || descriptor.context_window_tokens == 0
            || descriptor.max_output_tokens == 0
            || descriptor.capabilities.streaming
            || descriptor.capabilities.tool_calling
            || descriptor.capabilities.vision
            || descriptor.capabilities.json_mode
        {
            return Err(ModelError::invalid_request(
                "invalid OpenAI model descriptor",
            ));
        }
        Ok(Self {
            api_key,
            descriptor,
            transport,
            authorization,
        })
    }

    pub fn from_env(
        descriptor: ModelDescriptor,
        transport: Arc<dyn OpenAiTransport>,
        authorization: ExternalModelProcessingAuthorization,
    ) -> Result<Self, ModelError> {
        let key = std::env::var("DANAI_OPENAI_API_KEY").map_err(|_| {
            ModelError::new(
                ModelErrorKind::Authentication,
                "DANAI_OPENAI_API_KEY is not configured",
                false,
            )
        })?;
        Self::new(key, descriptor, transport, authorization)
    }

    fn encode_request(&self, request: &ModelRequest) -> Result<Vec<u8>, ModelError> {
        request.validate(&self.descriptor)?;
        let messages: Vec<Value> = request
            .messages
            .iter()
            .map(|message| {
                let role = match message.role {
                    ModelRole::System => "system",
                    ModelRole::Developer => "developer",
                    ModelRole::User => "user",
                    ModelRole::Assistant => "assistant",
                };
                json!({"role": role, "content": message.content})
            })
            .collect();
        let payload = json!({
            "model": request.model,
            "messages": messages,
            "max_completion_tokens": request.max_output_tokens,
            "temperature": request.temperature,
            "stream": false
        });
        let body = serde_json::to_vec(&payload).map_err(|_| {
            ModelError::new(
                ModelErrorKind::InvalidRequest,
                "failed to encode OpenAI request",
                false,
            )
        })?;
        if body.len() > MAX_REQUEST_BYTES {
            return Err(ModelError::new(
                ModelErrorKind::InvalidRequest,
                "encoded OpenAI request exceeds the byte limit",
                false,
            ));
        }
        Ok(body)
    }
}

impl ModelProvider for OpenAiProvider {
    fn provider_id(&self) -> &str {
        "openai"
    }

    fn descriptor(&self) -> ModelDescriptor {
        self.descriptor.clone()
    }

    fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ModelError> {
        if !self.authorization.authorizes_provider(self.provider_id()) {
            return Err(ModelError::invalid_request(
                "external processing authorization does not cover OpenAI",
            ));
        }
        let body = self.encode_request(request)?;
        let response = self
            .transport
            .post_json(OPENAI_CHAT_COMPLETIONS_URL, &self.api_key, &body)
            .map_err(|_| {
                ModelError::new(
                    ModelErrorKind::Transport,
                    "OpenAI transport request failed",
                    true,
                )
            })?;
        if !(200..300).contains(&response.status) {
            return Err(map_status(response.status));
        }

        let mut bytes = Vec::new();
        response
            .body
            .take((MAX_RESPONSE_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| {
                ModelError::new(
                    ModelErrorKind::Transport,
                    "failed to read OpenAI response body",
                    true,
                )
            })?;
        if bytes.len() > MAX_RESPONSE_BYTES {
            return Err(malformed("OpenAI response exceeded the byte limit"));
        }
        decode_response(&bytes, &self.descriptor.id)
    }
}

fn map_status(status: u16) -> ModelError {
    let (kind, retryable, message) = match status {
        401 | 403 => (
            ModelErrorKind::Authentication,
            false,
            "OpenAI rejected credentials",
        ),
        408 | 504 => (ModelErrorKind::Timeout, true, "OpenAI request timed out"),
        429 => (
            ModelErrorKind::RateLimited,
            true,
            "OpenAI rate limit reached",
        ),
        500..=599 => (
            ModelErrorKind::ProviderUnavailable,
            true,
            "OpenAI service unavailable",
        ),
        _ => (
            ModelErrorKind::Transport,
            false,
            "OpenAI rejected the request",
        ),
    };
    ModelError::new(kind, message, retryable)
}

fn decode_response(body: &[u8], requested_model: &str) -> Result<ModelResponse, ModelError> {
    let value: Value =
        serde_json::from_slice(body).map_err(|_| malformed("OpenAI returned invalid JSON"))?;
    let model = value
        .get("model")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| malformed("OpenAI response is missing model identity"))?;
    if model != requested_model {
        return Err(malformed(
            "OpenAI returned a different model than requested",
        ));
    }

    let choice = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .ok_or_else(|| malformed("OpenAI response contains no completion choice"))?;
    let output = choice
        .get("message")
        .and_then(|message| message.get("content"))
        .and_then(Value::as_str)
        .ok_or_else(|| malformed("OpenAI completion content is missing or not text"))?;
    let finish_reason = match choice.get("finish_reason").and_then(Value::as_str) {
        Some("stop") => FinishReason::Stop,
        Some("length") => FinishReason::Length,
        Some("tool_calls" | "function_call") => FinishReason::ToolCall,
        _ => return Err(malformed("OpenAI returned an unsupported finish reason")),
    };

    let usage = value
        .get("usage")
        .ok_or_else(|| malformed("OpenAI response is missing usage"))?;
    let input_tokens = token_count(usage, "prompt_tokens")?;
    let output_tokens = token_count(usage, "completion_tokens")?;
    let total_tokens = token_count(usage, "total_tokens")?;
    let expected = input_tokens
        .checked_add(output_tokens)
        .ok_or_else(|| malformed("OpenAI token usage overflow"))?;
    if total_tokens != expected {
        return Err(malformed("OpenAI token usage totals are inconsistent"));
    }

    Ok(ModelResponse {
        provider: "openai".to_owned(),
        model: model.to_owned(),
        output: output.to_owned(),
        usage: TokenUsage {
            input_tokens,
            output_tokens,
            total_tokens,
        },
        finish_reason,
    })
}

fn token_count(value: &Value, field: &str) -> Result<u32, ModelError> {
    value
        .get(field)
        .and_then(Value::as_u64)
        .and_then(|count| u32::try_from(count).ok())
        .ok_or_else(|| malformed("OpenAI response contains invalid token usage"))
}

fn malformed(message: &'static str) -> ModelError {
    ModelError::new(ModelErrorKind::MalformedResponse, message, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use danai_model::{ModelCapabilities, ModelClient, ModelMessage};
    use danai_policy::{Policy, PolicyErrorKind};
    use std::io::Cursor;
    use std::sync::Mutex;

    struct StubTransport {
        status: u16,
        response: Vec<u8>,
        captured: Mutex<Option<(String, String, Vec<u8>)>>,
    }

    impl OpenAiTransport for StubTransport {
        fn post_json(
            &self,
            url: &str,
            token: &str,
            body: &[u8],
        ) -> Result<HttpResponse, ModelError> {
            *self.captured.lock().map_err(|_| {
                ModelError::new(ModelErrorKind::Transport, "test lock poisoned", false)
            })? = Some((url.to_owned(), token.to_owned(), body.to_vec()));
            Ok(HttpResponse {
                status: self.status,
                body: Box::new(Cursor::new(self.response.clone())),
            })
        }
    }

    fn authorization() -> ExternalModelProcessingAuthorization {
        Policy {
            allow_external_model_processing: true,
            ..Policy::default()
        }
        .authorize_external_model_processing("openai")
        .expect("OpenAI external processing authorization")
    }

    fn descriptor() -> ModelDescriptor {
        ModelDescriptor {
            id: "gpt-4.1-mini".to_owned(),
            context_window_tokens: 128_000,
            max_output_tokens: 16_384,
            capabilities: ModelCapabilities {
                streaming: false,
                tool_calling: false,
                vision: false,
                json_mode: false,
            },
        }
    }

    fn request() -> ModelRequest {
        ModelRequest {
            model: "gpt-4.1-mini".to_owned(),
            messages: vec![
                ModelMessage {
                    role: ModelRole::System,
                    content: "You review code.".to_owned(),
                },
                ModelMessage {
                    role: ModelRole::User,
                    content: "Review this.".to_owned(),
                },
            ],
            max_output_tokens: 512,
            temperature: 0.2,
        }
    }

    fn response() -> Vec<u8> {
        br#"{"model":"gpt-4.1-mini","choices":[{"message":{"content":"Looks good."},"finish_reason":"stop"}],"usage":{"prompt_tokens":12,"completion_tokens":4,"total_tokens":16}}"#.to_vec()
    }

    fn transport(status: u16, response: Vec<u8>) -> Arc<StubTransport> {
        Arc::new(StubTransport {
            status,
            response,
            captured: Mutex::new(None),
        })
    }

    #[test]
    fn external_processing_is_denied_by_default() {
        let error = Policy::default()
            .authorize_external_model_processing("openai")
            .expect_err("external processing is disabled by default");
        assert_eq!(error.kind, PolicyErrorKind::ExternalProcessingDenied);
    }

    #[test]
    fn rejects_authorization_for_another_provider_before_network_access() {
        let transport = transport(200, response());
        let authorization = Policy {
            allow_external_model_processing: true,
            ..Policy::default()
        }
        .authorize_external_model_processing("other-provider")
        .expect("other provider authorization");
        let error = OpenAiProvider::new(
            "test-secret",
            descriptor(),
            transport.clone(),
            authorization,
        )
        .expect_err("wrong provider authorization");
        assert_eq!(error.kind, ModelErrorKind::InvalidRequest);
        assert!(transport.captured.lock().expect("capture").is_none());
    }

    #[test]
    fn maps_completion_through_model_client() {
        let transport = transport(200, response());
        let provider = OpenAiProvider::new(
            "test-secret",
            descriptor(),
            transport.clone(),
            authorization(),
        )
        .expect("provider");
        let result = ModelClient::new(Arc::new(provider))
            .complete(&request())
            .expect("completion");
        assert_eq!(result.provider, "openai");
        assert_eq!(result.output, "Looks good.");
        assert_eq!(result.usage.total_tokens, 16);
        let captured = transport.captured.lock().expect("capture");
        let (url, token, body) = captured.as_ref().expect("request captured");
        assert_eq!(url, OPENAI_CHAT_COMPLETIONS_URL);
        assert_eq!(token, "test-secret");
        let json: Value = serde_json::from_slice(body).expect("request JSON");
        assert_eq!(json["messages"][0]["role"], "system");
        assert_eq!(json["max_completion_tokens"], 512);
        assert_eq!(json["stream"], false);
    }

    #[test]
    fn debug_redacts_api_key() {
        let provider = OpenAiProvider::new(
            "do-not-print",
            descriptor(),
            transport(200, response()),
            authorization(),
        )
        .expect("provider");
        let debug = format!("{provider:?}");
        assert!(!debug.contains("do-not-print"));
        assert!(debug.contains("[REDACTED]"));
    }

    #[test]
    fn maps_auth_and_rate_limit_without_exposing_response_body() {
        for (status, kind, retryable) in [
            (401, ModelErrorKind::Authentication, false),
            (429, ModelErrorKind::RateLimited, true),
        ] {
            let provider = OpenAiProvider::new(
                "test-secret",
                descriptor(),
                transport(status, b"secret response body".to_vec()),
                authorization(),
            )
            .expect("provider");
            let error = provider.complete(&request()).expect_err("status error");
            assert_eq!(error.kind, kind);
            assert_eq!(error.retryable, retryable);
            assert!(!error.to_string().contains("secret"));
        }
    }

    #[test]
    fn rejects_bad_usage_and_model_mismatch() {
        let invalid = br#"{"model":"gpt-4.1-mini","choices":[{"message":{"content":"x"},"finish_reason":"stop"}],"usage":{"prompt_tokens":2,"completion_tokens":3,"total_tokens":99}}"#.to_vec();
        let provider =
            OpenAiProvider::new("k", descriptor(), transport(200, invalid), authorization())
                .expect("provider");
        assert_eq!(
            provider.complete(&request()).expect_err("usage").kind,
            ModelErrorKind::MalformedResponse
        );
        let mismatch = br#"{"model":"other","choices":[{"message":{"content":"x"},"finish_reason":"stop"}],"usage":{"prompt_tokens":2,"completion_tokens":3,"total_tokens":5}}"#.to_vec();
        let provider =
            OpenAiProvider::new("k", descriptor(), transport(200, mismatch), authorization())
                .expect("provider");
        assert_eq!(
            provider.complete(&request()).expect_err("model").kind,
            ModelErrorKind::MalformedResponse
        );
    }

    #[test]
    fn rejects_oversized_response() {
        let provider = OpenAiProvider::new(
            "k",
            descriptor(),
            transport(200, vec![b'x'; MAX_RESPONSE_BYTES + 1]),
            authorization(),
        )
        .expect("provider");
        assert_eq!(
            provider.complete(&request()).expect_err("size").kind,
            ModelErrorKind::MalformedResponse
        );
    }

    #[test]
    fn rejects_unsupported_descriptor_capabilities() {
        let mut descriptor = descriptor();
        descriptor.capabilities.streaming = true;
        let error =
            OpenAiProvider::new("k", descriptor, transport(200, response()), authorization())
                .expect_err("unsupported capability");
        assert_eq!(error.kind, ModelErrorKind::InvalidRequest);
    }

    #[test]
    fn rejects_unknown_finish_reason() {
        let body = br#"{"model":"gpt-4.1-mini","choices":[{"message":{"content":"x"},"finish_reason":"content_filter"}],"usage":{"prompt_tokens":2,"completion_tokens":1,"total_tokens":3}}"#.to_vec();
        let provider =
            OpenAiProvider::new("k", descriptor(), transport(200, body), authorization())
                .expect("provider");
        assert_eq!(
            provider
                .complete(&request())
                .expect_err("unknown finish reason")
                .kind,
            ModelErrorKind::MalformedResponse
        );
    }

    #[test]
    fn rejects_newline_in_key() {
        let error = OpenAiProvider::new(
            "bad\nkey",
            descriptor(),
            transport(200, response()),
            authorization(),
        )
        .expect_err("invalid key");
        assert_eq!(error.kind, ModelErrorKind::Authentication);
    }
}
