//! Immutable skill artifact manifests and content-integrity verification.
//!
//! This module treats skill files as opaque bytes. It never parses instructions,
//! executes scripts, activates skills, or grants capabilities.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt::{Display, Formatter};

pub const MAX_SKILL_SOURCE_BYTES: usize = 2_048;
pub const MAX_SKILL_REVISION_BYTES: usize = 64;
pub const MAX_SKILL_FILES: usize = 1_024;
pub const MAX_SKILL_PATH_BYTES: usize = 4_096;
pub const MAX_SKILL_FILE_BYTES: usize = 1024 * 1024;
pub const MAX_SKILL_TOTAL_BYTES: usize = 16 * 1024 * 1024;

/// Immutable expected content for one file in a skill artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillFileDigest {
    path: String,
    sha256: String,
}

impl SkillFileDigest {
    pub fn new(
        path: impl Into<String>,
        sha256: impl Into<String>,
    ) -> Result<Self, SkillManifestError> {
        let value = Self {
            path: path.into(),
            sha256: sha256.into(),
        };
        validate_path(&value.path)?;
        if !is_sha256(&value.sha256) {
            return Err(SkillManifestError::InvalidDigest);
        }
        Ok(value)
    }

    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    #[must_use]
    pub fn sha256(&self) -> &str {
        &self.sha256
    }
}

/// A pinned skill source and the complete expected file manifest.
///
/// Construct with `new` and verify every supplied file before using the
/// artifact. Deserialized manifests must still pass verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillManifest {
    source: String,
    revision: String,
    files: Vec<SkillFileDigest>,
}

impl SkillManifest {
    pub fn new(
        source: impl Into<String>,
        revision: impl Into<String>,
        mut files: Vec<SkillFileDigest>,
    ) -> Result<Self, SkillManifestError> {
        let manifest = Self {
            source: source.into(),
            revision: revision.into(),
            files: {
                files.sort_by(|left, right| left.path.cmp(&right.path));
                files
            },
        };
        manifest.validate()?;
        Ok(manifest)
    }

    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    #[must_use]
    pub fn revision(&self) -> &str {
        &self.revision
    }

    #[must_use]
    pub fn files(&self) -> &[SkillFileDigest] {
        &self.files
    }

    /// Verifies exact file membership and SHA-256 content for a pinned artifact.
    ///
    /// This proves integrity against the supplied manifest only. It does not
    /// establish that the publisher, instructions, or code are safe.
    pub fn verify(
        &self,
        files: &[SkillArtifactFile<'_>],
    ) -> Result<SkillVerification, SkillManifestError> {
        self.validate()?;
        let expected: BTreeMap<&str, &str> = self
            .files
            .iter()
            .map(|file| (file.path.as_str(), file.sha256.as_str()))
            .collect();
        let mut seen = BTreeSet::new();
        let mut total_bytes = 0usize;

        for file in files {
            validate_path(file.path)?;
            if !seen.insert(file.path) {
                return Err(SkillManifestError::DuplicatePath);
            }
            let expected_digest = expected
                .get(file.path)
                .ok_or(SkillManifestError::FileSetMismatch)?;
            if file.contents.len() > MAX_SKILL_FILE_BYTES {
                return Err(SkillManifestError::FileTooLarge);
            }
            total_bytes = total_bytes
                .checked_add(file.contents.len())
                .ok_or(SkillManifestError::ArtifactTooLarge)?;
            if total_bytes > MAX_SKILL_TOTAL_BYTES {
                return Err(SkillManifestError::ArtifactTooLarge);
            }
            if sha256_hex(file.contents).as_str() != *expected_digest {
                return Err(SkillManifestError::DigestMismatch);
            }
        }

        if seen.len() != expected.len() {
            return Err(SkillManifestError::FileSetMismatch);
        }

        let artifact_digest = self.digest()?;
        Ok(SkillVerification {
            artifact_digest,
            file_count: files.len(),
            total_bytes,
        })
    }

    /// Returns a stable digest binding the source, revision, and sorted file list.
    pub fn digest(&self) -> Result<String, SkillManifestError> {
        self.validate()?;
        let mut hasher = Sha256::new();
        hasher.update(b"DANAI-SKILL-MANIFEST-V1\0");
        hasher.update(self.source.as_bytes());
        hasher.update([0]);
        hasher.update(self.revision.as_bytes());
        hasher.update([0]);
        for file in &self.files {
            hasher.update(file.path.as_bytes());
            hasher.update([0]);
            hasher.update(file.sha256.as_bytes());
            hasher.update([0]);
        }
        Ok(hex_digest(&hasher.finalize()))
    }

    fn validate(&self) -> Result<(), SkillManifestError> {
        if self.source.trim().is_empty()
            || self.source.len() > MAX_SKILL_SOURCE_BYTES
            || self.source.chars().any(char::is_control)
            || self.source.chars().any(char::is_whitespace)
        {
            return Err(SkillManifestError::InvalidSource);
        }
        if !matches!(self.revision.len(), 40 | 64)
            || !self.revision.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(SkillManifestError::InvalidRevision);
        }
        if self.files.is_empty() {
            return Err(SkillManifestError::EmptyManifest);
        }
        if self.files.len() > MAX_SKILL_FILES {
            return Err(SkillManifestError::TooManyFiles);
        }

        let mut previous: Option<&str> = None;
        for file in &self.files {
            validate_path(&file.path)?;
            if !is_sha256(&file.sha256) {
                return Err(SkillManifestError::InvalidDigest);
            }
            if previous.is_some_and(|path| path >= file.path.as_str()) {
                return Err(SkillManifestError::DuplicatePath);
            }
            previous = Some(&file.path);
        }
        Ok(())
    }
}

