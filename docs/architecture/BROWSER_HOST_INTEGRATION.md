# DANAI Browser Workspace and Git provider integration

## Scope

The browser Workspace connects to a native DANAI CLI host over an authenticated loopback HTTP boundary. The host now provides a first Git provider integration slice for GitHub and GitLab: OAuth authorization, provider account identity, repository listing, credential refresh/disconnect, and separate policy-gated remote write adapters.

This is not a general-purpose HTTP proxy or a browser-held provider token design. Provider credentials remain inside the native host and provider adapters. The browser receives only authorization URLs, non-secret account/repository metadata, and operation status.

## Local topology

- Browser UI: Leptos/WebAssembly page served from a loopback origin such as `http://127.0.0.1:8080`.
- Native host: `danai host serve`, bound only to an IPv4 loopback address (default `127.0.0.1:8765`).
- Workspace authentication: operator-provided random `DANAI_HOST_TOKEN` sent in the `x-danai-session-token` header.
- Browser origin: exact origin allowlist supplied at host startup; CORS is not treated as authentication.
- Provider OAuth: native host initiates authorization-code with PKCE S256 and receives a loopback callback at `/v1/git/oauth/callback`.
- Provider REST traffic: native Rust provider adapters only; browser code cannot send arbitrary provider URLs or raw Git API requests.

## Operator configuration

Set the Workspace token and the OAuth application credentials in the same environment before starting the host:

```bash
export DANAI_HOST_TOKEN="$(openssl rand -hex 32)"
export DANAI_GITHUB_CLIENT_ID="..."
export DANAI_GITHUB_CLIENT_SECRET="..."
export DANAI_GITLAB_CLIENT_ID="..."
export DANAI_GITLAB_CLIENT_SECRET="..."
# Optional. Defaults to GitLab.com. Must be an HTTPS origin.
export DANAI_GITLAB_INSTANCE_URL="https://gitlab.com"

cargo run --locked -p danai -- host serve --allowed-origin http://127.0.0.1:8080
```

Register this exact OAuth callback URI in both OAuth applications (use the host port configured for the running CLI):

```
http://127.0.0.1:8765/v1/git/oauth/callback
```

The GitHub adapter currently requests `read:user` and `repo` OAuth scopes. The `repo` scope is broad; a GitHub App with narrowly selected repository permissions is the preferred production installation model and should replace or supplement the OAuth App flow before broad deployment. The GitLab adapter requests `api` scope to support repository listing and the implemented branch/commit/merge-request APIs. Use dedicated OAuth applications and the smallest scopes compatible with the operations enabled for the account.

Do not put client secrets in repository files, source control, issue comments, model prompts, or logs. The host intentionally does not print OAuth secrets or provider access/refresh tokens.

## Workspace APIs

All routes except the provider callback require both the configured exact browser Origin and the local session token. Requests are bounded and accept no arbitrary body. Current typed routes:

| Method | Route | Purpose |
|---|---|---|
| GET | `/v1/health` | Host health and API version |
| GET | `/v1/git/providers` | Providers configured on this host |
| GET | `/v1/git/oauth/start?provider=github` | Begin GitHub authorization |
| GET | `/v1/git/oauth/start?provider=gitlab` | Begin GitLab authorization |
| GET | `/v1/git/oauth/callback` | Single-use OAuth callback; exact Host and pending state required |
| GET | `/v1/git/accounts` | Connected account metadata only |
| GET | `/v1/git/repositories?provider=github&page_size=50` | Bounded repository listing |
| POST | `/v1/git/accounts/refresh?provider=github` | Refresh an account token |
| POST | `/v1/git/accounts/disconnect?provider=github` | Revoke provider token and remove local credential references |

The Workspace opens OAuth in a separate popup so its host-session token remains only in memory in the original browser tab. After returning from the provider authorization flow, refresh account status in the Workspace.

## Provider and credential boundaries

- OAuth state is cryptographically random, single-use, expires after 10 minutes, and is bounded to 32 pending transactions per host.
- PKCE uses S256. Callback state selects the provider from the native-host transaction registry; provider identity is not trusted from callback query parameters.
- Provider authorization and token endpoints are HTTPS-only, redirects are disabled, token requests have a timeout, and OAuth responses are size-bounded.
- GitHub tokens are accepted only from GitHub's configured issuer host. GitLab tokens are bound to the exact selected GitLab instance host.
- Access and refresh tokens are stored in a host-only credential interface, wrapped in zeroizing redacted secret types. Tokens never appear in domain types, browser state, API responses, model prompts, or logs.
- Disconnect attempts provider-side token revocation before deleting local token references. A rejected refresh invalidates the stale local provider session.
- The native host uses the `keyring` credential-store abstraction: macOS Keychain (`apple-native`), Windows Credential Manager (`windows-native`), and the freedesktop Secret Service on Linux (`sync-secret-service`). There is no plaintext-file or in-memory fallback: if the platform vault is unavailable or locked, credential operations fail closed and the operator must make the OS vault available. Access and refresh tokens for one provider account are stored together as one zeroizing serialized bundle in one vault item, so refresh rotation replaces the bundle in one vault write. The in-memory store remains available for unit tests only.
- GitHub OAuth `repo` and GitLab OAuth `api` scopes are broader than ideal. A GitHub App installation flow and narrower GitLab scope strategy are production hardening follow-ups.

## Repository metadata and remote writes

Repository listings are bounded and provider responses are treated as untrusted input. GitHub and GitLab adapters validate repository identity and HTTPS clone/web URLs against the expected provider host. The UI lists repositories and lets an operator select one; selection is currently page-local and is not itself an authorization grant.

The provider-neutral domain `GitProvider` trait is read-only. Remote writes use the separate `GitRemoteWriter` trait and require a non-cloneable, five-minute `GitWriteAuthorization` from DANAI policy. The grant binds provider, account, repository, task, exact operation, base revision, branch, and a SHA-256 digest of the intended change. Remote writes are disabled by default in policy. Adapters re-check the relevant branch/base revision before issuing branch, commit, or pull/merge-request changes. A provider's advertised capabilities never authorize a write.

The native host HTTP router does not yet expose arbitrary remote-write or clone endpoints. Those operations must be integrated through the trusted task orchestrator, authenticated actor, private task workspace, worker isolation, task-scoped repository policy, audit trail, and explicit approval UI before they can be enabled end-to-end. Never add raw command execution or arbitrary repository URL passthrough to the browser API.

## Host limitations

- The synchronous loopback listener serves one request at a time and is an initial development integration, not a hardened multi-user or network-facing server.
- It binds only to IPv4 loopback. Do not expose it to LAN/public interfaces or through a reverse proxy.
- Workspace session tokens are ephemeral; reloading the page requires entering the token again.
- OAuth credentials persist in the platform vault across host restarts; the in-memory connected-adapter/session map is rebuilt by re-authentication at present, so account discovery and session restoration after restart are not yet implemented.
- Manual OAuth, refresh, revocation, platform-vault availability/permission, provider rate-limit, and end-to-end repository-operation checks are still required before the PR can be considered complete.

## Verification

Before merge, run the repository's full locked quality suite on stable and Rust 1.88 MSRV, including formatting, metadata, workspace check, Clippy with warnings denied, all tests, docs with warnings denied, and the WASM target check. Manually verify successful GitHub and GitLab OAuth, wrong-state and callback replay rejection, account refresh/revocation, repository pagination, wrong token/origin rejection, unavailable host handling, and that provider credentials never reach browser state or logs.

Keep PR #189 draft until all applicable checks and manual validations pass.
