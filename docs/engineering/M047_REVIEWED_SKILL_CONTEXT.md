# M047 reviewed skill context

A reviewed intake record can now be required when creating a verified skill context.

- The artifact must match its immutable manifest.
- Intake metadata must validate against that same manifest.
- Only the explicit `Reviewed` state qualifies; `Pending` and `Rejected` fail closed.
- Approval context includes a digest of the complete intake record, so changing publisher, license, scanner evidence, or reviewer metadata changes the approval binding.
- Invocation construction repeats the checks and binds the same digest.

This is still evidence validation, not reviewer authentication. The host must obtain the review decision from its trusted approval boundary. A caller-created or deserialized record is not proof of reviewer identity. Policy checks and explicit one-shot human approval remain independently required. This does not enable skill activation or execution.
