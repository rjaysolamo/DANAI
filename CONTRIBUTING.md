# Contributing to DANAI

Contributions should improve correctness, safety, maintainability, or developer experience without compromising existing work.

## Workflow

1. Open an issue or discussion for substantial changes.
2. Create a focused branch from the current default branch.
3. Read relevant architecture and security documentation.
4. Implement the smallest complete change.
5. Add or update tests and documentation.
6. Run applicable formatting, lint, test, and security checks; keep changes compatible with the workspace Rust 1.85 MSRV.
7. Open a pull request describing motivation, design, compatibility, verification, and risks.

Routine development should use pull requests rather than direct pushes to the default branch.

## Pull request expectations

Include the problem, expected behavior, scope, design decisions, compatibility implications, tests and commands executed, security considerations, and known limitations.

Keep pull requests focused. Avoid unrelated formatting or generated-file churn.

## Code quality

- Preserve clear module and crate responsibilities.
- Prefer explicit interfaces and predictable error handling.
- Validate untrusted input and handle partial failures.
- Add regression tests for fixed bugs.
- Document public APIs and non-obvious invariants.
- Avoid unnecessary dependencies and abstractions.

## Security-sensitive changes

Changes involving credentials, network access, repository writes, command execution, sandboxing, model tools, or data retention require explicit threat analysis and tests. Follow [SECURITY.md](SECURITY.md).

## Reporting issues

Include reproducible steps, expected and actual behavior, relevant logs with secrets removed, environment details, and a minimal reproduction. Never publish credentials, private keys, access tokens, or private repository content.
