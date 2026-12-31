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

Repository URL attachment validates and pins URL metadata in the current in-memory session; it does not clone, fetch, scan, or read remote source. The chat can invoke the existing OpenAI Responses provider when the user explicitly enables the in-app external-processing control. Only chat messages are sent; repository source is not attached. The API key is read from DANAI_OPENAI_API_KEY and is never collected in the UI or persisted by this desktop shell. Provider calls run on a worker thread, use the existing bounded HTTPS transport, and retain a limited conversation history. Model tool calling is disabled. GitHub and GitLab connection controls are setup affordances only; OAuth authorization, callback handling, account identity, token storage, provider API adapters, and remote repository operations are not implemented. Do not display a provider or repository as connected until the backend has completed and verified that operation.

## Safety boundary

The UI is a presentation client, not an authorization engine. It may display policy decisions and collect operator intent, but the Rust application/policy layer must validate approval artifacts and enforce authorization before any side effect. Repository scanning, patch application, tool invocation, verification, OAuth token handling, and remote Git actions must never run directly from view components.

## In-product architecture view

The Leptos navigation includes an Architecture view. It presents the current apps/, crates/, and docs/architecture/ structure and summarizes the Leptos, Dioxus Desktop, Katang, and backend responsibility boundaries. Keep its workspace inventory aligned with Cargo workspace membership when adding or removing crates.

## Current status

The project has a Rust-native Leptos UI scaffold and an interactive Dioxus desktop workspace shell. The native shell supports local navigation, GitHub/GitLab URL validation, repository context pinned in the current in-memory session, and OpenAI chat when external processing is explicitly enabled and DANAI_OPENAI_API_KEY is configured. It does not claim live OAuth authorization, remote repository access, tool execution, task execution, policy decisions, worker results, or audit verification. The Leptos WebAssembly bundle is not yet loaded by the Dioxus host.

## Validation required before merge

- cargo fmt --all -- --check
- cargo metadata --locked --format-version 1
- cargo check --locked --workspace --all-targets
- cargo clippy --locked --workspace --all-targets -- -D warnings
- cargo test --locked --workspace --all-targets
- cargo check --locked -p danai-ui --target wasm32-unknown-unknown
- Package the Leptos WASM module and verify the Dioxus host can load it through the local asset adapter on supported desktop platforms.
