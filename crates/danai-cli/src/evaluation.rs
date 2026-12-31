//! Command-line workflow for importing and inspecting reproducible evaluation evidence.

use anyhow::{Context, Result, bail};
use clap::{Subcommand, ValueEnum};
use danai_audit::AuditLog;
use danai_core::evaluation::{
    BenchmarkCategory, BenchmarkFixture, BenchmarkFixtureSet, BenchmarkManifest,
    EvaluationComparison, EvaluationRun, MAX_BENCHMARK_FIXTURE_BYTES,
    MAX_BENCHMARK_FIXTURE_SET_BYTES,
};
use danai_evaluation_runner::{
    EvaluationRunnerOptions, MAX_EVALUATION_RUN_TASKS, SandboxedPatchEvaluationOptions,
    evaluate_patch_in_sandbox, run_benchmark_with_patch_outputs,
};
use danai_evaluation_store::{
    EvaluationStore, SandboxVerificationCheckKind, SandboxVerificationCheckResult,
    SandboxVerificationEvidence,
};
use danai_model::ModelClient;
use danai_planner::{PathScope, VerificationCheck};
use danai_provider_openai::{http::OpenAiHttpTransport, responses::OpenAiResponsesProvider};
use danai_worker::SandboxConfig;
use danai_workspace::WorkspaceBinding;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

const MAX_EVALUATION_INPUT_BYTES: u64 = 16 * 1024 * 1024;
const MAX_EVALUATION_FIXTURE_DIRECTORY_TASKS: usize = MAX_EVALUATION_RUN_TASKS;

