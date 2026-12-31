//! Command-line workflow for importing and inspecting reproducible evaluation evidence.

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use danai_core::evaluation::{BenchmarkManifest, EvaluationComparison, EvaluationRun};
use danai_evaluation_store::EvaluationStore;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_EVALUATION_INPUT_BYTES: u64 = 16 * 1024 * 1024;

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
            Ok(json!({
                "run_id": run_id,
                "manifest_sha256": run.manifest_sha256,
                "configuration": run.configuration,
                "report": report,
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
                "head_sha256": verification.head_hash,
            }))
        }
    }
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
