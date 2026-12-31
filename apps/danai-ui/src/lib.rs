#![forbid(unsafe_code)]
use leptos::prelude::*;

/// Root Leptos application. UI composition and interactions are authored in Rust.
#[component]
pub fn App() -> impl IntoView {
    let (active_view, set_active_view) = signal("Overview");
    let (task_filter, set_task_filter) = signal("All tasks");
    let (show_intake, set_show_intake) = signal(false);
    let nav_items = ["Overview", "Tasks", "Repository", "Approvals", "Verification", "Audit log"];

    view! {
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
                    <div class="host-state"><span class="state-dot"></span><strong>"HOST DISCONNECTED"</strong><small>"Connect a DANAI desktop host to begin."</small></div>
                    <div class="operator"><span class="operator-avatar">"RJ"</span><span><strong>"Workspace owner"</strong><small>"Operator"</small></span></div>
                </div>
            </aside>
            <section class="main-panel">
                <header class="topbar"><span>"Workspace  /  " {move || active_view.get()}</span><span class="environment">"●  LOCAL PREVIEW"</span></header>
                <div class="page">
                    <div class="page-heading">
                        <div><p class="eyebrow">"ENGINEERING CONTROL CENTER"</p><h1>{move || active_view.get()}</h1><p class="subheading">"A deliberate workspace for engineering tasks, decisions, and evidence."</p></div>
                        <button class="primary-button" on:click=move |_| set_show_intake.set(true)>"＋  New task"</button>
                    </div>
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
                    <Show when=move || active_view.get() == "Repository"><section class="work-card"><h2>"Repository intelligence"</h2><p class="card-copy">"Connect through a host-provided, capability-scoped repository adapter. The UI does not scan local files directly."</p><span class="status">"HOST REQUIRED"</span></section></Show>
                    <Show when=move || active_view.get() == "Approvals"><section class="work-card"><h2>"Operator approvals"</h2><p class="card-copy">"Approval requests must be rendered from policy-issued, scope-bound artifacts. No approval action is available in this disconnected preview."</p><span class="status waiting">"No live approval service"</span></section></Show>
                    <Show when=move || active_view.get() == "Verification"><section class="work-card"><h2>"Verification evidence"</h2><p class="card-copy">"Only worker-produced evidence can mark a check as passed. This screen currently has no connected worker."</p><span class="status">"NO RUNS"</span></section></Show>
                    <Show when=move || active_view.get() == "Audit log"><section class="work-card"><h2>"Audit trail"</h2><p class="card-copy">"Audit records will be loaded from the durable hash-chained ledger through the application host."</p><span class="status">"LEDGER NOT CONNECTED"</span></section></Show>
                </div>
            </section>
            <Show when=move || show_intake.get()>
                <div class="modal-backdrop"><section class="intake-modal"><div class="card-heading"><h2>"Create task"</h2><button class="close-button" on:click=move |_| set_show_intake.set(false)>"×"</button></div><p class="card-copy">"Task intake will connect to DANAI's validated application use case. No task is persisted in preview mode."</p><button class="secondary-button" on:click=move |_| set_show_intake.set(false)>"Close"</button></section></div>
            </Show>
        </main>
    }
}