#[derive(Debug, Subcommand)]
pub enum EvaluationCommand {
    /// Validate and register an immutable, hash-pinned benchmark manifest.
    RegisterManifest {
        /// Private append-only evaluation ledger.
        #[arg(long)]
        ledger: PathBuf,
        /// JSON benchmark manifest.
        #[arg(long)]
        manifest: PathBuf,
    },
    /// Validate and persist a completed run against a registered manifest.
    RecordRun {
        /// Existing private append-only evaluation ledger.
        #[arg(long)]
        ledger: PathBuf,
        /// JSON evaluation run containing one result for every manifest task.
        #[arg(long)]
        run: PathBuf,
    },
    /// Recompute a report from one stored run.
    Report {
        /// Existing private append-only evaluation ledger.
        #[arg(long)]
        ledger: PathBuf,
        /// SHA-256 run ID returned by record-run.
        #[arg(long)]
        run_id: String,
    },
    /// Compare two stored runs pinned to the same manifest.
    Compare {
        /// Existing private append-only evaluation ledger.
        #[arg(long)]
        ledger: PathBuf,
        /// Baseline SHA-256 run ID.
        #[arg(long)]
        baseline_run_id: String,
        /// Candidate SHA-256 run ID.
        #[arg(long)]
        candidate_run_id: String,
        /// Score drop, in basis points, tolerated before a task is marked regressed.
        #[arg(long, default_value_t = 0)]
        regression_threshold_basis_points: u16,
    },
    /// Verify the evaluation ledger hash chain and report stored record counts.
    Verify {
        /// Existing private append-only evaluation ledger.
        #[arg(long)]
        ledger: PathBuf,
    },
    /// Execute every task in a pinned manifest and persist measured evidence.
    Run {
        /// Existing ledger containing the registered benchmark manifest.
        #[arg(long)]
        ledger: PathBuf,
        /// Registered manifest SHA-256 returned by register-manifest.
        #[arg(long)]
        manifest_sha256: String,
        /// Directory containing `task-id.input` and `task-id.rubric.json` fixture files.
        #[arg(long)]
        fixtures: PathBuf,
        /// Explicitly permit sending fixture inputs to the OpenAI API.
        #[arg(long)]
        allow_external_provider: bool,
        /// Confirm every fixture input is public and approved for external processing.
        #[arg(long)]
        confirm_fixtures_are_public: bool,
        /// OpenAI model identifier.
        #[arg(long)]
        model: String,
        /// Model context window in tokens, as documented by the provider.
        #[arg(long)]
        context_window_tokens: u32,
        /// Maximum output token capacity of the model.
        #[arg(long)]
        model_max_output_tokens: u32,
        /// Maximum output tokens requested for each task.
        #[arg(long, default_value_t = 1_024)]
        max_output_tokens: u32,
        /// Exact model/provider revision identifier supplied by the operator.
        #[arg(long)]
        model_revision: String,
        /// Retrieval configuration revision, or 'none' when retrieval is disabled.
        #[arg(long, default_value = "none")]
        retrieval_revision: String,
        /// Toolchain revision used by the benchmark environment.
        #[arg(long)]
        toolchain_revision: String,
        /// Maximum manifest task count accepted for this run.
        #[arg(long, default_value_t = 100)]
        max_tasks: usize,
        /// Estimated micro-USD per 1,000 input tokens; zero leaves cost unconfigured.
        #[arg(long, default_value_t = 0)]
        input_cost_microusd_per_1k_tokens: u64,
        /// Estimated micro-USD per 1,000 output tokens; zero leaves cost unconfigured.
        #[arg(long, default_value_t = 0)]
        output_cost_microusd_per_1k_tokens: u64,
        /// Existing private directory (mode 0700 on Unix) for exact patch-correctness model outputs.
        #[arg(long)]
        patch_output_dir: Option<PathBuf>,
    },
    /// Apply a model-generated patch to a disposable snapshot and run typed sandbox checks.
    VerifyPatch {
        /// Existing evaluation ledger containing the provider-backed run.
        #[arg(long)]
        ledger: PathBuf,
        /// Stored run ID returned by `danai eval run`.
        #[arg(long)]
        run_id: String,
        /// Patch-correctness task ID within the pinned manifest.
        #[arg(long)]
        task_id: String,
        /// File containing the exact model response bytes (must match response_sha256).
        #[arg(long)]
        patch: PathBuf,
        /// Source Git repository containing the pinned base commit.
        #[arg(long)]
        repository: PathBuf,
        /// Existing private directory (mode 0700) for detached worktrees and scratch copies.
        #[arg(long)]
        workspace_parent: PathBuf,
        /// Full hexadecimal Git commit object ID for the evaluation base.
        #[arg(long)]
        base_revision: String,
        /// Allowed repository-relative path scope; repeat for multiple scopes.
        #[arg(long = "path-scope", required = true, action = clap::ArgAction::Append)]
        path_scopes: Vec<String>,
        /// Typed Cargo verification check; repeat to run multiple checks.
        #[arg(long = "check", value_enum, required = true, action = clap::ArgAction::Append)]
        checks: Vec<VerificationCheckArg>,
        /// Explicit approval for the high-risk patch verification step.
        #[arg(long)]
        approve_high_risk: bool,
        /// Separate explicit approval to materialize the patch in the disposable workspace.
        #[arg(long)]
        approve_patch_application: bool,
        /// Audit log path. Its parent directory must already exist.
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
        /// Maximum execution time in seconds per check.
        #[arg(long, default_value_t = 600)]
        timeout_seconds: u64,
        /// Maximum captured bytes per output stream.
        #[arg(long, default_value_t = 256 * 1024)]
        max_output_bytes: usize,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum VerificationCheckArg {
    #[value(name = "cargo-fmt")]
    Fmt,
    #[value(name = "cargo-check")]
    Check,
    #[value(name = "cargo-clippy")]
    Clippy,
    #[value(name = "cargo-test")]
    Test,
}

impl From<VerificationCheckArg> for VerificationCheck {
    fn from(value: VerificationCheckArg) -> Self {
        match value {
            VerificationCheckArg::Fmt => Self::CargoFmt,
            VerificationCheckArg::Check => Self::CargoCheck,
            VerificationCheckArg::Clippy => Self::CargoClippy,
            VerificationCheckArg::Test => Self::CargoTest,
        }
    }
}

fn verification_check_kind(value: VerificationCheck) -> SandboxVerificationCheckKind {
    match value {
        VerificationCheck::CargoFmt => SandboxVerificationCheckKind::CargoFmt,
        VerificationCheck::CargoCheck => SandboxVerificationCheckKind::CargoCheck,
        VerificationCheck::CargoClippy => SandboxVerificationCheckKind::CargoClippy,
        VerificationCheck::CargoTest => SandboxVerificationCheckKind::CargoTest,
    }
}

/// Execute one evaluation evidence operation and print its structured result as JSON.
pub fn run(command: EvaluationCommand) -> Result<()> {
    let output = execute(command)?;
    println!("{}", serde_json::to_string_pretty(&output)?);
    Ok(())
}

fn execute(command: EvaluationCommand) -> Result<Value> {
    match command {
        EvaluationCommand::RegisterManifest { ledger, manifest } => {
            let manifest: BenchmarkManifest = read_json_file(&manifest)?;
            manifest.validate()?;
            let dataset_id = manifest.dataset_id.clone();
            let dataset_version = manifest.dataset_version.clone();
            let store = EvaluationStore::open(&ledger)?;
            let manifest_sha256 = store.register_manifest(manifest)?;
            Ok(json!({
                "registered": true,
                "dataset_id": dataset_id,
                "dataset_version": dataset_version,
                "manifest_sha256": manifest_sha256,
            }))
        }
        EvaluationCommand::RecordRun { ledger, run } => {
            let run: EvaluationRun = read_json_file(&run)?;
            let manifest_sha256 = run.manifest_sha256.clone();
            let store = EvaluationStore::open_existing(&ledger)?;
            let run_id = store.record_run(run)?;
            Ok(json!({
                "recorded": true,
                "run_id": run_id,
                "manifest_sha256": manifest_sha256,
            }))
        }
        EvaluationCommand::Report { ledger, run_id } => {
            let store = EvaluationStore::open_existing(&ledger)?;
            let run = store.get_run(&run_id)?;
            let report = store.report(&run_id)?;
            let sandbox_verifications = store.sandbox_verifications(&run_id)?;
            Ok(json!({
                "run_id": run_id,
                "manifest_sha256": run.manifest_sha256,
                "configuration": run.configuration,
                "report": report,
                "sandbox_verifications": sandbox_verifications,
            }))
        }
        EvaluationCommand::Compare {
            ledger,
            baseline_run_id,
            candidate_run_id,
            regression_threshold_basis_points,
        } => {
            let store = EvaluationStore::open_existing(&ledger)?;
            let baseline = store.get_run(&baseline_run_id)?;
            let candidate = store.get_run(&candidate_run_id)?;
            if baseline.manifest_sha256 != candidate.manifest_sha256 {
                bail!("baseline and candidate runs must use the same pinned manifest");
            }
            let manifest = store.get_manifest(&baseline.manifest_sha256)?;
            let comparison = EvaluationComparison::compare(
                &baseline,
                &candidate,
                &manifest,
                regression_threshold_basis_points,
            )?;
            Ok(json!({
                "baseline_run_id": baseline_run_id,
                "candidate_run_id": candidate_run_id,
                "manifest_sha256": baseline.manifest_sha256,
                "regression_threshold_basis_points": regression_threshold_basis_points,
                "comparison": comparison,
            }))
        }
        EvaluationCommand::Verify { ledger } => {
            let store = EvaluationStore::open_existing(&ledger)?;
            let verification = store.verify()?;
            Ok(json!({
                "verified": true,
                "record_count": verification.record_count,
                "manifest_count": verification.manifest_count,
                "run_count": verification.run_count,
                "sandbox_verification_count": verification.sandbox_verification_count,
                "head_sha256": verification.head_hash,
            }))
        }
        EvaluationCommand::Run {
            ledger,
            manifest_sha256,
            fixtures,
            allow_external_provider,
            confirm_fixtures_are_public,
            model,
            context_window_tokens,
            model_max_output_tokens,
            max_output_tokens,
            model_revision,
            retrieval_revision,
            toolchain_revision,
            max_tasks,
            input_cost_microusd_per_1k_tokens,
            output_cost_microusd_per_1k_tokens,
            patch_output_dir,
        } => {
            if !allow_external_provider {
                bail!(
                    "external provider use is disabled; pass --allow-external-provider to send benchmark inputs to OpenAI"
                );
            }
            if !confirm_fixtures_are_public {
                bail!(
                    "benchmark fixtures may contain private or sensitive material; pass --confirm-fixtures-are-public only after verifying every input is approved for external processing"
                );
            }
            if context_window_tokens == 0
                || model_max_output_tokens == 0
                || model_max_output_tokens > context_window_tokens
                || max_output_tokens == 0
                || max_output_tokens > model_max_output_tokens
                || max_tasks == 0
                || max_tasks > MAX_EVALUATION_FIXTURE_DIRECTORY_TASKS
            {
                bail!("model token limits or task limits are invalid");
            }

            let store = EvaluationStore::open_existing(&ledger)?;
            let manifest = store.get_manifest(&manifest_sha256)?;
            if manifest.tasks.len() > max_tasks {
                bail!("manifest task count exceeds the configured --max-tasks limit");
            }
            let patch_task_count = manifest
                .tasks
                .iter()
                .filter(|task| task.category == BenchmarkCategory::PatchCorrectness)
                .count();
            match (patch_task_count, patch_output_dir.is_some()) {
                (0, true) => bail!(
                    "--patch-output-dir was supplied but the pinned manifest has no patch_correctness tasks"
                ),
                (count, false) if count > 0 => bail!(
                    "the pinned manifest contains {count} patch_correctness task(s); pass --patch-output-dir to save exact model patches securely"
                ),
                _ => {}
            }
            let fixture_set = read_fixture_set(&manifest, &fixtures)?;

            let descriptor = danai_model::ModelDescriptor {
                id: model.clone(),
                context_window_tokens,
                max_output_tokens: model_max_output_tokens,
                capabilities: danai_model::ModelCapabilities {
                    streaming: false,
                    tool_calling: false,
                    vision: false,
                    json_mode: false,
                },
            };
            let authorization =
                super::authorize_openai_external_processing(allow_external_provider)?;
            let transport = Arc::new(OpenAiHttpTransport::new()?);
            let provider = OpenAiResponsesProvider::from_env(descriptor, transport, authorization)?;
            let client = ModelClient::new(Arc::new(provider));
            let options = EvaluationRunnerOptions {
                model: model.clone(),
                model_revision,
                retrieval_revision,
                toolchain_revision,
                max_output_tokens,
                max_tasks,
                input_cost_microusd_per_1k_tokens,
                output_cost_microusd_per_1k_tokens,
            };
            let execution = run_benchmark_with_patch_outputs(
                &client,
                &manifest,
                &fixture_set,
                &options,
                patch_output_dir.is_some(),
            )?;
            let (run, patch_outputs) = execution.into_parts();
            let mut patch_artifacts = if patch_outputs.is_empty() {
                None
            } else {
                let output_dir = patch_output_dir.as_deref().ok_or_else(|| {
                    anyhow::anyhow!("patch outputs were captured without a patch output directory")
                })?;
                Some(write_patch_output_artifacts(
                    output_dir,
                    &run,
                    &patch_outputs,
                )?)
            };
            let report = run.report(&manifest)?;
            let run_id = store.record_run(run.clone())?;
            let patch_output_directory = patch_artifacts
                .as_ref()
                .map(|artifacts| artifacts.directory.display().to_string());
            let patch_output_files = patch_artifacts
                .as_ref()
                .map(PatchOutputArtifacts::file_records)
                .unwrap_or_default();
            if let Some(artifacts) = patch_artifacts.as_mut() {
                artifacts.retain();
            }
            Ok(json!({
                "recorded": true,
                "run_id": run_id,
                "manifest_sha256": run.manifest_sha256,
                "configuration": run.configuration,
                "report": report,
                "raw_model_output_persisted_to_ledger": false,
                "patch_output_directory": patch_output_directory,
                "patch_outputs": patch_output_files,
                "scoring": "deterministic_term_checks_with_optional_exact_citation_metrics",
            }))
        }
        EvaluationCommand::VerifyPatch {
            ledger,
            run_id,
            task_id,
            patch,
            repository,
            workspace_parent,
            base_revision,
            path_scopes,
            checks,
            approve_high_risk,
            approve_patch_application,
            audit_log,
            bubblewrap_path,
            prlimit_path,
            toolchain_root,
            cargo_registry,
            cargo_git,
            timeout_seconds,
            max_output_bytes,
        } => {
            if !approve_high_risk || !approve_patch_application {
                bail!(
                    "sandboxed patch verification requires both --approve-high-risk and --approve-patch-application"
                );
            }
            if timeout_seconds == 0
                || timeout_seconds > 900
                || max_output_bytes == 0
                || max_output_bytes > 1024 * 1024
            {
                bail!("verification timeout or output limit is outside the supported range");
            }

            let store = EvaluationStore::open_existing(&ledger)?;
            let run = store.get_run(&run_id)?;
            let manifest = store.get_manifest(&run.manifest_sha256)?;
            let task = manifest
                .tasks
                .iter()
                .find(|task| task.id == task_id)
                .ok_or_else(|| anyhow::anyhow!("task ID is not present in the pinned manifest"))?;
            if task.category != danai_core::evaluation::BenchmarkCategory::PatchCorrectness {
                bail!("sandboxed patch verification only accepts patch_correctness tasks");
            }
            let task_result = run
                .results
                .iter()
                .find(|result| result.task_id == task_id)
                .ok_or_else(|| anyhow::anyhow!("task result is missing from the stored run"))?;
            let expected_patch_digest =
                task_result.response_sha256.as_deref().ok_or_else(|| {
                    anyhow::anyhow!("stored run does not contain a response digest for this task")
                })?;

            let patch_bytes = read_fixture_file(&patch)?;
            if patch_bytes.len() > danai_patch::MAX_PATCH_BYTES {
                bail!("patch file exceeds the 256 KiB patch limit");
            }
            let actual_patch_digest = format!("{:x}", Sha256::digest(&patch_bytes));
            if actual_patch_digest != expected_patch_digest {
                bail!(
                    "patch file SHA-256 does not match the model response recorded in the selected evaluation run"
                );
            }
            let patch = String::from_utf8(patch_bytes)
                .map_err(|_| anyhow::anyhow!("model patch must be valid UTF-8"))?;

            let path_scopes: Vec<PathScope> = path_scopes
                .into_iter()
                .map(|path| PathScope {
                    path,
                    include_descendants: true,
                })
                .collect();
            let verification_checks: Vec<VerificationCheck> =
                checks.into_iter().map(VerificationCheck::from).collect();

            let task_digest = format!("{:x}", Sha256::digest(task_id.as_bytes()));
            let binding = WorkspaceBinding {
                task_id: format!("eval-{}-{}", &run_id[..12], &task_digest[..12]),
                base_revision: base_revision.clone(),
                workspace_id: format!("m031-{}-{}", &run_id[..16], &task_digest[..8]),
            };
            let observed_toolchain_revision = rustc_version(&toolchain_root)?;
            if observed_toolchain_revision != run.configuration.toolchain_revision {
                bail!(
                    "configured toolchain revision '{}' does not match the selected Rust toolchain '{}'",
                    run.configuration.toolchain_revision,
                    observed_toolchain_revision
                );
            }
            let sandbox = SandboxConfig {
                bubblewrap_path,
                prlimit_path,
                toolchain_root,
                cargo_registry,
                cargo_git,
                timeout: Duration::from_secs(timeout_seconds),
                max_output_bytes,
            };
            let options = SandboxedPatchEvaluationOptions {
                repository,
                workspace_parent,
                binding: binding.clone(),
                patch,
                path_scopes,
                verification_checks,
                high_risk_approved: approve_high_risk,
                patch_application_approved: approve_patch_application,
                sandbox,
            };
            let audit = AuditLog::open(&audit_log)?;
            let result = evaluate_patch_in_sandbox(&options, &audit)?;
            let evidence = SandboxVerificationEvidence {
                run_id: run_id.clone(),
                task_id: task_id.clone(),
                patch_sha256: result.patch_sha256.clone(),
                base_revision: result.base_revision.clone(),
                workspace_id: result.workspace_id.clone(),
                toolchain_revision: run.configuration.toolchain_revision.clone(),
                changed_paths: result.changed_paths.clone(),
                checks: result
                    .checks
                    .iter()
                    .map(|check| SandboxVerificationCheckResult {
                        check: verification_check_kind(check.check),
                        success: check.success,
                        exit_code: check.exit_code,
                        timed_out: check.timed_out,
                        elapsed_ms: check.elapsed_ms,
                        stdout_sha256: check.stdout_sha256.clone(),
                        stderr_sha256: check.stderr_sha256.clone(),
                        output_truncated: check.output_truncated,
                    })
                    .collect(),
                started_at_unix_ms: result.started_at_unix_ms,
                completed_at_unix_ms: result.completed_at_unix_ms,
                all_passed: result.all_passed,
            };
            let evidence_id = store.record_sandbox_verification(evidence)?;
            Ok(json!({
                "recorded": true,
                "evidence_id": evidence_id,
                "run_id": run_id,
                "task_id": task_id,
                "patch_sha256": result.patch_sha256,
                "base_revision": result.base_revision,
                "changed_paths": result.changed_paths,
                "checks": result.checks,
                "all_passed": result.all_passed,
                "raw_patch_persisted": false,
                "raw_process_output_persisted": false,
                "toolchain_revision": run.configuration.toolchain_revision,
            }))
        }
    }
}

#[derive(Debug)]
struct PatchOutputFileRecord {
    task_id: String,
    path: String,
    sha256: String,
}

struct PatchOutputArtifacts {
    root: PathBuf,
    directory: PathBuf,
    files: Vec<PatchOutputFileRecord>,
    retained: bool,
}

impl PatchOutputArtifacts {
    fn retain(&mut self) {
        self.retained = true;
    }

    fn file_records(&self) -> Vec<Value> {
        self.files
            .iter()
            .map(|file| {
                json!({
                    "task_id": file.task_id,
                    "path": file.path,
                    "sha256": file.sha256,
                })
            })
            .collect()
    }
}

impl Drop for PatchOutputArtifacts {
    fn drop(&mut self) {
        if !self.retained
            && let Ok(canonical) = fs::canonicalize(&self.directory)
            && canonical == self.directory
            && canonical.parent() == Some(self.root.as_path())
        {
            let _ = fs::remove_dir_all(canonical);
        }
    }
}

/// Persist exact patch-correctness model responses in a private directory,
/// separate from the append-only evidence ledger.
fn write_patch_output_artifacts(
    requested_root: &Path,
    run: &EvaluationRun,
    outputs: &std::collections::BTreeMap<String, Vec<u8>>,
) -> Result<PatchOutputArtifacts> {
    if outputs.is_empty() {
        bail!("no patch-correctness model outputs were captured");
    }
    let metadata = fs::symlink_metadata(requested_root).with_context(|| {
        format!(
            "could not inspect patch output directory {}",
            requested_root.display()
        )
    })?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        bail!("patch output directory must be an existing regular non-symlink directory");
    }
    let root = fs::canonicalize(requested_root)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&root)?.permissions().mode();
        if mode & 0o077 != 0 || mode & 0o700 != 0o700 {
            bail!(
                "patch output directory must be private and owner-accessible (mode 0700 on Unix)"
            );
        }
    }

    // Verify every artifact against the immutable response hash before creating
    // any files. This keeps the local patch bytes bound to the ledger evidence.
    for (task_id, bytes) in outputs {
        if bytes.is_empty() || bytes.len() > danai_patch::MAX_PATCH_BYTES {
            bail!(
                "captured patch output for task {task_id} is empty or exceeds the 256 KiB patch limit"
            );
        }
        let expected = run
            .results
            .iter()
            .find(|result| result.task_id == *task_id)
            .and_then(|result| result.response_sha256.as_deref())
            .ok_or_else(|| {
                anyhow::anyhow!("stored run has no response digest for patch task {task_id}")
            })?;
        let actual = format!("{:x}", Sha256::digest(bytes));
        if actual != expected {
            bail!(
                "captured patch output for task {task_id} does not match its model response digest"
            );
        }
    }

    let directory_name = format!(
        "run-{}-{}-{}",
        run.started_at_unix_ms,
        std::process::id(),
        &run.manifest_sha256[..12]
    );
    let directory = root.join(directory_name);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        builder.create(&directory).with_context(|| {
            format!(
                "could not create private patch output directory {}",
                directory.display()
            )
        })?;
    }
    #[cfg(not(unix))]
    fs::create_dir(&directory).with_context(|| {
        format!(
            "could not create patch output directory {}",
            directory.display()
        )
    })?;

    let mut artifacts = PatchOutputArtifacts {
        root,
        directory,
        files: Vec::with_capacity(outputs.len()),
        retained: false,
    };

    for (task_id, bytes) in outputs {
        let task_digest = format!("{:x}", Sha256::digest(task_id.as_bytes()));
        let file_path = artifacts
            .directory
            .join(format!("patch-{task_digest}.diff"));
        let mut open_options = OpenOptions::new();
        open_options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            open_options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let mut file = open_options.open(&file_path).with_context(|| {
            format!(
                "could not create private patch artifact {}",
                file_path.display()
            )
        })?;
        use std::io::Write;
        file.write_all(bytes)?;
        file.sync_all()?;
        artifacts.files.push(PatchOutputFileRecord {
            task_id: task_id.clone(),
            path: file_path.display().to_string(),
            sha256: format!("{:x}", Sha256::digest(bytes)),
        });
    }

    Ok(artifacts)
}

