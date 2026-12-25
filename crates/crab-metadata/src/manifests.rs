//! Versioned wrappers with generation counters for CAS-updated mutable state.
//!
//! `PackList` and `ShardList` are the two versioned lists in a crab
//! repository. Each is a JSON object with a monotonically increasing
//! `generation` counter and a list of entry names (pack or shard hashes).
//! Updates go through the JSON CAS loop owned by `crab-storage`.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::error::{MetadataError, Result};
use crate::segmented::{self, SegmentKind, SegmentWrite, ShardSegmentEntry};
use crate::validation::{corrupt_object, validate_content_hash, validate_sha1};

/// Canonical Crab manifest format version.
pub const MANIFEST_VERSION: u32 = 1;

/// A compacted repository snapshot.
///
/// Stored at `{repo}/manifest`. Contains refs inline and content hashes
/// pointing to immutable segmented indexes. Committed journal transactions
/// newer than this snapshot are materialized on reads until compaction.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// Format version. Always [`MANIFEST_VERSION`].
    pub version: u32,
    /// Monotonically increasing generation number.
    pub generation: u64,
    /// ISO 8601 timestamp of the push that created this generation.
    pub created_at: String,
    /// Identity of the pusher.
    pub pusher: Option<String>,
    /// Unique session ID for the push.
    pub session_id: String,
    /// Complete ref map: ref name to SHA.
    pub refs: BTreeMap<String, String>,
    /// Peeled-target map for annotated tags: ref name to target-commit SHA.
    pub peeled_refs: BTreeMap<String, String>,
    /// HEAD symref target, such as `refs/heads/main`.
    pub head: String,
    /// Blake3 hash of the segmented shard-index object.
    pub shard_index_hash: String,
    /// Blake3 hash of the segmented pack-index object.
    pub pack_index_hash: String,
    /// Blake3 commitment to the semantically validated Git state.
    pub git_validation_digest: String,
    /// Blake3 hash of the complete split commit-graph descriptor.
    pub commit_graph_hash: Option<String>,
    /// Blake3 hash of the generation-bound path-state descriptor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_state_hash: Option<String>,
    /// Blake3 hash of the ref-registry bulk object.
    pub ref_registry_hash: Option<String>,
}

impl Manifest {
    /// Create an empty generation-0 manifest for a freshly initialized repo.
    #[must_use]
    pub fn default_for_repo(head: &str) -> Self {
        let mut manifest = Self {
            version: MANIFEST_VERSION,
            generation: 0,
            created_at: String::new(),
            pusher: None,
            session_id: String::new(),
            refs: BTreeMap::new(),
            peeled_refs: BTreeMap::new(),
            head: head.to_owned(),
            shard_index_hash: String::new(),
            pack_index_hash: String::new(),
            git_validation_digest: String::new(),
            commit_graph_hash: None,
            path_state_hash: None,
            ref_registry_hash: None,
        };
        manifest.seal_git_validation();
        manifest
    }

    /// Seal the manifest of one captured Git state.
    ///
    /// Indexes derived from the state name these hashes, so every reader must
    /// arrive at the same ones. `packs` lists each pack once, ordered by ID.
    pub fn for_git_state(
        head: &str,
        generation: u64,
        refs: BTreeMap<String, String>,
        peeled_refs: BTreeMap<String, String>,
        packs: &[PackManifestEntry],
    ) -> Result<Self> {
        let mut manifest = Self::default_for_repo(head);
        manifest.generation = generation;
        manifest.refs = refs;
        manifest.peeled_refs = peeled_refs;
        if !packs.is_empty() {
            manifest.pack_index_hash = compact_pack_index(generation, packs)?.0;
        }
        manifest.seal_git_validation();
        Ok(manifest)
    }

    /// Seal the current Git state after its publication owner validates it.
    pub fn seal_git_validation(&mut self) {
        self.git_validation_digest = self.expected_git_validation_digest();
    }

