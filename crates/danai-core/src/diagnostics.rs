//! Bounded, provenance-backed diagnostic report contracts for root-cause analysis.
//!
//! Reports distinguish observed facts from hypotheses. They are data only and
//! never authorize tool execution, repository writes, or policy changes.

#![forbid(unsafe_code)]

use crate::TaskId;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const DIAGNOSTIC_SCHEMA_VERSION: u16 = 1;
pub const MAX_DIAGNOSTIC_FINDINGS: usize = 128;
pub const MAX_DIAGNOSTIC_EVIDENCE: usize = 256;
pub const MAX_DIAGNOSTIC_TEXT_BYTES: usize = 4 * 1024;
pub const MAX_DIAGNOSTIC_REPORT_BYTES: usize = 256 * 1024;

/// The origin of a diagnostic evidence reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticEvidenceKind {
    SourceFile,
    BuildDiagnostic,
    TestResult,
    CiRun,
    LogRecord,
    DependencyMetadata,
    KnowledgeRecord,
}

/// A reference to evidence pinned to a repository revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiagnosticEvidence {
    pub kind: DiagnosticEvidenceKind,
    pub locator: String,
    pub repository_revision: String,
    /// SHA-256 of the referenced evidence bytes or canonical record.
    pub sha256: String,
}

/// A directly observed fact. It must be supported by at least one evidence item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiagnosticFact {
    pub statement: String,
    pub evidence_indices: Vec<u16>,
}

/// Confidence is expressed in basis points: 0 = 0%, 10_000 = 100%.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DiagnosticConfidence(u16);

impl DiagnosticConfidence {
    pub fn new(basis_points: u16) -> Result<Self, DiagnosticReportError> {
        if basis_points > 10_000 {
            return Err(DiagnosticReportError::InvalidConfidence);
        }
        Ok(Self(basis_points))
    }

    #[must_use]
    pub const fn basis_points(self) -> u16 {
        self.0
    }
}

/// A possible explanation, explicitly separated from observed facts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RootCauseHypothesis {
    pub statement: String,
    pub confidence: DiagnosticConfidence,
    pub supporting_fact_indices: Vec<u16>,
    pub contradicting_fact_indices: Vec<u16>,
    pub unknowns: Vec<String>,
}

/// A bounded, evidence-linked report for one engineering task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiagnosticReport {
    pub schema_version: u16,
    pub task_id: TaskId,
    pub repository_revision: String,
    pub created_at_unix_ms: u64,
    pub evidence: Vec<DiagnosticEvidence>,
    pub observed_facts: Vec<DiagnosticFact>,
    pub hypotheses: Vec<RootCauseHypothesis>,
    pub remediation_steps: Vec<String>,
    pub limitations: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticReportError {
    InvalidText,
    InvalidDigest,
    InvalidConfidence,
    TooManyItems,
    InvalidEvidenceReference,
    InvalidReport,
    ReportTooLarge,
}

impl std::fmt::Display for DiagnosticReportError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "diagnostic report validation failed: {self:?}")
    }
}

impl std::error::Error for DiagnosticReportError {}

impl DiagnosticReport {
    /// Validates all bounds, provenance references, and canonical evidence digests.
    pub fn validate(&self) -> Result<(), DiagnosticReportError> {
        if self.schema_version != DIAGNOSTIC_SCHEMA_VERSION
            || self.created_at_unix_ms == 0
            || self.evidence.is_empty()
            || self.observed_facts.is_empty()
            || self.evidence.len() > MAX_DIAGNOSTIC_EVIDENCE
            || self.observed_facts.len() > MAX_DIAGNOSTIC_FINDINGS
            || self.hypotheses.len() > MAX_DIAGNOSTIC_FINDINGS
        {
            return Err(DiagnosticReportError::InvalidReport);
        }
        validate_text(&self.repository_revision)?;
        let mut evidence_keys = BTreeSet::new();
        for item in &self.evidence {
            validate_text(&item.locator)?;
            validate_text(&item.repository_revision)?;
            validate_digest(&item.sha256)?;
            if item.repository_revision != self.repository_revision
                || !evidence_keys.insert((&item.kind, &item.locator, &item.sha256))
            {
                return Err(DiagnosticReportError::InvalidEvidenceReference);
            }
        }
        for fact in &self.observed_facts {
            validate_text(&fact.statement)?;
            validate_indices(&fact.evidence_indices, self.evidence.len())?;
            if fact.evidence_indices.is_empty() {
                return Err(DiagnosticReportError::InvalidEvidenceReference);
            }
        }
        for hypothesis in &self.hypotheses {
            validate_text(&hypothesis.statement)?;
            validate_indices(
                &hypothesis.supporting_fact_indices,
                self.observed_facts.len(),
            )?;
            validate_indices(
                &hypothesis.contradicting_fact_indices,
                self.observed_facts.len(),
            )?;
            for unknown in &hypothesis.unknowns {
                validate_text(unknown)?;
            }
        }
        for item in self.remediation_steps.iter().chain(&self.limitations) {
            validate_text(item)?;
        }
        let encoded = serde_json::to_vec(self).map_err(|_| DiagnosticReportError::InvalidReport)?;
        if encoded.len() > MAX_DIAGNOSTIC_REPORT_BYTES {
            return Err(DiagnosticReportError::ReportTooLarge);
        }
        Ok(())
    }
}

