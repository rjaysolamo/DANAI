//! Bounded provenance and review metadata for an immutable skill artifact.
//!
//! Intake records are evidence only. They do not establish trust or authorize
//! activation, tool use, or execution.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::error::Error;
use std::fmt::{Display, Formatter};

use crate::skill::SkillManifest;

const MAX_PUBLISHER_BYTES: usize = 256;
const MAX_LICENSE_BYTES: usize = 256;
const MAX_SCANNER_BYTES: usize = 128;
const MAX_REVIEWER_BYTES: usize = 256;

/// Result reported by a scanner. A passing result is not an authorization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillScanStatus {
    NotRun,
    Passed,
    Findings,
    Failed,
}

/// Human review state, independent of scan results and runtime policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillReviewStatus {
    Pending,
    Reviewed,
    Rejected,
}

/// Provenance and review evidence bound to one exact manifest digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillIntakeRecord {
    source: String,
    revision: String,
    manifest_digest: String,
    publisher: String,
    license: Option<String>,
    scan_status: SkillScanStatus,
    scanner: Option<String>,
    scan_report_digest: Option<String>,
    review_status: SkillReviewStatus,
    reviewer: Option<String>,
    reviewed_manifest_digest: Option<String>,
}

impl SkillIntakeRecord {
    /// Creates metadata for a manifest without granting trust or permission.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        manifest: &SkillManifest,
        publisher: impl Into<String>,
        license: Option<String>,
        scan_status: SkillScanStatus,
        scanner: Option<String>,
        scan_report_digest: Option<String>,
        review_status: SkillReviewStatus,
        reviewer: Option<String>,
        reviewed_manifest_digest: Option<String>,
    ) -> Result<Self, SkillIntakeError> {
        let record = Self {
            source: manifest.source().to_owned(),
            revision: manifest.revision().to_owned(),
            manifest_digest: manifest
                .digest()
                .map_err(|_| SkillIntakeError::InvalidManifest)?,
            publisher: publisher.into(),
            license,
            scan_status,
            scanner,
            scan_report_digest,
            review_status,
            reviewer,
            reviewed_manifest_digest,
        };
        record.validate(manifest)?;
        Ok(record)
    }

    /// Rechecks the record against the exact manifest before relying on it.
    pub fn validate(&self, manifest: &SkillManifest) -> Result<(), SkillIntakeError> {
        let digest = manifest
            .digest()
            .map_err(|_| SkillIntakeError::InvalidManifest)?;
        if self.source != manifest.source()
            || self.revision != manifest.revision()
            || self.manifest_digest != digest
        {
            return Err(SkillIntakeError::ManifestMismatch);
        }
        validate_text(&self.publisher, MAX_PUBLISHER_BYTES)?;
        if let Some(license) = &self.license {
            validate_text(license, MAX_LICENSE_BYTES)?;
        }
        match self.scan_status {
            SkillScanStatus::NotRun
                if self.scanner.is_none() && self.scan_report_digest.is_none() => {}
            SkillScanStatus::NotRun => return Err(SkillIntakeError::InvalidScanEvidence),
            _ => {
                let scanner = self
                    .scanner
                    .as_deref()
                    .ok_or(SkillIntakeError::InvalidScanEvidence)?;
                validate_text(scanner, MAX_SCANNER_BYTES)?;
                if self
                    .scan_report_digest
                    .as_deref()
                    .is_some_and(|value| !is_sha256(value))
                {
                    return Err(SkillIntakeError::InvalidScanEvidence);
                }
            }
        }
        match self.review_status {
            SkillReviewStatus::Pending
                if self.reviewer.is_none() && self.reviewed_manifest_digest.is_none() => {}
            SkillReviewStatus::Pending => return Err(SkillIntakeError::InvalidReviewEvidence),
            SkillReviewStatus::Reviewed | SkillReviewStatus::Rejected => {
                let reviewer = self
                    .reviewer
                    .as_deref()
                    .ok_or(SkillIntakeError::InvalidReviewEvidence)?;
                validate_text(reviewer, MAX_REVIEWER_BYTES)?;
                if self.reviewed_manifest_digest.as_deref() != Some(digest.as_str()) {
                    return Err(SkillIntakeError::ManifestMismatch);
                }
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn publisher(&self) -> &str {
        &self.publisher
    }

    #[must_use]
    pub fn manifest_digest(&self) -> &str {
        &self.manifest_digest
    }

    #[must_use]
    pub fn scan_status(&self) -> SkillScanStatus {
        self.scan_status
    }

    #[must_use]
    pub fn review_status(&self) -> SkillReviewStatus {
        self.review_status
    }

    /// Requires an explicit reviewed state for a specific immutable manifest.
    pub fn validate_reviewed(&self, manifest: &SkillManifest) -> Result<(), SkillIntakeError> {
        self.validate(manifest)?;
        if self.review_status != SkillReviewStatus::Reviewed {
            return Err(SkillIntakeError::ReviewNotApproved);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillIntakeError {
    InvalidManifest,
    ManifestMismatch,
    InvalidText,
    InvalidScanEvidence,
    InvalidReviewEvidence,
    ReviewNotApproved,
}

impl Display for SkillIntakeError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "skill intake validation failed: {self:?}")
    }
}

impl Error for SkillIntakeError {}

fn validate_text(value: &str, max_bytes: usize) -> Result<(), SkillIntakeError> {
    if value.trim().is_empty() || value.len() > max_bytes || value.chars().any(char::is_control) {
        return Err(SkillIntakeError::InvalidText);
    }
    Ok(())
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skill::{SkillFileDigest, SkillManifest};

    fn manifest() -> SkillManifest {
        SkillManifest::new(
            "https://example.test/skills/demo",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            vec![
                SkillFileDigest::new(
                    "SKILL.md",
                    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
                )
                .expect("file digest"),
            ],
        )
        .expect("manifest")
    }

    #[test]
    fn records_provenance_scan_and_pending_review() {
        let manifest = manifest();
        let record = SkillIntakeRecord::new(
            &manifest,
            "publisher/example",
            Some("MIT".to_owned()),
            SkillScanStatus::Passed,
            Some("scanner-v1".to_owned()),
            None,
            SkillReviewStatus::Pending,
            None,
            None,
        )
        .expect("valid intake record");

        assert_eq!(record.scan_status(), SkillScanStatus::Passed);
        assert_eq!(record.review_status(), SkillReviewStatus::Pending);
        assert_eq!(record.manifest_digest(), manifest.digest().expect("digest"));
    }

    #[test]
    fn rejects_review_bound_to_another_manifest() {
        let manifest = manifest();
        assert_eq!(
            SkillIntakeRecord::new(
                &manifest,
                "publisher/example",
                None,
                SkillScanStatus::NotRun,
                None,
                None,
                SkillReviewStatus::Reviewed,
                Some("reviewer@example.test".to_owned()),
                Some("0".repeat(64)),
            ),
            Err(SkillIntakeError::ManifestMismatch)
        );
    }

    #[test]
    fn rejects_inconsistent_scan_and_review_evidence() {
        let manifest = manifest();
        assert_eq!(
            SkillIntakeRecord::new(
                &manifest,
                "publisher/example",
                None,
                SkillScanStatus::Passed,
                None,
                None,
                SkillReviewStatus::Pending,
                None,
                None,
            ),
            Err(SkillIntakeError::InvalidScanEvidence)
        );
        assert_eq!(
            SkillIntakeRecord::new(
                &manifest,
                "publisher/example",
                None,
                SkillScanStatus::NotRun,
                None,
                None,
                SkillReviewStatus::Reviewed,
                None,
                None,
            ),
            Err(SkillIntakeError::InvalidReviewEvidence)
        );
    }

    #[test]
    fn rejects_metadata_for_changed_manifest() {
        let manifest = manifest();
        let record = SkillIntakeRecord::new(
            &manifest,
            "publisher/example",
            None,
            SkillScanStatus::NotRun,
            None,
            None,
            SkillReviewStatus::Pending,
            None,
            None,
        )
        .expect("record");
        let changed = SkillManifest::new(
            manifest.source(),
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            manifest.files().to_vec(),
        )
        .expect("changed manifest");

        assert_eq!(
            record.validate(&changed),
            Err(SkillIntakeError::ManifestMismatch)
        );
    }

    #[test]
    fn scanner_pass_does_not_change_review_state() {
        let manifest = manifest();
        let record = SkillIntakeRecord::new(
            &manifest,
            "publisher/example",
            None,
            SkillScanStatus::Passed,
            Some("scanner-v1".to_owned()),
            None,
            SkillReviewStatus::Pending,
            None,
            None,
        )
        .expect("record");

        assert_eq!(record.review_status(), SkillReviewStatus::Pending);
    }
}
