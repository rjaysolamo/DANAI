#![forbid(unsafe_code)]

mod evaluation;
mod git_host;
mod host;

use anyhow::{Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use danai_application::Application;
use danai_audit::AuditLog;
use danai_config::DanaiConfig;
use danai_context::{ContextOptions, build_repository_context};
use danai_core::privacy::DataClassification;
use danai_core::{TaskAuditEvent, TaskEvent, TaskId, TaskStatus};
use danai_docs::{DEFAULT_MAX_DOCUMENT_BYTES, DEFAULT_MAX_SECTIONS, index_markdown};
use danai_language::{DEFAULT_MAX_SOURCE_BYTES, analyze_rust_source};
use danai_model::{ModelCapabilities, ModelClient, ModelDescriptor};
use danai_patch::{
    PatchProposalRequest, proposal::MAX_PATCH_OUTPUT_TOKENS, propose_patch_from_repository_audited,
};
use danai_planner::{EngineeringPlan, RiskLevel};
use danai_policy::{
    ActionKind, AuthorizationRequest, ExternalModelProcessingAuthorization, Policy, PolicySession,
};
use danai_provider_openai::{http::OpenAiHttpTransport, responses::OpenAiResponsesProvider};
use danai_repository::{RepositoryScanner, ScanOptions};
use danai_runtime::orchestration::{PlanOrchestrator, StepState};
use danai_runtime::{AgentRuntime, DEFAULT_MAX_OUTPUT_TOKENS, RuntimeLimits};
use danai_task_store::{TaskCheckpointStore, TaskStore};
use danai_worker::{SandboxConfig, VerificationWorker};
use danai_workspace::{GitWorktree, WorkspaceBinding, WorkspaceRegistry};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

fn authorize_openai_external_processing(
    allow_external_provider: bool,
) -> Result<ExternalModelProcessingAuthorization> {
    Policy {
        allow_external_model_processing: allow_external_provider,
        ..Policy::default()
    }
    .authorize_external_model_processing("openai")
    .map_err(anyhow::Error::from)
}

#[derive(Debug, Parser)]
#[command(name = "danai", version, about = "Autonomous AI engineering agent")]
struct Cli {
    /// Optional TOML configuration file.
    #[arg(long, global = true, value_name = "PATH")]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the authenticated loopback host for the browser Workspace.
    Host {
        #[command(subcommand)]
        command: HostCommand,
    },
    /// Print the current application status.
    Status,
    /// Validate configuration and report startup readiness.
    Doctor,
    /// Read-only repository intelligence commands.
    Repository {
        #[command(subcommand)]
        command: RepositoryCommand,
    },
    /// Analyze Rust source supplied on standard input.
    Source {
        #[command(subcommand)]
        command: SourceCommand,
    },
    /// Index Markdown documentation supplied on standard input.
    Docs {
        #[command(subcommand)]
        command: DocsCommand,
    },
    /// Build bounded, redacted repository context as JSON.
    Context {
        #[command(subcommand)]
        command: ContextCommand,
    },
    /// Inspect and verify the append-only audit log.
    Audit {
        #[command(subcommand)]
        command: AuditCommand,
    },
    /// Validate or propose bounded engineering plans.
    Plan {
        #[command(subcommand)]
        command: PlanCommand,
    },
    /// Propose a repository patch and authorize every changed path without applying it.
    Patch {
        #[command(subcommand)]
        command: PatchCommand,
    },
    /// Create, inspect, and transition persistent engineering tasks.
    Task {
        #[command(subcommand)]
        command: TaskCommand,
    },
    /// Manage reproducible engineering benchmark evidence.
    Eval {
        #[command(subcommand)]
        command: evaluation::EvaluationCommand,
    },
}

#[derive(Debug, Subcommand)]
enum HostCommand {
    /// Serve the authenticated local Workspace health endpoint.
    Serve {
        /// Loopback address and port for the local host.
        #[arg(long, default_value = "127.0.0.1:8765")]
        bind: String,
        /// Exact browser origin served by the Leptos Workspace.
        #[arg(long)]
        allowed_origin: String,
    },
}

#[derive(Debug, Subcommand)]
enum ContextCommand {
    /// Assemble a deterministic, redacted context snapshot from a local repository.
    Build {
        /// Repository directory to inspect.
        path: PathBuf,
        /// Maximum number of files to include.
        #[arg(long, default_value_t = 64)]
        max_files: usize,
        /// Maximum bytes to read from any one file.
        #[arg(long, default_value_t = 16 * 1024)]
        max_file_bytes: usize,
        /// Maximum total context bytes after redaction.
        #[arg(long, default_value_t = 128 * 1024)]
        max_total_bytes: usize,
        /// Maximum directory depth.
        #[arg(long, default_value_t = 64)]
        max_depth: usize,
    },
}

#[derive(Debug, Subcommand)]
enum AuditCommand {
    /// Verify the complete hash chain in a JSONL audit log.
    Verify {
        /// Path to the audit log file.
        path: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
enum PlanCommand {
    /// Validate a bounded plan and print its deterministic execution order.
    Validate {
        /// Maximum JSON input bytes.
        #[arg(long, default_value_t = 1024 * 1024)]
        max_input_bytes: usize,
    },
    /// Request one plan from OpenAI, validate it, and record typed audit metadata.
    Propose {
        /// Explicitly allow sending the supplied goal to the OpenAI API.
        #[arg(long)]
        allow_external_provider: bool,
        /// OpenAI model identifier to request.
        #[arg(long)]
        model: String,
        /// Model context window in tokens, as documented by the model provider.
        #[arg(long)]
        context_window_tokens: u32,
        /// Model's maximum output token capacity.
        #[arg(long)]
        model_max_output_tokens: u32,
        /// Maximum tokens requested for this plan response.
        #[arg(long, default_value_t = DEFAULT_MAX_OUTPUT_TOKENS)]
        max_output_tokens: u32,
        /// Audit log path. The parent directory must already exist.
        #[arg(long)]
        audit_log: PathBuf,
        /// Maximum goal bytes read from standard input.
        #[arg(long, default_value_t = danai_runtime::DEFAULT_MAX_GOAL_BYTES)]
        max_goal_bytes: usize,
    },
    /// Run only the typed verification checks declared by a validated plan step.
    Verify {
        /// Validated engineering plan JSON file.
        #[arg(long)]
        plan: PathBuf,
        /// Step ID within the validated plan to verify.
        #[arg(long)]
        step: String,
        /// Local repository root to mount read-only in the sandbox.
        #[arg(long)]
        repository: PathBuf,
        /// Explicitly approve verification for a high-risk plan step.
        #[arg(long)]
        approve_high_risk: bool,
        /// Audit log path. The parent directory must already exist.
        #[arg(long)]
        audit_log: PathBuf,
        /// Absolute path to bubblewrap.
        #[arg(long, default_value = "/usr/bin/bwrap")]
        bubblewrap_path: PathBuf,
        /// Absolute path to prlimit.
        #[arg(long, default_value = "/usr/bin/prlimit")]
        prlimit_path: PathBuf,
        /// Rust toolchain root containing cargo, rustc, rustfmt, rustdoc, cargo-fmt, and cargo-clippy.
        #[arg(long, default_value = "/opt/rust-toolchain")]
        toolchain_root: PathBuf,
        /// Optional read-only Cargo registry cache directory for offline verification.
        #[arg(long)]
        cargo_registry: Option<PathBuf>,
        /// Optional read-only Cargo git cache directory for offline verification.
        #[arg(long)]
        cargo_git: Option<PathBuf>,
        /// Maximum execution time in seconds.
        #[arg(long, default_value_t = 600)]
        timeout_seconds: u64,
        /// Maximum captured bytes per output stream.
        #[arg(long, default_value_t = 256 * 1024)]
        max_output_bytes: usize,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum SourceClassificationArg {
    Unknown,
    Public,
    Private,
    Sensitive,
    Restricted,
}

impl From<SourceClassificationArg> for DataClassification {
    fn from(classification: SourceClassificationArg) -> Self {
        match classification {
            SourceClassificationArg::Unknown => Self::Unknown,
            SourceClassificationArg::Public => Self::Public,
            SourceClassificationArg::Private => Self::Private,
            SourceClassificationArg::Sensitive => Self::Sensitive,
            SourceClassificationArg::Restricted => Self::Restricted,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum TaskEventArg {
    Start,
    #[value(name = "require-approval")]
    RequireApproval,
    Approve,
    Reject,
    Succeed,
    Fail,
    Cancel,
}

impl From<TaskEventArg> for TaskEvent {
    fn from(event: TaskEventArg) -> Self {
        match event {
            TaskEventArg::Start => Self::Start,
            TaskEventArg::RequireApproval => Self::RequireApproval,
            TaskEventArg::Approve => Self::Approve,
            TaskEventArg::Reject => Self::Reject,
            TaskEventArg::Succeed => Self::Succeed,
            TaskEventArg::Fail => Self::Fail,
            TaskEventArg::Cancel => Self::Cancel,
        }
    }
}

#[derive(Debug, Subcommand)]
enum TaskCommand {
    /// Create a new queued task.
    Create {
        /// Path to the persistent task ledger.
        #[arg(long)]
        store: PathBuf,
        /// Short, non-sensitive task description.
        #[arg(long)]
        description: String,
        /// Actor creating the task.
        #[arg(long)]
        actor: String,
        /// Optional bounded correlation identifier.
        #[arg(long)]
        correlation_id: Option<String>,
    },
    /// List all tasks in the ledger.
    List {
        /// Path to the persistent task ledger.
        #[arg(long)]
        store: PathBuf,
    },
    /// Read one task by its UUID.
    Get {
        /// Path to the persistent task ledger.
        #[arg(long)]
        store: PathBuf,
        /// Task UUID.
        #[arg(long)]
        task_id: String,
    },
    /// Apply one legal lifecycle event to a task.
    Transition {
        /// Path to the persistent task ledger.
        #[arg(long)]
        store: PathBuf,
        /// Task UUID.
        #[arg(long)]
        task_id: String,
        /// Lifecycle event.
        #[arg(long, value_enum)]
        event: TaskEventArg,
        /// Actor requesting the transition.
        #[arg(long)]
        actor: String,
        /// Optional bounded correlation identifier.
        #[arg(long)]
        correlation_id: Option<String>,
    },
    /// Recover durable orchestration checkpoints for every running task.
    Recover {
        /// Path to the persistent task ledger.
        #[arg(long)]
        store: PathBuf,
        /// Path to the task-scoped orchestration checkpoint store.
        #[arg(long)]
        checkpoints: PathBuf,
    },
    /// Run the plan-declared verification checks for a running task.
    RunVerification(Box<TaskVerificationArgs>),
    /// Create and inspect isolated task worktrees.
    Workspace {
        #[command(subcommand)]
        command: TaskWorkspaceCommand,
    },
    /// Verify the complete task ledger hash chain and lifecycle history.
    Verify {
        /// Path to the persistent task ledger.
        #[arg(long)]
        store: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
enum TaskWorkspaceCommand {
    /// Create a detached task worktree and durably audit its creation.
    Create {
        /// Source Git repository.
        #[arg(long)]
        repository: PathBuf,
        /// Existing private directory that will contain task worktrees.
        #[arg(long)]
        parent: PathBuf,
        /// Persistent task identifier.
        #[arg(long)]
        task_id: String,
        /// Full Git commit object ID to pin as the workspace base.
        #[arg(long)]
        base_revision: String,
        /// Stable workspace identifier.
        #[arg(long)]
        workspace_id: String,
        /// Audit log path; its parent directory must already exist.
        #[arg(long)]
        audit_log: PathBuf,
        /// Private durable task-to-workspace registry file.
        #[arg(long)]
        registry: PathBuf,
    },
    /// Reopen and inspect an existing task worktree without modifying it.
    Inspect {
        /// Source Git repository.
        #[arg(long)]
        repository: PathBuf,
        /// Existing private directory containing task worktrees.
        #[arg(long)]
        parent: PathBuf,
        /// Persistent task identifier.
        #[arg(long)]
        task_id: String,
        /// Full Git commit object ID pinned when the workspace was created.
        #[arg(long)]
        base_revision: String,
        /// Stable workspace identifier.
        #[arg(long)]
        workspace_id: String,
        /// Private durable task-to-workspace registry file.
        #[arg(long)]
        registry: PathBuf,
    },
}

#[derive(Debug, Args)]
struct TaskVerificationArgs {
    /// Path to the persistent task ledger.
    #[arg(long)]
    store: PathBuf,
    /// Task UUID. The task must be running.
    #[arg(long)]
    task_id: String,
    /// Validated engineering plan JSON file.
    #[arg(long)]
    plan: PathBuf,
    /// Step ID within the validated plan.
    #[arg(long)]
    step: String,
    /// Local repository root to mount read-only in the sandbox.
    #[arg(long)]
    repository: PathBuf,
    /// Actor recorded for approval and completion events.
    #[arg(long)]
    actor: String,
    /// Optional bounded correlation identifier.
    #[arg(long)]
    correlation_id: Option<String>,
    /// Explicitly approve a pending high-risk verification request.
    #[arg(long)]
    approve_high_risk: bool,
    /// Audit log path. The parent directory must already exist.
    #[arg(long)]
    audit_log: PathBuf,
    /// Absolute path to bubblewrap.
    #[arg(long, default_value = "/usr/bin/bwrap")]
    bubblewrap_path: PathBuf,
    /// Absolute path to prlimit.
    #[arg(long, default_value = "/usr/bin/prlimit")]
    prlimit_path: PathBuf,
    /// Rust toolchain root containing cargo, rustc, rustfmt, rustdoc, cargo-fmt, and cargo-clippy.
    #[arg(long, default_value = "/opt/rust-toolchain")]
    toolchain_root: PathBuf,
    /// Optional read-only Cargo registry cache directory for offline verification.
    #[arg(long)]
    cargo_registry: Option<PathBuf>,
    /// Optional read-only Cargo git cache directory for offline verification.
    #[arg(long)]
    cargo_git: Option<PathBuf>,
    /// Maximum execution time in seconds.
    #[arg(long, default_value_t = 600)]
    timeout_seconds: u64,
    /// Maximum captured bytes per output stream.
    #[arg(long, default_value_t = 256 * 1024)]
    max_output_bytes: usize,
}

#[derive(Debug, Subcommand)]
enum PatchCommand {
    /// Propose a patch from a validated plan step and a bounded local repository snapshot.
    Propose {
        /// Explicitly allow sending the selected goal and redacted repository context to OpenAI.
        #[arg(long)]
        allow_external_provider: bool,
        /// Trusted operator classification for all repository context; non-public data is denied externally.
        #[arg(long, value_enum, default_value = "unknown")]
        source_classification: SourceClassificationArg,
        /// Validated engineering plan JSON file.
        #[arg(long)]
        plan: PathBuf,
        /// Step ID within the validated plan to propose a patch for.
        #[arg(long)]
        step: String,
        /// Local repository root to inspect as bounded context.
        #[arg(long)]
        repository: PathBuf,
        /// OpenAI model identifier to request.
        #[arg(long)]
        model: String,
        /// Model context window in tokens, as documented by the model provider.
        #[arg(long)]
        context_window_tokens: u32,
        /// Model's maximum output token capacity.
        #[arg(long)]
        model_max_output_tokens: u32,
        /// Maximum tokens requested for the patch response.
        #[arg(long, default_value_t = 2_048)]
        max_output_tokens: u32,
        /// Explicitly approve a high-risk plan step.
        #[arg(long)]
        approve_high_risk: bool,
        /// Audit log path. The parent directory must already exist.
        #[arg(long)]
        audit_log: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
enum DocsCommand {
    /// Build a heading and provenance index from a Markdown stream.
    IndexMarkdown {
        /// Repository-relative Markdown path used as provenance.
        #[arg(long)]
        path: PathBuf,
        /// Maximum number of document bytes to read from standard input.
        #[arg(long, default_value_t = DEFAULT_MAX_DOCUMENT_BYTES)]
        max_document_bytes: usize,
        /// Maximum number of sections to include in the index.
        #[arg(long, default_value_t = DEFAULT_MAX_SECTIONS)]
        max_sections: usize,
    },
}

#[derive(Debug, Subcommand)]
enum SourceCommand {
    /// Parse a Rust source stream and print its symbol/import inventory.
    AnalyzeRust {
        /// Repository-relative path used as source provenance.
        #[arg(long)]
        path: PathBuf,
        /// Maximum number of source bytes to read from standard input.
        #[arg(long, default_value_t = DEFAULT_MAX_SOURCE_BYTES)]
        max_source_bytes: usize,
    },
}

#[derive(Debug, Subcommand)]
enum RepositoryCommand {
    /// Inventory a local repository without reading source contents or following symlinks.
    Inspect {
        /// Repository directory to inspect.
        path: PathBuf,
        /// Maximum number of files to include in the inventory.
        #[arg(long, default_value_t = 100_000)]
        max_files: usize,
        /// Maximum path depth relative to the repository root.
        #[arg(long, default_value_t = 64)]
        max_depth: usize,
        /// Print every discovered file path.
        #[arg(long)]
        list_files: bool,
    },
}

const MAX_PLAN_FILE_BYTES: usize = 1024 * 1024;

fn read_bounded_file(path: &Path, max_bytes: usize) -> Result<String> {
    let before = fs::symlink_metadata(path)?;
    if !before.is_file() || before.file_type().is_symlink() {
        bail!("plan input must be a regular, non-symlink file");
    }

    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(path)?;
    let opened = file.metadata()?;
    if !opened.is_file() || opened.len() != before.len() {
        bail!("plan input changed while it was being opened");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if before.dev() != opened.dev() || before.ino() != opened.ino() || opened.nlink() > 1 {
            bail!("plan input must not be a hard link or replaced file");
        }
    }

    let mut bytes = Vec::with_capacity(opened.len().min(max_bytes as u64) as usize);
    file.take(max_bytes.saturating_add(1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > max_bytes || bytes.len() as u64 != opened.len() {
        bail!("plan input exceeds the configured byte limit or changed while reading");
    }
    String::from_utf8(bytes).map_err(|error| anyhow::anyhow!("plan input is not UTF-8: {error}"))
}

fn verification_approval_binding(
    plan_bytes: &[u8],
    step_id: &str,
    repository_root: &Path,
) -> String {
    let mut digest = Sha256::new();
    digest.update(b"DANAI_HIGH_RISK_VERIFICATION_APPROVAL_V1\\0");
    digest.update((plan_bytes.len() as u64).to_be_bytes());
    digest.update(plan_bytes);
    digest.update((step_id.len() as u64).to_be_bytes());
    digest.update(step_id.as_bytes());
    let repository_bytes = repository_root.as_os_str().as_encoded_bytes();
    digest.update((repository_bytes.len() as u64).to_be_bytes());
    digest.update(repository_bytes);
    format!("{:x}", digest.finalize())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let config = DanaiConfig::load(cli.config.as_deref())?;
    let app = Application::new(config)?;

    match cli.command {
        Command::Host { command } => match command {
            HostCommand::Serve {
                bind,
                allowed_origin,
            } => {
                let token = std::env::var("DANAI_HOST_TOKEN").map_err(|_| {
                    anyhow::anyhow!(
                        "DANAI_HOST_TOKEN must contain a random 32-byte-or-longer secret"
                    )
                })?;
                host::serve(&bind, &allowed_origin, &token)?;
            }
        },
        Command::Eval { command } => evaluation::run(command)?,
        Command::Status => {
            let status = app.status();
            println!("{} {}", status.name, status.version);
            println!("Workspace: {}", status.workspace_root);
            println!("Max parallel tasks: {}", status.max_parallel_tasks);
        }
        Command::Doctor => {
            let status = app.status();
            println!("DANAI configuration: valid");
            println!("Application: {}", status.name);
            println!("Workspace: {}", status.workspace_root);
        }
        Command::Repository { command } => match command {
            RepositoryCommand::Inspect {
                path,
                max_files,
                max_depth,
                list_files,
            } => {
                let inventory = RepositoryScanner::scan(
                    &path,
                    ScanOptions {
                        max_files,
                        max_depth,
                        max_elapsed_ms: 10_000,
                    },
                )?;

                println!("Repository: {}", inventory.root.display());
                println!("Files indexed: {}", inventory.total_files);
                println!("Total size: {} bytes", inventory.total_bytes);
                println!("Truncated: {}", inventory.truncated);
                println!(
                    "Languages: {}",
                    if inventory.languages.is_empty() {
                        "none detected".to_owned()
                    } else {
                        inventory
                            .languages
                            .iter()
                            .map(|language| format!("{language:?}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    }
                );

                if !inventory.manifest_files.is_empty() {
                    println!("Manifests:");
                    for manifest in &inventory.manifest_files {
                        println!("  {manifest}");
                    }
                }

                if list_files {
                    println!("Files:");
                    for file in &inventory.files {
                        println!("  {} ({} bytes)", file.path, file.size_bytes);
                    }
                }
            }
        },
        Command::Source { command } => match command {
            SourceCommand::AnalyzeRust {
                path,
                max_source_bytes,
            } => {
                if max_source_bytes == 0 {
                    bail!("max_source_bytes must be greater than zero");
                }

                let read_limit = max_source_bytes.saturating_add(1) as u64;
                let mut source = String::new();
                std::io::stdin()
                    .take(read_limit)
                    .read_to_string(&mut source)?;

                let analysis = analyze_rust_source(&path, &source, max_source_bytes)?;
                println!("Source: {}", analysis.path);
                println!("Lines: {}", analysis.line_count);
                println!("Imports:");
                if analysis.imports.is_empty() {
                    println!("  none");
                } else {
                    for import in &analysis.imports {
                        println!("  {import}");
                    }
                }
                println!("Symbols:");
                if analysis.symbols.is_empty() {
                    println!("  none");
                } else {
                    for symbol in &analysis.symbols {
                        println!(
                            "  {:?} {} ({:?}, lines {}-{})",
                            symbol.kind,
                            symbol.name,
                            symbol.visibility,
                            symbol.line_start,
                            symbol.line_end
                        );
                    }
                }
            }
        },
        Command::Context { command } => match command {
            ContextCommand::Build {
                path,
                max_files,
                max_file_bytes,
                max_total_bytes,
                max_depth,
            } => {
                let context = build_repository_context(
                    &path,
                    ContextOptions {
                        max_files,
                        max_file_bytes,
                        max_total_bytes,
                        max_depth,
                        max_elapsed_ms: 10_000,
                    },
                )?;
                println!("{}", serde_json::to_string_pretty(&context)?);
            }
        },
        Command::Audit { command } => match command {
            AuditCommand::Verify { path } => {
                let verification = AuditLog::verify(&path)?;
                println!("Audit log: {}", path.display());
                println!("Records verified: {}", verification.record_count);
                println!("Head SHA-256: {}", verification.head_hash);
            }
        },
        Command::Task { command } => match command {
            TaskCommand::Create {
                store: store_path,
                description,
                actor,
                correlation_id,
            } => {
                let store = TaskStore::open(&store_path)?;
                let task = store.create(description, actor, correlation_id)?;
                println!("{}", serde_json::to_string_pretty(&task)?);
            }
            TaskCommand::List { store: store_path } => {
                let store = TaskStore::open_existing(&store_path)?;
                let tasks = store.list()?;
                println!("{}", serde_json::to_string_pretty(&tasks)?);
            }
            TaskCommand::Get {
                store: store_path,
                task_id,
            } => {
                let task_id: TaskId = task_id
                    .parse()
                    .map_err(|_| anyhow::anyhow!("task_id must be a valid UUID"))?;
                let store = TaskStore::open_existing(&store_path)?;
                let task = store.get(task_id)?;
                println!("{}", serde_json::to_string_pretty(&task)?);
            }
            TaskCommand::Transition {
                store: store_path,
                task_id,
                event,
                actor,
                correlation_id,
            } => {
                let task_id: TaskId = task_id
                    .parse()
                    .map_err(|_| anyhow::anyhow!("task_id must be a valid UUID"))?;
                let store = TaskStore::open_existing(&store_path)?;
                let task = store.transition(task_id, event.into(), actor, correlation_id)?;
                println!("{}", serde_json::to_string_pretty(&task)?);
            }
            TaskCommand::Recover {
                store: store_path,
                checkpoints: checkpoint_path,
            } => {
                let store = TaskStore::open_existing(&store_path)?;
                let checkpoints = TaskCheckpointStore::open(&checkpoint_path)?;
                let recovered = PlanOrchestrator::recover_running_tasks(&store, &checkpoints)?;
                let tasks = recovered
                    .into_iter()
                    .map(|(task, scheduler)| {
                        let in_flight_steps: Vec<_> = scheduler
                            .step_states()
                            .iter()
                            .filter_map(|(step_id, state)| {
                                matches!(state, StepState::Running { .. })
                                    .then_some(step_id.clone())
                            })
                            .collect();
                        let requires_side_effect_reconciliation = !in_flight_steps.is_empty();
                        serde_json::json!({
                            "task": task,
                            "run_status": scheduler.status(),
                            "step_states": scheduler.step_states(),
                            "in_flight_steps": in_flight_steps,
                            "requires_side_effect_reconciliation": requires_side_effect_reconciliation,
                        })
                    })
                    .collect::<Vec<_>>();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "recovered_task_count": tasks.len(),
                        "tasks": tasks,
                        "dispatch_resumed": false,
                        "operator_action": "Reconcile every in-flight side effect before redispatching or completing its step.",
                    }))?
                );
            }
            TaskCommand::Workspace { command } => match command {
                TaskWorkspaceCommand::Create {
                    repository,
                    parent,
                    task_id,
                    base_revision,
                    workspace_id,
                    audit_log,
                    registry,
                } => {
                    let binding = WorkspaceBinding {
                        task_id,
                        base_revision,
                        workspace_id,
                    };
                    let registry = WorkspaceRegistry::open(&registry)?;
                    registry.register(&binding)?;
                    let audit = AuditLog::open(&audit_log)?;
                    let worktree =
                        GitWorktree::create_audited(&repository, &parent, binding, &audit)?;
                    let state = worktree.inspect()?;
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "path": worktree.path(),
                            "binding": worktree.binding(),
                            "state": state,
                            "created": true,
                        }))?
                    );
                }
                TaskWorkspaceCommand::Inspect {
                    repository,
                    parent,
                    task_id,
                    base_revision,
                    workspace_id,
                    registry,
                } => {
                    let binding = WorkspaceBinding {
                        task_id,
                        base_revision,
                        workspace_id,
                    };
                    let registry = WorkspaceRegistry::open(&registry)?;
                    let registered = registry.get(&binding.task_id)?;
                    if registered != binding {
                        bail!(
                            "supplied workspace identity does not match the durable task registry"
                        );
                    }
                    let worktree = GitWorktree::open_existing(&repository, &parent, registered)?;
                    let state = worktree.inspect()?;
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "path": worktree.path(),
                            "binding": worktree.binding(),
                            "state": state,
                            "created": false,
                        }))?
                    );
                }
            },
            TaskCommand::RunVerification(args) => {
                let TaskVerificationArgs {
                    store: store_path,
                    task_id,
                    plan: plan_path,
                    step: step_id,
                    repository,
                    actor,
                    correlation_id,
                    approve_high_risk,
                    audit_log,
                    bubblewrap_path,
                    prlimit_path,
                    toolchain_root,
                    cargo_registry,
                    cargo_git,
                    timeout_seconds,
                    max_output_bytes,
                } = *args;
                let task_id: TaskId = task_id
                    .parse()
                    .map_err(|_| anyhow::anyhow!("task_id must be a valid UUID"))?;
                let store = TaskStore::open_existing(&store_path)?;
                let task = store.get(task_id)?;
                let repository_root = repository.canonicalize()?;
                if !repository_root.is_dir() {
                    bail!("repository path must resolve to a directory");
                }

                let plan_input = read_bounded_file(&plan_path, MAX_PLAN_FILE_BYTES)?;
                let plan: EngineeringPlan = serde_json::from_str(&plan_input)?;
                plan.validate()?;
                let step = plan
                    .steps
                    .iter()
                    .find(|candidate| candidate.id == step_id)
                    .ok_or_else(|| {
                        anyhow::anyhow!("step ID is not present in the validated plan")
                    })?;
                if !step.dependencies.is_empty() {
                    bail!(
                        "task-scoped verification does not execute plan dependencies; run dependency steps separately before selecting a dependency-free step"
                    );
                }

                let approval_binding = if step.risk == RiskLevel::High {
                    if correlation_id.is_some() {
                        bail!(
                            "--correlation-id is reserved for the plan-and-step approval binding on high-risk verification"
                        );
                    }
                    Some(verification_approval_binding(
                        plan_input.as_bytes(),
                        &step.id,
                        &repository_root,
                    ))
                } else {
                    None
                };
                let task_correlation_id = approval_binding.clone().or(correlation_id);

                if step.risk == RiskLevel::High {
                    match (task.status, approve_high_risk) {
                        (TaskStatus::Running, false) => {
                            let awaiting_approval = store.transition(
                                task_id,
                                TaskEvent::RequireApproval,
                                actor,
                                task_correlation_id.clone(),
                            )?;
                            println!(
                                "{}",
                                serde_json::to_string_pretty(&serde_json::json!({
                                    "task": awaiting_approval,
                                    "verification_started": false,
                                    "approval_required": true,
                                    "approval_binding": approval_binding,
                                }))?
                            );
                            return Ok(());
                        }
                        (TaskStatus::AwaitingApproval, false) => {
                            let latest = store.latest_transition(task_id)?;
                            if !latest.as_ref().is_some_and(|event| {
                                event.event == TaskEvent::RequireApproval
                                    && event.correlation_id.as_deref()
                                        == approval_binding.as_deref()
                            }) {
                                bail!(
                                    "task is awaiting approval for a different plan or step; this request cannot reuse that approval"
                                );
                            }
                            println!(
                                "{}",
                                serde_json::to_string_pretty(&serde_json::json!({
                                    "task": task,
                                    "verification_started": false,
                                    "approval_required": true,
                                    "approval_binding": approval_binding,
                                }))?
                            );
                            return Ok(());
                        }
                        (TaskStatus::AwaitingApproval, true) => {
                            let latest = store.latest_transition(task_id)?;
                            if !latest.as_ref().is_some_and(|event| {
                                event.event == TaskEvent::RequireApproval
                                    && event.correlation_id.as_deref()
                                        == approval_binding.as_deref()
                            }) {
                                bail!(
                                    "task is awaiting approval for a different plan or step; this request cannot reuse that approval"
                                );
                            }
                            store.transition(
                                task_id,
                                TaskEvent::Approve,
                                actor.clone(),
                                task_correlation_id.clone(),
                            )?;
                        }
                        (TaskStatus::Running, true) => {
                            bail!(
                                "high-risk verification must first enter awaiting_approval; rerun without --approve-high-risk to record the approval request"
                            );
                        }
                        _ => bail!("task must be running before verification can be requested"),
                    }
                } else if task.status != TaskStatus::Running {
                    bail!("task must be running before verification can execute");
                }

                let _validated_completion = TaskAuditEvent::new(
                    task_id,
                    TaskStatus::Running,
                    TaskEvent::Succeed,
                    actor.clone(),
                    0,
                    task_correlation_id.clone(),
                )?;

                let mut policy = PolicySession::new(Policy::default())?;
                let mut authorizations = Vec::with_capacity(step.verification.len());
                for check in &step.verification {
                    let authorization = policy.authorize(
                        step,
                        &AuthorizationRequest {
                            action: ActionKind::RunVerification,
                            target_path: None,
                            patch_bytes: 0,
                            high_risk_approved: approve_high_risk,
                            patch_application_approved: false,
                            verification: Some(*check),
                        },
                    )?;
                    authorizations.push(authorization);
                }

                let worker = VerificationWorker::new(SandboxConfig {
                    bubblewrap_path,
                    prlimit_path,
                    toolchain_root,
                    cargo_registry,
                    cargo_git,
                    timeout: Duration::from_secs(timeout_seconds),
                    max_output_bytes,
                })?;
                let audit = AuditLog::open(&audit_log)?;
                let mut all_success = true;
                let mut results = Vec::with_capacity(authorizations.len());

                for authorization in authorizations {
                    let result = match worker.run_verification_audited(
                        &repository_root,
                        authorization,
                        &audit,
                    ) {
                        Ok(result) => result,
                        Err(error) => {
                            if let Err(transition_error) = store.transition(
                                task_id,
                                TaskEvent::Fail,
                                actor.clone(),
                                task_correlation_id.clone(),
                            ) {
                                bail!(
                                    "verification failed: {error}; task failure could not be recorded: {transition_error}"
                                );
                            }
                            return Err(error.into());
                        }
                    };
                    all_success &= result.success;
                    results.push(serde_json::json!({
                        "check": result.check,
                        "success": result.success,
                        "exit_code": result.exit_code,
                        "timed_out": result.timed_out,
                        "elapsed_ms": result.elapsed.as_millis(),
                        "stdout": result.stdout,
                        "stderr": result.stderr,
                        "output_truncated": result.output_truncated,
                    }));
                }

                let completed_task = store.transition(
                    task_id,
                    if all_success {
                        TaskEvent::Succeed
                    } else {
                        TaskEvent::Fail
                    },
                    actor,
                    task_correlation_id,
                )?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "task": completed_task,
                        "step_id": &step.id,
                        "repository": repository_root.display().to_string(),
                        "sandboxed": true,
                        "network_enabled": false,
                        "repository_writable": false,
                        "results": results,
                    }))?
                );
                if !all_success {
                    bail!("one or more policy-authorized verification checks failed");
                }
            }
            TaskCommand::Verify { store: store_path } => {
                let store = TaskStore::open_existing(&store_path)?;
                let verification = store.verify()?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "record_count": verification.record_count,
                        "task_count": verification.task_count,
                        "head_hash": verification.head_hash,
                    }))?
                );
            }
        },
        Command::Plan { command } => match command {
            PlanCommand::Validate { max_input_bytes } => {
                if max_input_bytes == 0 {
                    bail!("max_input_bytes must be greater than zero");
                }

                let read_limit = max_input_bytes.saturating_add(1) as u64;
                let mut input = String::new();
                std::io::stdin()
                    .take(read_limit)
                    .read_to_string(&mut input)?;
                if input.len() > max_input_bytes {
                    bail!("plan JSON exceeds the configured byte limit");
                }

                let plan: EngineeringPlan = serde_json::from_str(&input)?;
                plan.validate()?;
                let order = plan.topological_order()?;
                println!("Plan: {}", plan.goal);
                println!("Steps: {}", plan.steps.len());
                println!("Max parallel steps: {}", plan.max_parallel_steps);
                println!("Execution order:");
                for (index, step_id) in order.iter().enumerate() {
                    println!("  {}. {step_id}", index + 1);
                }
            }
            PlanCommand::Propose {
                allow_external_provider,
                model,
                context_window_tokens,
                model_max_output_tokens,
                max_output_tokens,
                audit_log,
                max_goal_bytes,
            } => {
                if !allow_external_provider {
                    bail!(
                        "external provider use is disabled; pass --allow-external-provider to send the goal to OpenAI"
                    );
                }
                if context_window_tokens == 0
                    || model_max_output_tokens == 0
                    || model_max_output_tokens > context_window_tokens
                {
                    bail!("model token limits are invalid");
                }
                if max_output_tokens == 0 || max_output_tokens > model_max_output_tokens {
                    bail!("max_output_tokens must be within the model's output capacity");
                }
                if max_goal_bytes == 0 || max_goal_bytes > danai_runtime::DEFAULT_MAX_GOAL_BYTES {
                    bail!(
                        "max_goal_bytes must be between 1 and {}",
                        danai_runtime::DEFAULT_MAX_GOAL_BYTES
                    );
                }

                let read_limit = max_goal_bytes.saturating_add(1) as u64;
                let mut goal = String::new();
                std::io::stdin()
                    .take(read_limit)
                    .read_to_string(&mut goal)?;
                if goal.len() > max_goal_bytes {
                    bail!("goal exceeds the configured byte limit");
                }
                if goal.trim().is_empty() {
                    bail!("goal must not be empty");
                }

                let descriptor = ModelDescriptor {
                    id: model,
                    context_window_tokens,
                    max_output_tokens: model_max_output_tokens,
                    capabilities: ModelCapabilities {
                        streaming: false,
                        tool_calling: false,
                        vision: false,
                        json_mode: false,
                    },
                };
                let transport = Arc::new(OpenAiHttpTransport::new()?);
                let authorization = authorize_openai_external_processing(allow_external_provider)?;
                let provider = OpenAiResponsesProvider::from_env(
                    descriptor.clone(),
                    transport,
                    authorization,
                )?;
                let client = ModelClient::new(Arc::new(provider));
                let runtime = AgentRuntime::new(
                    client,
                    descriptor.id.clone(),
                    RuntimeLimits {
                        max_goal_bytes,
                        max_output_tokens,
                    },
                )
                .map_err(|error| anyhow::anyhow!(error.to_string()))?;
                let audit = AuditLog::open(&audit_log)?;
                let proposal = runtime
                    .propose_plan_audited(&goal, &audit)
                    .map_err(|error| anyhow::anyhow!(error.to_string()))?;

                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "provider": proposal.provider,
                        "model": proposal.model,
                        "usage": proposal.usage,
                        "plan": proposal.plan,
                    }))?
                );
            }
            PlanCommand::Verify {
                plan: plan_path,
                step: step_id,
                repository,
                approve_high_risk,
                audit_log,
                bubblewrap_path,
                prlimit_path,
                toolchain_root,
                cargo_registry,
                cargo_git,
                timeout_seconds,
                max_output_bytes,
            } => {
                let plan_input = read_bounded_file(&plan_path, MAX_PLAN_FILE_BYTES)?;
                let plan: EngineeringPlan = serde_json::from_str(&plan_input)?;
                plan.validate()?;
                let step = plan
                    .steps
                    .iter()
                    .find(|candidate| candidate.id == step_id)
                    .ok_or_else(|| {
                        anyhow::anyhow!("step ID is not present in the validated plan")
                    })?;

                let mut policy = PolicySession::new(Policy::default())?;
                let mut authorizations = Vec::with_capacity(step.verification.len());
                for check in &step.verification {
                    let authorization = policy.authorize(
                        step,
                        &AuthorizationRequest {
                            action: ActionKind::RunVerification,
                            target_path: None,
                            patch_bytes: 0,
                            high_risk_approved: approve_high_risk,
                            patch_application_approved: false,
                            verification: Some(*check),
                        },
                    )?;
                    authorizations.push(authorization);
                }

                let worker = VerificationWorker::new(SandboxConfig {
                    bubblewrap_path,
                    prlimit_path,
                    toolchain_root,
                    cargo_registry,
                    cargo_git,
                    timeout: Duration::from_secs(timeout_seconds),
                    max_output_bytes,
                })?;
                let audit = AuditLog::open(&audit_log)?;
                let mut all_success = true;
                let mut results = Vec::with_capacity(authorizations.len());

                for authorization in authorizations {
                    let result =
                        worker.run_verification_audited(&repository, authorization, &audit)?;
                    all_success &= result.success;
                    results.push(serde_json::json!({
                        "check": result.check,
                        "success": result.success,
                        "exit_code": result.exit_code,
                        "timed_out": result.timed_out,
                        "elapsed_ms": result.elapsed.as_millis(),
                        "stdout": result.stdout,
                        "stderr": result.stderr,
                        "output_truncated": result.output_truncated,
                    }));
                }

                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "step_id": &step.id,
                        "repository": repository.display().to_string(),
                        "sandboxed": true,
                        "network_enabled": false,
                        "repository_writable": false,
                        "results": results,
                    }))?
                );
                if !all_success {
                    bail!("one or more policy-authorized verification checks failed");
                }
            }
        },
        Command::Patch { command } => match command {
            PatchCommand::Propose {
                allow_external_provider,
                source_classification,
                plan: plan_path,
                step: step_id,
                repository,
                model,
                context_window_tokens,
                model_max_output_tokens,
                max_output_tokens,
                approve_high_risk,
                audit_log,
            } => {
                if !allow_external_provider {
                    bail!(
                        "external provider use is disabled; pass --allow-external-provider to send the goal and repository context to OpenAI"
                    );
                }
                if context_window_tokens == 0
                    || model_max_output_tokens == 0
                    || model_max_output_tokens > context_window_tokens
                {
                    bail!("model token limits are invalid");
                }
                if max_output_tokens == 0
                    || max_output_tokens > model_max_output_tokens
                    || max_output_tokens > MAX_PATCH_OUTPUT_TOKENS
                {
                    bail!("max_output_tokens must be within the model and patch proposal limits");
                }

                let plan_input = read_bounded_file(&plan_path, MAX_PLAN_FILE_BYTES)?;
                let plan: EngineeringPlan = serde_json::from_str(&plan_input)?;
                plan.validate()?;
                let step = plan
                    .steps
                    .iter()
                    .find(|candidate| candidate.id == step_id)
                    .ok_or_else(|| {
                        anyhow::anyhow!("step ID is not present in the validated plan")
                    })?;

                let descriptor = ModelDescriptor {
                    id: model,
                    context_window_tokens,
                    max_output_tokens: model_max_output_tokens,
                    capabilities: ModelCapabilities {
                        streaming: false,
                        tool_calling: false,
                        vision: false,
                        json_mode: false,
                    },
                };
                let transport = Arc::new(OpenAiHttpTransport::new()?);
                let authorization = authorize_openai_external_processing(allow_external_provider)?;
                let provider = OpenAiResponsesProvider::from_env(
                    descriptor.clone(),
                    transport,
                    authorization,
                )?;
                let client = ModelClient::new(Arc::new(provider));
                let mut policy = PolicySession::new(Policy {
                    allow_external_model_processing: allow_external_provider,
                    ..Policy::default()
                })?;
                let audit = AuditLog::open(&audit_log)?;
                let request = PatchProposalRequest {
                    model: &descriptor.id,
                    goal: &plan.goal,
                    repository_context: "",
                    source_classification: source_classification.into(),
                    step,
                    high_risk_approved: approve_high_risk,
                    max_output_tokens,
                };
                let proposal = propose_patch_from_repository_audited(
                    &client,
                    request,
                    &repository,
                    ContextOptions::default(),
                    &mut policy,
                    &audit,
                )?;

                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "provider": proposal.provider,
                        "model": proposal.model,
                        "usage": proposal.usage,
                        "patch": proposal.patch,
                        "review": {
                            "patch_bytes": proposal.review.patch_bytes,
                            "total_additions": proposal.review.total_additions,
                            "total_deletions": proposal.review.total_deletions,
                            "total_hunks": proposal.review.total_hunks,
                            "files": proposal.review.files.iter().map(|file| serde_json::json!({
                                "path": &file.path,
                                "additions": file.additions,
                                "deletions": file.deletions,
                                "hunks": file.hunks,
                            })).collect::<Vec<_>>(),
                        },
                        "applied": false,
                    }))?
                );
            }
        },
        Command::Docs { command } => match command {
            DocsCommand::IndexMarkdown {
                path,
                max_document_bytes,
                max_sections,
            } => {
                if max_document_bytes == 0 {
                    bail!("max_document_bytes must be greater than zero");
                }
                if max_sections == 0 {
                    bail!("max_sections must be greater than zero");
                }

                let read_limit = max_document_bytes.saturating_add(1) as u64;
                let mut markdown = String::new();
                std::io::stdin()
                    .take(read_limit)
                    .read_to_string(&mut markdown)?;

                let index = index_markdown(&path, &markdown, max_document_bytes, max_sections)?;
                println!("Document: {}", index.path);
                println!("Bytes: {}", index.byte_length);
                println!("Sections: {}", index.sections.len());
                println!("Truncated: {}", index.truncated);
                for section in &index.sections {
                    let level = section
                        .heading_level
                        .map_or_else(|| "preamble".to_owned(), |value| format!("h{value}"));
                    println!(
                        "  {} [{}] lines {}-{}: {}",
                        section.id, level, section.line_start, section.line_end, section.title
                    );
                }
            }
        },
    }

    Ok(())
}
