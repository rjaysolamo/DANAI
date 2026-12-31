//! OpenAI Responses API adapter for DANAI's provider-neutral model API.
//!
//! This adapter shares the host-supplied transport boundary with the Chat
//! Completions adapter. The host remains responsible for HTTPS/TLS validation,
//! finite timeouts, redirect refusal, and secret-safe logging.

use super::{MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES, OpenAiTransport, malformed, map_status};
use danai_model::{
    FinishReason, ModelDescriptor, ModelError, ModelErrorKind, ModelProvider, ModelRequest,
    ModelResponse, ModelRole, TokenUsage,
};
use danai_policy::ExternalModelProcessingAuthorization;
use serde_json::{Value, json};
use std::fmt::{Debug, Formatter};
use std::io::Read;
use std::sync::Arc;

/// Fixed endpoint for OpenAI's Responses API.
pub const OPENAI_RESPONSES_URL: &str = "https://api.openai.com/v1/responses";

/// Non-streaming Responses API provider.
pub struct OpenAiResponsesProvider {
    api_key: String,
    descriptor: ModelDescriptor,
    transport: Arc<dyn OpenAiTransport>,
    authorization: ExternalModelProcessingAuthorization,
}

impl Debug for OpenAiResponsesProvider {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAiResponsesProvider")
            .field("api_key", &"[REDACTED]")
            .field("descriptor", &self.descriptor)
            .finish_non_exhaustive()
    }
}

impl OpenAiResponsesProvider {
    /// Creates a provider using a caller-supplied, security-compliant transport.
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
                "invalid OpenAI Responses model descriptor",
            ));
        }

        Ok(Self {
            api_key,
            descriptor,
            transport,
            authorization,
        })
    }

    /// Loads the credential from DANAI_OPENAI_API_KEY.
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
        let input: Vec<Value> = request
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
            "input": input,
            "max_output_tokens": request.max_output_tokens,
            "temperature": request.temperature,
            "stream": false,
            "store": false
        });
        let body = serde_json::to_vec(&payload).map_err(|_| {
            ModelError::new(
                ModelErrorKind::InvalidRequest,
                "failed to encode OpenAI Responses request",
                false,
            )
        })?;
        if body.len() > MAX_REQUEST_BYTES {
            return Err(ModelError::new(
                ModelErrorKind::InvalidRequest,
                "encoded OpenAI Responses request exceeds the byte limit",
                false,
            ));
        }
        Ok(body)
    }
}

impl ModelProvider for OpenAiResponsesProvider {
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
            .post_json(OPENAI_RESPONSES_URL, &self.api_key, &body)
            .map_err(|_| {
                ModelError::new(
                    ModelErrorKind::Transport,
                    "OpenAI Responses transport request failed",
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
                    "failed to read OpenAI Responses body",
                    true,
                )
            })?;
        if bytes.len() > MAX_RESPONSE_BYTES {
            return Err(malformed("OpenAI Responses body exceeded the byte limit"));
        }
        decode_response(&bytes, &self.descriptor.id)
    }
}

