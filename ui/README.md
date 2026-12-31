# DANAI UI — product surface foundation

This directory contains the initial desktop-first UI shell for DANAI. The UI is intentionally separated from the Rust workspace and does not claim to execute repository operations itself.

## Product principles

- Show the real state of the engineering workflow: repository context, plan, approvals, execution, verification, review, and audit.
- Treat model output as proposals, never as authorization.
- Make side effects visible and approval-bound.
- Distinguish implemented capability from planned or unavailable integration.
- Keep the interface usable without a live backend by using clearly marked local demo data.

## Integration boundary

The current repository is a Rust CLI/workspace. No HTTP application API is exposed by the current root workspace. The frontend therefore uses a typed `DanaiApi` interface and a demo adapter. A future host/API adapter can implement that interface without coupling UI components to Rust internals.

## Run locally

Serve this directory with any static file server, for example:

```bash
python3 -m http.server 4173 --directory ui
```

Then open http://localhost:4173.

## Current screens

- Overview: operational snapshot, active task, pipeline stages, recent activity.
- Tasks: task lifecycle and status.
- Repository: read-only inventory/context entry point.
- Approvals: review of pending consequential actions.
- Verification: typed checks and evidence.
- Audit: tamper-evident event trail presentation.

All demo records are illustrative and must not be confused with live repository or execution state.
