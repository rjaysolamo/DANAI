# M007 - Bounded planning runtime

## Objective

Connect the provider-neutral model boundary to validated engineering plans without granting the model execution capabilities.

## Initial implementation

The danai-runtime crate:
- accepts a bounded user goal;
- makes exactly one model call with a fixed system/developer instruction set;
- requests JSON only and parses the response into EngineeringPlan;
- rejects truncated model output;
- runs the planner's full structural, path-scope, and dependency validation;
- returns the validated plan with provider/model identity and token usage.

## Safety boundaries

- No repository files are read.
- No tools, shell commands, network access, or patch application are exposed to the model.
- Model output is untrusted until strict JSON parsing and plan validation succeed.
- Output token limits are requested and checked against provider-reported usage.
- There are no automatic retries or recursive agent loops.
- A valid plan does not grant execution permissions.

## Known limitations

This is a single-call plan proposal runtime, not a full autonomous agent loop. It does not gather repository context, perform multi-step reasoning, call tools, stream output, recover from provider errors, or execute plans. Those capabilities require explicit policy, worker isolation, and audit layers.

## Verification

Tests cover valid plan proposals, malformed JSON, invalid plans, truncated responses, goal bounds, runtime configuration, and model output limits.

## CLI integration

Validate a plan JSON document from standard input:

```bash
cat plan.json | cargo run -p danai -- plan validate
```

The CLI enforces a bounded input size, parses the strict plan schema, validates dependency and path-scope rules, and prints deterministic topological order. It does not execute the plan.
