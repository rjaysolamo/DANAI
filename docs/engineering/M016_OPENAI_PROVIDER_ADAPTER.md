# M016 - OpenAI Chat Completions adapter boundary

## Objective

Add an OpenAI Chat Completions adapter that implements the existing provider-neutral `ModelProvider` contract without coupling the model domain crate to a vendor SDK or HTTP library.

## Implementation

The `danai-provider-openai` crate:
- maps DANAI system, developer, user, and assistant messages to Chat Completions messages;
- sends a non-streaming request to the fixed OpenAI Chat Completions endpoint;
- obtains its API key from an explicit constructor argument or `DANAI_OPENAI_API_KEY`;
- keeps the key out of Debug output and maps HTTP status codes to typed, credential-safe errors;
- bounds serialized request and response body sizes;
- validates response model identity, completion content, finish reason, and exact token accounting;
- implements the existing `ModelProvider` trait so the standard `ModelClient` response validation remains in force.

## Transport boundary

The crate deliberately defines an injected `OpenAiTransport` instead of choosing a network stack. The host must provide an implementation that:
- uses HTTPS and validates certificates;
- enforces finite connect and total-request timeouts;
- refuses redirects so bearer credentials cannot be forwarded to another origin;
- does not log authorization headers, prompts, source code, or response bodies;
- caps transport-level resource use and returns a streaming response body.

The adapter itself fixes the URL to `https://api.openai.com/v1/chat/completions` and caps bytes read from the response body. M016 originally shipped only the injected boundary; M018 adds the crate-provided `OpenAiHttpTransport` with HTTPS-only TLS validation, disabled redirects, finite timeouts, and bounded request handling. Hosts may still inject their own compliant transport.

## Scope and limitations

- Synchronous, non-streaming Chat Completions only.
- No tool calling, retries, backoff, streaming, vision, embeddings, or Responses API support.
- Model limits and capabilities are explicitly supplied by the host; the adapter does not guess model metadata or tokenize input to enforce context-window limits.
- No API key is persisted to configuration files, audit logs, or model request types.
- The API key is held in process memory; environment variables are not a secret-management system.
- Provider response errors are mapped without returning raw provider bodies.

## Verification

Unit tests use an injected deterministic transport and cover request mapping, ModelClient integration, key redaction, authentication and rate-limit mapping, malformed usage, model mismatch, oversized response bodies, and invalid key characters. CI must pass locked metadata, dependency audit, formatting, Clippy, workspace tests, sandbox integration, CLI smoke tests, and the Rust 1.85 MSRV job before merge.


## M018 transport implementation

The host-injected transport remains available for tests and custom integrations. M018 adds the crate-provided `OpenAiHttpTransport` using reqwest with rustls. It enforces HTTPS-only requests, accepts only the two fixed OpenAI endpoints, disables redirects, applies finite connect and total-request timeouts, caps request bytes, and sanitizes transport errors. See [M018 OpenAI HTTPS transport](M018_OPENAI_HTTPS_TRANSPORT.md). The adapter remains synchronous and non-streaming.
