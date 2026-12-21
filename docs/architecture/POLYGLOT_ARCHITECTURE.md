# Polyglot architecture

## 1. Objective

DANAI should reason about and verify software across languages without turning its core into a collection of language-specific implementations.

Rust is the preferred systems foundation. Other languages are supported through toolchain adapters and isolated workers where needed.

## 2. Separation of concerns

- Core orchestration owns task lifecycle and policy.
- Language adapters identify project conventions and describe available checks.
- Workers invoke toolchains in controlled environments.
- Results return through a language-neutral evidence schema.

A language adapter cannot grant itself execution permissions.

## 3. Language capability contract

A language capability describes language and ecosystem identifiers, project detection rules, supported formatting/lint/build/test commands, toolchain versions, environment variable names (never values), network requirements, expected artifacts, resource limits, and detection evidence.

Commands are suggestions until validated by policy and approved execution configuration. Never execute arbitrary commands copied from repository files without inspection and authorization.

## 4. Worker interface

Worker requests include protocol version, task identifier, workspace reference, operation identifier, bounded arguments, deadline, and granted capabilities.

Responses include protocol version, operation identifier, status, exit code where applicable, bounded output references, artifact references, resource usage, and structured diagnostics.

Workers receive no unrestricted host filesystem, network, process, or credential access.

## 5. Initial language support

Add languages incrementally using real fixtures and reproducible toolchains. Rust, TypeScript/JavaScript, and Python are reasonable initial candidates, but support is incomplete until detection, execution, failure handling, and regression tests exist.

## 6. Cross-language safety

Treat manifests, scripts, build hooks, compiler plugins, and test code as untrusted. Use disposable workspaces and non-privileged identities. Deny network access by default. Mount only necessary files. Enforce CPU, memory, disk, process, and wall-clock limits. Redact logs and cap output. Destroy or reset workers after tasks. Preserve toolchain versions and execution metadata.
