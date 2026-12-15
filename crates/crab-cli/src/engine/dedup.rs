//! Dedup planner: A/B/C chunk classifier and per-file/push statistics.
//!
//! Three chunk classes:
//! - **A** (`Existing`): already in remote storage (three-tier lookup hit).
//! - **B** (`Staged`): already in local staging (session-seen set).
//! - **C** (`New`): needs to be staged and uploaded.
//!
//! Three-tier dedup lookup chain (first hit wins):
//! 1. In-memory `ChunkIndex` HashMap — O(1) lookup
//! 2. `PersistentChunkIndex` (SQLite) — indexed lookup
//! 3. On-disk `MDBShardFile` handles — O(1)-amortized via interpolation search
//!
//! Lookup order is remote-first, then session set — this is a
//! non-negotiable invariant ensuring remote-first precedence.

use std::collections::HashSet;
use std::sync::Arc;

use tracing::{trace, warn};

use crab_metadata::chunk_index::ChunkIndex;
use crab_metadata::persistent_chunk_index::PersistentChunkIndex;
use crab_xet::shard::MDBShardFile;
use crab_xet::xorb::format::{MerkleHash, XorbRef};

/// Chunk classification result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChunkClass {
    /// Already in remote storage (three-tier lookup hit).
    Existing(XorbRef),
    /// Already seen in this session (staging hit).
    Staged,
    /// New chunk — needs to be staged and uploaded.
    New,
}

/// Bundles the three dedup lookup tiers for classification.
///
/// Tier 1: in-memory `ChunkIndex` (O(1) HashMap lookup).
/// Tier 2: `PersistentChunkIndex` (indexed SQLite lookup).
/// Tier 3: on-disk `MDBShardFile` handles (O(1)-amortized interpolation search).
///
/// First hit wins — lower tiers are not checked once a match is found.
pub struct DedupContext<'a> {
    /// Tier 1: in-memory chunk index.
    pub chunk_index: &'a ChunkIndex,
    /// Tier 2: persistent on-disk index (optional).
    pub persistent_index: Option<&'a PersistentChunkIndex>,
    /// Tier 3: on-disk shard file handles (optional).
    pub shard_files: &'a [Arc<MDBShardFile>],
}

/// Classifies chunks for dedup decisions.
///
/// Maintains a session-scoped set of chunk hashes that have been seen
/// during this push. Classification checks the [`ChunkIndex`] first
/// (repo-first precedence), then the session set.
pub struct Classifier {
    session_seen: HashSet<MerkleHash>,
}

impl Default for Classifier {
    fn default() -> Self {
        Self::new()
    }
}

impl Classifier {
    /// Create a new classifier with an empty session set.
    #[must_use]
    pub fn new() -> Self {
        Self {
            session_seen: HashSet::new(),
        }
    }

    /// Classify a chunk using only the in-memory ChunkIndex (tier 1).
    ///
    /// This is the legacy single-tier path. Prefer `classify_with_context`
    /// for the full three-tier lookup chain.
    #[must_use]
    pub fn classify(&self, hash: &MerkleHash, chunk_index: &ChunkIndex) -> ChunkClass {
        // Class A: already in remote storage.
        if let Some(xorb_ref) = chunk_index.get(hash) {
            trace!(chunk = %hash, "class A: existing in ChunkIndex");
            return ChunkClass::Existing(*xorb_ref);
        }

        // Class B: already seen in this session.
        if self.session_seen.contains(hash) {
            trace!(chunk = %hash, "class B: staged (session seen)");
            return ChunkClass::Staged;
        }

        // Class C: new chunk.
        trace!(chunk = %hash, "class C: new");
        ChunkClass::New
    }

