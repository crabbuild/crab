//! Dataset/model release manifest data model.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::core::error::{CrabError, Result};

pub const RELEASE_MANIFEST_SCHEMA_VERSION: u16 = 1;
pub const RELEASE_MANIFEST_DIGEST_PREFIX: &str = "b3:";

/// Deterministic release manifest binding a Git revision to Crab content.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ReleaseManifest {
    pub schema_version: u16,
    pub release_id: String,
    pub revision: ReleaseRevision,
    pub selected_refs: BTreeMap<String, ReleaseRefTarget>,
    pub crab: ReleaseCrabInventory,
    pub workflow: ReleaseWorkflowMetadata,
    pub signature: ReleaseSignature,
}

impl ReleaseManifest {
    /// Return a copy with order-insensitive child lists sorted canonically.
    #[must_use]
    pub fn normalized(&self) -> Self {
        let mut manifest = self.clone();
        manifest.crab.large_files.sort_by(|left, right| {
            left.path
                .cmp(&right.path)
                .then_with(|| left.file_hash.cmp(&right.file_hash))
                .then_with(|| left.size.cmp(&right.size))
        });
        manifest.workflow.stages.sort_by(|left, right| {
            left.name
                .cmp(&right.name)
                .then_with(|| left.stage_hash.cmp(&right.stage_hash))
        });
        for stage in &mut manifest.workflow.stages {
            stage.outs.sort_by(|left, right| {
                left.path
                    .cmp(&right.path)
                    .then_with(|| left.file_hash.cmp(&right.file_hash))
                    .then_with(|| left.size.cmp(&right.size))
            });
        }
        manifest
    }

    /// Return a copy suitable for detached-signature identity checks.
    #[must_use]
    pub fn unsigned_identity(&self) -> Self {
        let mut manifest = self.clone();
        manifest.signature = ReleaseSignature::default();
        manifest
    }

    /// Serialize the normalized manifest as compact deterministic JSON bytes.
    pub fn canonical_bytes(&self) -> Result<Vec<u8>> {
        serde_json::to_vec(&self.normalized())
            .map_err(|e| CrabError::Internal(format!("release manifest serialize: {e}")))
    }

    /// Return the Blake3 content digest of the canonical manifest bytes.
    pub fn content_digest(&self) -> Result<String> {
        let bytes = self.canonical_bytes()?;
        Ok(format!(
            "{RELEASE_MANIFEST_DIGEST_PREFIX}{}",
            blake3::hash(&bytes).to_hex()
        ))
    }

    /// Return the digest over manifest content excluding detached-signature metadata.
    pub fn identity_digest(&self) -> Result<String> {
        self.unsigned_identity().content_digest()
    }
}

/// Git revision selected for the release.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ReleaseRevision {
    pub requested: String,
    pub commit: String,
}

/// Selected Git ref target included in a release manifest.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ReleaseRefTarget {
    pub oid: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peeled_oid: Option<String>,
}

/// Crab-managed large-file inventory included in a release manifest.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ReleaseCrabInventory {
    pub large_files: Vec<ReleaseLargeFile>,
}

/// One Crab pointer-backed file recorded by a release manifest.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ReleaseLargeFile {
    pub path: String,
    pub file_hash: String,
    pub size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shard_hint: Option<String>,
}

/// Workflow metadata captured alongside repository content.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ReleaseWorkflowMetadata {
    pub params: BTreeMap<String, String>,
    pub metrics: BTreeMap<String, String>,
    pub stages: Vec<ReleaseWorkflowStage>,
}

/// Workflow stage identity included in a release manifest.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ReleaseWorkflowStage {
    pub name: String,
    pub stage_hash: String,
    pub outs: Vec<ReleaseWorkflowOutput>,
}

/// One workflow output included in a release manifest stage.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ReleaseWorkflowOutput {
    pub path: String,
    pub file_hash: String,
    pub size: u64,
}

/// Detached signature metadata for a release manifest.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ReleaseSignature {
    pub state: ReleaseSignatureState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature_digest: Option<String>,
}

impl Default for ReleaseSignature {
    fn default() -> Self {
        Self {
            state: ReleaseSignatureState::Unsigned,
            key_id: None,
            signature_digest: None,
        }
    }
}

/// Signature state reported by release verification.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseSignatureState {
    Unsigned,
    Signed,
    Unsupported,
}

#[cfg(test)]
#[path = "release_tests.rs"]
mod tests;
