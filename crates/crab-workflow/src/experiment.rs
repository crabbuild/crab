//! Experiment identifier + canonical naming for experiment-scoped refs
//! and remote storage paths.
//!
//! Every experiment is keyed by a [`ExperimentId`] — a UUIDv7 newtype.
//! UUIDv7 has a 48-bit millisecond Unix timestamp in its leading bits,
//! so sorting IDs lexicographically orders them by creation time (R19).
//! Stage cache entries and experiment metadata live under deterministic
//! ref and object-store paths that are derived here, never ad-hoc at
//! the call site.
//!
//! Naming helpers define the shared layout below. Metadata encoding and
//! validation use the same contracts; the asynchronous reader obtains bytes
//! through caller-supplied storage operations.
//!
//! - `refs/crab/exp/<uuid>` — experiment commit refs
//! - `refs/crab/exp-meta/<uuid>` — experiment metadata blob refs
//! - `refs/crab/stages/<hex>` — stage cache entry refs
//! - `workflow/stages/<ab>/<full-hex>.json` — sharded stage entry objects
//! - `workflow/exp/<uuid>/meta.json` — experiment metadata objects
//! - `workflow/exp/<uuid>/stage-refs.json` — experiment stage-ref lists

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub use crate::ExperimentId;
use crate::{Result, WorkflowError as CrabError};
use crab_types::workflow::StageHash;

/// Ref-name prefix (including trailing slash) for stage cache entries.
///
/// Kept as a `const` so the GC live-set walker (task 4.5) can match refs
/// by prefix without re-hardcoding the string.
pub const STAGE_REF_PREFIX: &str = "refs/crab/stages/";

/// Ref-name prefix (including trailing slash) for experiment commit refs.
///
/// An experiment commit ref points at a real git commit on a hidden
/// branch, so `git fetch` replicates it naturally (design §"Remote
/// Storage Layout").
pub const EXP_REF_PREFIX: &str = "refs/crab/exp/";

/// Ref-name prefix (including trailing slash) for experiment metadata
/// blob refs.
///
/// Separate namespace from `EXP_REF_PREFIX` so the commit ref and its
/// metadata can evolve independently under CAS (design §"Remote Storage
/// Layout").
pub const EXP_META_REF_PREFIX: &str = "refs/crab/exp-meta/";

/// A compare-and-swap update for one Git ref.
#[derive(Debug, Clone)]
pub struct RefCasOp {
    /// Full ref name, for example `refs/heads/main`.
    pub ref_name: String,
    /// ETag for a conditional update, or `None` when creating the ref.
    pub expected_etag: Option<String>,
    /// New object id or content hash the ref should target.
    pub new_sha: String,
}

/// Ref name for the experiment commit ref: `refs/crab/exp/<uuid>`.
///
/// This ref points at a real git commit on a disposable branch, so
/// `crab fetch` / `git fetch` replicate it alongside other refs
/// (design §"Remote Storage Layout").
pub fn exp_ref(id: &ExperimentId) -> String {
    format!("{EXP_REF_PREFIX}{id}")
}

/// Ref name for the experiment metadata ref: `refs/crab/exp-meta/<uuid>`.
///
/// Stored in its own namespace so the metadata blob can be CAS'd
/// independently of the commit ref.
pub fn exp_meta_ref(id: &ExperimentId) -> String {
    format!("{EXP_META_REF_PREFIX}{id}")
}

/// Ref name for a stage cache entry: `refs/crab/stages/<hex>`.
///
/// `<hex>` is the 64-character lowercase hex form of [`StageHash`]
/// (`hasher::StageHash::as_hex`). These refs live under
/// [`STAGE_REF_PREFIX`] for the GC live-set walker's benefit.
pub fn stage_ref(stage_hash: &StageHash) -> String {
    format!("{STAGE_REF_PREFIX}{}", stage_hash.as_hex())
}

