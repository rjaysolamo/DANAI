#![forbid(unsafe_code)]

mod chat_history;
mod chat_runtime;
mod repository_runtime;
mod theme;

use chat_history::{ChatMessage, MessageRole};
use repository_runtime::{
    RepositoryCancellation, RepositoryContextBundle, fetch_public_repository,
};

use dioxus::desktop::{Config, WindowBuilder};
use dioxus::prelude::*;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

fn main() {
    let config = Config::new().with_window(WindowBuilder::new().with_title("DANAI"));
    LaunchBuilder::desktop().with_cfg(config).launch(App);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Provider {
    GitHub,
    GitLab,
}

impl Provider {
    const fn label(self) -> &'static str {
        match self {
            Self::GitHub => "GitHub",
            Self::GitLab => "GitLab",
        }
    }

    const fn symbol(self) -> &'static str {
        match self {
            Self::GitHub => "GH",
            Self::GitLab => "GL",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RepositoryLink {
    provider: Provider,
    slug: String,
    url: String,
}

#[derive(Clone, Copy)]
struct RepositorySignals {
    repository: Signal<Option<RepositoryLink>>,
    context: Signal<Option<RepositoryContextBundle>>,
    busy: Signal<bool>,
    share_context: Signal<bool>,
    cancellation: Signal<Option<RepositoryCancellation>>,
}

fn parse_repository_url(input: &str) -> Result<RepositoryLink, String> {
    let value = input.trim();
    if value.is_empty() {
        return Err("Paste a GitHub or GitLab repository URL first.".to_owned());
    }
    if value.len() > 2_048 || value.chars().any(char::is_control) {
        return Err("The repository URL is too long or contains invalid characters.".to_owned());
    }

    let value = value.trim_end_matches('/');
    let value = value.strip_suffix(".git").unwrap_or(value);
    let rest = value
        .strip_prefix("https://")
        .ok_or_else(|| "Use an HTTPS GitHub or GitLab repository URL.".to_owned())?;
    let (host, path) = rest
        .split_once('/')
        .ok_or_else(|| "The URL must include an owner or group and repository name.".to_owned())?;

    if path.contains(['?', '#', '@', ':']) {
        return Err(
            "Query strings, fragments, ports, and embedded credentials are not accepted."
                .to_owned(),
        );
    }

    let segments: Vec<&str> = path.split('/').collect();
    if segments.len() < 2
        || segments.iter().any(|segment| {
            segment.is_empty()
                || matches!(*segment, "." | "..")
                || !segment.chars().all(|character| {
                    character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
                })
        })
    {
        return Err(
            "The repository path contains an invalid owner, group, or project name.".to_owned(),
        );
    }

    let provider = match host {
        "github.com" if segments.len() == 2 => Provider::GitHub,
        "gitlab.com" => Provider::GitLab,
        "github.com" => {
            return Err("GitHub URLs must use the owner/repository format.".to_owned());
        }
        _ => {
            return Err(
                "Only github.com and gitlab.com URLs are supported in this preview.".to_owned(),
            );
        }
    };

    let slug = segments.join("/");
    Ok(RepositoryLink {
        provider,
        url: format!("https://{host}/{slug}"),
        slug,
    })
}

fn begin_repository_fetch(
    link: RepositoryLink,
    repository_signals: RepositorySignals,
    mut messages: Signal<Vec<ChatMessage>>,
    mut activity: Signal<String>,
) {
    let mut repository = repository_signals.repository;
    let mut repository_context = repository_signals.context;
    let mut repository_busy = repository_signals.busy;
    let mut share_repository_context = repository_signals.share_context;
    let mut repository_cancellation = repository_signals.cancellation;

    if repository_busy() {
        return;
    }

    repository.set(Some(link.clone()));
    repository_context.set(None);
    share_repository_context.set(false);
    repository_busy.set(true);
    activity.set(format!("Fetching public repository {}…", link.slug));
    let cancellation = Arc::new(AtomicBool::new(false));
    repository_cancellation.set(Some(cancellation.clone()));

    let (sender, receiver) = futures_channel::oneshot::channel();
    let worker_cancellation = cancellation.clone();
    std::thread::spawn(move || {
        let result = fetch_public_repository(link, worker_cancellation);
        let _ = sender.send(result);
    });

    spawn(async move {
        let result = receiver.await;
        if cancellation.load(Ordering::Acquire) {
            repository_context.set(None);
            messages.write().push(ChatMessage {
                role: MessageRole::Workspace,
                content: "Repository fetch cancelled. The temporary workspace was cleaned up."
                    .to_owned(),
            });
            activity.set("Repository fetch cancelled.".to_owned());
        } else {
            match result {
                Ok(Ok(context)) => {
                    let slug = context.link.slug.clone();
                    let revision = context.revision.chars().take(12).collect::<String>();
                    let file_count = context.files.len();
                    let total_bytes = context.total_bytes;
                    let omitted_files = context.omitted_files;
                    let truncated = context.truncated;
                    repository.set(Some(context.link.clone()));
                    repository_context.set(Some(context));
                    messages.write().push(ChatMessage {
                        role: MessageRole::Workspace,
                        content: format!(
                            "Fetched public repository {slug} at {revision}. Indexed {file_count} redacted files ({total_bytes} bytes); {omitted_files} files were omitted. Truncated: {truncated}. Repository code was not executed."
                        ),
                    });
                    activity.set(format!("{} indexed at {}.", slug, revision));
                }
                Ok(Err(error)) => {
                    repository_context.set(None);
                    messages.write().push(ChatMessage {
                        role: MessageRole::Workspace,
                        content: format!("Repository ingestion failed: {error}"),
                    });
                    activity.set("Repository ingestion failed.".to_owned());
                }
                Err(_) => {
                    repository_context.set(None);
                    messages.write().push(ChatMessage {
                        role: MessageRole::Workspace,
                        content:
                            "The repository ingestion worker stopped before returning a result."
                                .to_owned(),
                    });
                    activity.set("Repository ingestion worker stopped.".to_owned());
                }
            }
        }
        repository_cancellation.set(None);
        repository_busy.set(false);
    });
}

fn send_prompt(
    mut prompt: Signal<String>,
    mut messages: Signal<Vec<ChatMessage>>,
    repository_signals: RepositorySignals,
    mut activity: Signal<String>,
    mut busy: Signal<bool>,
    mut external_processing_approval: Signal<bool>,
) {
    let repository_context = repository_signals.context;
    let repository_busy = repository_signals.busy;
    let share_repository_context = repository_signals.share_context;
    let draft = prompt.read().trim().to_owned();
    let external_processing_approved = external_processing_approval();
    if draft.is_empty() || busy() || repository_busy() {
        return;
    }

    if draft.starts_with("https://github.com/") || draft.starts_with("https://gitlab.com/") {
        prompt.set(String::new());
        messages.write().push(ChatMessage {
            role: MessageRole::User,
            content: draft.clone(),
        });
        match parse_repository_url(&draft) {
            Ok(link) => begin_repository_fetch(link, repository_signals, messages, activity),
            Err(error) => messages.write().push(ChatMessage {
                role: MessageRole::Workspace,
                content: error,
            }),
        }
        return;
    }

    if !external_processing_approved {
        messages.write().push(ChatMessage {
            role: MessageRole::Workspace,
            content: "Nothing was sent. Explicitly approve OpenAI processing for the next request, then send your message again.".to_owned(),
        });
        activity.set("OpenAI processing is disabled; your draft has not been sent.".to_owned());
        return;
    }

    // Consent authorizes one outbound request only. It is consumed before
    // starting the provider worker so later requests require fresh approval.
    external_processing_approval.set(false);
    messages.write().push(ChatMessage {
        role: MessageRole::User,
        content: draft,
    });
    prompt.set(String::new());

    let history: Vec<(bool, String)> = messages
        .read()
        .iter()
        .filter_map(|message| match message.role {
            MessageRole::User
                if !message.content.starts_with("https://github.com/")
                    && !message.content.starts_with("https://gitlab.com/") =>
            {
                Some((false, message.content.clone()))
            }
            MessageRole::Assistant => Some((true, message.content.clone())),
            MessageRole::User | MessageRole::Workspace => None,
        })
        .collect();

    let context_for_model = chat_runtime::repository_context_for_request(
        repository_context.read().clone(),
        external_processing_approved,
        share_repository_context(),
    );
    let (sender, receiver) = futures_channel::oneshot::channel();
    busy.set(true);
    activity.set("Waiting for the OpenAI response…".to_owned());

    std::thread::spawn(move || {
        let result =
            chat_runtime::complete_chat(history, external_processing_approved, context_for_model);
        let _ = sender.send(result);
    });

    spawn(async move {
        match receiver.await {
            Ok(Ok(output)) => {
                messages.write().push(ChatMessage {
                    role: MessageRole::Assistant,
                    content: output,
                });
                activity.set("OpenAI response received.".to_owned());
            }
            Ok(Err(error)) => {
                messages.write().push(ChatMessage {
                    role: MessageRole::Workspace,
                    content: format!("The model request could not be completed: {error}"),
                });
                activity.set("OpenAI request failed. Check the local configuration.".to_owned());
            }
            Err(_) => {
                messages.write().push(ChatMessage {
                    role: MessageRole::Workspace,
                    content: "The model worker stopped before returning a response.".to_owned(),
                });
                activity.set("OpenAI worker stopped unexpectedly.".to_owned());
            }
        }
        busy.set(false);
    });
}

#[component]
fn SidebarItem(
    label: &'static str,
    glyph: &'static str,
    selected: bool,
    on_select: EventHandler<()>,
) -> Element {
    rsx! {
        button {
            class: if selected { "side-item selected" } else { "side-item" },
            onclick: move |_| on_select.call(()),
            span { class: "side-glyph", "{glyph}" }
            span { "{label}" }
        }
    }
}

#[component]
fn MessageBubble(message: ChatMessage) -> Element {
    let is_user = message.role == MessageRole::User;
    let author = match message.role {
        MessageRole::User => "YOU",
        MessageRole::Assistant => "DANAI",
        MessageRole::Workspace => "DANAI WORKSPACE",
    };
    rsx! {
        div {
            class: if is_user { "message-row user-message" } else { "message-row workspace-message" },
            div { class: "message-avatar", if is_user { "YOU" } else { "D" } }
            div {
                class: "message-body",
                span { class: "message-author", "{author}" }
                p { "{message.content}" }
            }
        }
    }
}

#[component]
fn RepositoryCard(
    repository: RepositoryLink,
    indexed_files: usize,
    total_bytes: usize,
    is_fetching: bool,
    on_remove: EventHandler<()>,
) -> Element {
    rsx! {
        div {
            class: "repository-context-card",
            div { class: "repo-provider-mark", "{repository.provider.symbol()}" }
            div {
                class: "repo-context-copy",
                strong { "{repository.slug}" }
                span {
                    if is_fetching {
                        "Fetching public source…"
                    } else if indexed_files > 0 {
                        "{indexed_files} redacted files · {total_bytes} bytes indexed"
                    } else {
                        "{repository.provider.label()} · URL added, not indexed"
                    }
                }
            }
            button {
                class: "icon-button",
                title: "Remove repository from this session",
                onclick: move |_| on_remove.call(()),
                "×"
            }
        }
    }
}

#[component]
fn App() -> Element {
    let mut active_section = use_signal(|| "Staging".to_owned());
    let mut prompt = use_signal(String::new);
    let mut repository_url = use_signal(String::new);
    let mut repository = use_signal(|| None::<RepositoryLink>);
    let mut repository_context = use_signal(|| None::<RepositoryContextBundle>);
    let mut share_repository_context = use_signal(|| false);
    let mut repository_cancellation = use_signal(|| None::<RepositoryCancellation>);
    let (initial_messages, history_status, history_writable) = match chat_history::load() {
        Ok(messages) => (
            messages,
            "Chat history is stored locally on this device.".to_owned(),
            true,
        ),
        Err(error) => (Vec::new(), error, false),
    };
    let mut messages = use_signal(|| initial_messages);
    let mut history_writable = use_signal(|| history_writable);
    let mut provider_dialog = use_signal(|| None::<Provider>);
    let mut external_processing_approved = use_signal(|| false);
    let busy = use_signal(|| false);
    let repository_busy = use_signal(|| false);
    let mut activity = use_signal(|| history_status);
    let repository_signals = RepositorySignals {
        repository,
        context: repository_context,
        busy: repository_busy,
        share_context: share_repository_context,
        cancellation: repository_cancellation,
    };

    use_effect(move || {
        let snapshot = messages();
        if history_writable() {
            if let Err(error) = chat_history::save(&snapshot) {
                history_writable.set(false);
                activity.set(error);
            }
        }
    });

    rsx! {
        style { "{theme::STYLE_SHEET}" }
        main {
            class: "workspace-app",
            style: theme::CSS_VARIABLES,
            header {
                class: "app-toolbar",
                div {
                    class: "toolbar-brand",
                    div { class: "brand-mark", "D" }
                    strong { "DANAI" }
                    span { class: "brand-divider" }
                    span { class: "toolbar-workspace-label", "ENGINEERING WORKSPACE" }
                }
                div {
                    class: "project-tab-strip",
                    div { class: "project-tab active-tab", span { class: "tab-dot" } "Workspace" }
                    if let Some(link) = repository.read().clone() {
                        div { class: "project-tab", span { class: "provider-tab-mark", "{link.provider.symbol()}" } "{link.slug}" }
                    }
                    button {
                        class: "new-tab-button",
                        title: "New session",
                        onclick: move |_| {
                            messages.set(Vec::new());
                            activity.set("New local session started.".to_owned());
                        },
                        "+"
                    }
                }
                div {
                    class: "toolbar-actions",
                    span { class: "local-mode-indicator", span { class: "status-dot" } "LOCAL PREVIEW" }
                    button { class: "toolbar-icon", title: "Settings", "⚙" }
                }
            }

            div {
                class: "workspace-grid",
                aside {
                    class: "navigation-sidebar",
                    div {
                        class: "workspace-switcher",
                        div { class: "workspace-avatar", "D" }
                        div {
                            strong { "Personal workspace" }
                            span { "Local environment" }
                        }
                        span { class: "switcher-chevron", "⌄" }
                    }

                    div {
                        class: "nav-group",
                        p { class: "nav-group-label", "PROJECT" }
                        SidebarItem { label: "Files", glyph: "▤", selected: active_section() == "Files", on_select: move |_| active_section.set("Files".to_owned()) }
                        SidebarItem { label: "Find in Files", glyph: "⌕", selected: active_section() == "Find in Files", on_select: move |_| active_section.set("Find in Files".to_owned()) }
                        SidebarItem { label: "Script Runner", glyph: "▷", selected: active_section() == "Script Runner", on_select: move |_| active_section.set("Script Runner".to_owned()) }
                    }

                    div {
                        class: "nav-group",
                        p { class: "nav-group-label", "GIT" }
                        SidebarItem { label: "Commits", glyph: "◷", selected: active_section() == "Commits", on_select: move |_| active_section.set("Commits".to_owned()) }
                        SidebarItem { label: "Staging", glyph: "◈", selected: active_section() == "Staging", on_select: move |_| active_section.set("Staging".to_owned()) }
                        SidebarItem { label: "Stashes", glyph: "▱", selected: active_section() == "Stashes", on_select: move |_| active_section.set("Stashes".to_owned()) }
                        SidebarItem { label: "Reflog", glyph: "↶", selected: active_section() == "Reflog", on_select: move |_| active_section.set("Reflog".to_owned()) }
                    }

                    div {
                        class: "nav-group",
                        p { class: "nav-group-label", "DEVOPS" }
                        SidebarItem { label: "Issues", glyph: "◇", selected: active_section() == "Issues", on_select: move |_| active_section.set("Issues".to_owned()) }
                        SidebarItem { label: "Pull Requests", glyph: "⇄", selected: active_section() == "Pull Requests", on_select: move |_| active_section.set("Pull Requests".to_owned()) }
                        SidebarItem { label: "Actions", glyph: "◎", selected: active_section() == "Actions", on_select: move |_| active_section.set("Actions".to_owned()) }
                        SidebarItem { label: "Releases", glyph: "⬡", selected: active_section() == "Releases", on_select: move |_| active_section.set("Releases".to_owned()) }
                    }

                    div {
                        class: "nav-group assist-nav-group",
                        p { class: "nav-group-label", "ASSIST" }
                        SidebarItem { label: "Commands", glyph: "⌘", selected: active_section() == "Commands", on_select: move |_| active_section.set("Commands".to_owned()) }
                        SidebarItem { label: "Session List", glyph: "☷", selected: active_section() == "Session List", on_select: move |_| active_section.set("Session List".to_owned()) }
                    }

                    div {
                        class: "sidebar-bottom",
                        div { class: "sidebar-status-mark" }
                        div {
                            strong { "DANAI DESKTOP" }
                            span { "Rust-native workspace" }
                        }
                    }
                }

                section {
                    class: "repository-pane",
                    header {
                        class: "pane-heading",
                        div {
                            p { class: "pane-kicker", "WORKSPACE" }
                            h2 { "{active_section}" }
                        }
                        span { class: "pane-menu-dot", "···" }
                    }

                    div {
                        class: "repository-input-card",
                        p { class: "section-label", "ADD REPOSITORY" }
                        input {
                            class: "repository-url-input",
                            value: "{repository_url}",
                            placeholder: "https://github.com/owner/repo",
                            oninput: move |event| repository_url.set(event.value()),
                        }
                        button {
                            class: "add-repository-button",
                            disabled: repository_busy(),
                            onclick: move |_| {
                                let candidate = repository_url.read().trim().to_owned();
                                match parse_repository_url(&candidate) {
                                    Ok(link) => {
                                        repository_url.set(String::new());
                                        begin_repository_fetch(link, repository_signals, messages, activity);
                                    }
                                    Err(error) => activity.set(error),
                                }
                            },
                            if repository_busy() { "Fetching repository…" } else { "＋  Fetch & index repository" }
                        }
                        if repository_busy() {
                            button {
                                class: "consent-toggle",
                                onclick: move |_| {
                                    if let Some(cancellation) = repository_cancellation.read().as_ref() {
                                        cancellation.store(true, Ordering::Release);
                                        activity.set("Cancelling repository fetch and cleaning temporary files…".to_owned());
                                    }
                                },
                                "CANCEL FETCH"
                            }
                        }
                        p { class: "input-help", "Public HTTPS repositories are fetched shallowly with a bounded temporary workspace. Private repositories require provider OAuth, which is not configured yet." }
                    }

                    div {
                        class: "repo-context-section",
                        div {
                            class: "section-heading-row",
                            span { class: "section-label", "SESSION CONTEXT" }
                            span { class: "item-count", if repository.read().is_some() { "01" } else { "00" } }
                        }
                        if let Some(link) = repository.read().clone() {
                            RepositoryCard {
                                repository: link,
                                indexed_files: repository_context.read().as_ref().map_or(0, |context| context.files.len()),
                                total_bytes: repository_context.read().as_ref().map_or(0, |context| context.total_bytes),
                                is_fetching: repository_busy(),
                                on_remove: move |_| {
                                    if let Some(cancellation) = repository_cancellation.read().as_ref() {
                                        cancellation.store(true, Ordering::Release);
                                    }
                                    repository_cancellation.set(None);
                                    repository.set(None);
                                    repository_context.set(None);
                                    share_repository_context.set(false);
                                    activity.set("Repository removed from this local session.".to_owned());
                                }
                            }
                        } else {
                            div {
                                class: "empty-repository-card",
                                div { class: "empty-repo-icon", "⌁" }
                                strong { "No repository attached" }
                                p { "Add a GitHub or GitLab URL to pin it to this conversation." }
                            }
                        }
                    }

                    div {
                        class: "provider-section",
                        div {
                            class: "section-heading-row",
                            span { class: "section-label", "ACCOUNT CONNECTIONS" }
                            span { class: "connection-count", "2 providers" }
                        }
                        div {
                            class: "provider-row",
                            div { class: "provider-mark", "GH" }
                            div {
                                class: "provider-copy",
                                strong { "GitHub" }
                                span { "Not connected" }
                            }
                            button {
                                class: "connect-button",
                                onclick: move |_| provider_dialog.set(Some(Provider::GitHub)),
                                "Connect"
                            }
                        }
                        div {
                            class: "provider-row",
                            div { class: "provider-mark", "GL" }
                            div {
                                class: "provider-copy",
                                strong { "GitLab" }
                                span { "Not connected" }
                            }
                            button {
                                class: "connect-button",
                                onclick: move |_| provider_dialog.set(Some(Provider::GitLab)),
                                "Connect"
                            }
                        }
                    }

                    div {
                        class: "repository-pane-footer",
                        span { class: "status-dot muted-dot" }
                        "{activity}"
                    }
                }

                section {
                    class: "assistant-pane",
                    header {
                        class: "assistant-tabs",
                        div { class: "assistant-tab selected-assistant-tab", span { class: "assistant-tab-mark", "D" } "DANAI Assist" }
                        button {
                            class: "new-session-tab",
                            onclick: move |_| {
                                messages.set(Vec::new());
                                activity.set("New local session started.".to_owned());
                            },
                            "＋  New Session"
                        }
                        div { class: "assistant-toolbar-spacer" }
                        span { class: "session-mode-badge", "PLAN MODE" }
                        button { class: "assistant-menu-button", "···" }
                    }

                    header {
                        class: "assistant-subheader",
                        div {
                            span { class: "assistant-status-dot" }
                            strong { "DANAI Assistant" }
                            span { class: "assistant-subtitle", "Repository-aware engineering workspace" }
                        }
                        div { class: "assistant-context-indicator", "SESSION  /  LOCAL" }
                    }

                    div {
                        class: "conversation-area",
                        if messages.read().is_empty() {
                            div {
                                class: "conversation-welcome",
                                div { class: "welcome-orbit orbit-one" }
                                div { class: "welcome-orbit orbit-two" }
                                div { class: "welcome-core", "D" }
                                p { class: "welcome-kicker", "DANAI ENGINEERING ASSISTANT" }
                                h1 { "What are we building today?" }
                                p { class: "welcome-description", "Bring a repository, describe the problem, and shape the next engineering task." }
                                div {
                                    class: "suggestion-grid",
                                    button {
                                        class: "suggestion-card",
                                        onclick: move |_| prompt.set("Analyze this repository and map its architecture.".to_owned()),
                                        span { "⌘  REPOSITORY" }
                                        strong { "Understand a codebase" }
                                        small { "Explore structure and key modules" }
                                    }
                                    button {
                                        class: "suggestion-card",
                                        onclick: move |_| prompt.set("Investigate the most important reliability and security risks.".to_owned()),
                                        span { "◇  INVESTIGATE" }
                                        strong { "Find an engineering issue" }
                                        small { "Trace behavior and identify risks" }
                                    }
                                    button {
                                        class: "suggestion-card",
                                        onclick: move |_| prompt.set("Create a bounded implementation plan with verification steps.".to_owned()),
                                        span { "≡  PLAN" }
                                        strong { "Plan an implementation" }
                                        small { "Break work into reviewable steps" }
                                    }
                                }
                            }
                        } else {
                            div {
                                class: "message-list",
                                for message in messages.read().iter().cloned() {
                                    MessageBubble { message }
                                }
                            }
                        }
                    }

                    div {
                        class: "composer-shell",
                        div {
                            class: "composer-context-row",
                            span { class: "composer-context-label", "CURRENT CONTEXT" }
                            if let Some(link) = repository.read().clone() {
                                span { class: "composer-repository-chip", span { class: "chip-provider-mark", "{link.provider.symbol()}" } "{link.slug}" }
                            } else {
                                span { class: "composer-no-context", "No repository attached" }
                            }
                        }
                        textarea {
                            class: "chat-composer",
                            value: "{prompt}",
                            placeholder: "Ask DANAI anything, or paste a GitHub / GitLab repository URL…",
                            rows: 3,
                            oninput: move |event| prompt.set(event.value()),
                        }
                        div {
                            class: "composer-toolbar",
                            div {
                                button {
                                    class: if external_processing_approved() { "consent-toggle consent-enabled" } else { "consent-toggle" },
                                    onclick: move |_| external_processing_approved.set(!external_processing_approved()),
                                    if external_processing_approved() { "NEXT REQUEST · APPROVED" } else { "APPROVE NEXT OPENAI REQUEST" }
                                }
                                if repository_context.read().is_some() {
                                    button {
                                        class: if share_repository_context() { "consent-toggle consent-enabled" } else { "consent-toggle" },
                                        onclick: move |_| share_repository_context.set(!share_repository_context()),
                                        if share_repository_context() { "REPOSITORY CONTEXT · ON" } else { "SHARE REPOSITORY CONTEXT" }
                                    }
                                }
                                span { class: "composer-hint", "History stays local. Each OpenAI request needs fresh approval; repository source needs separate approval." }
                            }
                            button {
                                class: "send-button",
                                disabled: prompt.read().trim().is_empty() || busy() || repository_busy(),
                                onclick: move |_| send_prompt(
                                    prompt,
                                    messages,
                                    repository_signals,
                                    activity,
                                    busy,
                                    external_processing_approved,
                                ),
                                if repository_busy() { "Indexing…" } else if busy() { "Thinking…" } else { "Send  ↑" }
                            }
                        }
                    }
                }
            }

            footer {
                class: "status-bar",
                div { span { class: "status-bar-dot" } "DANAI" span { class: "status-separator" } "LOCAL WORKSPACE" }
                div { "PUBLIC HTTPS INGESTION" span { class: "status-separator" } "PRIVATE PROVIDER AUTH  /  NOT CONFIGURED" }
            }

            if let Some(provider) = provider_dialog.read().as_ref().copied() {
                div {
                    class: "modal-backdrop",
                    section {
                        class: "connection-modal",
                        div {
                            class: "connection-modal-heading",
                            div { class: "provider-mark modal-provider-mark", "{provider.symbol()}" }
                            div {
                                p { class: "pane-kicker", "ACCOUNT INTEGRATION" }
                                h2 { "Connect {provider.label()}" }
                            }
                            button {
                                class: "icon-button modal-close",
                                onclick: move |_| provider_dialog.set(None),
                                "×"
                            }
                        }
                        p { class: "connection-modal-copy", "The {provider.label()} connection surface is ready, but OAuth authorization is not configured in this build." }
                        div {
                            class: "connection-requirements",
                            strong { "Required before sign-in can work" }
                            p { "Register a provider OAuth application, add a local callback handler, request the minimum repository scopes, and store tokens in the operating system credential store." }
                        }
                        p { class: "connection-safety-note", "Do not paste client secrets or access tokens into the chat. No credentials have been requested or stored." }
                        button {
                            class: "modal-dismiss-button",
                            onclick: move |_| provider_dialog.set(None),
                            "Close"
                        }
                    }
                }
            }
        }
    }
}
