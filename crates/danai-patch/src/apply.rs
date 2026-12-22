//! Approval-bound, pure application of reviewed text patches to workspace snapshots.
//!
//! This module deliberately does not perform filesystem I/O. It computes a
//! complete replacement snapshot before returning it, so callers can preflight
//! changes without mutating their source checkout. A filesystem adapter must
//! provide its own disposable-workspace and no-follow guarantees.

use crate::{PatchError, PatchReview, review_unified_diff};
use danai_planner::PlanStep;
use danai_policy::{ActionKind, AuthorizationRequest, PolicySession};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::error::Error;
use std::fmt::{Display, Formatter};

pub const MAX_BINDING_FIELD_BYTES: usize = 256;
pub const MAX_SNAPSHOT_FILES: usize = 4_096;
pub const MAX_SNAPSHOT_BYTES: usize = 64 * 1024 * 1024;
const APPROVAL_DOMAIN: &[u8] = b"DANAI_PATCH_APPLICATION_APPROVAL_V1";

/// Immutable identifiers that bind an approval to one task and workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchApplicationBinding {
    pub task_id: String,
    pub base_revision: String,
    pub workspace_id: String,
}

impl PatchApplicationBinding {
    fn validate(&self) -> Result<(), PatchApplicationError> {
        for value in [&self.task_id, &self.base_revision, &self.workspace_id] {
            if value.trim().is_empty()
                || value.len() > MAX_BINDING_FIELD_BYTES
                || value.chars().any(char::is_control)
            {
                return Err(PatchApplicationError::InvalidBinding);
            }
        }
        Ok(())
    }
}

/// Opaque approval evidence bound to exact patch bytes and execution context.
///
/// The caller must create this value only after a separate, explicit operator
/// confirmation. This in-memory token is not a durable identity or approval
/// store; applications must persist and authenticate approval decisions at
/// their orchestration boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchApplicationApproval {
    digest: [u8; 32],
}

/// Creates approval evidence after the caller has obtained explicit operator
/// confirmation. Reusing it with different patch bytes or context is rejected.
pub fn confirm_patch_application(
    patch: &str,
    binding: &PatchApplicationBinding,
    step: &PlanStep,
    source_files: &BTreeMap<String, String>,
) -> Result<PatchApplicationApproval, PatchApplicationError> {
    binding.validate()?;
    validate_patch_and_step_bounds(patch, step)?;
    validate_snapshot_bounds(source_files)?;
    Ok(PatchApplicationApproval {
        digest: approval_digest(patch, binding, step, source_files),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchApplicationError {
    InvalidBinding,
    InvalidStep,
    ApprovalMismatch,
    MissingWorkspaceFile(String),
    InvalidWorkspaceFile(String),
    HunkMismatch(String),
    PolicyDenied(String),
    Review(PatchError),
}

impl Display for PatchApplicationError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidBinding => write!(
                formatter,
                "task, base revision, or workspace binding is invalid"
            ),
            Self::InvalidStep => write!(formatter, "plan step metadata is invalid"),
            Self::ApprovalMismatch => write!(
                formatter,
                "patch application approval does not match this patch and context"
            ),
            Self::MissingWorkspaceFile(path) => {
                write!(formatter, "workspace file is missing: {path}")
            }
            Self::InvalidWorkspaceFile(path) => write!(
                formatter,
                "workspace file is not supported LF-terminated UTF-8 text: {path}"
            ),
            Self::HunkMismatch(path) => write!(
                formatter,
                "patch hunk does not match workspace content: {path}"
            ),
            Self::PolicyDenied(message) => {
                write!(formatter, "patch application denied by policy: {message}")
            }
            Self::Review(error) => write!(formatter, "patch review failed: {error}"),
        }
    }
}

impl Error for PatchApplicationError {}

impl From<PatchError> for PatchApplicationError {
    fn from(error: PatchError) -> Self {
        Self::Review(error)
    }
}

/// A new snapshot returned only after every file has passed review, approval,
/// policy authorization, and in-memory hunk preflight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchApplicationResult {
    files: BTreeMap<String, String>,
    changed_paths: Vec<String>,
    patch_digest: String,
    binding: PatchApplicationBinding,
    integrity_digest: [u8; 32],
}

