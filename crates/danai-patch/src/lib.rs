//! Strict, bounded review and approval-bound snapshot application of text-only unified Git diffs.
//!
//! The review layer authorizes every affected path. The application layer
//! computes replacement files in memory and never performs filesystem I/O.
//! A future filesystem adapter must independently enforce disposable
//! workspaces and no-follow path handling.

#![forbid(unsafe_code)]

pub mod apply;
pub mod proposal;
pub use apply::{
    PatchApplicationApproval, PatchApplicationBinding, PatchApplicationError,
    PatchApplicationRequest, PatchApplicationResult, apply_reviewed_patch_to_snapshot,
    confirm_patch_application,
};
pub use proposal::{
    PatchProposal, PatchProposalError, PatchProposalRequest, propose_patch,
    propose_patch_from_repository, propose_patch_from_repository_audited,
};

use danai_planner::PlanStep;
use danai_policy::{ActionKind, AuthorizationRequest, PolicySession};
use std::error::Error;
use std::fmt::{Display, Formatter};

pub const MAX_PATCH_BYTES: usize = 256 * 1024;
pub const MAX_PATCH_FILES: usize = 16;
pub const MAX_PATCH_HUNKS: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchReview {
    pub patch_bytes: usize,
    pub files: Vec<PatchFileReview>,
    pub total_additions: usize,
    pub total_deletions: usize,
    pub total_hunks: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchFileReview {
    pub path: String,
    pub additions: usize,
    pub deletions: usize,
    pub hunks: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatchErrorKind {
    EmptyPatch,
    PatchTooLarge,
    TooManyFiles,
    TooManyHunks,
    InvalidDiffHeader,
    UnsupportedPatchFeature,
    InvalidFileHeader,
    InvalidHunkHeader,
    InvalidHunkBody,
    NoChanges,
    PolicyDenied,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchError {
    pub kind: PatchErrorKind,
    message: String,
}

impl PatchError {
    fn new(kind: PatchErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl Display for PatchError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{:?}: {}", self.kind, self.message)
    }
}

impl Error for PatchError {}

/// Validates a text-only unified Git diff and authorizes each changed path.
///
/// Paths are checked against the step's declared scopes and the supplied
/// policy session. High-risk steps require the caller to set the explicit
/// approval flag. The action budget is consumed once per changed file.
pub fn review_unified_diff(
    patch: &str,
    step: &PlanStep,
    policy: &mut PolicySession,
    high_risk_approved: bool,
) -> Result<PatchReview, PatchError> {
    if patch.trim().is_empty() {
        return Err(PatchError::new(
            PatchErrorKind::EmptyPatch,
            "patch is empty",
        ));
    }
    if patch.len() > MAX_PATCH_BYTES {
        return Err(PatchError::new(
            PatchErrorKind::PatchTooLarge,
            "patch exceeds the configured byte limit",
        ));
    }

    let lines: Vec<&str> = patch.lines().collect();
    let mut index = 0;
    let mut files = Vec::new();
    let mut total_hunks = 0;

    while index < lines.len() {
        if files.len() >= MAX_PATCH_FILES {
            return Err(PatchError::new(
                PatchErrorKind::TooManyFiles,
                "patch exceeds the configured file limit",
            ));
        }
        let header = lines[index];
        let path = parse_diff_header(header)?;
        if files.iter().any(|file: &PatchFileReview| file.path == path) {
            return Err(PatchError::new(
                PatchErrorKind::InvalidDiffHeader,
                "a patch cannot contain duplicate file sections",
            ));
        }
        index += 1;

        while index < lines.len() && !lines[index].starts_with("--- ") {
            reject_unsupported_metadata(lines[index])?;
            if !lines[index].starts_with("index ") {
                return Err(PatchError::new(
                    PatchErrorKind::InvalidFileHeader,
                    "unexpected metadata before unified file headers",
                ));
            }
            index += 1;
        }

        let old_path = lines.get(index).copied().ok_or_else(|| {
            PatchError::new(PatchErrorKind::InvalidFileHeader, "missing old file header")
        })?;
        let new_path = lines.get(index + 1).copied().ok_or_else(|| {
            PatchError::new(PatchErrorKind::InvalidFileHeader, "missing new file header")
        })?;
        if old_path != format!("--- a/{path}") || new_path != format!("+++ b/{path}") {
            return Err(PatchError::new(
                PatchErrorKind::InvalidFileHeader,
                "patch must modify the same existing path without create/delete or rename",
            ));
        }
        index += 2;

        let mut file = PatchFileReview {
            path: path.clone(),
            additions: 0,
            deletions: 0,
            hunks: 0,
        };

        while index < lines.len() && !lines[index].starts_with("diff --git ") {
            let line = lines[index];
            if line.starts_with("\\ No newline at end of file") {
                index += 1;
                continue;
            }
            if !line.starts_with("@@ ") {
                reject_unsupported_metadata(line)?;
                return Err(PatchError::new(
                    PatchErrorKind::InvalidHunkHeader,
                    "expected a unified diff hunk header",
                ));
            }

            let (old_count, new_count) = parse_hunk_header(line)?;
            if old_count == 0 && new_count == 0 {
                return Err(PatchError::new(
                    PatchErrorKind::InvalidHunkHeader,
                    "empty hunks are not accepted",
                ));
            }
            file.hunks += 1;
            total_hunks += 1;
            if total_hunks > MAX_PATCH_HUNKS {
                return Err(PatchError::new(
                    PatchErrorKind::TooManyHunks,
                    "patch exceeds the configured hunk limit",
                ));
            }
            index += 1;

            let (mut old_seen, mut new_seen) = (0, 0);
            while old_seen < old_count || new_seen < new_count {
                let body_line = lines.get(index).copied().ok_or_else(|| {
                    PatchError::new(
                        PatchErrorKind::InvalidHunkBody,
                        "hunk ended before its declared line counts",
                    )
                })?;
                if body_line.starts_with("diff --git ") || body_line.starts_with("@@ ") {
                    return Err(PatchError::new(
                        PatchErrorKind::InvalidHunkBody,
                        "next hunk or file started before current hunk was complete",
                    ));
                }

                match body_line.as_bytes().first().copied() {
                    Some(b' ') => {
                        old_seen += 1;
                        new_seen += 1;
                    }
                    Some(b'+') => {
                        new_seen += 1;
                        file.additions += 1;
                    }
                    Some(b'-') => {
                        old_seen += 1;
                        file.deletions += 1;
                    }
                    Some(b'\\') if body_line == "\\ No newline at end of file" => {}
                    _ => {
                        return Err(PatchError::new(
                            PatchErrorKind::InvalidHunkBody,
                            "hunk lines must begin with space, plus, or minus",
                        ));
                    }
                }
                if old_seen > old_count || new_seen > new_count {
                    return Err(PatchError::new(
                        PatchErrorKind::InvalidHunkBody,
                        "hunk body exceeds its declared line counts",
                    ));
                }
                index += 1;
            }
        }

        if file.hunks == 0 || (file.additions == 0 && file.deletions == 0) {
            return Err(PatchError::new(
                PatchErrorKind::NoChanges,
                "file diff contains no text changes",
            ));
        }

        policy
            .authorize(
                step,
                &AuthorizationRequest {
                    action: ActionKind::ProposePatch,
                    target_path: Some(path.clone()),
                    patch_bytes: patch.len(),
                    high_risk_approved,
                    patch_application_approved: false,
                    verification: None,
                },
            )
            .map_err(|error| PatchError::new(PatchErrorKind::PolicyDenied, error.to_string()))?;

        files.push(file);
        if files.len() > MAX_PATCH_FILES {
            return Err(PatchError::new(
                PatchErrorKind::TooManyFiles,
                "patch exceeds the configured file limit",
            ));
        }
    }

    if files.is_empty() {
        return Err(PatchError::new(
            PatchErrorKind::NoChanges,
            "patch contains no file changes",
        ));
    }

    let total_additions = files.iter().map(|file| file.additions).sum();
    let total_deletions = files.iter().map(|file| file.deletions).sum();

    Ok(PatchReview {
        patch_bytes: patch.len(),
        files,
        total_additions,
        total_deletions,
        total_hunks,
    })
}

fn parse_diff_header(line: &str) -> Result<String, PatchError> {
    let rest = line.strip_prefix("diff --git ").ok_or_else(|| {
        PatchError::new(
            PatchErrorKind::InvalidDiffHeader,
            "expected diff --git header",
        )
    })?;
    let (old, new) = rest.split_once(" b/").ok_or_else(|| {
        PatchError::new(PatchErrorKind::InvalidDiffHeader, "invalid diff path pair")
    })?;
    let old = old.strip_prefix("a/").ok_or_else(|| {
        PatchError::new(
            PatchErrorKind::InvalidDiffHeader,
            "old path must use a/ prefix",
        )
    })?;
    if old != new || old.is_empty() || old.chars().any(char::is_whitespace) || old.contains('"') {
        return Err(PatchError::new(
            PatchErrorKind::UnsupportedPatchFeature,
            "quoted, whitespace, renamed, and mismatched paths are not supported",
        ));
    }
    Ok(old.to_owned())
}

fn parse_hunk_header(line: &str) -> Result<(usize, usize), PatchError> {
    let rest = line
        .strip_prefix("@@ -")
        .ok_or_else(|| PatchError::new(PatchErrorKind::InvalidHunkHeader, "invalid hunk prefix"))?;
    let (old_range, rest) = rest.split_once(" +").ok_or_else(|| {
        PatchError::new(PatchErrorKind::InvalidHunkHeader, "missing new hunk range")
    })?;
    let (new_range, _) = rest.split_once(" @@").ok_or_else(|| {
        PatchError::new(PatchErrorKind::InvalidHunkHeader, "missing hunk terminator")
    })?;

    Ok((parse_range_count(old_range)?, parse_range_count(new_range)?))
}

fn parse_range_count(range: &str) -> Result<usize, PatchError> {
    let (start, count) = range.split_once(',').unwrap_or((range, "1"));
    start.parse::<usize>().map_err(|_| {
        PatchError::new(PatchErrorKind::InvalidHunkHeader, "invalid hunk start line")
    })?;
    count
        .parse::<usize>()
        .map_err(|_| PatchError::new(PatchErrorKind::InvalidHunkHeader, "invalid hunk line count"))
}

fn reject_unsupported_metadata(line: &str) -> Result<(), PatchError> {
    let unsupported = [
        "old mode ",
        "new mode ",
        "new file mode ",
        "deleted file mode ",
        "rename from ",
        "rename to ",
        "copy from ",
        "copy to ",
        "GIT binary patch",
        "Binary files ",
        "Submodule ",
    ];
    if unsupported.iter().any(|prefix| line.starts_with(prefix)) {
        return Err(PatchError::new(
            PatchErrorKind::UnsupportedPatchFeature,
            "binary, mode, rename, copy, and submodule changes are not supported",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use danai_planner::{PathScope, RiskLevel, VerificationCheck};
    use danai_policy::Policy;

    fn step(risk: RiskLevel) -> PlanStep {
        PlanStep {
            id: "edit-core".to_owned(),
            title: "Edit core".to_owned(),
            description: "Propose a scoped text patch.".to_owned(),
            dependencies: Vec::new(),
            path_scopes: vec![PathScope {
                path: "crates/danai-core".to_owned(),
                include_descendants: true,
            }],
            verification: vec![VerificationCheck::CargoFmt, VerificationCheck::CargoTest],
            risk,
        }
    }

    fn patch(path: &str) -> String {
        format!(
            "diff --git a/{path} b/{path}\nindex 1234567..abcdef0 100644\n--- a/{path}\n+++ b/{path}\n@@ -1,2 +1,3 @@\n pub fn old() {{}}\n+// added\n pub fn tail() {{}}\n"
        )
    }

    #[test]
    fn reviews_hunks_and_authorizes_each_changed_path() {
        let mut policy = PolicySession::new(Policy::default()).expect("policy");
        let review = review_unified_diff(
            &patch("crates/danai-core/src/lib.rs"),
            &step(RiskLevel::Low),
            &mut policy,
            false,
        )
        .expect("valid patch");

        assert_eq!(review.files.len(), 1);
        assert_eq!(review.files[0].additions, 1);
        assert_eq!(review.files[0].deletions, 0);
        assert_eq!(review.total_hunks, 1);
        assert_eq!(review.total_additions, 1);
    }

    #[test]
    fn rejects_paths_outside_step_scope_and_parent_traversal() {
        let mut policy = PolicySession::new(Policy::default()).expect("policy");
        let error = review_unified_diff(
            &patch("README.md"),
            &step(RiskLevel::Low),
            &mut policy,
            false,
        )
        .expect_err("out of scope");
        assert_eq!(error.kind, PatchErrorKind::PolicyDenied);

        let mut policy = PolicySession::new(Policy::default()).expect("policy");
        let error = review_unified_diff(
            &patch("../secret.txt"),
            &step(RiskLevel::Low),
            &mut policy,
            false,
        )
        .expect_err("parent traversal");
        assert_eq!(error.kind, PatchErrorKind::PolicyDenied);
    }

    #[test]
    fn requires_approval_for_high_risk_patch_proposals() {
        let mut policy = PolicySession::new(Policy::default()).expect("policy");
        let error = review_unified_diff(
            &patch("crates/danai-core/src/lib.rs"),
            &step(RiskLevel::High),
            &mut policy,
            false,
        )
        .expect_err("approval required");
        assert_eq!(error.kind, PatchErrorKind::PolicyDenied);

        let mut policy = PolicySession::new(Policy::default()).expect("policy");
        assert!(
            review_unified_diff(
                &patch("crates/danai-core/src/lib.rs"),
                &step(RiskLevel::High),
                &mut policy,
                true,
            )
            .is_ok()
        );
    }

    #[test]
    fn rejects_binary_rename_mode_and_malformed_hunks() {
        let mut policy = PolicySession::new(Policy::default()).expect("policy");
        let binary = "diff --git a/crates/danai-core/file.bin b/crates/danai-core/file.bin\nGIT binary patch\n";
        assert_eq!(
            review_unified_diff(binary, &step(RiskLevel::Low), &mut policy, false)
                .expect_err("binary patch")
                .kind,
            PatchErrorKind::UnsupportedPatchFeature
        );

        let mut policy = PolicySession::new(Policy::default()).expect("policy");
        let rename = "diff --git a/crates/danai-core/old.rs b/crates/danai-core/new.rs\n";
        assert_eq!(
            review_unified_diff(rename, &step(RiskLevel::Low), &mut policy, false)
                .expect_err("rename")
                .kind,
            PatchErrorKind::UnsupportedPatchFeature
        );

        let mut policy = PolicySession::new(Policy::default()).expect("policy");
        let malformed =
            patch("crates/danai-core/src/lib.rs").replace("@@ -1,2 +1,3 @@", "@@ -1,9 +1,9 @@");
        assert_eq!(
            review_unified_diff(&malformed, &step(RiskLevel::Low), &mut policy, false)
                .expect_err("bad hunk counts")
                .kind,
            PatchErrorKind::InvalidHunkBody
        );
    }

    #[test]
    fn enforces_patch_size_and_rejects_empty_input() {
        let mut policy = PolicySession::new(Policy::default()).expect("policy");
        assert_eq!(
            review_unified_diff("", &step(RiskLevel::Low), &mut policy, false)
                .expect_err("empty patch")
                .kind,
            PatchErrorKind::EmptyPatch
        );

        let large = "x".repeat(MAX_PATCH_BYTES + 1);
        assert_eq!(
            review_unified_diff(&large, &step(RiskLevel::Low), &mut policy, false)
                .expect_err("oversized patch")
                .kind,
            PatchErrorKind::PatchTooLarge
        );
    }

    #[test]
    fn denies_sensitive_paths_through_policy_layer() {
        let mut policy = PolicySession::new(Policy::default()).expect("policy");
        let error = review_unified_diff(
            &patch("crates/danai-core/.env"),
            &step(RiskLevel::Low),
            &mut policy,
            false,
        )
        .expect_err("secret path");
        assert_eq!(error.kind, PatchErrorKind::PolicyDenied);
    }
}
