# M005 - Model provider contracts

## Objective

Define a provider-neutral boundary so orchestration code does not depend on a vendor SDK, network transport, or credential format.

## Initial implementation

The danai-model crate defines:
- typed messages and roles;
- model request validation for model identity, message count and size, user-message presence, output limits, and finite temperature;
- provider descriptors and capability flags;
- typed responses, usage, and finish reasons;
- structured provider error kinds and retryability;
- a ModelProvider trait and ModelClient boundary that validates provider responses;
- a deterministic local StubProvider for tests and development wiring.

## Security boundaries

- No provider SDK or HTTP client is included.
- No API key, credential, or endpoint is stored in model request types.
- Provider adapters must redact secrets and sensitive response data before returning errors.
- The model crate has no repository filesystem access and cannot execute tools.
- The stub provider performs no network access and is not a simulation of model quality.

## Known limitations

The initial provider contract is synchronous. Streaming, tool calling, vision, structured output enforcement, retries, rate-limit scheduling, context-window tokenization, and real provider adapters are not implemented. Capability flags describe support; they do not enable those features by themselves.

## Verification

Tests cover deterministic stub responses, request bounds, unsupported model/output limits, invalid temperatures, provider response validation, and malformed provider output. CI must pass formatting, Clippy, and all workspace tests before merge.
