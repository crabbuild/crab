//! Per-pack annotation for ref-based fetch filtering.
//!
//! [`PackMetadata`] records ref tip commits known to be reachable from objects
//! in a pack. Stored alongside the pack at `packs/pack-{sha}.meta` as JSON.
//! A content-addressed pack can be selected by more than one push, so writers
//! CAS-union tips while the committed pack-index entry may contain a subset.

use serde::{Deserialize, Serialize};

use crate::error::{MetadataError, Result};
use crate::manifests::PackManifestEntry;
use crate::validation::{corrupt_object, validate_content_hash, validate_sha1};

/// Maximum size of a per-pack ref-tip sidecar read into memory.
///
/// The sidecar is an optional fetch-filtering hint. Readers that encounter a
/// larger object can safely treat it as legacy metadata, while writers replace
/// an oversized ref-tip list with an empty hint before publishing.
pub const MAX_PACK_METADATA_BYTES: u64 = 8 * 1024 * 1024;

/// Per-pack annotation recording which ref tip commits are reachable
/// from objects in the pack.
///
/// Enables ref-based fetch filtering: the fetch pipeline can skip packs
/// whose `ref_tips` do not intersect the requested refs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackMetadata {
    /// Pack ID (SHA hash).
    pub pack_id: String,
    /// Ref tip commit OIDs reachable from this pack's objects.
    pub ref_tips: Vec<String>,
    /// Object count in the pack.
    pub object_count: u64,
}

/// Serializes a pack metadata sidecar when it fits the bounded sidecar format.
///
/// Returns `Ok(None)` when the ref-tip hint would exceed
/// [`MAX_PACK_METADATA_BYTES`]. Callers can safely publish an empty hint in
/// that case; fetch then retains the pack instead of relying on incomplete
/// filtering metadata.
pub fn serialize_pack_metadata_bounded(metadata: &PackMetadata) -> Result<Option<Vec<u8>>> {
    let bytes = serde_json::to_vec(metadata).map_err(|error| {
        MetadataError::Internal(format!("pack metadata serialization failed: {error}"))
    })?;
    if u64::try_from(bytes.len()).is_ok_and(|size| size > MAX_PACK_METADATA_BYTES) {
        return Ok(None);
    }
    Ok(Some(bytes))
}

/// Parses a pack metadata sidecar from JSON bytes.
///
/// Returns [`crate::error::MetadataError::CorruptObject`] with `path` when the
/// payload is not valid JSON for [`PackMetadata`].
pub fn parse_pack_metadata(bytes: &[u8], path: &str) -> Result<PackMetadata> {
    if u64::try_from(bytes.len()).is_ok_and(|size| size > MAX_PACK_METADATA_BYTES) {
        return Err(corrupt_object(
            path,
            format!(
                "pack metadata is {} bytes; bounded reads support at most {MAX_PACK_METADATA_BYTES} bytes",
                bytes.len()
            ),
        ));
    }
    serde_json::from_slice(bytes)
        .map_err(|error| corrupt_object(path, format!("invalid pack metadata JSON: {error}")))
}

/// Validates that a pack metadata sidecar matches its pack-index entry.
///
/// Returns [`crate::error::MetadataError::CorruptObject`] when the sidecar's
/// pack ID or object count disagrees with `entry`, or the sidecar does not
/// cover every reachable ref tip committed by `entry`.
pub fn validate_pack_metadata_for_entry(
    metadata: &PackMetadata,
    entry: &PackManifestEntry,
) -> Result<()> {
    validate_content_hash(&metadata.pack_id, "pack metadata pack_id", "pack metadata")?;
    if metadata.pack_id != entry.pack_id {
        return Err(corrupt_object(
            "pack metadata",
            "pack metadata pack_id does not match pack entry",
        ));
    }
    if metadata.object_count != entry.object_count {
        return Err(corrupt_object(
            "pack metadata",
            "pack metadata object_count does not match pack entry",
        ));
    }
    for tip in &metadata.ref_tips {
        validate_sha1(tip, "pack metadata ref tip", "pack metadata")?;
    }
    let metadata_tips = metadata
        .ref_tips
        .iter()
        .map(String::as_str)
        .collect::<std::collections::HashSet<_>>();
    if entry
        .ref_tips
        .iter()
        .any(|tip| !metadata_tips.contains(tip.as_str()))
    {
        return Err(corrupt_object(
            "pack metadata",
            "pack metadata does not cover pack entry ref_tips",
        ));
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
#[path = "pack_metadata_tests.rs"]
mod tests;
