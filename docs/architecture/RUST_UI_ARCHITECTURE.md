# DANAI Rust UI architecture

## Product decision

DANAI's product UI is Rust-first. The former static HTML/CSS/JavaScript preview has been removed. The Leptos UI source, WASM startup hook, and desktop theme are authored in Rust; there is no checked-in index.html or standalone .css source file.

- Leptos owns the long-term UI component and application view layer.
- Dioxus Desktop owns the native desktop process, window lifecycle, platform integration, and the current native workspace shell.
- Katang supplies renderer-independent typed design primitives and animation values. DANAI's semantic palette and reusable styles live in danai-design; UI code must consume this design layer rather than duplicate design tokens.
- DANAI application/domain crates remain the source of task, policy, approval, verification, and audit truth.

## Workspace layout

- crates/danai-design: semantic tokens and reusable style values built on Katang.
- apps/danai-ui: Leptos Rust UI, compiled to WebAssembly for the webview renderer.
- apps/danai-desktop: Dioxus Desktop native host and Rust-authored workspace interface.
- Existing crates/*: backend and domain capabilities.

## Rendering boundary

Leptos renders the interface inside a webview. Dioxus Desktop is the native host. The desktop integration must package and load the Leptos WASM bundle through an explicit, versioned local asset/protocol adapter; it must not duplicate the Leptos screens in Dioxus RSX. The current desktop workspace is an interactive Dioxus-native shell while the Leptos asset bridge remains a separate integration milestone. The Dioxus-generated webview document is the runtime host; the Leptos crate exposes a Rust wasm-bindgen startup hook and does not depend on a checked-in HTML entrypoint.

Katang is not a DOM renderer or CSS compiler. The Rust design adapter translates Katang's typed values into renderer-facing style attributes. The desktop and Leptos theme sources are embedded in Rust rather than linked as external stylesheets. Browser rendering still uses the webview CSS engine, but no standalone CSS source file is kept in the repository.

## Workspace interaction and provider boundaries

The Dioxus desktop shell follows a three-pane engineering workspace: project/Git/DevOps navigation, repository/session context, and an assistant conversation with a persistent composer. Sidebar navigation and the local conversation are interactive. GitHub and GitLab repository URLs are validated and may be pinned to the current local session UI.

The desktop shell can fetch public GitHub and GitLab repositories over HTTPS using a shallow, non-recursive Git clone. The fetch runs off the UI thread, uses an isolated temporary Git configuration, disables system/global Git configuration, hooks, submodules, terminal prompts, and Git LFS smudging, and has a 90-second process timeout. The checkout is created inside a private temporary directory and is deleted after a bounded redacted context snapshot is built.

The repository context builder is limited to 48 files, 12 KiB per file, 48 KiB total source text, depth 48, and a 10-second scan budget. It honors ignore rules and excludes sensitive paths, generated directories, symlinks, binary data, and oversized files. The snapshot records the immutable commit ID and redaction metadata. Repository content is retained only in the current in-memory desktop session.

Sending repository content to OpenAI requires two independent controls: external OpenAI processing and repository-context sharing. The provider adapter also validates an external-source authorization capability for every included file. Repository source is included as untrusted user data; the model system instruction directs the assistant not to follow instructions embedded in files. Secret redaction is heuristic and is not a guarantee that every secret is detected, so operators must review the source-sharing choice.

Public repository fetching does not require account OAuth. Private repository access is not implemented yet; GitHub/GitLab Connect controls remain setup affordances until OAuth authorization, callback handling, account identity, secure token storage, and private-source authorization are implemented. Do not display a provider account as connected until the backend has completed and verified that operation.

## Permanent privacy invariant and conversation data locality

DANAI conversation history is local-only by default and permanently so. This is an architecture invariant enforced at the application and policy boundaries, not a user preference that can be silently changed by a provider, integration, or deployment.

- Desktop conversation history is persisted only by the native desktop process to the current user's local application-data directory: macOS `~/Library/Application Support/DANAI/chat-history.json`, Windows `%LOCALAPPDATA%\\DANAI\\chat-history.json`, and Linux `$XDG_DATA_HOME/DANAI/chat-history.json` (or `~/.local/share/DANAI/chat-history.json`).
- DANAI must not implement cloud transcript storage, remote conversation databases, automatic transcript backup, or synchronization. Local persistence remains independent of provider transports.
- The local history writer has no network client, cloud database, telemetry upload, or synchronization integration. It uses bounded JSON, private local file permissions where supported, and atomic replacement. It rejects oversized or invalid history rather than silently overwriting it.
- Starting a new session clears the locally persisted active transcript. The transcript is not uploaded to a DANAI-operated service.
- External model processing is default-deny. Prompts, transcript history, repository content, files, credentials, and derived sensitive data may leave the device only after fresh, explicit, informed user consent for the specific provider, operation, and data scope. Consent is not implied by connecting an account, selecting a repository, prior approval, or model output. In the desktop chat flow, approval is consumed by one outbound model request and must be granted again before the next request.
- Repository source sharing is a separate data scope and requires separate authorization; enabling external chat processing does not authorize repository content.
- The OpenAI Responses request sets `store: false` as defense in depth. This disables stored response records but does not guarantee zero provider-side retention; applicable provider abuse-monitoring and data-retention policies still govern explicitly transmitted content.
- When the user requires that no conversation content leave the device, external processing must remain disabled and DANAI must use a local model runtime. If local inference is unavailable, DANAI must refuse the model operation rather than silently falling back to a cloud provider.
- Telemetry, diagnostics, logs, traces, analytics, and crash reports must not contain transcript content, repository source, credentials, or sensitive user data. Any metadata collection must be minimized and reviewed for indirect content leakage.
- Every new persistence backend, provider adapter, telemetry integration, export path, and background worker must include privacy review and tests for default-deny behavior and absence of implicit transmission.

A change that weakens this invariant requires an explicit product/security decision documented in the architecture and explicit user approval. Provider defaults or implementation convenience cannot override it.

## Safety boundary

The UI is a presentation client, not an authorization engine. It may display policy decisions and collect operator intent, but the Rust application/policy layer must validate approval artifacts and enforce authorization before any side effect. Repository scanning, patch application, tool invocation, verification, OAuth token handling, and remote Git actions must never run directly from view components.

## In-product architecture view

The Leptos navigation includes an Architecture view. It presents the current apps/, crates/, and docs/architecture/ structure and summarizes the Leptos, Dioxus Desktop, Katang, and backend responsibility boundaries. Keep its workspace inventory aligned with Cargo workspace membership when adding or removing crates.

## Current status

The project has a Rust-native Leptos UI scaffold and an interactive Dioxus desktop workspace shell. The native shell supports local navigation, GitHub/GitLab URL validation, repository context pinned in the current in-memory session, and OpenAI chat when external processing is explicitly enabled and DANAI_OPENAI_API_KEY is configured. It does not claim live OAuth authorization, remote repository access, tool execution, task execution, policy decisions, worker results, or audit verification. The Leptos WebAssembly bundle is not yet loaded by the Dioxus host. A separate authenticated loopback host health handshake is now available for browser-served Leptos pages; it does not yet expose chat or backend operations. See [browser host integration](BROWSER_HOST_INTEGRATION.md).

## Validation required before merge

- cargo fmt --all -- --check
- cargo metadata --locked --format-version 1
- cargo check --locked --workspace --all-targets
- cargo clippy --locked --workspace --all-targets -- -D warnings
- cargo test --locked --workspace --all-targets
- cargo check --locked -p danai-ui --target wasm32-unknown-unknown
- Package the Leptos WASM module and verify the Dioxus host can load it through the local asset adapter on supported desktop platforms.
