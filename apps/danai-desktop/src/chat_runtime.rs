//! Explicitly authorized OpenAI chat completion for the desktop shell.

#![forbid(unsafe_code)]

use danai_model::{
    ModelCapabilities, ModelClient, ModelDescriptor, ModelMessage, ModelRequest, ModelRole,
};
use danai_policy::Policy;
use danai_provider_openai::{http::OpenAiHttpTransport, responses::OpenAiResponsesProvider};
use std::sync::Arc;

const MODEL_ID: &str = "gpt-4.1-mini";
const MAX_HISTORY_MESSAGES: usize = 40;
const MAX_OUTPUT_TOKENS: u32 = 2_048;

pub(crate) fn complete_chat(
    history: Vec<(bool, String)>,
    external_processing_approved: bool,
) -> Result<String, String> {
    if !external_processing_approved {
        return Err("External model processing was not explicitly authorized.".to_owned());
    }

    let policy = Policy {
        allow_external_model_processing: true,
        ..Policy::default()
    };
    let authorization = policy
        .authorize_external_model_processing("openai")
        .map_err(|_| "OpenAI processing is denied by the active policy.".to_owned())?;

    let descriptor = ModelDescriptor {
        id: MODEL_ID.to_owned(),
        context_window_tokens: 128_000,
        max_output_tokens: MAX_OUTPUT_TOKENS,
        capabilities: ModelCapabilities {
            streaming: false,
            tool_calling: false,
            vision: false,
            json_mode: false,
        },
    };
    let transport = Arc::new(
        OpenAiHttpTransport::new()
            .map_err(|error| format!("Could not initialize HTTPS transport: {error}"))?,
    );
    let provider = OpenAiResponsesProvider::from_env(descriptor, transport, authorization)
        .map_err(|error| error.to_string())?;
    let client = ModelClient::new(Arc::new(provider));

    let request = build_request(history);

    let response = client
        .complete(&request)
        .map_err(|error| error.to_string())?;

    Ok(response.output)
}

fn build_request(history: Vec<(bool, String)>) -> ModelRequest {
    let mut messages = Vec::with_capacity(MAX_HISTORY_MESSAGES + 1);
    messages.push(ModelMessage {
        role: ModelRole::System,
        content: "You are DANAI, a careful software engineering assistant. Help users reason about code, architecture, testing, reliability, and security. Do not claim to inspect repositories, run commands, or modify files unless those capabilities are actually available in the current conversation. Be concise, technically precise, and state uncertainty.".to_owned(),
    });

    let retained: Vec<(bool, String)> = history
        .into_iter()
        .rev()
        .take(MAX_HISTORY_MESSAGES)
        .collect();
    for (is_assistant, content) in retained.into_iter().rev() {
        messages.push(ModelMessage {
            role: if is_assistant {
                ModelRole::Assistant
            } else {
                ModelRole::User
            },
            content,
        });
    }

    ModelRequest {
        model: MODEL_ID.to_owned(),
        messages,
        max_output_tokens: MAX_OUTPUT_TOKENS,
        temperature: 0.2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_processing_must_be_explicitly_approved() {
        let error = complete_chat(vec![(false, "hello".to_owned())], false)
            .expect_err("unapproved external processing must fail");
        assert!(error.contains("not explicitly authorized"));
    }

    #[test]
    fn history_is_bounded_to_the_model_request_limit() {
        let history = (0..MAX_HISTORY_MESSAGES + 8)
            .map(|index| (false, format!("message {index}")))
            .collect::<Vec<_>>();
        let request = build_request(history);

        assert_eq!(request.messages.len(), MAX_HISTORY_MESSAGES + 1);
        assert_eq!(request.messages[0].role, ModelRole::System);
        assert_eq!(request.messages[1].content, "message 8");
        assert_eq!(
            request
                .messages
                .last()
                .map(|message| message.content.as_str()),
            Some("message 47")
        );
    }
}
