//! Provider-neutral model request and response contracts.
//!
//! This crate contains no provider SDK, network client, credential handling,
//! prompt storage, or repository access. Provider adapters implement the trait.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::sync::Arc;

/// Maximum number of messages accepted in one request.
pub const MAX_REQUEST_MESSAGES: usize = 64;

/// Maximum UTF-8 byte length accepted for one message.
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;

/// Maximum temperature accepted by the provider-neutral request contract.
pub const MAX_TEMPERATURE: f32 = 2.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelRole {
    System,
    Developer,
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelMessage {
    pub role: ModelRole,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelRequest {
    pub model: String,
    pub messages: Vec<ModelMessage>,
    pub max_output_tokens: u32,
    pub temperature: f32,
}

impl ModelRequest {
    pub fn validate(&self, descriptor: &ModelDescriptor) -> Result<(), ModelError> {
        if self.model.trim().is_empty() || self.model != descriptor.id {
            return Err(ModelError::invalid_request(
                "requested model does not match the provider descriptor",
            ));
        }
        if self.messages.is_empty() || self.messages.len() > MAX_REQUEST_MESSAGES {
            return Err(ModelError::invalid_request(
                "message count is outside the supported range",
            ));
        }
        if !self
            .messages
            .iter()
            .any(|message| message.role == ModelRole::User)
        {
            return Err(ModelError::invalid_request(
                "at least one user message is required",
            ));
        }
        if self
            .messages
            .iter()
            .any(|message| message.content.len() > MAX_MESSAGE_BYTES)
        {
            return Err(ModelError::invalid_request(
                "a message exceeds the configured byte limit",
            ));
        }
        if self.max_output_tokens == 0 || self.max_output_tokens > descriptor.max_output_tokens {
            return Err(ModelError::invalid_request(
                "requested output token limit is unsupported",
            ));
        }
        if !self.temperature.is_finite() || !(0.0..=MAX_TEMPERATURE).contains(&self.temperature) {
            return Err(ModelError::invalid_request(
                "temperature must be finite and between 0 and 2",
            ));
        }

        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelDescriptor {
    pub id: String,
    pub context_window_tokens: u32,
    pub max_output_tokens: u32,
    pub capabilities: ModelCapabilities,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCapabilities {
    pub streaming: bool,
    pub tool_calling: bool,
    pub vision: bool,
    pub json_mode: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelResponse {
    pub provider: String,
    pub model: String,
    pub output: String,
    pub usage: TokenUsage,
    pub finish_reason: FinishReason,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u32,
    pub output_tokens: u32,
    pub total_tokens: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    Stop,
    Length,
    ToolCall,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelErrorKind {
    InvalidRequest,
    UnsupportedFeature,
    Authentication,
    RateLimited,
    Timeout,
    ProviderUnavailable,
    Transport,
    MalformedResponse,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelError {
    pub kind: ModelErrorKind,
    message: String,
    pub retryable: bool,
}

impl ModelError {
    pub fn new(kind: ModelErrorKind, message: impl Into<String>, retryable: bool) -> Self {
        Self {
            kind,
            message: message.into(),
            retryable,
        }
    }

    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(ModelErrorKind::InvalidRequest, message, false)
    }

    fn malformed_response(message: impl Into<String>) -> Self {
        Self::new(ModelErrorKind::MalformedResponse, message, false)
    }
}

impl Display for ModelError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{:?}: {}", self.kind, self.message)
    }
}

impl Error for ModelError {}

/// Provider adapters must redact credentials and sensitive response data from
/// errors before returning them through this interface.
pub trait ModelProvider: Send + Sync {
    fn provider_id(&self) -> &str;
    fn descriptor(&self) -> ModelDescriptor;
    fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ModelError>;
}

/// Validates requests and provider responses at the application boundary.
pub struct ModelClient {
    provider: Arc<dyn ModelProvider>,
}

impl ModelClient {
    pub fn new(provider: Arc<dyn ModelProvider>) -> Self {
        Self { provider }
    }

    /// Returns the provider identity used for policy capability scoping.
    pub fn provider_id(&self) -> &str {
        self.provider.provider_id()
    }

    pub fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ModelError> {
        let descriptor = self.provider.descriptor();
        request.validate(&descriptor)?;

        let response = self.provider.complete(request)?;
        if response.provider != self.provider.provider_id()
            || response.model != descriptor.id
            || response.output.trim().is_empty()
        {
            return Err(ModelError::malformed_response(
                "provider returned an invalid identity or empty output",
            ));
        }

        if response.usage.output_tokens > request.max_output_tokens {
            return Err(ModelError::malformed_response(
                "provider exceeded the requested output token limit",
            ));
        }

        let Some(reported_tokens) = response
            .usage
            .input_tokens
            .checked_add(response.usage.output_tokens)
        else {
            return Err(ModelError::malformed_response(
                "provider token usage totals overflow",
            ));
        };
        if response.usage.total_tokens != reported_tokens {
            return Err(ModelError::malformed_response(
                "provider token usage totals are inconsistent",
            ));
        }

        Ok(response)
    }
}

/// Deterministic local provider for tests and development wiring.
///
/// This provider performs no network access and does not simulate model
/// quality. It echoes the last user message with a fixed prefix.
#[derive(Debug, Clone)]
pub struct StubProvider {
    descriptor: ModelDescriptor,
}

impl Default for StubProvider {
    fn default() -> Self {
        Self {
            descriptor: ModelDescriptor {
                id: "stub-v1".to_owned(),
                context_window_tokens: 8_192,
                max_output_tokens: 1_024,
                capabilities: ModelCapabilities {
                    streaming: false,
                    tool_calling: false,
                    vision: false,
                    json_mode: false,
                },
            },
        }
    }
}

impl ModelProvider for StubProvider {
    fn provider_id(&self) -> &str {
        "stub"
    }

    fn descriptor(&self) -> ModelDescriptor {
        self.descriptor.clone()
    }

    fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ModelError> {
        let input = request
            .messages
            .iter()
            .rev()
            .find(|message| message.role == ModelRole::User)
            .map(|message| message.content.as_str())
            .ok_or_else(|| ModelError::invalid_request("a user message is required"))?;

        Ok(ModelResponse {
            provider: self.provider_id().to_owned(),
            model: self.descriptor.id.clone(),
            output: format!("Stub response: {input}"),
            usage: TokenUsage::default(),
            finish_reason: FinishReason::Stop,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> ModelRequest {
        ModelRequest {
            model: "stub-v1".to_owned(),
            messages: vec![ModelMessage {
                role: ModelRole::User,
                content: "Inspect this function.".to_owned(),
            }],
            max_output_tokens: 256,
            temperature: 0.2,
        }
    }

    fn client() -> ModelClient {
        ModelClient::new(Arc::new(StubProvider::default()))
    }

    #[test]
    fn stub_provider_returns_deterministic_response() {
        let response = client().complete(&request()).expect("stub response");

        assert_eq!(response.provider, "stub");
        assert_eq!(response.model, "stub-v1");
        assert_eq!(response.output, "Stub response: Inspect this function.");
        assert_eq!(response.finish_reason, FinishReason::Stop);
    }

    #[test]
    fn rejects_requests_without_user_message() {
        let mut request = request();
        request.messages[0].role = ModelRole::System;

        let error = client().complete(&request).expect_err("invalid request");
        assert_eq!(error.kind, ModelErrorKind::InvalidRequest);
    }

    #[test]
    fn rejects_invalid_temperature_values() {
        let mut request = request();
        request.temperature = f32::NAN;

        let error = client()
            .complete(&request)
            .expect_err("invalid temperature");
        assert_eq!(error.kind, ModelErrorKind::InvalidRequest);
    }

    #[test]
    fn rejects_output_limits_above_provider_capability() {
        let mut request = request();
        request.max_output_tokens = 1_025;

        let error = client()
            .complete(&request)
            .expect_err("unsupported output size");
        assert_eq!(error.kind, ModelErrorKind::InvalidRequest);
    }

    #[test]
    fn rejects_empty_or_mismatched_model_ids() {
        let mut request = request();
        request.model = "other-model".to_owned();

        let error = client().complete(&request).expect_err("model mismatch");
        assert_eq!(error.kind, ModelErrorKind::InvalidRequest);
    }

    #[test]
    fn validates_message_count_and_size() {
        let mut too_many = request();
        too_many.messages = (0..=MAX_REQUEST_MESSAGES)
            .map(|_| ModelMessage {
                role: ModelRole::User,
                content: "x".to_owned(),
            })
            .collect();
        assert_eq!(
            client()
                .complete(&too_many)
                .expect_err("too many messages")
                .kind,
            ModelErrorKind::InvalidRequest
        );

        let mut too_large = request();
        too_large.messages[0].content = "x".repeat(MAX_MESSAGE_BYTES + 1);
        assert_eq!(
            client()
                .complete(&too_large)
                .expect_err("message too large")
                .kind,
            ModelErrorKind::InvalidRequest
        );
    }

    struct InvalidProvider;

    impl ModelProvider for InvalidProvider {
        fn provider_id(&self) -> &str {
            "invalid"
        }

        fn descriptor(&self) -> ModelDescriptor {
            StubProvider::default().descriptor()
        }

        fn complete(&self, _request: &ModelRequest) -> Result<ModelResponse, ModelError> {
            Ok(ModelResponse {
                provider: "wrong-provider".to_owned(),
                model: "wrong-model".to_owned(),
                output: String::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
            })
        }
    }

    #[test]
    fn rejects_malformed_provider_responses() {
        let client = ModelClient::new(Arc::new(InvalidProvider));
        let error = client.complete(&request()).expect_err("malformed response");
        assert_eq!(error.kind, ModelErrorKind::MalformedResponse);
    }

    struct OversizedOutputProvider;

    impl ModelProvider for OversizedOutputProvider {
        fn provider_id(&self) -> &str {
            "stub"
        }

        fn descriptor(&self) -> ModelDescriptor {
            StubProvider::default().descriptor()
        }

        fn complete(&self, _request: &ModelRequest) -> Result<ModelResponse, ModelError> {
            Ok(ModelResponse {
                provider: "stub".to_owned(),
                model: "stub-v1".to_owned(),
                output: "response".to_owned(),
                usage: TokenUsage {
                    input_tokens: 1,
                    output_tokens: 257,
                    total_tokens: 258,
                },
                finish_reason: FinishReason::Stop,
            })
        }
    }

    struct InconsistentUsageProvider;

    impl ModelProvider for InconsistentUsageProvider {
        fn provider_id(&self) -> &str {
            "stub"
        }

        fn descriptor(&self) -> ModelDescriptor {
            StubProvider::default().descriptor()
        }

        fn complete(&self, _request: &ModelRequest) -> Result<ModelResponse, ModelError> {
            Ok(ModelResponse {
                provider: "stub".to_owned(),
                model: "stub-v1".to_owned(),
                output: "response".to_owned(),
                usage: TokenUsage {
                    input_tokens: 1,
                    output_tokens: 2,
                    total_tokens: 4,
                },
                finish_reason: FinishReason::Stop,
            })
        }
    }

    #[test]
    fn rejects_token_totals_that_do_not_equal_input_plus_output() {
        let client = ModelClient::new(Arc::new(InconsistentUsageProvider));
        let error = client
            .complete(&request())
            .expect_err("inconsistent token totals");
        assert_eq!(error.kind, ModelErrorKind::MalformedResponse);
    }

    #[test]
    fn rejects_provider_output_over_requested_token_limit() {
        let client = ModelClient::new(Arc::new(OversizedOutputProvider));
        let error = client.complete(&request()).expect_err("oversized output");
        assert_eq!(error.kind, ModelErrorKind::MalformedResponse);
    }
}
