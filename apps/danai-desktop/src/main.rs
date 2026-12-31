#![forbid(unsafe_code)]

mod theme;

use dioxus::desktop::{Config, WindowBuilder};
use dioxus::prelude::*;

fn main() {
    let desktop_config =
        Config::new().with_window(WindowBuilder::new().with_title("DANAI"));

    LaunchBuilder::desktop()
        .with_cfg(desktop_config)
        .launch(App);
}

#[component]
fn App() -> Element {
    rsx! {
        style { "{theme::STYLE_SHEET}" }
        main {
            class: "app-window",
            style: theme::CSS_VARIABLES,
            aside {
                class: "sidebar",
                div {
                    class: "brand",
                    div { class: "brand-mark", "D" }
                    div {
                        class: "brand-copy",
                        strong { "DANAI" }
                        span { "ENGINEERING WORKSPACE" }
                    }
                }
                div {
                    class: "workspace-card",
                    div { class: "workspace-avatar", "R" }
                    div {
                        strong { "Local workspace" }
                        span { "Personal environment" }
                    }
                    span { class: "workspace-chevron", "⌄" }
                }
                nav {
                    p { class: "nav-caption", "WORKSPACE" }
                    div { class: "nav-item active", span { class: "nav-symbol", "◈" } "Overview" }
                    div { class: "nav-item", span { class: "nav-symbol", "▤" } "Tasks" }
                    div { class: "nav-item", span { class: "nav-symbol", "⌘" } "Repository" }
                    div { class: "nav-item", span { class: "nav-symbol", "◇" } "Approvals" }
                    div { class: "nav-item", span { class: "nav-symbol", "✓" } "Verification" }
                    div { class: "nav-item", span { class: "nav-symbol", "≡" } "Audit log" }
                }
                div {
                    class: "sidebar-footer",
                    div { class: "host-indicator" }
                    div {
                        strong { "DESKTOP HOST ONLINE" }
                        span { "Native window initialized" }
                    }
                }
            }
            section {
                class: "main-panel",
                header {
                    class: "topbar",
                    div {
                        span { "WORKSPACE" }
                        span { class: "breadcrumb-separator", "/" }
                        strong { "OVERVIEW" }
                    }
                    div {
                        class: "topbar-status",
                        span { class: "status-dot" }
                        "LOCAL PREVIEW"
                    }
                }
                div {
                    class: "page-content",
                    div {
                        class: "page-heading",
                        div {
                            p { class: "eyebrow", "SYSTEMS ENGINEERING / CONTROL CENTER" }
                            h1 { "Engineering, under control." }
                            p { class: "page-description", "A focused workspace for planning, building, and verifying software with DANAI." }
                        }
                        span { class: "edition-label", "RUST-NATIVE EDITION" }
                    }
                    section {
                        class: "hero-card",
                        div {
                            class: "hero-copy",
                            p { class: "hero-kicker", "AUTONOMOUS ENGINEERING WORKSPACE" }
                            h2 { "Build deliberately.\nVerify everything." }
                            p { "DANAI brings repository understanding, task orchestration, policy boundaries, and verification evidence into one engineering environment." }
                            div {
                                class: "hero-status",
                                span { class: "hero-status-mark", "✓" }
                                span { "NATIVE DESKTOP SHELL IS RUNNING" }
                            }
                        }
                        div {
                            class: "hero-art",
                            div { class: "orbit orbit-outer" }
                            div { class: "orbit orbit-inner" }
                            div { class: "core-mark", "D" }
                            span { class: "art-label", "RUST / SYSTEMS" }
                        }
                    }
                    section {
                        class: "metrics-grid",
                        article {
                            class: "metric-card",
                            span { class: "metric-label", "APPLICATION SOURCE" }
                            strong { "Rust" }
                            p { "UI composition, theme tokens, and application logic are authored in Rust." }
                            span { class: "metric-foot", "01  /  SOURCE" }
                        }
                        article {
                            class: "metric-card",
                            span { class: "metric-label", "NATIVE HOST" }
                            strong { "Ready" }
                            p { "Dioxus has initialized the native desktop window." }
                            span { class: "metric-foot", "02  /  DESKTOP" }
                        }
                        article {
                            class: "metric-card",
                            span { class: "metric-label", "LEPTOS BRIDGE" }
                            strong { "Next" }
                            p { "The Leptos WebAssembly bundle still needs to be loaded by this host." }
                            span { class: "metric-foot", "03  /  INTEGRATION" }
                        }
                    }
                    section {
                        class: "details-grid",
                        article {
                            class: "details-card",
                            div {
                                class: "section-heading",
                                div {
                                    p { class: "eyebrow", "FOUNDATION" }
                                    h3 { "Built around Rust" }
                                }
                                span { class: "section-tag", "CORE STACK" }
                            }
                            div { class: "foundation-row", span { class: "foundation-icon", "01" } div { strong { "Typed engineering workflows" } p { "Explicit task states and structured contracts." } } }
                            div { class: "foundation-row", span { class: "foundation-icon", "02" } div { strong { "Policy-first execution" } p { "Capability boundaries and deliberate approvals." } } }
                            div { class: "foundation-row", span { class: "foundation-icon", "03" } div { strong { "Verifiable outcomes" } p { "Checks and evidence stay traceable." } } }
                        }
                        article {
                            class: "details-card integration-card",
                            div {
                                class: "section-heading",
                                div {
                                    p { class: "eyebrow", "INTEGRATION STATUS" }
                                    h3 { "Runtime connections" }
                                }
                                span { class: "section-tag", "LOCAL" }
                            }
                            div { class: "integration-row", span { "Dioxus desktop host" } strong { class: "state-ready", "RUNNING" } }
                            div { class: "integration-row", span { "Leptos UI bundle" } strong { class: "state-pending", "PENDING" } }
                            div { class: "integration-row", span { "DANAI backend services" } strong { class: "state-muted", "NOT CONNECTED" } }
                            p { class: "integration-note", "This preview does not execute tasks or connect to backend services yet." }
                        }
                    }
                    footer {
                        class: "page-footer",
                        span { "DANAI  /  LOCAL DESKTOP PREVIEW" }
                        span { "RUST-FIRST · BUILT FOR ENGINEERING" }
                    }
                }
            }
        }
    }
}