    /// Classify a chunk using the three-tier dedup lookup chain.
    ///
    /// Checks tiers in order (first hit wins):
    /// 1. In-memory `ChunkIndex` — O(1) HashMap lookup
    /// 2. `PersistentChunkIndex` — indexed SQLite lookup
    /// 3. On-disk `MDBShardFile` handles — O(1)-amortized interpolation search
    ///
    /// Falls back to session-seen check (class B) and finally class C (new).
    #[must_use]
    pub fn classify_with_context(&self, hash: &MerkleHash, ctx: &DedupContext<'_>) -> ChunkClass {
        // Tier 1: in-memory ChunkIndex.
        if let Some(xorb_ref) = ctx.chunk_index.get(hash) {
            trace!(chunk = %hash, tier = 1, "class A: existing in ChunkIndex");
            return ChunkClass::Existing(*xorb_ref);
        }

        // Tier 2: persistent on-disk index.
        if let Some(pi) = ctx.persistent_index {
            match pi.get(hash) {
                Ok(Some(xorb_ref)) => {
                    trace!(chunk = %hash, tier = 2, "class A: existing in PersistentChunkIndex");
                    return ChunkClass::Existing(xorb_ref);
                }
                Ok(None) => {}
                Err(e) => {
                    warn!(chunk = %hash, error = %e, "persistent index lookup failed, continuing to tier 3");
                }
            }
        }

        // Tier 3: on-disk MDBShardFile handles via interpolation search.
        if !ctx.shard_files.is_empty() {
            let query = &[*hash];
            for shard_file in ctx.shard_files {
                match shard_file.chunk_hash_dedup_query(query) {
                    Ok(Some((_count, entry))) => {
                        let xorb_ref = XorbRef {
                            xorb_hash: entry.xorb_hash,
                            chunk_index: entry.chunk_index_start,
                            uncompressed_size: entry.unpacked_segment_bytes,
                        };
                        trace!(chunk = %hash, tier = 3, "class A: existing in on-disk MDBShardFile");
                        return ChunkClass::Existing(xorb_ref);
                    }
                    Ok(None) => {}
                    Err(e) => {
                        warn!(
                            chunk = %hash,
                            shard = %shard_file.path.display(),
                            error = %e,
                            "on-disk shard query failed, trying next shard"
                        );
                    }
                }
            }
        }

        // Class B: already seen in this session.
        if self.session_seen.contains(hash) {
            trace!(chunk = %hash, "class B: staged (session seen)");
            return ChunkClass::Staged;
        }

        // Class C: new chunk.
        trace!(chunk = %hash, "class C: new");
        ChunkClass::New
    }

    /// Mark a chunk as seen in this session (for session dedup).
    ///
    /// After marking, subsequent [`classify`](Self::classify) calls for
    /// the same hash will return [`ChunkClass::Staged`] (unless the
    /// `ChunkIndex` also contains it, in which case `Existing` wins).
    pub fn mark_seen(&mut self, hash: MerkleHash) {
        self.session_seen.insert(hash);
    }

    /// Number of unique chunks seen in this session.
    #[must_use]
    pub fn session_seen_count(&self) -> usize {
        self.session_seen.len()
    }
}

/// Perform a three-tier lookup for a single chunk hash without
/// classification (no session-seen check).
///
/// Returns the `XorbRef` if found in any tier, `None` otherwise.
/// Used by the shard builder (step 8) to resolve existing chunk
/// placements for reconstruction terms.
pub fn lookup_three_tier(hash: &MerkleHash, ctx: &DedupContext<'_>) -> Option<XorbRef> {
    // Tier 1: in-memory ChunkIndex.
    if let Some(xorb_ref) = ctx.chunk_index.get(hash) {
        return Some(*xorb_ref);
    }

    // Tier 2: persistent on-disk index.
    if let Some(pi) = ctx.persistent_index {
        match pi.get(hash) {
            Ok(Some(xorb_ref)) => return Some(xorb_ref),
            Ok(None) => {}
            Err(e) => {
                warn!(chunk = %hash, error = %e, "persistent index lookup failed in placement merge");
            }
        }
    }

    // Tier 3: on-disk MDBShardFile handles.
    if !ctx.shard_files.is_empty() {
        let query = &[*hash];
        for shard_file in ctx.shard_files {
            match shard_file.chunk_hash_dedup_query(query) {
                Ok(Some((_count, entry))) => {
                    return Some(XorbRef {
                        xorb_hash: entry.xorb_hash,
                        chunk_index: entry.chunk_index_start,
                        uncompressed_size: entry.unpacked_segment_bytes,
                    });
                }
                Ok(None) => {}
                Err(e) => {
                    warn!(
                        chunk = %hash,
                        shard = %shard_file.path.display(),
                        error = %e,
                        "on-disk shard query failed in placement merge"
                    );
                }
            }
        }
    }

    None
}

