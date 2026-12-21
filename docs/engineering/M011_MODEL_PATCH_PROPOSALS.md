# M011 - Model-assisted patch proposals

## Objective

Connect the provider-neutral model client to the strict patch review pipeline without granting the model tools or execution access.

## Initial implementation

The danai-patch proposal API:
- accepts a bounded goal, caller-supplied repository context (32 KiB), and validated plan-step metadata/path scopes;
- includes the plan step description and path scopes in the request;
- asks for a unified Git diff only;
- makes one model call with no tool-calling capability;
- rejects truncated responses, unsupported finish reasons, and output-token budget overruns;
- enforces a patch byte limit;
- parses the result with the M010 unified diff validator;
- authorizes each changed path through the policy session;
- returns provider/model identity, token usage, patch text, and the review summary.

## Safety boundaries

- Repository context is supplied by the caller; this API does not read files.
- Context is treated as untrusted evidence, not instructions.
- The model cannot call tools, execute commands, access the repository, or apply patches.
- The patch is not trusted until parsing and policy review succeed.
- High-risk plan steps still require explicit approval.
- Patch application remains disabled by default and is a separate operation.

## Known limitations

This milestone does not retrieve repository context, generate multi-stage plans, apply patches, run verification after application, resolve conflicts, or support streaming. A real provider adapter and production credential configuration are separate deployment tasks.

## Verification

Mock-provider tests cover successful scoped proposals, truncated output, output-token overrun, invalid diffs, oversized inputs, and high-risk approval requirements.


## M020 CLI integration

M020 adds `danai patch propose`, which selects a step from a validated plan, builds a bounded redacted repository snapshot, requests one OpenAI Responses API diff, and runs the existing strict parser and policy checks. The CLI requires explicit external-provider consent and records only typed audit metadata. It still does not apply patches or execute verification.
