# Browser Workspace local host integration

## Scope of this slice

The Leptos browser Workspace can perform an authenticated health handshake with a native DANAI CLI host. This is connectivity only. It does not connect chat, task persistence, repository access, policy decisions, approvals, workers, audit storage, or execution.

## Local topology

- Browser UI: existing local Leptos/WebAssembly page, served from a loopback origin such as `http://127.0.0.1:8080`.
- Native host: `danai host serve`, bound only to a loopback IP and a dedicated port (default `127.0.0.1:8765`).
- Protocol: HTTP/1.1, versioned `GET /v1/health`, JSON response.
- Authentication: operator-provided random session token in the `x-danai-session-token` header.
- Browser origin: exact-match allowlist supplied at host startup. CORS is not treated as authentication; the session token is also required.

The host rejects non-loopback bind addresses, non-loopback browser origins, unexpected Host/Origin headers, unsupported methods and paths, malformed/duplicate headers, oversized headers, request bodies, and invalid tokens. It applies read/write timeouts and does not log token values. The browser client only accepts a localhost/127.0.0.1 endpoint and keeps the token in page memory; it is not persisted in local storage.

## Start the host

Generate a fresh local token and start the host with the exact origin used in the browser address bar:

```bash
export DANAI_HOST_TOKEN="$(openssl rand -hex 32)"
cargo run --locked -p danai -- host serve --allowed-origin http://127.0.0.1:8080
```

If the browser page is opened as `http://localhost:8080`, use that exact origin instead:

```bash
cargo run --locked -p danai -- host serve --allowed-origin http://localhost:8080
```

Keep the token in the same terminal environment and paste it into the Workspace's Session token field. Do not paste it into chat, source files, issue comments, or logs. The host does not print the token.

The host binds to `127.0.0.1:8765`. Enter `http://127.0.0.1:8765` in the Workspace endpoint field. A successful connection confirms only that the authenticated local host health endpoint is reachable.

## Security and lifecycle limitations

- This endpoint is intentionally health-only. It must not be extended with model or repository operations without versioned request/response contracts, task identity and scope binding, policy authorization, explicit external-processing consent, request/response limits, cancellation, audit handling, and adversarial tests.
- The current host is a small synchronous loopback listener. It handles one connection at a time and is an initial development integration, not a hardened multi-user or network-facing server.
- HTTP is acceptable only for the loopback development boundary described here. Do not bind to LAN/public interfaces or proxy this endpoint externally.
- The browser session token is ephemeral. Reloading the page requires entering it again.
- No automatic host discovery, token provisioning, token rotation, or shutdown endpoint is provided in this slice.

## Validation

Before merging, run the repository's required locked Rust quality suite and the WASM target check. Also manually verify successful handshake, wrong-token rejection, wrong-origin rejection, host-unavailable handling, and browser preflight behavior.