/// Object-store key for a stage cache entry:
/// `workflow/stages/<ab>/<full-hex>.json`.
///
/// The two-character shard (`<ab>`) is the first two hex characters of
/// `stage_hash`. Sharding keeps single-prefix listings bounded for very
/// large repos where ~10^6 entries would otherwise fan out into one
/// directory (design §"Remote Storage Layout"). The value is a small
/// canonical JSON object, not a xorb.
///
/// Returns a relative object-store key with no leading slash — callers
/// prepend the per-repo `{repo_prefix}` when they talk to the
/// [`object_store::ObjectStore`].
pub fn stage_entry_object_path(stage_hash: &StageHash) -> String {
    let hex = stage_hash.as_hex();
    // `StageHash::as_hex` yields exactly 64 hex characters, so the
    // first two exist for every possible value and the slice is safe.
    // Assert via a defensive bound to make the invariant visible to
    // future maintainers without panicking in release builds.
    debug_assert_eq!(hex.len(), 64, "stage hash hex must be 64 chars");
    let shard = &hex[..2];
    format!("workflow/stages/{shard}/{hex}.json")
}

/// Object-store key for an experiment's metadata JSON blob:
/// `workflow/exp/<uuid>/meta.json`.
pub fn exp_meta_object_path(id: &ExperimentId) -> String {
    format!("workflow/exp/{id}/meta.json")
}

/// Object-store key for an experiment's list of referenced stage
/// hashes: `workflow/exp/<uuid>/stage-refs.json`.
///
/// Kept as a sibling to `meta.json` so the GC live-set walker can
/// enumerate an experiment's reachable stage refs with a single read
/// rather than scanning the metadata blob.
pub fn exp_stage_refs_object_path(id: &ExperimentId) -> String {
    format!("workflow/exp/{id}/stage-refs.json")
}

/// Current schema version for the experiment metadata blob on disk.
///
/// Readers refuse any blob outside the canonical v1 contract.
pub const EXPERIMENT_METADATA_SCHEMA_VERSION: u16 = 1;

/// Highest schema version this binary knows how to read.
pub const EXPERIMENT_METADATA_MAX_SUPPORTED_SCHEMA: u16 = EXPERIMENT_METADATA_SCHEMA_VERSION;

/// Full experiment state, persisted as a single canonical-JSON blob
/// under [`exp_meta_object_path`].
///
/// Field layout mirrors the on-disk JSON shape: every map is a
/// [`BTreeMap`] so serde emits sorted keys, producing byte-stable
/// output across builds and platforms. Two equivalent structs must
/// serialize to byte-identical bytes — consumers (GC live-set
/// walker, `exp diff`) rely on that property to cache meta-blob
/// content hashes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExperimentMetadata {
    /// Forward-compat schema stamp. Bumped whenever the on-disk
    /// shape gains or renames a field.
    pub schema_version: u16,

    /// Stable id of this experiment. Redundant with the ref name
    /// (the ref embeds the id), but carrying it inside the blob
    /// means a downloaded meta JSON is self-describing.
    pub exp_id: ExperimentId,

    /// Commit HEAD was at when the run started. Captured at run
    /// start, NOT at queue submission, because HEAD may have moved
    /// in between.
    pub base_commit: String,

    /// Commit HEAD was at when the experiment was queued, if
    /// known. Recorded for auditability when `crab exp run` is
    /// invoked via a queue. `None` for immediate runs where there
    /// is no distinct queue time.
    pub queue_commit: Option<String>,

    /// Optional human-readable experiment label from `crab exp run
    /// --name` or `crab exp save --name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// Optional human-readable experiment message from `crab exp run
    /// --message` or `crab exp save --message`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,

    /// Terminal state for list filters and audits.
    pub status: String,

    /// Parameter overrides applied to the tmpdir worktree before
    /// the DAG ran. Captured so `exp show` / `exp diff` can render
    /// what actually changed relative to `base_commit` without
    /// re-executing the override logic.
    pub param_overrides: BTreeMap<String, String>,

    /// Per-stage summary: stage name → lowercase-hex stage hash.
    /// Used by the GC live-set walker to enumerate an experiment's
    /// reachable stage cache entries without downloading the stage
    /// blobs themselves.
    pub stages: BTreeMap<String, String>,

    /// Collected metrics snapshots: declared metrics file path →
    /// parsed JSON value. A `serde_json::Value` rather than a
    /// structured type because metrics files are user-authored and
    /// schema-free.
    pub metrics: BTreeMap<String, serde_json::Value>,

    /// The `crab exp run` CLI args that produced this experiment,
    /// captured verbatim for `exp show` reproducibility. Does not
    /// include the `crab` prefix or environment variables.
    pub cli_args: Vec<String>,

    /// Host fingerprint string in the same format
    /// [`crate::cache::StageCacheEntry`] uses — e.g.
    /// `"linux-x86_64-crab-0.8.0"`. Used for cross-host diffing.
    pub host_fingerprint: String,

    /// RFC3339 millisecond timestamp of the run start. Wall-clock,
    /// so it's human-readable; humans don't compare durations off
    /// this field — they use `ended_at - started_at` interpreted by
    /// a date library, not by subtracting strings.
    pub started_at: String,

    /// RFC3339 millisecond timestamp of terminal state (success or
    /// failure). `None` while the experiment is still in-flight.
    pub ended_at: Option<String>,
}