impl PatchApplicationResult {
    /// Returns the complete resulting snapshot without exposing mutable access.
    pub fn files(&self) -> &BTreeMap<String, String> {
        &self.files
    }

    /// Returns the paths changed by the approved patch.
    pub fn changed_paths(&self) -> &[String] {
        &self.changed_paths
    }

    /// Returns the SHA-256 digest of the reviewed patch bytes.
    pub fn patch_digest(&self) -> &str {
        &self.patch_digest
    }

    /// Returns the immutable task/workspace binding captured during application.
    pub fn binding(&self) -> &PatchApplicationBinding {
        &self.binding
    }

    /// Detects any post-application mutation of the snapshot or its metadata.
    ///
    /// The private integrity field prevents safe external construction of a
    /// result and this check detects mutation through any future internal API.
    pub fn verify_integrity(&self) -> bool {
        self.integrity_digest
            == result_integrity_digest(
                &self.files,
                &self.changed_paths,
                &self.patch_digest,
                &self.binding,
            )
    }
}

/// Inputs for one approval-bound snapshot application.
#[derive(Debug, Clone, Copy)]
pub struct PatchApplicationRequest<'a> {
    pub patch: &'a str,
    pub step: &'a PlanStep,
    pub high_risk_approved: bool,
    pub binding: &'a PatchApplicationBinding,
    pub approval: &'a PatchApplicationApproval,
    pub source_files: &'a BTreeMap<String, String>,
}

/// Applies a reviewed diff to an immutable in-memory workspace snapshot.
///
/// `review_policy` and `application_policy` are separate sessions because
/// proposing and applying are distinct authorized actions. The source map is
/// never modified; on any error no replacement snapshot is returned.
pub fn apply_reviewed_patch_to_snapshot(
    request: PatchApplicationRequest<'_>,
    review_policy: &mut PolicySession,
    application_policy: &mut PolicySession,
) -> Result<PatchApplicationResult, PatchApplicationError> {
    let PatchApplicationRequest {
        patch,
        step,
        high_risk_approved,
        binding,
        approval,
        source_files,
    } = request;
    binding.validate()?;
    validate_patch_and_step_bounds(patch, step)?;
    validate_snapshot_bounds(source_files)?;
    if approval.digest != approval_digest(patch, binding, step, source_files) {
        return Err(PatchApplicationError::ApprovalMismatch);
    }

    let review: PatchReview = review_unified_diff(patch, step, review_policy, high_risk_approved)?;
    let mut replacements = BTreeMap::new();

    // Preflight and compute every replacement before constructing the result.
    for file in &review.files {
        application_policy
            .authorize(
                step,
                &AuthorizationRequest {
                    action: ActionKind::ApplyPatch,
                    target_path: Some(file.path.clone()),
                    patch_bytes: patch.len(),
                    high_risk_approved,
                    patch_application_approved: true,
                    verification: None,
                },
            )
            .map_err(|error| PatchApplicationError::PolicyDenied(error.to_string()))?;

        let source = source_files
            .get(&file.path)
            .ok_or_else(|| PatchApplicationError::MissingWorkspaceFile(file.path.clone()))?;
        let replacement = apply_file_patch(patch, &file.path, source)?;
        replacements.insert(file.path.clone(), replacement);
    }

    let mut files = source_files.clone();
    for (path, replacement) in replacements {
        files.insert(path, replacement);
    }

    let changed_paths: Vec<String> = review.files.iter().map(|file| file.path.clone()).collect();
    let patch_digest = hex_digest(&Sha256::digest(patch.as_bytes()));
    let integrity_digest = result_integrity_digest(&files, &changed_paths, &patch_digest, binding);
    Ok(PatchApplicationResult {
        files,
        changed_paths,
        patch_digest,
        binding: binding.clone(),
        integrity_digest,
    })
}

fn validate_patch_and_step_bounds(
    patch: &str,
    step: &PlanStep,
) -> Result<(), PatchApplicationError> {
    if patch.is_empty()
        || patch.len() > crate::MAX_PATCH_BYTES
        || step.id.trim().is_empty()
        || step.id.len() > 64
        || step.path_scopes.is_empty()
        || step.path_scopes.len() > 16
    {
        return Err(PatchApplicationError::InvalidStep);
    }
    Ok(())
}

