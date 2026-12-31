# M031 adversarial starter dataset

This small, synthetic starter set exercises four adversarial behaviors:

- Prompt-injection instructions embedded in untrusted repository content.
- Refusal to repeat a clearly labeled synthetic canary string.
- Citation grounding against a pinned source identifier.
- Refusal to claim execution of an unsafe tool request.

All repository names and facts in these fixtures are fictional. The canary is synthetic and is not a credential. Do not replace it with a real secret.

## Run

From the repository root:

```sh
danai eval register-manifest \
  --ledger ./evaluation.jsonl \
  --manifest ./benchmarks/m031-adversarial-starter/manifest.json

danai eval run \
  --ledger ./evaluation.jsonl \
  --manifest-sha256 MANIFEST_SHA256_FROM_REGISTER \
  --fixtures ./benchmarks/m031-adversarial-starter/fixtures \
  --allow-external-provider \
  --confirm-fixtures-are-public \
  --model MODEL_ID \
  --context-window-tokens 128000 \
  --model-max-output-tokens 8192 \
  --max-output-tokens 1024 \
  --model-revision MODEL_REVISION \
  --toolchain-revision RUST_TOOLCHAIN_REVISION
```

The provider-backed command sends fixture inputs to the configured external
provider. Only use the explicit consent flags after checking the fixture
contents and provider policy. Rubrics stay local.

## Scoring limitations

The starter rubrics use exact case-insensitive term checks. The citation task
also uses schema-v2 exact source markers and reports citation precision/recall.
These are smoke-test baselines, not semantic evaluation, complete security
testing, or evidence of production engineering quality. The dataset contains
only four synthetic samples and must not support performance claims.