impl ExperimentMetadata {
    /// Serialize to canonical JSON bytes.
    ///
    /// Byte-stable for equivalent structs: two calls on the same
    /// logical value produce identical output on every platform. The
    /// recipe is:
    ///
    /// 1. Use [`BTreeMap`] for every map field so serde_json emits
    ///    sorted keys directly.
    /// 2. Route through [`serde_json::Value`] and reorder object
    ///    keys with a canonicalizer, belt-and-braces in case a
    ///    nested user-supplied metrics object arrived with keys
    ///    ordered by insertion rather than sort.
    /// 3. Emit with `serde_json::to_vec` (no pretty-printing), so
    ///    there is no whitespace variation across writers.
    ///
    /// Returns [`CrabError::Internal`] if serde_json somehow fails
    /// to serialize the struct — in practice only a user-supplied
    /// metrics `serde_json::Value` with non-string object keys could
    /// trigger this, and that is already rejected by
    /// `MetricsSchemaMismatch` upstream.
    pub fn canonical_json(&self) -> Result<Vec<u8>> {
        let value = serde_json::to_value(self).map_err(|e| {
            CrabError::Internal(format!(
                "experiment metadata serialization failed for {}: {e}",
                self.exp_id
            ))
        })?;
        let canonical = canonicalize_json(value);
        serde_json::to_vec(&canonical).map_err(|e| {
            CrabError::Internal(format!(
                "experiment metadata canonical serialization failed for {}: {e}",
                self.exp_id
            ))
        })
    }

    /// Verify the requested experiment ID and canonical metadata hash.
    ///
    /// Returns [`CrabError::CorruptObject`] when either identity differs. The
    /// hash covers canonical metadata, so JSON whitespace does not affect it.
    pub fn verify_identity(&self, id: &ExperimentId, expected_hash: &str) -> Result<()> {
        self.verify_id(id)?;
        let actual_hash = self.content_hash()?;
        if expected_hash != actual_hash {
            return Err(CrabError::CorruptObject {
                path: exp_meta_ref(id),
                reason: format!(
                    "metadata ref points at {expected_hash}, but object hashes to {actual_hash}"
                ),
            });
        }
        Ok(())
    }

    fn verify_id(&self, id: &ExperimentId) -> Result<()> {
        if self.exp_id != *id {
            return Err(CrabError::CorruptObject {
                path: exp_meta_object_path(id),
                reason: format!(
                    "metadata id {} does not match requested experiment {id}",
                    self.exp_id
                ),
            });
        }
        Ok(())
    }

    /// Decode supported metadata and verify its requested experiment ID.
    ///
    /// Unsupported versions fail before full deserialization. Malformed JSON
    /// retains its source in [`CrabError::ExperimentMetadataMalformed`]. This
    /// checks schema and ID; remote readers must also verify the ref hash.
    pub fn from_json(bytes: &[u8], id: &ExperimentId) -> Result<Self> {
        let malformed = |source| CrabError::ExperimentMetadataMalformed {
            id: id.to_string(),
            source,
        };
        let probe: SchemaProbe = serde_json::from_slice(bytes).map_err(malformed)?;
        if probe.schema_version != EXPERIMENT_METADATA_SCHEMA_VERSION {
            return Err(CrabError::WorkflowExperimentMetadataSchemaNewer {
                id: id.to_string(),
                found: probe.schema_version,
                supported: EXPERIMENT_METADATA_MAX_SUPPORTED_SCHEMA,
            });
        }
        let metadata: Self = serde_json::from_slice(bytes).map_err(malformed)?;
        metadata.verify_id(id)?;
        Ok(metadata)
    }

