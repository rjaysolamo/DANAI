# M017 - OpenAI Responses API adapter

## Objective

Add a provider adapter for OpenAI's Responses API while preserving DANAI's provider-neutral `ModelProvider` interface. The existing Chat Completions adapter remains available as a compatibility path.

OpenAI's current API quickstart demonstrates `POST /v1/responses` for new integrations. The Responses API models assistant output as typed output items, so the adapter parses those items rather than assuming a Chat Completions `choices` array.

## Implementation

The `danai-provider-openai::responses` module:
- sends a non-streaming request to the fixed `https://api.openai.com/v1/responses` endpoint;
- maps system, developer, user, and assistant messages into the Responses `input` array;
- sends `max_output_tokens` and the requested temperature;
- extracts assistant `output_text` content while ignoring reasoning summary items;
- maps completed responses to `FinishReason::Stop` and max-output-token incomplete responses to `FinishReason::Length`;
- rejects unsupported tool-call items, unknown output item/content types, refusals, and unsupported incomplete reasons;
- validates exact model identity and input/output/total token accounting;
- uses the existing injected transport, credential redaction, and bounded request/response handling.

## Security boundary

M017 introduced the Responses adapter over the injected `OpenAiTransport` boundary. M018 now supplies `OpenAiHttpTransport`, a concrete reqwest/rustls implementation with HTTPS-only connections, certificate validation, finite timeouts, disabled redirects, endpoint allowlisting, and bounded request/response handling. Hosts may still supply an alternative transport that meets the same security contract.

The API key is accepted explicitly or through `DANAI_OPENAI_API_KEY`. It is not persisted by this crate. Do not send private repository content to an external model provider unless the applicable user and organization policy authorizes that data transfer.

## Scope and limitations

- Synchronous, non-streaming text requests only.
- No tools, web search, computer use, image/audio input, streaming, retries, or conversation persistence.
- Model capabilities and token limits are supplied by the host; the adapter rejects descriptors advertising unsupported features.
- The adapter validates the returned model identifier exactly against the configured descriptor.
- The existing model contract does not yet represent Responses-specific reasoning usage details or cached-token breakdowns.

## Verification

Deterministic transport tests cover request mapping, model-client integration, credential redaction, output item extraction, incomplete output handling, unsupported tool calls, model mismatch, token accounting, and oversized response bodies. CI must pass locked metadata, dependency audit, formatting, Clippy, workspace tests, sandbox integration, CLI smoke tests, and the Rust 1.85 MSRV job before merge.


## M018 transport implementation

M018 adds a concrete `OpenAiHttpTransport` that can be passed to `OpenAiResponsesProvider::new` or `from_env`. The transport uses reqwest/rustls, fixes the allowed OpenAI endpoint set, enforces HTTPS, disables redirects, applies finite timeouts, and returns a streaming body that the adapter reads within its byte cap. See [M018 OpenAI HTTPS transport](M018_OPENAI_HTTPS_TRANSPORT.md).
