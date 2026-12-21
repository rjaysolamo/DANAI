# M018 - Concrete OpenAI HTTPS transport

## Objective

Ship a concrete network transport for the existing OpenAI Chat Completions and Responses API adapters without moving network concerns into the provider-neutral model contract.

## Implementation

`danai_provider_openai::http::OpenAiHttpTransport` uses reqwest 0.13.5 with default features disabled and only the `blocking` and `rustls` features enabled.

The transport:
- validates that requests target only the fixed Chat Completions or Responses API HTTPS endpoints;
- enforces HTTPS-only connections and rustls certificate verification;
- disables redirects so bearer credentials cannot be forwarded to another origin;
- explicitly disables reqwest's default protocol-NACK retries, implicit proxies, and Referer generation;
- enforces a 10-second connect timeout and 60-second total request timeout;
- sends only JSON POST requests with a bearer authorization header;
- rejects malformed bearer credentials and request bodies larger than the adapter's 4 MiB limit;
- returns a streaming response body, which the adapters read with a 1 MiB + 1 byte cap;
- maps timeout failures to a typed timeout error and sanitizes all other reqwest errors;
- does not retry requests or log credentials, prompts, source code, or response bodies.

The existing `OpenAiTransport` trait remains injectable, so deterministic tests and host-specific transport implementations remain possible.

## Security decisions

- **TLS:** reqwest's rustls backend performs certificate validation using its configured platform verifier. No custom roots or certificate pinning are configured.
- **Endpoint policy:** arbitrary URLs are rejected before network access. Only the two OpenAI API endpoints are accepted.
- **Redirects:** disabled, not followed.
- **Retries:** explicitly disabled, including reqwest's default protocol-NACK retries.
- **Proxy:** explicitly disabled; a future configurable proxy policy must be an intentional host-level setting.
- **Referer:** automatic Referer generation disabled.
- **Timeouts:** explicit finite connect and total-request deadlines.
- **Payloads:** the provider adapters bound request serialization and response reads. Error response bodies are not copied into typed errors.
- **Secrets:** bearer credentials are validated before header construction. Errors and Debug output do not include credentials.

## Usage

Construct one transport and share it between provider instances:

```rust
use std::sync::Arc;

use danai_model::{ModelCapabilities, ModelDescriptor, ModelError};
use danai_provider_openai::http::OpenAiHttpTransport;
use danai_provider_openai::responses::OpenAiResponsesProvider;

fn main() -> Result<(), ModelError> {
    let descriptor = ModelDescriptor {
        id: "gpt-6-luna".to_owned(),
        context_window_tokens: 128_000,
        max_output_tokens: 16_384,
        capabilities: ModelCapabilities {
            streaming: false,
            tool_calling: false,
            vision: false,
            json_mode: false,
        },
    };

    let transport = Arc::new(OpenAiHttpTransport::new()?);
    let _provider = OpenAiResponsesProvider::from_env(descriptor, transport)?;
    Ok(())
}
```

The provider API is synchronous. Do not call the blocking transport directly from inside an async runtime; use the runtime's blocking-work facility or adopt an async provider contract in a separate architecture change.

## Limitations

- No streaming, retries, backoff, tool execution, image/audio input, or conversation persistence.
- No live OpenAI request is made by CI; tests verify endpoint policy, credential validation, request bounds, formatting, linting, and compile-time integration.
- No certificate pinning, private CA configuration, explicit egress firewall, secret vault, or request-level cost accounting.
- The model contract does not yet expose Responses-specific reasoning-token and cached-token usage details.
- A valid API key and an enabled API project are still required for live requests.

## Verification

CI must pass locked metadata, RustSec audit, formatting, Clippy, workspace tests, sandbox integration, CLI smoke tests, and the Rust 1.85 MSRV job. Unit tests verify client construction, endpoint allowlisting, HTTPS-only policy rejection, bearer-token validation, and request-size enforcement.
