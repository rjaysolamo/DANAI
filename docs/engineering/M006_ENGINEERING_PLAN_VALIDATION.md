# M006 - Engineering plan validation

## Objective

Define a bounded, reviewable plan format before adding autonomous task generation or execution.

## Initial implementation

The danai-planner crate defines goals, steps, dependencies, path scopes, risk levels, and a typed verification checklist. It provides:
- structural validation and unique step identifiers;
- dependency existence and cycle detection;
- deterministic topological ordering;
- ready-step selection from an explicit completed-step set, capped by max_parallel_steps;
- repository-relative path-scope validation;
- a fixed verification enum for Cargo formatting, checking, Clippy, and tests.

## Safety boundaries

- Plans are data only; this crate does not execute commands or modify files.
- Arbitrary shell commands are not accepted as verification steps.
- Empty path scopes represent read-only steps.
- Path scopes reject absolute paths, parent traversal, Windows separators, and drive prefixes.
- A valid plan does not grant execution permissions. Policy and worker isolation remain separate milestones.

## Known limitations

This is a plan schema and validator, not an LLM planner. It does not infer file scopes, generate tasks from repository evidence, estimate cost, schedule workers, or execute steps. Path scopes are declarative and still require enforcement by a future runtime.

## Verification

Tests cover DAG ordering, ready-step selection, missing dependencies, cycles, invalid paths, malformed step identifiers, verification requirements, and unknown completion state.