    fn expected_git_validation_digest(&self) -> String {
        fn field(hasher: &mut blake3::Hasher, bytes: &[u8]) {
            hasher.update(&(bytes.len() as u64).to_le_bytes());
            hasher.update(bytes);
        }

        let mut hasher = blake3::Hasher::new();
        hasher.update(b"crab manifest validated git state\0");
        hasher.update(&self.generation.to_le_bytes());
        field(&mut hasher, self.pack_index_hash.as_bytes());
        field(&mut hasher, self.head.as_bytes());
        for (name, oid) in &self.refs {
            field(&mut hasher, name.as_bytes());
            field(&mut hasher, oid.as_bytes());
        }
        for (name, oid) in &self.peeled_refs {
            field(&mut hasher, name.as_bytes());
            field(&mut hasher, oid.as_bytes());
        }
        hasher.finalize().to_hex().to_string()
    }
}

/// Validates a manifest payload before callers trust its references.
///
/// Returns [`MetadataError::CorruptObject`] when the manifest version, ref OIDs,
/// HEAD target, or metadata content hashes are malformed.
pub fn validate_manifest_payload(manifest: &Manifest) -> Result<()> {
    if manifest.version != MANIFEST_VERSION {
        return Err(corrupt_object(
            "manifest",
            format!("manifest must use version {MANIFEST_VERSION}"),
        ));
    }
    for oid in manifest.refs.values() {
        validate_sha1(oid, "manifest ref oid", "manifest")?;
    }
    for oid in manifest.peeled_refs.values() {
        validate_sha1(oid, "manifest peeled ref oid", "manifest")?;
    }
    // An unborn branch remains valid when tags or other branches already exist.
    if !manifest.refs.is_empty()
        && !manifest.refs.contains_key(&manifest.head)
        && !manifest.head.starts_with("refs/heads/")
    {
        return Err(corrupt_object(
            "manifest",
            "manifest HEAD does not resolve to a ref",
        ));
    }
    validate_optional_content_hash(
        &manifest.shard_index_hash,
        "manifest shard_index_hash",
        "manifest",
    )?;
    validate_optional_content_hash(
        &manifest.pack_index_hash,
        "manifest pack_index_hash",
        "manifest",
    )?;
    validate_content_hash(
        &manifest.git_validation_digest,
        "manifest git_validation_digest",
        "manifest",
    )?;
    if manifest.git_validation_digest != manifest.expected_git_validation_digest() {
        return Err(corrupt_object(
            "manifest",
            "manifest Git validation digest does not match its committed Git state",
        ));
    }
    if let Some(hash) = &manifest.commit_graph_hash {
        validate_content_hash(hash, "manifest commit_graph_hash", "manifest")?;
    }
    if let Some(hash) = &manifest.path_state_hash {
        validate_content_hash(hash, "manifest path_state_hash", "manifest")?;
    }
    if let Some(hash) = &manifest.ref_registry_hash {
        validate_content_hash(hash, "manifest ref_registry_hash", "manifest")?;
    }
    Ok(())
}

fn validate_optional_content_hash(value: &str, field: &str, path: &str) -> Result<()> {
    if value.is_empty() {
        return Ok(());
    }
    validate_content_hash(value, field, path)
}

/// A single entry in the segmented pack index.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PackManifestEntry {
    /// Pack ID.
    pub pack_id: String,
    /// Pack size in bytes.
    pub size: u64,
    /// Blake3 content hash of the pack.
    pub content_hash: String,
    /// Ref tip commits reachable from this pack.
    pub ref_tips: Vec<String>,
    /// Number of Git objects in this pack.
    pub object_count: u64,
}

