# M001 - Rust workspace and core infrastructure

## Scope

M001 establishes the smallest runnable Rust foundation: a four-crate workspace, stable domain identifiers and task lifecycle types, validated configuration, an application facade, a CLI, and deterministic CI quality gates.

## Crate boundaries

- danai-core: provider- and infrastructure-independent domain types.
- danai-config: TOML configuration, environment overrides, and validation.
- danai-application: startup validation and application-level status use case.
- danai: command-line interface only; business rules remain outside the binary.

The workspace intentionally does not create placeholder crates for future systems.

## Configuration precedence

1. Built-in defaults.
2. Optional TOML file supplied with --config.
3. Supported environment overrides: DANAI_LOG_LEVEL, DANAI_WORKSPACE_ROOT, and DANAI_MAX_PARALLEL_TASKS.

Invalid values fail startup with contextual errors. Secrets and provider credentials are not part of this initial configuration surface.

## Security and execution posture

This milestone does not execute repository code, invoke a model, access Git remotes, or mutate a workspace. The CLI is a local status/configuration shell only. Future tool execution must be introduced behind explicit policy and isolation boundaries.

## Verification

CI runs formatting, Clippy with warnings denied, and workspace tests. The implementation must not be described as verified until those checks have actually run.