    /// Content-address hash of the canonical JSON bytes.
    ///
    /// The meta-ref CAS (`refs/crab/exp-meta/<uuid>`) points at
    /// this hash rather than a git OID; the stored object lives at
    /// [`exp_meta_object_path`]. Two writers that produce the same
    /// logical metadata see the same hash, which is what makes
    /// ref-CAS ties resolvable by "read the winner's blob, compare
    /// hashes".
    ///
    /// Blake3 to match the rest of crab's content addressing; the
    /// returned string is 64 lowercase hex characters with no prefix.
    pub fn content_hash(&self) -> Result<String> {
        let bytes = self.canonical_json()?;
        Ok(blake3::hash(&bytes).to_hex().to_string())
    }
}

/// Canonicalize a `serde_json::Value` by recursively reordering
/// object keys alphabetically. Array order is preserved.
///
/// Kept private: callers only see the byte output via
/// [`ExperimentMetadata::canonical_json`]. This is the same pattern
/// `workflow::cache` uses — duplicated here rather than shared
/// because a cross-module helper would tie two otherwise
/// independent modules together for a three-line function.
fn canonicalize_json(value: serde_json::Value) -> serde_json::Value {
    use serde_json::{Map, Value};
    match value {
        Value::Object(map) => {
            let sorted: std::collections::BTreeMap<String, Value> = map.into_iter().collect();
            let mut out = Map::with_capacity(sorted.len());
            for (k, v) in sorted {
                out.insert(k, canonicalize_json(v));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.into_iter().map(canonicalize_json).collect()),
        other => other,
    }
}

/// In-memory handle to an experiment.
///
/// Wraps the durable [`ExperimentMetadata`] plus the git commit OID
/// that the experiment's commit ref
/// (`refs/crab/exp/<uuid>`) resolves to. The commit OID lives
/// outside the metadata blob because the blob is content-addressed —
/// the commit value pinning the ref can change over the experiment's
/// lifetime as the DAG progresses, while the metadata captures a
/// snapshot of the final (or current) state.
#[derive(Debug, Clone)]
pub struct Experiment {
    /// Durable metadata snapshot. The value written under
    /// [`exp_meta_object_path`].
    pub metadata: ExperimentMetadata,

    /// Git commit OID this experiment's commit ref points at, once
    /// it has been CAS'd. `None` before the initial commit-ref CAS
    /// has published a value.
    pub commit_oid: Option<String>,
}

impl Experiment {
    /// Build a fresh experiment with no published commit yet.
    pub fn new(metadata: ExperimentMetadata) -> Self {
        Self {
            metadata,
            commit_oid: None,
        }
    }

    /// Convenience borrow of the underlying id.
    pub fn id(&self) -> &ExperimentId {
        &self.metadata.exp_id
    }
}

/// Build a [`RefCasOp`] that CAS-writes the experiment's commit ref
/// (`refs/crab/exp/<uuid>`) to `commit_oid`.
///
/// For a brand-new experiment (no prior commit ref), pass
/// `expected_etag = None`; the existing CAS layer treats `None` as
/// "create only if absent" and fails loudly on collision.
///
/// For an update (retry after a contention, or a progressing DAG
/// advancing the commit), pass the etag observed on the most recent
/// read so the CAS is a conditional write.
pub fn build_exp_ref_cas(
    id: &ExperimentId,
    commit_oid: &str,
    expected_etag: Option<String>,
) -> RefCasOp {
    RefCasOp {
        ref_name: exp_ref(id),
        expected_etag,
        new_sha: commit_oid.to_owned(),
    }
}

/// Build a [`RefCasOp`] that CAS-writes the experiment's metadata
/// ref (`refs/crab/exp-meta/<uuid>`) to `meta_blob_hash`.
///
/// `meta_blob_hash` is the content-addressed hash of the metadata
/// blob's canonical bytes (see
/// [`ExperimentMetadata::content_hash`]), not a git OID — the
/// metadata blob is a plain JSON object, not a git commit.
///
/// Etag semantics match [`build_exp_ref_cas`].
pub fn build_exp_meta_ref_cas(
    id: &ExperimentId,
    meta_blob_hash: &str,
    expected_etag: Option<String>,
) -> RefCasOp {
    RefCasOp {
        ref_name: exp_meta_ref(id),
        expected_etag,
        new_sha: meta_blob_hash.to_owned(),
    }
}

/// Minimal read surface for fetching experiment metadata.
///
/// Callers supply ref and object reads for [`read_experiment_metadata`].
///
/// Implementations must be infallible for "not found" — the
/// absence of a ref or object is a normal state, not an error. All
/// other failures (auth, network, corruption) surface as
/// [`CrabError`].
pub trait ExperimentMetaRead: Send + Sync {
    /// Resolve a ref name to its current target.
    ///
    /// Returns `Ok(None)` if the ref does not exist, `Ok(Some(..))`
    /// with the ref's current value on hit. The value for a meta
    /// ref is the content hash of the meta blob (see
    /// [`build_exp_meta_ref_cas`]).
    fn read_ref(
        &self,
        ref_name: &str,
    ) -> impl std::future::Future<Output = Result<Option<String>>> + Send;

    /// Read the object stored at `object_path` and return its raw
    /// bytes.
    ///
    /// Returns `Ok(None)` if the object does not exist; `Err(..)`
    /// for auth or transport failures. Byte-identical semantics:
    /// the caller parses JSON from these bytes, so no implicit
    /// transcoding.
    fn read_object(
        &self,
        object_path: &str,
    ) -> impl std::future::Future<Output = Result<Option<Vec<u8>>>> + Send;
}

/// Read and deserialize the experiment metadata for `id`.
///
/// Two-step lookup:
///
/// 1. Resolve the meta ref `refs/crab/exp-meta/<uuid>` to find the
///    current content hash of the blob.
/// 2. Fetch the blob at [`exp_meta_object_path`] and deserialize.
///
/// Returns `Ok(None)` when either step misses — the experiment
/// simply doesn't exist for this reader. Schema mismatches surface
/// as [`CrabError::WorkflowExperimentMetadataSchemaNewer`] (blob
/// from a newer binary) or
/// [`CrabError::ExperimentMetadataMalformed`] for invalid JSON or field shapes.
///
/// The decoded experiment ID and canonical content hash must match the lookup
/// and ref target; mismatches return [`CrabError::CorruptObject`].
pub async fn read_experiment_metadata<S>(
    store: &S,
    id: &ExperimentId,
) -> Result<Option<ExperimentMetadata>>
where
    S: ExperimentMetaRead + ?Sized,
{
    let ref_name = exp_meta_ref(id);

    let Some(content_hash) = store.read_ref(&ref_name).await? else {
        return Ok(None);
    };

    let object_path = exp_meta_object_path(id);
    let Some(bytes) = store.read_object(&object_path).await? else {
        // Ref exists but object is missing. Could mean a concurrent
        // GC just deleted the blob, or the ref was created without
        // a backing blob. Neither is recoverable here — but it's
        // also not a "metadata unreadable" error the caller must
        // surface with a distinct code. Treat as not-found; the GC
        // walker and `exp show` both handle that case cleanly.
        tracing::warn!(
            %id,
            %ref_name,
            %object_path,
            "experiment meta ref present but object missing"
        );
        return Ok(None);
    };

    let metadata = ExperimentMetadata::from_json(&bytes, id)?;
    metadata.verify_identity(id, &content_hash)?;
    Ok(Some(metadata))
}

/// Minimal prelude parse used to surface schema-newer errors with
/// actionable diagnostics before interpreting unknown fields.
#[derive(Deserialize)]
struct SchemaProbe {
    schema_version: u16,
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test assertions"
)]
#[path = "experiment_tests.rs"]
mod tests;