/// Per-file dedup plan summarizing classification results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePlan {
    /// Content hash of the file.
    pub file_hash: MerkleHash,
    /// Total number of chunks in the file.
    pub total_chunks: u64,
    /// Chunks classified as Existing (class A).
    pub existing_chunks: u64,
    /// Chunks classified as Staged (class B).
    pub staged_chunks: u64,
    /// Chunks classified as New (class C).
    pub new_chunks: u64,
    /// Total uncompressed bytes across all chunks.
    pub total_bytes: u64,
}

impl FilePlan {
    /// Create a new empty plan for a file.
    #[must_use]
    pub fn new(file_hash: MerkleHash) -> Self {
        Self {
            file_hash,
            total_chunks: 0,
            existing_chunks: 0,
            staged_chunks: 0,
            new_chunks: 0,
            total_bytes: 0,
        }
    }

    /// Record a classified chunk into this plan.
    pub fn record(&mut self, class: &ChunkClass, chunk_bytes: u64) {
        self.total_chunks += 1;
        self.total_bytes += chunk_bytes;
        match class {
            ChunkClass::Existing(_) => self.existing_chunks += 1,
            ChunkClass::Staged => self.staged_chunks += 1,
            ChunkClass::New => self.new_chunks += 1,
        }
    }

    /// Dedup ratio for this file: fraction of chunks that are not new.
    #[must_use]
    pub fn dedup_ratio(&self) -> f64 {
        if self.total_chunks == 0 {
            return 0.0;
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "chunk counts are well under 2^53"
        )]
        let ratio = (self.existing_chunks + self.staged_chunks) as f64 / self.total_chunks as f64;
        ratio
    }
}

/// Aggregate statistics across all files in a push.
#[derive(Debug, Clone, PartialEq)]
pub struct FileStats {
    /// Total number of files processed.
    pub total_files: u64,
    /// Total number of chunks across all files.
    pub total_chunks: u64,
    /// Chunks classified as Existing (class A).
    pub existing_chunks: u64,
    /// Chunks classified as New (class C).
    pub new_chunks: u64,
    /// Overall dedup ratio (fraction of chunks that are not new).
    pub dedup_ratio: f64,
}

impl Default for FileStats {
    fn default() -> Self {
        Self::new()
    }
}

impl FileStats {
    /// Create empty aggregate stats.
    #[must_use]
    pub fn new() -> Self {
        Self {
            total_files: 0,
            total_chunks: 0,
            existing_chunks: 0,
            new_chunks: 0,
            dedup_ratio: 0.0,
        }
    }

    /// Fold a [`FilePlan`] into the aggregate.
    pub fn add(&mut self, plan: &FilePlan) {
        self.total_files += 1;
        self.total_chunks += plan.total_chunks;
        self.existing_chunks += plan.existing_chunks;
        self.new_chunks += plan.new_chunks;
        self.recompute_ratio();
    }

    /// Recompute the dedup ratio from current totals.
    fn recompute_ratio(&mut self) {
        if self.total_chunks == 0 {
            self.dedup_ratio = 0.0;
        } else {
            #[expect(
                clippy::cast_precision_loss,
                reason = "chunk counts are well under 2^53"
            )]
            {
                self.dedup_ratio =
                    (self.total_chunks - self.new_chunks) as f64 / self.total_chunks as f64;
            }
        }
    }
}

#[cfg(test)]
#[path = "dedup_tests.rs"]
mod tests;