/// One already-read file. The verifier does not access the filesystem.
#[derive(Debug, Clone, Copy)]
pub struct SkillArtifactFile<'a> {
    pub path: &'a str,
    pub contents: &'a [u8],
}

/// Evidence that all files exactly match a manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillVerification {
    pub artifact_digest: String,
    pub file_count: usize,
    pub total_bytes: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillManifestError {
    InvalidSource,
    InvalidRevision,
    EmptyManifest,
    TooManyFiles,
    InvalidPath,
    DuplicatePath,
    InvalidDigest,
    FileSetMismatch,
    FileTooLarge,
    ArtifactTooLarge,
    DigestMismatch,
}

impl Display for SkillManifestError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "skill manifest verification failed: {self:?}")
    }
}

impl Error for SkillManifestError {}

fn validate_path(path: &str) -> Result<(), SkillManifestError> {
    if path.is_empty()
        || path.len() > MAX_SKILL_PATH_BYTES
        || path.starts_with('/')
        || path.contains('\\')
        || path.contains(':')
        || path.chars().any(char::is_control)
        || path
            .split('/')
            .any(|part| part.is_empty() || matches!(part, "." | ".."))
    {
        return Err(SkillManifestError::InvalidPath);
    }
    Ok(())
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn sha256_hex(contents: &[u8]) -> String {
    hex_digest(&Sha256::digest(contents))
}

fn hex_digest(digest: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(digest.len() * 2);
    for byte in digest {
        output.push(char::from(HEX[usize::from(byte >> 4)]));
        output.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_digest(path: &str, contents: &[u8]) -> SkillFileDigest {
        SkillFileDigest::new(path, sha256_hex(contents)).expect("valid file digest")
    }

    #[test]
    fn verifies_pinned_complete_artifact_and_is_order_independent() {
        let readme = b"# Untrusted skill instructions";
        let script = b"echo must not run";
        let manifest = SkillManifest::new(
            "https://example.test/skills/demo",
            "a".repeat(40),
            vec![
                file_digest("scripts/check.sh", script),
                file_digest("SKILL.md", readme),
            ],
        )
        .expect("valid manifest");

        let result = manifest
            .verify(&[
                SkillArtifactFile {
                    path: "SKILL.md",
                    contents: readme,
                },
                SkillArtifactFile {
                    path: "scripts/check.sh",
                    contents: script,
                },
            ])
            .expect("exact artifact verifies");

        assert_eq!(result.file_count, 2);
        assert_eq!(result.total_bytes, readme.len() + script.len());
        assert_eq!(result.artifact_digest, manifest.digest().expect("digest"));
    }

    #[test]
    fn rejects_content_changed_after_review() {
        let manifest = SkillManifest::new(
            "https://example.test/skills/demo",
            "b".repeat(40),
            vec![file_digest("SKILL.md", b"reviewed")],
        )
        .expect("valid manifest");

        assert_eq!(
            manifest.verify(&[SkillArtifactFile {
                path: "SKILL.md",
                contents: b"changed",
            }]),
            Err(SkillManifestError::DigestMismatch)
        );
    }

    #[test]
    fn rejects_missing_extra_and_duplicate_files() {
        let manifest = SkillManifest::new(
            "https://example.test/skills/demo",
            "c".repeat(40),
            vec![file_digest("SKILL.md", b"ok")],
        )
        .expect("valid manifest");

        assert_eq!(
            manifest.verify(&[]),
            Err(SkillManifestError::FileSetMismatch)
        );
        assert_eq!(
            manifest.verify(&[
                SkillArtifactFile {
                    path: "SKILL.md",
                    contents: b"ok",
                },
                SkillArtifactFile {
                    path: "extra.txt",
                    contents: b"extra",
                },
            ]),
            Err(SkillManifestError::FileSetMismatch)
        );
        assert_eq!(
            manifest.verify(&[
                SkillArtifactFile {
                    path: "SKILL.md",
                    contents: b"ok",
                },
                SkillArtifactFile {
                    path: "SKILL.md",
                    contents: b"ok",
                },
            ]),
            Err(SkillManifestError::DuplicatePath)
        );
    }

    #[test]
    fn rejects_traversal_and_non_portable_paths() {
        for path in [
            "../secret",
            "/absolute",
            "a/../b",
            "a//b",
            "a\\b",
            "C:/secret",
        ] {
            assert_eq!(
                SkillFileDigest::new(path, "0".repeat(64)),
                Err(SkillManifestError::InvalidPath),
                "accepted unsafe path: {path}"
            );
        }
    }

    #[test]
    fn rejects_unpinned_revisions_and_noncanonical_digests() {
        assert_eq!(
            SkillManifest::new(
                "https://example.test/skills/demo",
                "main",
                vec![file_digest("SKILL.md", b"ok")],
            ),
            Err(SkillManifestError::InvalidRevision)
        );
        assert_eq!(
            SkillFileDigest::new("SKILL.md", "A".repeat(64)),
            Err(SkillManifestError::InvalidDigest)
        );
    }

    #[test]
    fn enforces_file_and_total_byte_limits() {
        let oversized = vec![0u8; MAX_SKILL_FILE_BYTES + 1];
        let manifest = SkillManifest::new(
            "https://example.test/skills/demo",
            "d".repeat(40),
            vec![file_digest("SKILL.md", &oversized)],
        )
        .expect("manifest can describe content larger than allowed");
        assert_eq!(
            manifest.verify(&[SkillArtifactFile {
                path: "SKILL.md",
                contents: &oversized,
            }]),
            Err(SkillManifestError::FileTooLarge)
        );
    }

    #[test]
    fn enforces_aggregate_byte_limit() {
        let contents = vec![vec![0u8; MAX_SKILL_FILE_BYTES]; 17];
        let paths: Vec<String> = (0..contents.len())
            .map(|index| format!("file-{index}.bin"))
            .collect();
        let digests = paths
            .iter()
            .zip(&contents)
            .map(|(path, bytes)| {
                SkillFileDigest::new(path.clone(), sha256_hex(bytes)).expect("valid digest")
            })
            .collect();
        let manifest = SkillManifest::new(
            "https://example.test/skills/demo",
            "f".repeat(40),
            digests,
        )
        .expect("valid manifest");
        let files: Vec<SkillArtifactFile<'_>> = paths
            .iter()
            .zip(&contents)
            .map(|(path, bytes)| SkillArtifactFile {
                path,
                contents: bytes,
            })
            .collect();

        assert_eq!(
            manifest.verify(&files),
            Err(SkillManifestError::ArtifactTooLarge)
        );
    }

    #[test]
    fn manifest_digest_changes_when_source_revision_or_content_changes() {
        let first = SkillManifest::new(
            "https://example.test/skills/demo",
            "e".repeat(40),
            vec![file_digest("SKILL.md", b"first")],
        )
        .expect("first manifest");
        let changed = SkillManifest::new(
            "https://example.test/skills/demo",
            "f".repeat(40),
            vec![file_digest("SKILL.md", b"first")],
        )
        .expect("changed manifest");
        assert_ne!(
            first.digest().expect("digest"),
            changed.digest().expect("digest")
        );
    }
}
