# Repository instructions for coding agents

These instructions apply to all automated and human-assisted changes in DANAI.

## Before changing code

1. Read relevant architecture and security documents.
2. Inspect existing implementation and tests; documentation is not proof of implementation.
3. Identify the smallest coherent change and affected interfaces.
4. Check repository status and preserve unrelated user work.
5. Do not overwrite, delete, or reformat unrelated files.

## Engineering rules

- Keep domain logic independent of provider SDKs, network clients, and user interfaces.
- Make side effects explicit and injectable.
- Prefer typed errors and structured results over panics or silent fallbacks.
- Validate external input at trust boundaries.
- Apply timeouts, bounded concurrency, and resource limits.
- Avoid hidden global mutable state.
- Never log credentials, tokens, private source content, or sensitive environment values.
- Do not execute repository-provided scripts or binaries without policy authorization and isolation.
- Explain new dependencies and pin or constrain them deliberately.
- Add tests for behavior, failure paths, and security boundaries.

## Change workflow

- Use focused feature branches after the initial repository foundation.
- Keep commits small and descriptive.
- Run formatting, linting, unit tests, and relevant integration tests.
- Report checks that were not run and why.
- Never claim a test passed unless its output was observed.
- Do not weaken tests, CI gates, or security policy to obtain a green build.
- Do not push directly to the default branch for routine implementation work.

## Architecture changes

Changes to crate boundaries, public interfaces, execution permissions, persistence formats, or provider contracts require an architecture note in the pull request and corresponding documentation updates.

## Completion report

Summarize files and behavior changed, design decisions, checks actually executed, limitations, remaining risks, and required operator actions.
