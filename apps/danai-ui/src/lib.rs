#![forbid(unsafe_code)]

mod host_client;
mod theme;

use leptos::prelude::*;

/// WASM entrypoint. The native Dioxus host owns the containing webview document.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn mount() {
    leptos::mount::mount_to_body(App);
}

/// Root Leptos application. UI composition and interactions are authored in Rust.
#[component]
pub fn App() -> impl IntoView {
    let (active_view, set_active_view) = signal("Overview");
    let (host_endpoint, set_host_endpoint) = signal("http://127.0.0.1:8765".to_owned());
    let (host_token, set_host_token) = signal(String::new());
    let (host_status, set_host_status) = signal("Disconnected".to_owned());
    let (task_filter, set_task_filter) = signal("All tasks");
    let (show_intake, set_show_intake) = signal(false);
    let nav_items = [
        "Overview",
        "Tasks",
        "Repository",
        "Approvals",
        "Verification",
        "Audit log",
        "Architecture",
    ];

    // Keep this inventory aligned with the Cargo workspace members.
    let crate_items = [
        ("danai-core", "Core domain types and shared contracts"),
        (
            "danai-application",
            "Application use cases and orchestration",
        ),
        ("danai-runtime", "Agent and task execution runtime"),
        ("danai-policy", "Policy decisions and capability boundaries"),
        ("danai-workspace", "Isolated engineering workspaces"),
        ("danai-design", "Katang-backed design primitives"),
        ("danai-evaluation-runner", "Evaluation execution"),
        ("danai-evaluation-store", "Evaluation result persistence"),
        ("danai-task-store", "Task persistence"),
        ("danai-memory-store", "Memory persistence"),
        ("danai-config", "Configuration loading and validation"),
        ("danai-cli", "Command-line interface"),
        ("danai-repository", "Repository access and inspection"),
        ("danai-language", "Language support and code intelligence"),
        ("danai-docs", "Documentation processing"),
        ("danai-model", "Model abstractions"),
        ("danai-planner", "Task planning"),
        ("danai-worker", "Worker execution"),
        ("danai-patch", "Patch lifecycle and application"),
        ("danai-audit", "Audit records and evidence"),
        ("danai-context", "Task context assembly"),
        ("danai-provider-openai", "OpenAI model provider"),
    ];

    view! {
        <style>{theme::STYLE_SHEET}</style>
        <main class="danai-shell" style=danai_design::css_variables()>
            <aside class="sidebar">
                <div class="brand"><span class="brand-mark">"D"</span><span>"DANAI"</span></div>
                <div class="workspace-switch"><span class="workspace-glyph">"D"</span><div><strong>"Personal workspace"</strong><small>"Local environment"</small></div></div>
                <p class="nav-caption">"WORKSPACE"</p>
                <nav aria-label="Workspace navigation">
                    {nav_items.into_iter().map(|item| {
                        view! {
                            <button
                                class=move || if active_view.get() == item { "nav-item active" } else { "nav-item" }
                                on:click=move |_| set_active_view.set(item)
                            >
                                <span class="nav-indicator">"•"</span>{item}
                            </button>
                        }
                    }).collect_view()}
                </nav>
                <div class="sidebar-bottom">
                    <div class="host-state"><span class="state-dot"></span><strong>{move || if host_status.get().starts_with("Connected") { "HOST CONNECTED" } else { "HOST DISCONNECTED" }}</strong><small>{move || host_status.get()}</small></div>
                    <div class="operator"><span class="operator-avatar">"RJ"</span><span><strong>"Workspace owner"</strong><small>"Operator"</small></span></div>
                </div>
            </aside>
            <section class="main-panel">
                <header class="topbar"><span>"Workspace  /  " {move || active_view.get()}</span><span class="environment">{move || if host_status.get().starts_with("Connected") { "●  LOCAL HOST CONNECTED" } else { "●  LOCAL PREVIEW" }}</span></header>
                <div class="page">
                    <div class="page-heading">
                        <div><p class="eyebrow">"ENGINEERING CONTROL CENTER"</p><h1>{move || active_view.get()}</h1><p class="subheading">"A deliberate workspace for engineering tasks, decisions, and evidence."</p></div>
                        <button class="primary-button" on:click=move |_| set_show_intake.set(true)>"＋  New task"</button>
                    </div>
                    <section class="work-card host-connection-card">
                        <div class="card-heading"><div><p class="eyebrow">"LOCAL RUNTIME"</p><h2>"Connect DANAI host"</h2></div><span class="status">{move || if host_status.get().starts_with("Connected") { "CONNECTED" } else { "NOT CONNECTED" }}</span></div>
                        <p class="card-copy">"Connect this browser to a DANAI host running on your machine. The session token stays in this page's memory and is sent only to a loopback address."</p>
                        <div class="host-connect-fields">
                            <label>"Host endpoint"<input type="url" prop:value=move || host_endpoint.get() on:input=move |event| set_host_endpoint.set(event_target_value(&event)) /></label>
                            <label>"Session token"<input type="password" autocomplete="off" prop:value=move || host_token.get() on:input=move |event| set_host_token.set(event_target_value(&event)) /></label>
                            <button class="secondary-button" on:click=move |_| {
                                let endpoint = host_endpoint.get();
                                let token = host_token.get();
                                set_host_status.set("Connecting…".to_owned());
                                host_client::connect(endpoint, token, move |result| {
                                    set_host_status.set(match result {
                                        Ok(()) => "Connected · local host health verified".to_owned(),
                                        Err(error) => format!("Disconnected · {error}"),
                                    });
                                });
                            }>"Connect to host"</button>
                        </div>
                        <p class="host-connection-status">{move || host_status.get()}</p>
                    </section>
                    <div class="preview-note"><strong>"Preview state"</strong><span>" UI is running locally; task, policy, worker, and audit services are not connected."</span></div>
                    <Show when=move || active_view.get() == "Overview">
                        <section class="metric-grid">
                            <article class="metric"><span>"OPEN TASKS"</span><strong>"03"</strong><small>"Sample workspace data"</small></article>
                            <article class="metric"><span>"AWAITING APPROVAL"</span><strong>"01"</strong><small>"No live policy session"</small></article>
                            <article class="metric"><span>"VERIFICATION"</span><strong>"—"</strong><small>"No worker evidence"</small></article>
                            <article class="metric"><span>"AUDIT INTEGRITY"</span><strong>"—"</strong><small>"Ledger not connected"</small></article>
                        </section>
                        <section class="work-card">
                            <div class="card-heading"><div><p class="eyebrow">"ACTIVE WORK ITEM  /  TASK-024"</p><h2>"Review authentication flow and propose regression tests"</h2></div><span class="status waiting">"Awaiting approval"</span></div>
                            <p class="card-copy">"Inspect the authentication module, identify risk areas, and prepare a bounded verification plan."</p>
                            <div class="steps"><span class="step done">"01  Discovery"</span><span class="step done">"02  Planning"</span><span class="step current">"03  Approval"</span><span class="step">"04  Verification"</span></div>
                            <div class="card-footer"><span>"Operator decision required for this sample task."</span><button class="secondary-button" on:click=move |_| set_active_view.set("Approvals")>"Review approval  →"</button></div>
                        </section>
                    </Show>
                    <Show when=move || active_view.get() == "Tasks">
                        <section class="work-card"><div class="card-heading"><h2>"Task ledger"</h2><span class="status">"DEMO DATA"</span></div>
                            <div class="filter-row">{["All tasks", "Running", "Queued", "Approval"].into_iter().map(|filter| view! { <button class=move || if task_filter.get() == filter { "filter selected" } else { "filter" } on:click=move |_| set_task_filter.set(filter)>{filter}</button> }).collect_view()}</div>
                            <p class="card-copy">{move || format!("Filter: {}", task_filter.get())}</p>
                            <div class="task-line"><strong>"TASK-024"</strong><span>"Authentication regression plan"</span><em>"Awaiting approval"</em></div>
                            <div class="task-line"><strong>"TASK-023"</strong><span>"Map service boundaries"</span><em>"Running"</em></div>
                            <div class="task-line"><strong>"TASK-022"</strong><span>"Document error conventions"</span><em>"Queued"</em></div>
                        </section>
                    </Show>
                    <Show when=move || active_view.get() == "Repository">
                        <section class="work-card"><h2>"Repository intelligence"</h2><p class="card-copy">"Connect through a host-provided, capability-scoped repository adapter. The UI does not scan local files directly."</p><span class="status">"HOST REQUIRED"</span></section>
                    </Show>
                    <Show when=move || active_view.get() == "Approvals">
                        <section class="work-card"><h2>"Operator approvals"</h2><p class="card-copy">"Approval requests must be rendered from policy-issued, scope-bound artifacts. No approval action is available in this disconnected preview."</p><span class="status waiting">"No live approval service"</span></section>
                    </Show>
                    <Show when=move || active_view.get() == "Verification">
                        <section class="work-card"><h2>"Verification evidence"</h2><p class="card-copy">"Only worker-produced evidence can mark a check as passed. This screen currently has no connected worker."</p><span class="status">"NO RUNS"</span></section>
                    </Show>
                    <Show when=move || active_view.get() == "Audit log">
                        <section class="work-card"><h2>"Audit trail"</h2><p class="card-copy">"Audit records will be loaded from the durable hash-chained ledger through the application host."</p><span class="status">"LEDGER NOT CONNECTED"</span></section>
                    </Show>
                    <Show when=move || active_view.get() == "Architecture">
                        <section class="architecture-metrics">
                            <article class="architecture-metric"><span>"APPLICATION TARGETS"</span><strong>"02"</strong><small>"Leptos UI + Dioxus Desktop"</small></article>
                            <article class="architecture-metric"><span>"RUST WORKSPACE CRATES"</span><strong>{crate_items.len().to_string()}</strong><small>"All current Cargo workspace crates"</small></article>
                            <article class="architecture-metric"><span>"ARCHITECTURE DOCUMENT"</span><strong>"01"</strong><small>"Rust UI architecture"</small></article>
                        </section>
                        <section class="work-card architecture-card">
                            <div class="architecture-title">
                                <div>
                                    <p class="eyebrow">"PROJECT STRUCTURE"</p>
                                    <h2>"DANAI/"</h2>
                                    <p class="card-copy">"The application workspace, grouped by runtime target, Rust responsibility, and engineering documentation."</p>
                                </div>
                                <span class="status">"CARGO WORKSPACE"</span>
                            </div>
                            <div class="tree-root">
                                <div class="tree-folder tree-root-folder"><span class="tree-chevron">"▾"</span><strong>"DANAI/"</strong></div>
                                <section class="tree-group">
                                    <div class="tree-folder"><span class="tree-branch">"├──"</span><span class="tree-chevron">"▾"</span><strong>"apps/"</strong><span class="tree-count">"2 targets"</span></div>
                                    <div class="tree-children">
                                        <div class="tree-leaf"><span class="tree-branch">"├──"</span><strong>"danai-ui/"</strong><span class="tree-role">"Leptos · Rust UI and interaction state"</span></div>
                                        <div class="tree-leaf"><span class="tree-branch">"└──"</span><strong>"danai-desktop/"</strong><span class="tree-role">"Dioxus Desktop · native application host"</span></div>
                                    </div>
                                </section>
                                <section class="tree-group">
                                    <div class="tree-folder"><span class="tree-branch">"├──"</span><span class="tree-chevron">"▾"</span><strong>"crates/"</strong><span class="tree-count">{format!("{} crates", crate_items.len())}</span></div>
                                    <div class="tree-children">
                                        {crate_items.into_iter().map(|(name, description)| view! {
                                            <div class="tree-leaf">
                                                <span class="tree-branch">"├──"</span>
                                                <strong>{name}</strong>
                                                <span class="tree-role">{description}</span>
                                            </div>
                                        }).collect_view()}
                                    </div>
                                </section>
                                <section class="tree-group">
                                    <div class="tree-folder"><span class="tree-branch">"└──"</span><span class="tree-chevron">"▾"</span><strong>"docs/"</strong><span class="tree-count">"architecture"</span></div>
                                    <div class="tree-children">
                                        <div class="tree-leaf"><span class="tree-branch">"└──"</span><strong>"architecture/"</strong></div>
                                        <div class="tree-leaf tree-file"><span class="tree-branch">"└──"</span><strong>"RUST_UI_ARCHITECTURE.md"</strong><span class="tree-role">"UI, renderer, desktop-host, and backend boundaries"</span></div>
                                    </div>
                                </section>
                            </div>
                        </section>
                        <section class="architecture-boundaries">
                            <article class="boundary-card"><span class="boundary-index">"01"</span><strong>"Leptos"</strong><p>"Owns the screens, components, navigation, and UI interaction state."</p></article>
                            <article class="boundary-card"><span class="boundary-index">"02"</span><strong>"Dioxus Desktop"</strong><p>"Owns the native desktop process, window, and host lifecycle."</p></article>
                            <article class="boundary-card"><span class="boundary-index">"03"</span><strong>"Katang"</strong><p>"Supplies renderer-independent design values and motion primitives through danai-design."</p></article>
                            <article class="boundary-card"><span class="boundary-index">"04"</span><strong>"DANAI crates"</strong><p>"Keep core, runtime, policy, workspace, patch, verification, and audit behavior in Rust."</p></article>
                        </section>
                        <p class="architecture-footnote">"This view is a checked-in workspace map, not a live filesystem browser. The Dioxus host and Leptos bundle are not yet connected."</p>
                    </Show>
                </div>
            </section>
            <Show when=move || show_intake.get()>
                <div class="modal-backdrop"><section class="intake-modal"><div class="card-heading"><h2>"Create task"</h2><button class="close-button" on:click=move |_| set_show_intake.set(false)>"×"</button></div><p class="card-copy">"Task intake will connect to DANAI's validated application use case. No task is persisted in preview mode."</p><button class="secondary-button" on:click=move |_| set_show_intake.set(false)>"Close"</button></section></div>
            </Show>
        </main>
    }
}