/// Validates a segmented pack-index record before callers trust it.
///
/// Returns [`MetadataError::CorruptObject`] when content-addressed IDs, size,
/// object count, or reachable ref-tip fields are malformed.
pub fn validate_pack_manifest_entry(entry: &PackManifestEntry) -> Result<()> {
    validate_content_hash(
        &entry.pack_id,
        "pack metadata pack_id",
        "pack metadata entry",
    )?;
    validate_content_hash(
        &entry.content_hash,
        "pack metadata content_hash",
        "pack metadata entry",
    )?;
    if entry.pack_id != entry.content_hash {
        return Err(corrupt_object(
            "pack metadata entry",
            "pack metadata content_hash must match pack_id",
        ));
    }
    if entry.size == 0 || entry.object_count == 0 {
        return Err(corrupt_object(
            "pack metadata entry",
            "pack metadata entry must describe a non-empty pack",
        ));
    }
    for tip in &entry.ref_tips {
        validate_sha1(tip, "pack metadata ref tip", "pack metadata entry")?;
    }
    Ok(())
}

/// Bulk metadata objects produced during manifest construction.
#[derive(Debug, Clone)]
pub struct BulkData {
    /// New shard segments and index object to upload before manifest CAS.
    pub shard_index: SegmentWrite,
    /// New pack segments and index object to upload before manifest CAS.
    pub pack_index: SegmentWrite,
}

/// Build an append-only shard-index update.
pub fn append_shard_index(
    base: segmented::SegmentIndex,
    generation: u64,
    shard_hashes: &[String],
) -> Result<(String, segmented::SegmentIndex, SegmentWrite)> {
    let entries: Vec<ShardSegmentEntry> = shard_hashes
        .iter()
        .map(|hash| ShardSegmentEntry {
            shard_hash: hash.clone(),
            size: 0,
        })
        .collect();
    segmented::append_records(SegmentKind::Shard, base, generation, &entries)
}

/// Build an append-only pack-index update.
pub fn append_pack_index(
    base: segmented::SegmentIndex,
    generation: u64,
    packs: &[PackManifestEntry],
) -> Result<(String, segmented::SegmentIndex, SegmentWrite)> {
    segmented::append_records(SegmentKind::Pack, base, generation, packs)
}

/// Build a compacted shard-index snapshot.
pub fn compact_shard_index(
    generation: u64,
    shard_hashes: &[String],
) -> Result<(String, segmented::SegmentIndex, SegmentWrite)> {
    let entries: Vec<ShardSegmentEntry> = shard_hashes
        .iter()
        .map(|hash| ShardSegmentEntry {
            shard_hash: hash.clone(),
            size: 0,
        })
        .collect();
    segmented::compact_records(SegmentKind::Shard, generation, &entries)
}

/// Build a compacted pack-index snapshot.
pub fn compact_pack_index(
    generation: u64,
    packs: &[PackManifestEntry],
) -> Result<(String, segmented::SegmentIndex, SegmentWrite)> {
    segmented::compact_records(SegmentKind::Pack, generation, packs)
}

/// Serialize a list of shard hashes into newline-delimited hex format.
#[must_use]
pub fn serialize_shard_list(hashes: &[String]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(hashes.len() * 65);
    for hash in hashes {
        buf.extend_from_slice(hash.as_bytes());
        buf.push(b'\n');
    }
    buf
}

/// Parse a newline-delimited shard list back into hex hash strings.
pub fn parse_shard_list(bytes: &[u8]) -> Result<Vec<String>> {
    let text = std::str::from_utf8(bytes).map_err(|e| MetadataError::CorruptObject {
        path: "shard-list".to_owned(),
        reason: format!("invalid UTF-8: {e}"),
    })?;

    if text.is_empty() {
        return Ok(Vec::new());
    }

    let mut hashes = Vec::new();
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        validate_content_hash(line, "shard-list hash", "shard-list")?;
        hashes.push(line.to_owned());
    }
    Ok(hashes)
}

/// Serialize a list of pack entries into JSONL format.
#[must_use]
pub fn serialize_pack_list(packs: &[PackManifestEntry]) -> Vec<u8> {
    let mut buf = Vec::new();
    for pack in packs {
        if let Ok(json) = serde_json::to_string(pack) {
            buf.extend_from_slice(json.as_bytes());
            buf.push(b'\n');
        }
    }
    buf
}

