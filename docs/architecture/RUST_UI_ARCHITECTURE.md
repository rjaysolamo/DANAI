# DANAI Rust UI architecture

## Product decision

DANAI's product UI is Rust-first. The former static HTML/CSS/JavaScript preview has been removed. The Leptos UI source, WASM startup hook, and theme are authored in Rust; there is no checked-in `index.html` or `.css` source file.

- **Leptos** owns UI components, view composition, state, and interaction logic.
- **Katang** supplies renderer-independent typed design primitives and animation values. DANAI's semantic palette and reusable styles live in `danai-design`; UI code must consume this design layer rather than duplicate design tokens.
- **Dioxus Desktop** owns the native desktop process, window lifecycle, platform integration, and packaged application boundary.
- **DANAI application/domain crates** remain the source of task, policy, approval, verification, and audit truth.

## Workspace layout

- `crates/danai-design`: semantic tokens and reusable style values built on Katang.
- `apps/danai-ui`: Leptos Rust UI, compiled to WebAssembly for the webview renderer.
- `apps/danai-desktop`: Dioxus Desktop native host.
- Existing `crates/*`: backend and domain capabilities.

## Rendering boundary

Leptos renders the interface inside a webview. Dioxus Desktop is the native host. The desktop integration must package and load the Leptos WASM bundle through an explicit, versioned local asset/protocol adapter; it must not duplicate the Leptos screens in Dioxus RSX. The Dioxus-generated webview document is the runtime host; the Leptos crate exposes a Rust `wasm-bindgen` startup hook and does not depend on a checked-in HTML entrypoint. The current Dioxus shell is still only a host bootstrap and does not yet embed the Leptos bundle.

Katang is not a DOM renderer or CSS compiler. The Rust design adapter translates Katang's typed values into renderer-facing style attributes; the Leptos view embeds the theme source from `src/theme.rs` rather than linking an external stylesheet. Browser rendering still uses the webview's CSS engine, but no standalone CSS source file is kept in the repository. Katang's host-driven timing contract remains owned by the UI/desktop host.

## Safety boundary

The UI is a presentation client, not an authorization engine. It may display policy decisions and collect operator intent, but the Rust application/policy layer must validate approval artifacts and enforce authorization before any side effect. Repository scanning, patch application, tool invocation, verification, and remote Git actions must never run directly from view components.

## In-product architecture view

The Leptos navigation includes an **Architecture** view. It presents the current `apps/`, `crates/`, and `docs/architecture/` structure, lists the workspace crates from the root `Cargo.toml`, and summarizes the Leptos, Dioxus Desktop, Katang, and backend responsibility boundaries. This is a checked-in workspace inventory for orientation, not a live filesystem browser; keep its crate inventory aligned with Cargo workspace membership when adding or removing crates.

## Current status

This PR establishes the Rust workspace crates, semantic design foundation, Leptos application scaffold, and Dioxus desktop host bootstrap. The Leptos UI currently uses clearly marked sample data. It does not claim live task persistence, host connectivity, policy decisions, worker results, or audit verification.

## Validation required before merge

- `cargo fmt --all -- --check`
- `cargo metadata --locked --format-version 1`
- `cargo check --locked --workspace --all-targets`
- `cargo clippy --locked --workspace --all-targets -- -D warnings`
- `cargo test --locked --workspace --all-targets`
- `cargo check --locked -p danai-ui --target wasm32-unknown-unknown`
- Package the Leptos WASM module and verify the Dioxus host can load it through the local asset adapter on supported desktop platforms.