fn validate_text(value: &str) -> Result<(), DiagnosticReportError> {
    if value.trim().is_empty()
        || value.len() > MAX_DIAGNOSTIC_TEXT_BYTES
        || value.chars().any(char::is_control)
    {
        return Err(DiagnosticReportError::InvalidText);
    }
    Ok(())
}

fn validate_digest(value: &str) -> Result<(), DiagnosticReportError> {
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(DiagnosticReportError::InvalidDigest);
    }
    Ok(())
}

fn validate_indices(indices: &[u16], upper_bound: usize) -> Result<(), DiagnosticReportError> {
    let mut unique = BTreeSet::new();
    if indices
        .iter()
        .any(|index| usize::from(*index) >= upper_bound || !unique.insert(*index))
    {
        return Err(DiagnosticReportError::InvalidEvidenceReference);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_report() -> DiagnosticReport {
        DiagnosticReport {
            schema_version: DIAGNOSTIC_SCHEMA_VERSION,
            task_id: TaskId::new(),
            repository_revision: "a".repeat(40),
            created_at_unix_ms: 1_800_000_000_000,
            evidence: vec![DiagnosticEvidence {
                kind: DiagnosticEvidenceKind::BuildDiagnostic,
                locator: "ci://run/123/job/check".to_owned(),
                repository_revision: "a".repeat(40),
                sha256: "b".repeat(64),
            }],
            observed_facts: vec![DiagnosticFact {
                statement: "The workspace check exited with status 101.".to_owned(),
                evidence_indices: vec![0],
            }],
            hypotheses: vec![RootCauseHypothesis {
                statement: "A compiler error prevented the check from completing.".to_owned(),
                confidence: DiagnosticConfidence::new(7_500).expect("valid confidence"),
                supporting_fact_indices: vec![0],
                contradicting_fact_indices: Vec::new(),
                unknowns: vec![
                    "The complete compiler diagnostic has not been inspected.".to_owned(),
                ],
            }],
            remediation_steps: vec!["Inspect the pinned compiler diagnostic.".to_owned()],
            limitations: vec!["The hypothesis is not yet confirmed.".to_owned()],
        }
    }

    #[test]
    fn validates_provenance_backed_report() {
        assert!(valid_report().validate().is_ok());
    }

    #[test]
    fn rejects_evidence_from_a_different_revision() {
        let mut report = valid_report();
        report.evidence[0].repository_revision = "c".repeat(40);
        assert_eq!(
            report.validate(),
            Err(DiagnosticReportError::InvalidEvidenceReference)
        );
    }

    #[test]
    fn rejects_facts_without_evidence_and_out_of_range_indices() {
        let mut report = valid_report();
        report.observed_facts[0].evidence_indices.clear();
        assert_eq!(
            report.validate(),
            Err(DiagnosticReportError::InvalidEvidenceReference)
        );
        report.observed_facts[0].evidence_indices = vec![1];
        assert_eq!(
            report.validate(),
            Err(DiagnosticReportError::InvalidEvidenceReference)
        );
    }

    #[test]
    fn rejects_invalid_digest_and_confidence() {
        let mut report = valid_report();
        report.evidence[0].sha256 = "not-a-digest".to_owned();
        assert_eq!(report.validate(), Err(DiagnosticReportError::InvalidDigest));
        assert_eq!(
            DiagnosticConfidence::new(10_001),
            Err(DiagnosticReportError::InvalidConfidence)
        );
    }

    #[test]
    fn rejects_duplicate_evidence_and_duplicate_fact_references() {
        let mut report = valid_report();
        report.evidence.push(report.evidence[0].clone());
        assert_eq!(
            report.validate(),
            Err(DiagnosticReportError::InvalidEvidenceReference)
        );
        let mut report = valid_report();
        report.observed_facts[0].evidence_indices = vec![0, 0];
        assert_eq!(
            report.validate(),
            Err(DiagnosticReportError::InvalidEvidenceReference)
        );
    }
}
