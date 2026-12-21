# Engineering quality standards

## 1. Expectations

Correctness, security, maintainability, and observable behavior take precedence over premature optimization or abstraction. Every change has a clear scope, expected behavior, and verification plan.

## 2. Testing strategy

Use:
- unit tests for domain rules and deterministic logic;
- contract tests for provider, storage, and worker boundaries;
- integration tests for adapter interactions with controlled fixtures;
- end-to-end tests for critical workflows;
- security tests for authorization, isolation, validation, and data handling;
- regression tests for confirmed defects.

Cover failure paths, cancellation, timeouts, malformed external data, and partial results.

## 3. CI quality gates

As implementation is added, CI should progressively enforce formatting, compilation and type checking, linting, unit and documentation tests, integration and contract tests, dependency and secret scanning, security tests, and reproducible build checks.

Do not add workflows that claim to test components that do not exist. Keep required checks deterministic and document environment-dependent tests.

## 4. Rust guidance

For Rust components, manage dependency versions deliberately, isolate and justify unsafe code, prefer explicit errors at public boundaries, avoid panics for recoverable runtime failures, document concurrency and cancellation, and run rustfmt, cargo check, clippy, and tests as applicable.

The exact toolchain and lint policy will be established with the initial Rust workspace.

## 5. Observability

Use structured events with stable task and operation identifiers. Include durations, outcomes, and bounded diagnostic context. Never emit credentials, tokens, private keys, or unredacted sensitive data.

## 6. Performance

Benchmark meaningful hot paths and measure before optimizing. Bound memory, concurrency, output size, and queue growth. Track model-call and worker-execution latency separately.

## 7. Definition of done

A change is complete when behavior and interfaces are documented, relevant tests pass, formatting and lint checks pass, security implications are reviewed, errors and cancellation are handled, observability is redacted, compatibility effects are understood, and the pull request reports checks not run and remaining risks.
