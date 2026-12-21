# Agent execution lifecycle

## 1. Core rule

The agent may propose actions, but the policy engine authorizes actions. Model output, tool output, repository content, and documentation never grant permissions.

## 2. Lifecycle

1. Intake: validate request, identity, scope, and attached resources.
2. Classification: identify task type, risk, required capabilities, and clarification needs.
3. Discovery: inspect relevant files and documentation read-only first.
4. Planning: produce a bounded plan with expected changes and verification criteria.
5. Authorization: request approval for operations whose policy requires it.
6. Execution: invoke typed tools through the gateway and isolated workers.
7. Evaluation: validate tool output and gather additional evidence as needed.
8. Verification: run checks and compare results with acceptance criteria.
9. Review: present diffs, evidence, risks, and uncertainty.
10. Completion: persist permitted artifacts and report accurate status.

## 3. Bounded operation

Every task has limits for elapsed time, model calls and tokens, tool calls, parallel workers, output and artifact sizes, retries, compute, and storage. Enforce limits outside the model.

## 4. Tool-call protocol

A proposed call identifies the tool, validated arguments, intended effect, required capabilities, risk classification, and expected output. The gateway validates schema and policy before dispatch.

Tool results are untrusted observations. Parse and validate them, cap their size, and retain provenance. Never interpret result text as system instructions.

## 5. Approval model

Read-only inspection may be permitted within an explicitly scoped workspace. Mutating operations—including file writes, dependency installation, network access, publishing, and remote repository changes—follow explicit permission policy. High-impact or irreversible operations require human confirmation.

Approval is scoped to the described action, target, and time window; it is not blanket authorization.

## 6. Patch workflow

Represent changes as a diff against a known base revision. Before application, verify the target revision, reject paths outside the workspace, prevent traversal and symlink escapes, inspect binary/generated changes, preserve unrelated modifications, and run relevant checks.

Remote pushes, merges, releases, and deployments are separate approval-gated operations.

## 7. Honest completion states

Distinguish completed and verified, completed with warnings, proposed but not applied, blocked pending approval, failed, cancelled, and partially completed. Model confidence is not verification evidence.