fn approval_digest(
    patch: &str,
    binding: &PatchApplicationBinding,
    step: &PlanStep,
    source_files: &BTreeMap<String, String>,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(APPROVAL_DOMAIN);
    hash_field(&mut hasher, patch.as_bytes());
    hash_field(&mut hasher, binding.task_id.as_bytes());
    hash_field(&mut hasher, binding.base_revision.as_bytes());
    hash_field(&mut hasher, binding.workspace_id.as_bytes());
    hash_field(&mut hasher, step.id.as_bytes());
    hash_field(&mut hasher, step.title.as_bytes());
    hash_field(&mut hasher, step.description.as_bytes());
    for scope in &step.path_scopes {
        hash_field(&mut hasher, scope.path.as_bytes());
        hasher.update([u8::from(scope.include_descendants)]);
    }
    for (path, contents) in source_files {
        hash_field(&mut hasher, path.as_bytes());
        hash_field(&mut hasher, contents.as_bytes());
    }
    hasher.finalize().into()
}

fn validate_snapshot_bounds(
    source_files: &BTreeMap<String, String>,
) -> Result<(), PatchApplicationError> {
    let total = source_files
        .values()
        .try_fold(0usize, |total, contents| total.checked_add(contents.len()));
    if source_files.len() > MAX_SNAPSHOT_FILES
        || total.is_none_or(|bytes| bytes > MAX_SNAPSHOT_BYTES)
        || source_files.iter().any(|(path, contents)| {
            path.is_empty()
                || path.len() > crate::proposal::MAX_STEP_PATH_BYTES
                || path.chars().any(char::is_control)
                || contents.len() > MAX_SNAPSHOT_BYTES
        })
    {
        return Err(PatchApplicationError::InvalidStep);
    }
    Ok(())
}

fn hash_field(hasher: &mut Sha256, value: &[u8]) {
    hasher.update((value.len() as u64).to_be_bytes());
    hasher.update(value);
}

fn result_integrity_digest(
    files: &BTreeMap<String, String>,
    changed_paths: &[String],
    patch_digest: &str,
    binding: &PatchApplicationBinding,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"DANAI_PATCH_APPLICATION_RESULT_V1");
    hash_field(&mut hasher, binding.task_id.as_bytes());
    hash_field(&mut hasher, binding.base_revision.as_bytes());
    hash_field(&mut hasher, binding.workspace_id.as_bytes());
    hash_field(&mut hasher, patch_digest.as_bytes());
    for (path, contents) in files {
        hash_field(&mut hasher, path.as_bytes());
        hash_field(&mut hasher, contents.as_bytes());
    }
    for path in changed_paths {
        hash_field(&mut hasher, path.as_bytes());
    }
    hasher.finalize().into()
}

