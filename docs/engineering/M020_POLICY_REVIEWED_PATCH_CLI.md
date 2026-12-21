# M020 - Policy-reviewed patch proposal CLI

## Objective

Expose the existing model-assisted patch proposal pipeline through the CLI. The command selects a step from a validated engineering plan, builds a bounded and redacted local repository context, requests one patch from OpenAI Responses, and runs the existing unified-diff and policy review. It never applies the patch.

## Command

```text
danai patch propose
  --allow-external-provider
  --plan <PLAN_JSON>
  --step <STEP_ID>
  --repository <PATH>
  --model <MODEL_ID>
  --context-window-tokens <TOKENS>
  --model-max-output-tokens <TOKENS>
  [--max-output-tokens <TOKENS>]
  [--approve-high-risk]
  --audit-log <PATH>
```

The plan file must be valid `EngineeringPlan` JSON. The selected step must have path scopes, and the plan goal is used as the patch request goal. The plan file is bounded to 1 MiB and rejected if it is a symlink or (on Unix) a hard link. The audit log's parent directory must already exist.

## External data consent

The command checks `--allow-external-provider` before reading the plan file, opening the repository, initializing the network client, or looking up the API key. This flag is required because the command transmits the plan goal and a bounded, redacted repository context to OpenAI. Do not use it unless the repository data is authorized for external processing.

The repository scanner reads only inventoried regular files within its configured bounds, excludes sensitive paths, and redacts common credential formats. Redaction is defense in depth, not a guarantee that all proprietary or sensitive content is removed. The caller must still review the data-transfer policy before opting in.

The API key is read from `DANAI_OPENAI_API_KEY`; it is not accepted on the command line or persisted.

## Policy and patch safety

- The selected plan is validated before the step is used.
- The existing patch proposal API caps goal, context, output tokens, and diff bytes.
- The model receives no tools and cannot execute commands or access files directly.
- The unified-diff parser rejects unsupported metadata, binary changes, file creation/deletion, renames, copies, mode changes, malformed hunks, and duplicate file sections.
- Every changed path is authorized against the selected step's declared path scopes and the default policy's denied paths and action budget.
- High-risk steps require the separate `--approve-high-risk` flag.
- Patch application remains disabled by default. The output includes `"applied": false`; no file is modified.

The output JSON contains provider/model identity, token usage, the proposed patch, and the path-level review summary. The patch is untrusted until review succeeds; even a reviewed patch is only a proposal and must be inspected before a separate, future apply workflow.

## Audit behavior

The command requires an explicit `--audit-log` path. The existing append-only, hash-chained log records typed outcome metadata and byte counts without persisting the goal, repository context, API key, or raw patch.

## Verification

CI checks the command's help output and confirms that the consent gate rejects a request before attempting to read a deliberately missing plan or repository path. Workspace tests cover bounded context assembly, patch parsing, path authorization, high-risk approval, and audit behavior. No live OpenAI request is made by CI.