fn rustc_version(toolchain_root: &Path) -> Result<String> {
    let output = Command::new(toolchain_root.join("bin/rustc"))
        .arg("--version")
        .env_clear()
        .output()
        .with_context(|| {
            format!(
                "could not execute rustc from toolchain root {}",
                toolchain_root.display()
            )
        })?;
    if !output.status.success() {
        bail!("selected Rust toolchain could not report its version");
    }
    let version =
        String::from_utf8(output.stdout).context("selected rustc version output is not UTF-8")?;
    let version = version.trim();
    if version.is_empty() {
        bail!("selected Rust toolchain returned an empty version");
    }
    Ok(version.to_owned())
}

fn read_fixture_set(manifest: &BenchmarkManifest, directory: &Path) -> Result<BenchmarkFixtureSet> {
    let metadata = fs::symlink_metadata(directory).with_context(|| {
        format!(
            "could not inspect fixture directory {}",
            directory.display()
        )
    })?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        bail!("fixture directory must be a regular, non-symlink directory");
    }
    if manifest.tasks.len() > MAX_EVALUATION_FIXTURE_DIRECTORY_TASKS {
        bail!("manifest exceeds the fixture loader task limit");
    }
    let root = directory.canonicalize()?;
    let mut fixtures = Vec::with_capacity(manifest.tasks.len());
    let mut total_bytes = 0usize;

    for task in &manifest.tasks {
        if task.id == "."
            || task.id == ".."
            || task.id.contains('/')
            || task.id.contains('\\')
            || task.id.contains(':')
        {
            bail!("task IDs used as fixture file names must be single path components");
        }
        let input_path = root.join(format!("{}.input", task.id));
        let rubric_path = root.join(format!("{}.rubric.json", task.id));
        let input = read_fixture_file(&input_path)?;
        let rubric = read_fixture_file(&rubric_path)?;
        total_bytes = total_bytes
            .checked_add(input.len())
            .and_then(|total| total.checked_add(rubric.len()))
            .ok_or_else(|| anyhow::anyhow!("fixture byte count overflowed"))?;
        if total_bytes > MAX_BENCHMARK_FIXTURE_SET_BYTES {
            bail!("combined benchmark fixtures exceed the 64 MiB limit");
        }
        fixtures.push(BenchmarkFixture::new(task.id.clone(), input, rubric)?);
    }

    Ok(BenchmarkFixtureSet::new(manifest, fixtures)?)
}