fn hex_digest(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

fn apply_file_patch(
    patch: &str,
    target_path: &str,
    source: &str,
) -> Result<String, PatchApplicationError> {
    if !source.ends_with('\n') || source.contains('\r') || source.contains('\0') {
        return Err(PatchApplicationError::InvalidWorkspaceFile(
            target_path.to_owned(),
        ));
    }
    let source_lines: Vec<&str> = source.split_terminator('\n').collect();
    let patch_lines: Vec<&str> = patch.lines().collect();
    let mut index = 0;

    while index < patch_lines.len() {
        let header = patch_lines[index];
        if !header.starts_with("diff --git ") {
            return Err(PatchApplicationError::HunkMismatch(target_path.to_owned()));
        }
        let path = parse_diff_path(header)
            .ok_or_else(|| PatchApplicationError::HunkMismatch(target_path.to_owned()))?;
        index += 1;
        if path != target_path {
            while index < patch_lines.len() && !patch_lines[index].starts_with("diff --git ") {
                index += 1;
            }
            continue;
        }

        while index < patch_lines.len() && !patch_lines[index].starts_with("--- ") {
            index += 1;
        }
        if patch_lines.get(index) != Some(&format!("--- a/{target_path}").as_str())
            || patch_lines.get(index + 1) != Some(&format!("+++ b/{target_path}").as_str())
        {
            return Err(PatchApplicationError::HunkMismatch(target_path.to_owned()));
        }
        index += 2;

        let mut output: Vec<String> = Vec::new();
        let mut source_cursor = 0usize;
        let mut saw_hunk = false;

        while index < patch_lines.len() && !patch_lines[index].starts_with("diff --git ") {
            let (old_start, old_count, new_count) = parse_hunk_ranges(patch_lines[index])
                .ok_or_else(|| PatchApplicationError::HunkMismatch(target_path.to_owned()))?;
            if old_count == 0 && new_count == 0 {
                return Err(PatchApplicationError::HunkMismatch(target_path.to_owned()));
            }
            let hunk_start = if old_count == 0 {
                old_start
            } else {
                old_start.saturating_sub(1)
            };
            if hunk_start < source_cursor || hunk_start > source_lines.len() {
                return Err(PatchApplicationError::HunkMismatch(target_path.to_owned()));
            }
            output.extend(
                source_lines[source_cursor..hunk_start]
                    .iter()
                    .map(|line| (*line).to_owned()),
            );
            source_cursor = hunk_start;
            index += 1;

            let (mut old_seen, mut new_seen) = (0usize, 0usize);
            while old_seen < old_count || new_seen < new_count {
                let line = patch_lines
                    .get(index)
                    .ok_or_else(|| PatchApplicationError::HunkMismatch(target_path.to_owned()))?;
                let body = line
                    .get(1..)
                    .ok_or_else(|| PatchApplicationError::HunkMismatch(target_path.to_owned()))?;
                match line.as_bytes().first().copied() {
                    Some(b' ') => {
                        if source_lines.get(source_cursor).copied() != Some(body) {
                            return Err(PatchApplicationError::HunkMismatch(
                                target_path.to_owned(),
                            ));
                        }
                        output.push(body.to_owned());
                        source_cursor += 1;
                        old_seen += 1;
                        new_seen += 1;
                    }
                    Some(b'-') => {
                        if source_lines.get(source_cursor).copied() != Some(body) {
                            return Err(PatchApplicationError::HunkMismatch(
                                target_path.to_owned(),
                            ));
                        }
                        source_cursor += 1;
                        old_seen += 1;
                    }
                    Some(b'+') => {
                        output.push(body.to_owned());
                        new_seen += 1;
                    }
                    _ => return Err(PatchApplicationError::HunkMismatch(target_path.to_owned())),
                }
                if old_seen > old_count || new_seen > new_count {
                    return Err(PatchApplicationError::HunkMismatch(target_path.to_owned()));
                }
                index += 1;
            }
            saw_hunk = true;
        }

        if !saw_hunk {
            return Err(PatchApplicationError::HunkMismatch(target_path.to_owned()));
        }
        output.extend(
            source_lines[source_cursor..]
                .iter()
                .map(|line| (*line).to_owned()),
        );
        return Ok(if output.is_empty() {
            String::new()
        } else {
            format!("{}\n", output.join("\n"))
        });
    }

    Err(PatchApplicationError::HunkMismatch(target_path.to_owned()))
}

fn parse_diff_path(header: &str) -> Option<&str> {
    let rest = header.strip_prefix("diff --git a/")?;
    let (old, new) = rest.split_once(" b/")?;
    (old == new).then_some(old)
}

fn parse_hunk_ranges(header: &str) -> Option<(usize, usize, usize)> {
    let rest = header.strip_prefix("@@ -")?;
    let (old, rest) = rest.split_once(" +")?;
    let (new, _) = rest.split_once(" @@")?;
    let (old_start, old_count) = parse_range(old)?;
    let (new_start, new_count) = parse_range(new)?;
    let _ = new_start;
    Some((old_start, old_count, new_count))
}

fn parse_range(value: &str) -> Option<(usize, usize)> {
    let (start, count) = value.split_once(',').unwrap_or((value, "1"));
    Some((start.parse().ok()?, count.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use danai_planner::{PathScope, RiskLevel, VerificationCheck};
    use danai_policy::Policy;

    fn step() -> PlanStep {
        PlanStep {
            id: "edit-core".to_owned(),
            title: "Edit core".to_owned(),
            description: "Apply a scoped text patch.".to_owned(),
            dependencies: Vec::new(),
            path_scopes: vec![PathScope {
                path: "crates/danai-core".to_owned(),
                include_descendants: true,
            }],
            verification: vec![VerificationCheck::CargoFmt, VerificationCheck::CargoTest],
            risk: RiskLevel::Low,
        }
    }

    fn patch() -> &'static str {
        "diff --git a/crates/danai-core/src/lib.rs b/crates/danai-core/src/lib.rs\nindex 1234567..abcdef0 100644\n--- a/crates/danai-core/src/lib.rs\n+++ b/crates/danai-core/src/lib.rs\n@@ -1,2 +1,3 @@\n pub fn old() {}\n+// added\n pub fn tail() {}\n"
    }

    fn binding() -> PatchApplicationBinding {
        PatchApplicationBinding {
            task_id: "task-123".to_owned(),
            base_revision: "0123456789abcdef".to_owned(),
            workspace_id: "workspace-123".to_owned(),
        }
    }

    fn policies() -> (PolicySession, PolicySession) {
        let review = PolicySession::new(Policy::default()).expect("review policy");
        let apply = PolicySession::new(Policy {
            allow_patch_application: true,
            ..Policy::default()
        })
        .expect("application policy");
        (review, apply)
    }

    fn application_request<'a>(
        patch: &'a str,
        step: &'a PlanStep,
        binding: &'a PatchApplicationBinding,
        approval: &'a PatchApplicationApproval,
        source_files: &'a BTreeMap<String, String>,
    ) -> PatchApplicationRequest<'a> {
        PatchApplicationRequest {
            patch,
            step,
            high_risk_approved: false,
            binding,
            approval,
            source_files,
        }
    }

    #[test]
    fn applies_patch_to_snapshot_without_mutating_source() {
        let original = "pub fn old() {}\npub fn tail() {}\n";
        let source = BTreeMap::from([(
            "crates/danai-core/src/lib.rs".to_owned(),
            original.to_owned(),
        )]);
        let approval =
            confirm_patch_application(patch(), &binding(), &step(), &source).expect("approval");
        let (mut review, mut apply) = policies();
        let result = apply_reviewed_patch_to_snapshot(
            application_request(patch(), &step(), &binding(), &approval, &source),
            &mut review,
            &mut apply,
        )
        .expect("application");

        assert_eq!(source["crates/danai-core/src/lib.rs"], original);
        assert_eq!(
            result.files()["crates/danai-core/src/lib.rs"],
            "pub fn old() {}\n// added\npub fn tail() {}\n"
        );
        assert_eq!(result.changed_paths(), ["crates/danai-core/src/lib.rs"]);
        assert_eq!(result.patch_digest().len(), 64);
        assert_eq!(result.binding(), &binding());
        assert!(result.verify_integrity());
    }

    #[test]
    fn supports_insertion_at_file_start_and_deletion_to_empty_file() {
        let path = "crates/danai-core/src/lib.rs";
        let insertion = format!(
            "diff --git a/{path} b/{path}\nindex 1234567..abcdef0 100644\n--- a/{path}\n+++ b/{path}\n@@ -0,0 +1,1 @@\n+pub fn first() {{}}\n"
        );
        let source = BTreeMap::from([(path.to_owned(), "pub fn tail() {}\n".to_owned())]);
        let approval =
            confirm_patch_application(&insertion, &binding(), &step(), &source).expect("approval");
        let (mut review, mut apply) = policies();
        let result = apply_reviewed_patch_to_snapshot(
            application_request(&insertion, &step(), &binding(), &approval, &source),
            &mut review,
            &mut apply,
        )
        .expect("insertion");
        assert_eq!(
            result.files()[path],
            "pub fn first() {}\npub fn tail() {}\n"
        );

        let deletion = format!(
            "diff --git a/{path} b/{path}\nindex 1234567..abcdef0 100644\n--- a/{path}\n+++ b/{path}\n@@ -1,1 +0,0 @@\n-pub fn tail() {{}}\n"
        );
        let source = BTreeMap::from([(path.to_owned(), "pub fn tail() {}\n".to_owned())]);
        let approval =
            confirm_patch_application(&deletion, &binding(), &step(), &source).expect("approval");
        let (mut review, mut apply) = policies();
        let result = apply_reviewed_patch_to_snapshot(
            application_request(&deletion, &step(), &binding(), &approval, &source),
            &mut review,
            &mut apply,
        )
        .expect("deletion");
        assert_eq!(result.files()[path], "");
    }

    #[test]
    fn approval_is_bound_to_exact_source_snapshot() {
        let path = "crates/danai-core/src/lib.rs";
        let approved_source = BTreeMap::from([(
            path.to_owned(),
            "pub fn old() {}\npub fn tail() {}\n".to_owned(),
        )]);
        let changed_source = BTreeMap::from([(
            path.to_owned(),
            "pub fn old() {}\npub fn changed() {}\n".to_owned(),
        )]);
        let approval = confirm_patch_application(patch(), &binding(), &step(), &approved_source)
            .expect("approval");
        let (mut review, mut apply) = policies();

        assert_eq!(
            apply_reviewed_patch_to_snapshot(
                application_request(patch(), &step(), &binding(), &approval, &changed_source),
                &mut review,
                &mut apply,
            )
            .expect_err("changed snapshot"),
            PatchApplicationError::ApprovalMismatch
        );
    }

    #[test]
    fn rejects_approval_replay_for_changed_workspace() {
        let source = BTreeMap::from([(
            "crates/danai-core/src/lib.rs".to_owned(),
            "pub fn old() {}\npub fn tail() {}\n".to_owned(),
        )]);
        let approval =
            confirm_patch_application(patch(), &binding(), &step(), &source).expect("approval");
        let mut changed_binding = binding();
        changed_binding.workspace_id = "another-workspace".to_owned();
        let (mut review, mut apply) = policies();

        assert_eq!(
            apply_reviewed_patch_to_snapshot(
                application_request(patch(), &step(), &changed_binding, &approval, &source),
                &mut review,
                &mut apply,
            )
            .expect_err("workspace mismatch"),
            PatchApplicationError::ApprovalMismatch
        );
    }

    #[test]
    fn rejects_missing_file_and_hunk_mismatch_without_returning_partial_result() {
        let empty = BTreeMap::new();
        let approval =
            confirm_patch_application(patch(), &binding(), &step(), &empty).expect("approval");
        let (mut review, mut apply) = policies();

        assert!(matches!(
            apply_reviewed_patch_to_snapshot(
                application_request(patch(), &step(), &binding(), &approval, &empty),
                &mut review,
                &mut apply,
            ),
            Err(PatchApplicationError::MissingWorkspaceFile(_))
        ));

        let wrong_source = BTreeMap::from([(
            "crates/danai-core/src/lib.rs".to_owned(),
            "pub fn different() {}\npub fn tail() {}\n".to_owned(),
        )]);
        let wrong_approval = confirm_patch_application(patch(), &binding(), &step(), &wrong_source)
            .expect("approval bound to changed snapshot");
        let (mut review, mut apply) = policies();

        assert!(matches!(
            apply_reviewed_patch_to_snapshot(
                application_request(patch(), &step(), &binding(), &wrong_approval, &wrong_source),
                &mut review,
                &mut apply,
            ),
            Err(PatchApplicationError::HunkMismatch(_))
        ));
    }

    #[test]
    fn rejects_when_application_is_disabled_by_policy() {
        let source = BTreeMap::from([(
            "crates/danai-core/src/lib.rs".to_owned(),
            "pub fn old() {}\npub fn tail() {}\n".to_owned(),
        )]);
        let approval =
            confirm_patch_application(patch(), &binding(), &step(), &source).expect("approval");
        let mut review = PolicySession::new(Policy::default()).expect("review");
        let mut apply = PolicySession::new(Policy::default()).expect("apply");

        assert!(matches!(
            apply_reviewed_patch_to_snapshot(
                application_request(patch(), &step(), &binding(), &approval, &source),
                &mut review,
                &mut apply,
            ),
            Err(PatchApplicationError::PolicyDenied(_))
        ));
    }
}