fn decode_response(body: &[u8], requested_model: &str) -> Result<ModelResponse, ModelError> {
    let value: Value = serde_json::from_slice(body)
        .map_err(|_| malformed("OpenAI Responses returned invalid JSON"))?;
    let model = value
        .get("model")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| malformed("OpenAI Responses is missing model identity"))?;
    if model != requested_model {
        return Err(malformed(
            "OpenAI Responses returned a different model than requested",
        ));
    }

    let status = value
        .get("status")
        .and_then(Value::as_str)
        .ok_or_else(|| malformed("OpenAI Responses is missing status"))?;
    let finish_reason = match status {
        "completed" => FinishReason::Stop,
        "incomplete" => {
            let reason = value
                .get("incomplete_details")
                .and_then(|details| details.get("reason"))
                .and_then(Value::as_str);
            match reason {
                Some("max_output_tokens") => FinishReason::Length,
                _ => {
                    return Err(malformed(
                        "OpenAI Responses ended for an unsupported incomplete reason",
                    ));
                }
            }
        }
        _ => return Err(malformed("OpenAI Responses did not complete successfully")),
    };

    let output_items = value
        .get("output")
        .and_then(Value::as_array)
        .ok_or_else(|| malformed("OpenAI Responses output is missing"))?;
    let mut output = String::new();
    for item in output_items {
        match item.get("type").and_then(Value::as_str) {
            Some("message") => {
                if item.get("role").and_then(Value::as_str) != Some("assistant") {
                    continue;
                }
                let content = item
                    .get("content")
                    .and_then(Value::as_array)
                    .ok_or_else(|| malformed("OpenAI Responses message content is missing"))?;
                for part in content {
                    match part.get("type").and_then(Value::as_str) {
                        Some("output_text") => {
                            let text =
                                part.get("text").and_then(Value::as_str).ok_or_else(|| {
                                    malformed("OpenAI Responses output text is malformed")
                                })?;
                            output.push_str(text);
                        }
                        Some("refusal") => {
                            return Err(malformed(
                                "OpenAI Responses returned a refusal instead of text",
                            ));
                        }
                        _ => {
                            return Err(malformed(
                                "OpenAI Responses returned an unsupported content part",
                            ));
                        }
                    }
                }
            }
            Some("reasoning") => {}
            Some("function_call" | "computer_call" | "web_search_call") => {
                return Err(malformed(
                    "OpenAI Responses returned an unsupported tool call",
                ));
            }
            _ => {
                return Err(malformed(
                    "OpenAI Responses returned an unknown output item",
                ));
            }
        }
    }
    if output.trim().is_empty() {
        return Err(malformed("OpenAI Responses contained no assistant text"));
    }

    let usage = value
        .get("usage")
        .ok_or_else(|| malformed("OpenAI Responses is missing usage"))?;
    let input_tokens = token_count(usage, "input_tokens")?;
    let output_tokens = token_count(usage, "output_tokens")?;
    let total_tokens = token_count(usage, "total_tokens")?;
    let expected = input_tokens
        .checked_add(output_tokens)
        .ok_or_else(|| malformed("OpenAI Responses token usage overflow"))?;
    if total_tokens != expected {
        return Err(malformed(
            "OpenAI Responses token usage totals are inconsistent",
        ));
    }

    Ok(ModelResponse {
        provider: "openai".to_owned(),
        model: model.to_owned(),
        output,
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
        .ok_or_else(|| malformed("OpenAI Responses contains invalid token usage"))
}

#[cfg(test)]
mod tests {
    use super::super::HttpResponse;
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
            id: "gpt-6-luna".to_owned(),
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
            model: "gpt-6-luna".to_owned(),
            messages: vec![
                ModelMessage {
                    role: ModelRole::Developer,
                    content: "Review code.".to_owned(),
                },
                ModelMessage {
                    role: ModelRole::User,
                    content: "Check this patch.".to_owned(),
                },
            ],
            max_output_tokens: 512,
            temperature: 0.0,
        }
    }

    fn response() -> Vec<u8> {
        br#"{"model":"gpt-6-luna","status":"completed","output":[{"type":"reasoning","id":"rs_1","summary":[]},{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Looks good.","annotations":[]}]}],"usage":{"input_tokens":12,"output_tokens":4,"total_tokens":16}}"#.to_vec()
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
        let error = OpenAiResponsesProvider::new(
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
    fn maps_responses_api_completion_through_model_client() {
        let transport = transport(200, response());
        let provider = OpenAiResponsesProvider::new(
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
        assert_eq!(url, OPENAI_RESPONSES_URL);
        assert_eq!(token, "test-secret");
        let json: Value = serde_json::from_slice(body).expect("request JSON");
        assert_eq!(json["input"][0]["role"], "developer");
        assert_eq!(json["max_output_tokens"], 512);
        assert_eq!(json["stream"], false);
        assert_eq!(json["store"], false);
    }

    #[test]
    fn debug_redacts_api_key() {
        let provider = OpenAiResponsesProvider::new(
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
    fn maps_token_limit_incomplete_status() {
        let body = br#"{"model":"gpt-6-luna","status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"partial"}]}],"usage":{"input_tokens":2,"output_tokens":3,"total_tokens":5}}"#.to_vec();
        let provider =
            OpenAiResponsesProvider::new("k", descriptor(), transport(200, body), authorization())
                .expect("provider");
        let response = provider.complete(&request()).expect("partial response");
        assert_eq!(response.finish_reason, FinishReason::Length);
    }

    #[test]
    fn rejects_tool_calls_and_unknown_incomplete_reasons() {
        let tool_call = br#"{"model":"gpt-6-luna","status":"completed","output":[{"type":"function_call","name":"run"}],"usage":{"input_tokens":2,"output_tokens":1,"total_tokens":3}}"#.to_vec();
        let provider = OpenAiResponsesProvider::new(
            "k",
            descriptor(),
            transport(200, tool_call),
            authorization(),
        )
        .expect("provider");
        assert_eq!(
            provider.complete(&request()).expect_err("tool call").kind,
            ModelErrorKind::MalformedResponse
        );

        let incomplete = br#"{"model":"gpt-6-luna","status":"incomplete","incomplete_details":{"reason":"content_filter"},"output":[],"usage":{"input_tokens":2,"output_tokens":0,"total_tokens":2}}"#.to_vec();
        let provider = OpenAiResponsesProvider::new(
            "k",
            descriptor(),
            transport(200, incomplete),
            authorization(),
        )
        .expect("provider");
        assert_eq!(
            provider.complete(&request()).expect_err("incomplete").kind,
            ModelErrorKind::MalformedResponse
        );
    }

    #[test]
    fn rejects_inconsistent_usage_and_wrong_model() {
        let invalid = br#"{"model":"gpt-6-luna","status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"x"}]}],"usage":{"input_tokens":2,"output_tokens":3,"total_tokens":99}}"#.to_vec();
        let provider = OpenAiResponsesProvider::new(
            "k",
            descriptor(),
            transport(200, invalid),
            authorization(),
        )
        .expect("provider");
        assert_eq!(
            provider.complete(&request()).expect_err("usage").kind,
            ModelErrorKind::MalformedResponse
        );

        let mismatch = br#"{"model":"other","status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"x"}]}],"usage":{"input_tokens":2,"output_tokens":1,"total_tokens":3}}"#.to_vec();
        let provider = OpenAiResponsesProvider::new(
            "k",
            descriptor(),
            transport(200, mismatch),
            authorization(),
        )
        .expect("provider");
        assert_eq!(
            provider.complete(&request()).expect_err("model").kind,
            ModelErrorKind::MalformedResponse
        );
    }

    #[test]
    fn sanitizes_transport_errors() {
        struct FailingTransport;

        impl OpenAiTransport for FailingTransport {
            fn post_json(
                &self,
                _url: &str,
                _token: &str,
                _body: &[u8],
            ) -> Result<HttpResponse, ModelError> {
                Err(ModelError::new(
                    ModelErrorKind::Transport,
                    "request failed with secret bearer-token-value",
                    false,
                ))
            }
        }

        let provider = OpenAiResponsesProvider::new(
            "k",
            descriptor(),
            Arc::new(FailingTransport),
            authorization(),
        )
        .expect("provider");
        let error = provider
            .complete(&request())
            .expect_err("transport failure");
        assert_eq!(error.kind, ModelErrorKind::Transport);
        assert!(!error.to_string().contains("bearer-token-value"));
    }

    #[test]
    fn rejects_serialized_request_over_byte_limit_before_transport() {
        let transport = transport(200, response());
        let provider =
            OpenAiResponsesProvider::new("k", descriptor(), transport.clone(), authorization())
                .expect("provider");
        let mut request = request();
        request.messages = (0..64)
            .map(|index| ModelMessage {
                role: if index == 0 {
                    ModelRole::User
                } else {
                    ModelRole::Assistant
                },
                content: "x".repeat(64 * 1024),
            })
            .collect();

        let error = provider.complete(&request).expect_err("request too large");
        assert_eq!(error.kind, ModelErrorKind::InvalidRequest);
        assert!(transport.captured.lock().expect("capture").is_none());
    }

    #[test]
    fn rejects_oversized_response() {
        let provider = OpenAiResponsesProvider::new(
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
}