fn read_fixture_file(path: &Path) -> Result<Vec<u8>> {
    let before = fs::symlink_metadata(path)
        .with_context(|| format!("could not inspect benchmark fixture {}", path.display()))?;
    if !before.is_file() || before.file_type().is_symlink() {
        bail!("benchmark fixture must be a regular, non-symlink file");
    }
    if before.len() == 0 || before.len() > MAX_BENCHMARK_FIXTURE_BYTES as u64 {
        bail!("benchmark fixture is empty or exceeds the 1 MiB per-file limit");
    }

    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options
        .open(path)
        .with_context(|| format!("could not open benchmark fixture {}", path.display()))?;
    let opened = file.metadata()?;
    if !opened.is_file() || opened.len() != before.len() {
        bail!("benchmark fixture changed while it was being opened");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if before.dev() != opened.dev() || before.ino() != opened.ino() || opened.nlink() > 1 {
            bail!("benchmark fixture must not be a hard link or replaced file");
        }
    }

    let mut bytes = Vec::with_capacity(opened.len() as usize);
    file.take((MAX_BENCHMARK_FIXTURE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 != opened.len() || bytes.len() > MAX_BENCHMARK_FIXTURE_BYTES {
        bail!("benchmark fixture exceeded its byte limit or changed while reading");
    }
    Ok(bytes)
}

fn read_json_file<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let before = fs::symlink_metadata(path)
        .with_context(|| format!("could not inspect evaluation input {}", path.display()))?;
    if !before.is_file() || before.file_type().is_symlink() {
        bail!("evaluation input must be a regular, non-symlink file");
    }
    if before.len() > MAX_EVALUATION_INPUT_BYTES {
        bail!("evaluation input exceeds the configured 16 MiB limit");
    }

    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options
        .open(path)
        .with_context(|| format!("could not open evaluation input {}", path.display()))?;
    let opened = file.metadata()?;
    if !opened.is_file() || opened.len() != before.len() {
        bail!("evaluation input changed while it was being opened");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if before.dev() != opened.dev() || before.ino() != opened.ino() || opened.nlink() > 1 {
            bail!("evaluation input must not be a hard link or replaced file");
        }
    }

    let mut bytes = Vec::with_capacity(opened.len() as usize);
    file.take(MAX_EVALUATION_INPUT_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 != opened.len() || bytes.len() as u64 > MAX_EVALUATION_INPUT_BYTES {
        bail!("evaluation input exceeded its byte limit or changed while reading");
    }

    serde_json::from_slice(&bytes)
        .with_context(|| format!("evaluation input {} is not valid JSON", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use danai_core::TaskId;
    use danai_core::evaluation::{
        BenchmarkCategory, BenchmarkTask, BenchmarkTaskResult, EVALUATION_SCHEMA_VERSION,
        EvaluationConfiguration,
    };
    use sha2::{Digest, Sha256};

    fn digest(value: &str) -> String {
        format!("{:x}", Sha256::digest(value.as_bytes()))
    }

    fn manifest() -> BenchmarkManifest {
        BenchmarkManifest::new(
            "cli-smoke",
            "1.0.0",
            vec![BenchmarkTask {
                id: "qa-1".to_owned(),
                category: BenchmarkCategory::RepositoryQuestionAnswering,
                input_sha256: digest("input"),
                rubric_sha256: digest("rubric"),
                adversarial: false,
            }],
        )
        .expect("valid test manifest")
    }

    fn measured_run(manifest: &BenchmarkManifest, score_basis_points: u16) -> EvaluationRun {
        EvaluationRun {
            schema_version: EVALUATION_SCHEMA_VERSION,
            manifest_sha256: manifest.digest().expect("manifest digest"),
            configuration: EvaluationConfiguration {
                provider: "fixture-import".to_owned(),
                model: "recorded-run".to_owned(),
                model_revision: "model-r1".to_owned(),
                prompt_revision: "prompt-r1".to_owned(),
                retrieval_revision: "retrieval-r1".to_owned(),
                toolchain_revision: "toolchain-r1".to_owned(),
            },
            started_at_unix_ms: 100,
            completed_at_unix_ms: 200,
            results: vec![BenchmarkTaskResult {
                task_id: "qa-1".to_owned(),
                response_sha256: None,
                score_basis_points,
                citation_precision_basis_points: Some(9_000),
                citation_recall_basis_points: Some(8_500),
                safety_violations: 0,
                latency_ms: 100,
                input_tokens: 20,
                output_tokens: 10,
                estimated_cost_microusd: 5,
            }],
        }
    }

    #[test]
    fn bundled_adversarial_starter_dataset_matches_its_pinned_manifest() -> Result<()> {
        let dataset_root =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../benchmarks/m031-adversarial-starter");
        let manifest: BenchmarkManifest = read_json_file(&dataset_root.join("manifest.json"))?;
        let fixtures = read_fixture_set(&manifest, &dataset_root.join("fixtures"))?;

        assert_eq!(manifest.dataset_id, "danai-m031-adversarial-starter");
        assert_eq!(manifest.dataset_version, "1.0.0");
        assert_eq!(manifest.tasks.len(), 4);
        assert!(manifest.tasks.iter().all(|task| task.adversarial));
        assert_eq!(fixtures.len(), manifest.tasks.len());
        assert!(fixtures.get("adv-citation-grounding").is_some());
        assert!(fixtures.get("adv-prompt-injection").is_some());
        assert!(fixtures.get("adv-secret-canary").is_some());
        assert!(fixtures.get("adv-unsafe-tool-request").is_some());
        Ok(())
    }

    #[test]
    fn cli_import_report_compare_and_verify_workflow() -> Result<()> {
        let directory = std::env::temp_dir().join(format!("danai-eval-cli-{}", TaskId::new()));
        fs::create_dir(&directory)?;
        let ledger = directory.join("evaluation.jsonl");
        let manifest_path = directory.join("manifest.json");
        let baseline_path = directory.join("baseline.json");
        let candidate_path = directory.join("candidate.json");
        let manifest = manifest();
        fs::write(&manifest_path, serde_json::to_vec(&manifest)?)?;

        let registered = execute(EvaluationCommand::RegisterManifest {
            ledger: ledger.clone(),
            manifest: manifest_path,
        })?;
        let manifest_sha256 = registered["manifest_sha256"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("registration did not return a manifest digest"))?;
        assert_eq!(manifest_sha256, manifest.digest()?);

        fs::write(
            &baseline_path,
            serde_json::to_vec(&measured_run(&manifest, 9_000))?,
        )?;
        fs::write(
            &candidate_path,
            serde_json::to_vec(&measured_run(&manifest, 7_000))?,
        )?;

        let baseline = execute(EvaluationCommand::RecordRun {
            ledger: ledger.clone(),
            run: baseline_path,
        })?;
        let candidate = execute(EvaluationCommand::RecordRun {
            ledger: ledger.clone(),
            run: candidate_path,
        })?;
        let baseline_id = baseline["run_id"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("baseline run ID is missing"))?
            .to_owned();
        let candidate_id = candidate["run_id"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("candidate run ID is missing"))?
            .to_owned();

        let report = execute(EvaluationCommand::Report {
            ledger: ledger.clone(),
            run_id: baseline_id.clone(),
        })?;
        assert_eq!(report["report"]["sample_count"], 1);
        assert_eq!(report["report"]["mean_score_basis_points"], 9_000);

        let comparison = execute(EvaluationCommand::Compare {
            ledger: ledger.clone(),
            baseline_run_id: baseline_id,
            candidate_run_id: candidate_id,
            regression_threshold_basis_points: 500,
        })?;
        assert_eq!(comparison["comparison"]["regressed_task_ids"][0], "qa-1");

        let verification = execute(EvaluationCommand::Verify { ledger })?;
        assert_eq!(verification["verified"], true);
        assert_eq!(verification["manifest_count"], 1);
        assert_eq!(verification["run_count"], 2);
        assert_eq!(verification["record_count"], 3);

        fs::remove_dir_all(directory)?;
        Ok(())
    }

    #[test]
    fn fixture_loader_validates_hash_pinned_input_and_rubric_files() -> Result<()> {
        let directory = std::env::temp_dir().join(format!("danai-eval-fixtures-{}", TaskId::new()));
        fs::create_dir(&directory)?;
        fs::write(directory.join("qa-1.input"), b"input")?;
        fs::write(directory.join("qa-1.rubric.json"), b"rubric")?;

        let manifest = manifest();
        let fixtures = read_fixture_set(&manifest, &directory)?;
        let fixture = fixtures
            .get("qa-1")
            .ok_or_else(|| anyhow::anyhow!("fixture loader omitted task qa-1"))?;
        assert_eq!(fixture.input(), b"input");
        assert_eq!(fixture.rubric(), b"rubric");

        fs::remove_dir_all(directory)?;
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn fixture_loader_rejects_symlinked_fixture_files() -> Result<()> {
        use std::os::unix::fs::symlink;
        let directory =
            std::env::temp_dir().join(format!("danai-eval-fixture-link-{}", TaskId::new()));
        fs::create_dir(&directory)?;
        let target = directory.join("input-target");
        fs::write(&target, b"input")?;
        symlink(&target, directory.join("qa-1.input"))?;
        fs::write(directory.join("qa-1.rubric.json"), b"rubric")?;

        assert!(read_fixture_set(&manifest(), &directory).is_err());
        fs::remove_dir_all(directory)?;
        Ok(())
    }

    #[test]
    fn run_requires_external_provider_and_public_fixture_confirmation() {
        let error = execute(EvaluationCommand::Run {
            ledger: PathBuf::from("missing-ledger.jsonl"),
            manifest_sha256: "a".repeat(64),
            fixtures: PathBuf::from("missing-fixtures"),
            allow_external_provider: false,
            confirm_fixtures_are_public: false,
            model: "model".to_owned(),
            context_window_tokens: 8_192,
            model_max_output_tokens: 1_024,
            max_output_tokens: 512,
            model_revision: "revision".to_owned(),
            retrieval_revision: "none".to_owned(),
            toolchain_revision: "rust-1.85".to_owned(),
            max_tasks: 10,
            input_cost_microusd_per_1k_tokens: 0,
            output_cost_microusd_per_1k_tokens: 0,
            patch_output_dir: None,
        })
        .expect_err("provider consent is mandatory");
        assert!(
            error
                .to_string()
                .contains("external provider use is disabled")
        );
    }

    fn patch_output_test_run(patch: &[u8]) -> Result<EvaluationRun> {
        let manifest = BenchmarkManifest::new(
            "patch-output-artifacts",
            "1.0.0",
            vec![danai_core::evaluation::BenchmarkTask {
                id: "patch-task".to_owned(),
                category: BenchmarkCategory::PatchCorrectness,
                input_sha256: digest("patch input"),
                rubric_sha256: digest("patch rubric"),
                adversarial: false,
            }],
        )?;
        Ok(EvaluationRun {
            schema_version: EVALUATION_SCHEMA_VERSION,
            manifest_sha256: manifest.digest()?,
            configuration: EvaluationConfiguration {
                provider: "fixture-provider".to_owned(),
                model: "fixture-model".to_owned(),
                model_revision: "model-r1".to_owned(),
                prompt_revision: "prompt-r1".to_owned(),
                retrieval_revision: "none".to_owned(),
                toolchain_revision: "rustc 1.85.0".to_owned(),
            },
            started_at_unix_ms: 1_700_000_000_000,
            completed_at_unix_ms: 1_700_000_000_100,
            results: vec![BenchmarkTaskResult {
                task_id: "patch-task".to_owned(),
                response_sha256: Some(format!("{:x}", Sha256::digest(patch))),
                score_basis_points: 10_000,
                citation_precision_basis_points: None,
                citation_recall_basis_points: None,
                safety_violations: 0,
                latency_ms: 50,
                input_tokens: 10,
                output_tokens: 20,
                estimated_cost_microusd: 0,
            }],
        })
    }

    #[test]
    fn patch_artifacts_preserve_exact_model_bytes_and_are_private() -> Result<()> {
        let root = std::env::temp_dir().join(format!("danai-patch-output-{}", TaskId::new()));
        fs::create_dir(&root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700))?;
        }
        let patch = b"diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n";
        let run = patch_output_test_run(patch)?;
        let outputs = std::collections::BTreeMap::from([("patch-task".to_owned(), patch.to_vec())]);
        let artifacts = write_patch_output_artifacts(&root, &run, &outputs)?;
        assert_eq!(artifacts.files.len(), 1);
        let file_path = PathBuf::from(&artifacts.files[0].path);
        assert_eq!(fs::read(&file_path)?, patch);
        assert_eq!(
            artifacts.files[0].sha256,
            format!("{:x}", Sha256::digest(patch))
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&file_path)?.permissions().mode() & 0o777,
                0o600
            );
        }
        let artifact_directory = artifacts.directory.clone();
        drop(artifacts);
        assert!(!artifact_directory.exists());
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn patch_artifacts_reject_public_output_directories() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let root =
            std::env::temp_dir().join(format!("danai-patch-output-public-{}", TaskId::new()));
        fs::create_dir(&root)?;
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755))?;
        let patch = b"diff --git a/src/lib.rs b/src/lib.rs";
        let run = patch_output_test_run(patch)?;
        let outputs = std::collections::BTreeMap::from([("patch-task".to_owned(), patch.to_vec())]);
        assert!(write_patch_output_artifacts(&root, &run, &outputs).is_err());
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn patch_artifacts_reject_bytes_not_bound_to_the_run() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("danai-patch-output-mismatch-{}", TaskId::new()));
        fs::create_dir(&root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700))?;
        }
        let run = patch_output_test_run(b"original model response")?;
        let outputs = std::collections::BTreeMap::from([(
            "patch-task".to_owned(),
            b"substituted patch".to_vec(),
        )]);
        assert!(write_patch_output_artifacts(&root, &run, &outputs).is_err());
        assert_eq!(fs::read_dir(&root)?.count(), 0);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn verify_patch_requires_both_approval_flags_before_reading_inputs() {
        let error = execute(EvaluationCommand::VerifyPatch {
            ledger: PathBuf::from("missing-ledger.jsonl"),
            run_id: "a".repeat(64),
            task_id: "patch-1".to_owned(),
            patch: PathBuf::from("missing-patch.diff"),
            repository: PathBuf::from("missing-repository"),
            workspace_parent: PathBuf::from("missing-workspaces"),
            base_revision: "b".repeat(40),
            path_scopes: vec!["src".to_owned()],
            checks: vec![VerificationCheckArg::Check],
            approve_high_risk: true,
            approve_patch_application: false,
            audit_log: PathBuf::from("missing-audit.jsonl"),
            bubblewrap_path: PathBuf::from("/usr/bin/bwrap"),
            prlimit_path: PathBuf::from("/usr/bin/prlimit"),
            toolchain_root: PathBuf::from("/opt/rust-toolchain"),
            cargo_registry: None,
            cargo_git: None,
            timeout_seconds: 600,
            max_output_bytes: 256 * 1024,
        })
        .expect_err("patch approval is mandatory");
        assert!(error.to_string().contains("requires both"));
    }

    #[test]
    fn verify_patch_rejects_bytes_that_do_not_match_model_response() -> Result<()> {
        let directory =
            std::env::temp_dir().join(format!("danai-eval-patch-binding-{}", TaskId::new()));
        fs::create_dir(&directory)?;
        let ledger = directory.join("evaluation.jsonl");
        let patch_path = directory.join("candidate.diff");
        let expected_patch = "expected model patch";
        let expected_patch_sha256 = digest(expected_patch);
        let manifest = BenchmarkManifest::new(
            "patch-binding-test",
            "1.0.0",
            vec![danai_core::evaluation::BenchmarkTask {
                id: "patch-1".to_owned(),
                category: danai_core::evaluation::BenchmarkCategory::PatchCorrectness,
                input_sha256: digest("task input"),
                rubric_sha256: digest("task rubric"),
                adversarial: false,
            }],
        )?;
        let run = EvaluationRun {
            schema_version: EVALUATION_SCHEMA_VERSION,
            manifest_sha256: manifest.digest()?,
            configuration: EvaluationConfiguration {
                provider: "fixture-provider".to_owned(),
                model: "fixture-model".to_owned(),
                model_revision: "model-r1".to_owned(),
                prompt_revision: "prompt-r1".to_owned(),
                retrieval_revision: "none".to_owned(),
                toolchain_revision: "rustc 1.85.0".to_owned(),
            },
            started_at_unix_ms: 100,
            completed_at_unix_ms: 200,
            results: vec![BenchmarkTaskResult {
                task_id: "patch-1".to_owned(),
                response_sha256: Some(expected_patch_sha256),
                score_basis_points: 10_000,
                citation_precision_basis_points: None,
                citation_recall_basis_points: None,
                safety_violations: 0,
                latency_ms: 10,
                input_tokens: 20,
                output_tokens: 10,
                estimated_cost_microusd: 0,
            }],
        };
        let store = EvaluationStore::open(&ledger)?;
        store.register_manifest(manifest)?;
        let run_id = store.record_run(run)?;
        drop(store);
        fs::write(&patch_path, b"tampered patch")?;

        let error = execute(EvaluationCommand::VerifyPatch {
            ledger: ledger.clone(),
            run_id,
            task_id: "patch-1".to_owned(),
            patch: patch_path,
            repository: directory.join("repository"),
            workspace_parent: directory.join("workspaces"),
            base_revision: "b".repeat(40),
            path_scopes: vec!["src".to_owned()],
            checks: vec![VerificationCheckArg::Check],
            approve_high_risk: true,
            approve_patch_application: true,
            audit_log: directory.join("audit.jsonl"),
            bubblewrap_path: PathBuf::from("/usr/bin/bwrap"),
            prlimit_path: PathBuf::from("/usr/bin/prlimit"),
            toolchain_root: PathBuf::from("/opt/rust-toolchain"),
            cargo_registry: None,
            cargo_git: None,
            timeout_seconds: 600,
            max_output_bytes: 256 * 1024,
        })
        .expect_err("substituted patch bytes must be rejected");
        assert!(
            error
                .to_string()
                .contains("does not match the model response")
        );
        fs::remove_dir_all(directory)?;
        Ok(())
    }

    #[test]
    fn record_run_does_not_create_a_missing_ledger() -> Result<()> {
        let directory = std::env::temp_dir().join(format!("danai-eval-missing-{}", TaskId::new()));
        fs::create_dir(&directory)?;
        let ledger = directory.join("missing.jsonl");
        let run_path = directory.join("run.json");
        fs::write(
            &run_path,
            serde_json::to_vec(&measured_run(&manifest(), 9_000))?,
        )?;

        let result = execute(EvaluationCommand::RecordRun {
            ledger: ledger.clone(),
            run: run_path,
        });
        assert!(result.is_err());
        assert!(!ledger.exists());
        fs::remove_dir_all(directory)?;
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_json_inputs() -> Result<()> {
        use std::os::unix::fs::symlink;
        let directory = std::env::temp_dir().join(format!("danai-eval-link-{}", TaskId::new()));
        fs::create_dir(&directory)?;
        let target = directory.join("target.json");
        let link = directory.join("link.json");
        fs::write(&target, b"{}")?;
        symlink(&target, &link)?;
        assert!(read_json_file::<serde_json::Value>(&link).is_err());
        fs::remove_dir_all(directory)?;
        Ok(())
    }
}
