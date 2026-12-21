# M019 - OpenAI plan proposal CLI

## Objective

Expose the existing bounded `AgentRuntime` through the CLI using the OpenAI Responses API adapter and the concrete M018 HTTPS transport.

## Command

```text
danai plan propose
  --allow-external-provider
  --model <MODEL_ID>
  --context-window-tokens <TOKENS>
  --model-max-output-tokens <TOKENS>
  [--max-output-tokens <TOKENS>]
  --audit-log <PATH>
  [--max-goal-bytes <BYTES>]
```

The goal is read from standard input. The audit log's parent directory must exist before the command is run (for example, create `.danai` with `mkdir -p .danai`). The command requires `DANAI_OPENAI_API_KEY` in the environment. Model identity and token limits are explicit CLI inputs because those values vary by selected model and must not be guessed by DANAI.

## External data consent

The command checks `--allow-external-provider` before reading standard input, initializing the network client, or looking up the API key. This is an explicit per-invocation consent gate for transmitting the supplied goal to OpenAI. The command does not scan a repository, attach local files, or collect source code automatically. If the caller places private source material in the goal input, that text is sent to the provider and must be covered by the caller's applicable authorization and data policy.

The API key is read from the process environment and is never printed or written to the audit log. Do not put the key in command-line arguments, config files, or shell history.

## Bounded behavior

- Reads at most the configured goal byte limit plus one byte to detect overflow.
- Enforces the runtime's 4 KiB maximum goal size.
- Requires nonzero model context/output capacities and ensures requested output tokens do not exceed the declared model capacity.
- Makes exactly one non-streaming Responses API request.
- Rejects truncated, malformed, or structurally invalid plans.
- Prints a JSON envelope containing provider, model, token usage, and the validated plan.
- Does not execute plan steps, invoke tools, modify files, or grant permissions.

## Audit behavior

An explicit `--audit-log` path is required. Its parent directory must already exist. The existing append-only, hash-chained audit log records plan success/failure, byte counts, and elapsed time. It does not record the goal text, API key, provider response body, or raw prompt. The log is synced on append and can be verified with `danai audit verify <PATH>`.

## Verification

CI checks the CLI command's help surface without making an external request or requiring an API key. Workspace tests continue to validate the provider, runtime, plan schema, and audit log independently. A live API call is intentionally not part of CI.