/// Parse a JSONL-formatted pack list back into pack records.
pub fn parse_pack_list(bytes: &[u8]) -> Result<Vec<PackManifestEntry>> {
    let text = std::str::from_utf8(bytes).map_err(|e| MetadataError::CorruptObject {
        path: "pack-list".to_owned(),
        reason: format!("invalid UTF-8: {e}"),
    })?;

    if text.is_empty() {
        return Ok(Vec::new());
    }

    let mut entries = Vec::new();
    for (i, line) in text.lines().enumerate() {
        if line.is_empty() {
            continue;
        }
        let entry: PackManifestEntry =
            serde_json::from_str(line).map_err(|e| MetadataError::CorruptObject {
                path: "pack-list".to_owned(),
                reason: format!("line {i}: {e}"),
            })?;
        validate_pack_manifest_entry(&entry)?;
        entries.push(entry);
    }
    Ok(entries)
}

/// Parses and validates pack segment entries from a segment body.
pub fn parse_pack_segment_entries(
    segment: &segmented::SegmentRef,
    bytes: &[u8],
    path: &str,
) -> Result<Vec<PackManifestEntry>> {
    let entries = segmented::parse_segment_records::<PackManifestEntry>(
        SegmentKind::Pack,
        segment,
        bytes,
        path,
    )?;
    validate_pack_manifest_entries(&entries)?;
    Ok(entries)
}

fn validate_pack_manifest_entries(entries: &[PackManifestEntry]) -> Result<()> {
    for entry in entries {
        validate_pack_manifest_entry(entry)?;
    }
    Ok(())
}

/// Set of all commit SHAs reachable from the advertised refs.
#[must_use]
pub fn manifest_reachable_objects(
    manifest: &Manifest,
    graph: Option<&dyn crate::commit_graph::CommitGraphTraversal>,
) -> HashSet<String> {
    let mut reachable: HashSet<String> = manifest.refs.values().cloned().collect();

    let Some(graph) = graph else {
        return reachable;
    };
    let roots = manifest
        .refs
        .iter()
        .map(|(name, oid)| manifest.peeled_refs.get(name).unwrap_or(oid).clone())
        .collect::<Vec<_>>();
    if let Some(commits) = graph.reachable_to_boundary(&roots, &[]) {
        reachable.extend(commits);
    }

    reachable
}

/// Versioned wrapper with a generation counter for CAS updates.
///
/// The generation counter is bumped on every successful CAS write,
/// providing a total ordering of versions. Readers use the
/// generation to detect stale cached copies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Versioned<T> {
    /// Monotonically increasing version counter.
    pub generation: u64,
    /// The manifest payload (list of pack names, shard hashes, etc.).
    pub entries: T,
}

impl<T: Default> Default for Versioned<T> {
    fn default() -> Self {
        Self {
            generation: 0,
            entries: T::default(),
        }
    }
}

/// Canonical pack entry with the ref tips reachable from the pack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackEntry {
    /// Pack ID (SHA hash).
    pub pack_id: String,
    /// Pack size in bytes.
    pub size: u64,
    /// Ref tips reachable from this pack. Empty means no filtering proof.
    pub ref_tips: Vec<String>,
}

impl PackEntry {
    /// Create one canonical pack entry.
    pub fn new(pack_id: impl Into<String>, size: u64, ref_tips: Vec<String>) -> Self {
        Self {
            pack_id: pack_id.into(),
            size,
            ref_tips,
        }
    }
}

/// Mutable list of pack entries, CAS-updated.
pub type PackList = Versioned<Vec<PackEntry>>;

/// Mutable list of shard hashes, CAS-updated.
pub type ShardList = Versioned<Vec<String>>;

#[cfg(test)]
#[allow(clippy::unwrap_used)]
#[path = "manifests_tests.rs"]
mod tests;
