//! Global `chunk_index_db`: three-tier cache-first committed candidates.
//!
//! The store wraps one remote [`Db`] (the globally shared
//! `chunk_index_db`) plus local cache tiers — in-memory `ChunkIndex`
//! and, when available, on-disk `PersistentChunkIndex`. Every `get`
//! runs cache-first; remote hits warm all available local tiers so the
//! next lookup for the same chunk short-circuits in nanoseconds.
//!
//! Immutable receipt history remains the repair source. A rebuildable
//! point-readable head per chunk avoids one remote prefix scan per cache miss;
//! every returned candidate still needs manifest, GC-root, and origin proof.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use crate::core::error::{CrabError, Result};
use crate::core::metrics::Metrics;
use crate::metadata::metadb::db::Db;
use crate::metadata::metadb::transaction::{DbTarget, Transaction};
use bytes::Bytes;
use crab_metadata::chunk_index::ChunkIndex;
#[cfg(test)]
use crab_metadata::key_codec::encode_content_key;
use crab_metadata::key_codec::{
    encode_committed_chunk_head_key, encode_committed_chunk_key, encode_origin_proof_key,
    encode_source_anchor_key,
};
use crab_metadata::persistent_chunk_index::PersistentChunkIndex;
use crab_metadata::receipts::{
    CommittedChunkPlacement, CommittedChunkReceipt, OriginReceipt, SourceAnchor,
};
use crab_xet::hash::MerkleHash;
use crab_xet::xorb::format::XorbRef;

/// Logical database label used in error payloads and structured logs.
pub(crate) const DB_LABEL: &str = "chunk_index_db";
// Keep large add/push dedup lookups from materializing every cache miss
// as one SQLite or SlateDB request while preserving batch amortization.
const GET_BATCH_TIER_CHUNK_LIMIT: usize = 4096;

/// Compact remote candidates with shared proof records retained once.
#[derive(Debug, Default)]
pub(crate) struct CommittedChunkCandidateBatch {
    pub(crate) placements: HashMap<MerkleHash, CommittedChunkPlacement>,
    pub(crate) origin_proofs: HashMap<[u8; 32], OriginReceipt>,
    pub(crate) source_anchors: HashMap<[u8; 32], SourceAnchor>,
}

/// Cheap-cloneable three-tier owning accessor over the global
/// `chunk_index_db`.
///
/// Constructed by [`MetaDb::chunk_index`] once the remote [`Db`]
/// handle and both local cache tiers have been initialised.
///
/// [`MetaDb::chunk_index`]: crate::metadata::metadb::MetaDb::chunk_index
#[derive(Clone)]
pub struct ChunkIndexStore {
    /// Remote SlateDB. The only place the global chunk_index_db lives.
    db: Arc<Db>,

    /// In-memory hot tier. The existing `ChunkIndex` is synchronous,
    /// so it lives behind a blocking `Mutex`.
    memory: Arc<Mutex<ChunkIndex>>,

    /// On-disk warm tier. Optional so diagnostics and degraded cache
    /// opens can still use memory + remote SlateDB.
    persistent: Option<Arc<PersistentChunkIndex>>,

    /// Optional metrics sink. When populated, local-cache counters
    /// (hit / miss / lazy_fill) are bumped for each `get` /
    /// `get_batch` call. The remote `Db` owns its own metrics hook
    /// for the SlateDB-level counters.
    metrics: Option<Arc<Metrics>>,
}

impl ChunkIndexStore {
    /// Wrap session-owned tiers for point-only access.
    pub fn new(
        db: Arc<Db>,
        memory: Arc<Mutex<ChunkIndex>>,
        persistent: Arc<PersistentChunkIndex>,
    ) -> Self {
        Self::new_with_optional_persistent(db, memory, Some(persistent))
    }

    /// Wrap session-owned tiers when the on-disk tier is unavailable.
    pub(crate) fn new_with_optional_persistent(
        db: Arc<Db>,
        memory: Arc<Mutex<ChunkIndex>>,
        persistent: Option<Arc<PersistentChunkIndex>>,
    ) -> Self {
        Self {
            db,
            memory,
            persistent,
            metrics: None,
        }
    }

    /// Attach a metrics sink to the store for cache-tier counters.
    #[must_use]
    pub fn with_metrics(mut self, metrics: Arc<Metrics>) -> Self {
        self.metrics = Some(metrics);
        self
    }

    /// Look up a single chunk hash through all three tiers.
    ///
    /// Cache-first: in-memory → persistent, when available → remote.
    /// Remote hits warm all available local tiers before returning.
    /// A lock-poisoned in-memory
    /// mutex is mapped to [`CrabError::Internal`] so the caller can
    /// surface it rather than silently missing.
    pub async fn get(&self, chunk_hash: &MerkleHash) -> Result<Option<XorbRef>> {
        self.get_batch(std::slice::from_ref(chunk_hash))
            .await
            .map(|mut values| values.pop().flatten())
    }

    /// Batch lookup with the same three-tier flow.
    ///
    /// Passes:
    ///   1. In-memory mirror — every input.
    ///   2. Persistent on-disk index, when available — remaining misses;
    ///      warms in-memory on hit.
    ///   3. Committed receipt-prefix scans for the final misses; warms both
    ///      local tiers with candidate placements.
    ///
    /// Returns a `Vec` aligned with the input.
    pub async fn get_batch(&self, chunk_hashes: &[MerkleHash]) -> Result<Vec<Option<XorbRef>>> {
        self.get_batch_with_candidates(chunk_hashes)
            .await
            .map(|(placements, _)| placements)
    }

    /// Batch candidate lookup plus compact shared remote proof records.
    pub(crate) async fn get_batch_with_candidates(
        &self,
        chunk_hashes: &[MerkleHash],
    ) -> Result<(Vec<Option<XorbRef>>, CommittedChunkCandidateBatch)> {
        let (placements, candidates, _) = self
            .get_batch_with_candidates_inner(chunk_hashes, None)
            .await?;
        Ok((placements, candidates))
    }

    /// Resolve local candidates first, then consult remote receipt heads only
    /// in bounded pages until the caller's deadline, retaining completed hits.
    pub(crate) async fn get_batch_with_candidates_until(
        &self,
        chunk_hashes: &[MerkleHash],
        deadline: tokio::time::Instant,
    ) -> Result<(Vec<Option<XorbRef>>, CommittedChunkCandidateBatch, usize)> {
        self.get_batch_with_candidates_inner(chunk_hashes, Some(deadline))
            .await
    }

    async fn get_batch_with_candidates_inner(
        &self,
        chunk_hashes: &[MerkleHash],
        deadline: Option<tokio::time::Instant>,
    ) -> Result<(Vec<Option<XorbRef>>, CommittedChunkCandidateBatch, usize)> {
        if chunk_hashes.is_empty() {
            return Ok((Vec::new(), CommittedChunkCandidateBatch::default(), 0));
        }

        let mut results: Vec<Option<XorbRef>> = vec![None; chunk_hashes.len()];

        // Pass 1: in-memory. Single lock acquisition covers the whole
        // input, so the batch cost is one mutex-uncontested lock not
        // N of them.
        let mut persistent_todo: Vec<usize> = Vec::new();
        let mut memory_hits: u64 = 0;
        {
            let guard = self.memory.lock().map_err(|_| {
                CrabError::Internal(String::from("in-memory chunk index mutex poisoned"))
            })?;
            for (idx, hash) in chunk_hashes.iter().enumerate() {
                if let Some(xorb_ref) = guard.get(hash) {
                    results[idx] = Some(*xorb_ref);
                    memory_hits += 1;
                } else {
                    persistent_todo.push(idx);
                }
            }
        }

        if persistent_todo.is_empty() {
            if let Some(m) = self.metrics.as_ref() {
                m.add_metadb_chunk_index_cache_hits(memory_hits);
            }
            return Ok((results, CommittedChunkCandidateBatch::default(), 0));
        }

        let mut remote_todo: Vec<usize> = Vec::new();
        let mut persistent_hit_count = 0u64;
        if let Some(persistent) = &self.persistent {
            // Pass 2: persistent on-disk index.
            for batch in persistent_todo.chunks(GET_BATCH_TIER_CHUNK_LIMIT) {
                let persistent_hashes: Vec<MerkleHash> =
                    batch.iter().map(|&idx| chunk_hashes[idx]).collect();
                let persistent_results = persistent.get_batch(&persistent_hashes)?;
                if persistent_results.len() != batch.len() {
                    return Err(CrabError::Internal(format!(
                        "persistent chunk-index batch returned {} entries for {} hashes",
                        persistent_results.len(),
                        batch.len()
                    )));
                }
                let mut persistent_hits = Vec::new();
                for (&idx, hit) in batch.iter().zip(persistent_results) {
                    let hash = chunk_hashes[idx];
                    match hit {
                        Some(xorb_ref) => {
                            results[idx] = Some(xorb_ref);
                            persistent_hit_count += 1;
                            persistent_hits.push((hash, xorb_ref));
                        }
                        None => remote_todo.push(idx),
                    }
                }
                if !persistent_hits.is_empty() {
                    insert_many(&self.memory, &persistent_hits)?;
                }
            }
        } else {
            remote_todo = persistent_todo;
        }
        let cache_hits = memory_hits + persistent_hit_count;

        if remote_todo.is_empty() {
            if let Some(m) = self.metrics.as_ref() {
                m.add_metadb_chunk_index_cache_hits(cache_hits);
            }
            return Ok((results, CommittedChunkCandidateBatch::default(), 0));
        }

        // Pass 3: generation/GC receipt candidates for remaining misses.
        // Legacy unversioned remote rows are intentionally not a read path.
        let remote_miss_count = remote_todo.len() as u64;
        if let Some(m) = self.metrics.as_ref() {
            m.add_metadb_chunk_index_cache_hits(cache_hits);
            m.add_metadb_chunk_index_cache_misses(remote_miss_count);
        }
        let mut candidates = CommittedChunkCandidateBatch::default();
        let mut skipped_remote = remote_todo.len();
        for batch in remote_todo.chunks(GET_BATCH_TIER_CHUNK_LIMIT) {
            let remote_hashes = batch
                .iter()
                .map(|&idx| chunk_hashes[idx])
                .collect::<Vec<_>>();
            let page = if let Some(deadline) = deadline {
                // Check before polling: an immediately ready read can otherwise
                // succeed after the deadline and keep an arbitrarily large loop alive.
                if tokio::time::Instant::now() >= deadline {
                    break;
                }
                match tokio::time::timeout_at(
                    deadline,
                    self.get_committed_candidates_page(&remote_hashes),
                )
                .await
                {
                    Ok(Ok(page)) => page,
                    Ok(Err(error)) => {
                        tracing::debug!(error = %error, skipped_remote, "remote candidate page unavailable");
                        break;
                    }
                    Err(_) => break,
                }
            } else {
                self.get_committed_candidates_page(&remote_hashes).await?
            };
            candidates.placements.extend(page.placements);
            candidates.origin_proofs.extend(page.origin_proofs);
            candidates.source_anchors.extend(page.source_anchors);
            skipped_remote -= batch.len();
        }
        let mut lazy_fills = 0u64;
        let mut warm_entries: Vec<(MerkleHash, XorbRef)> =
            Vec::with_capacity(GET_BATCH_TIER_CHUNK_LIMIT);
        for &idx in &remote_todo {
            if let Some(placement) = candidates.placements.get(&chunk_hashes[idx]) {
                let xorb_ref = XorbRef {
                    xorb_hash: MerkleHash::from(placement.xorb_hash),
                    chunk_index: placement.chunk_index,
                    uncompressed_size: placement.uncompressed_size,
                };
                results[idx] = Some(xorb_ref);
                warm_entries.push((chunk_hashes[idx], xorb_ref));
            }

            if warm_entries.len() == GET_BATCH_TIER_CHUNK_LIMIT {
                lazy_fills += warm_entries.len() as u64;
                if let Some(persistent) = &self.persistent {
                    persistent.insert_batch(&warm_entries)?;
                }
                insert_many(&self.memory, &warm_entries)?;
                warm_entries.clear();
            }
        }
        if !warm_entries.is_empty() {
            lazy_fills += warm_entries.len() as u64;
            if let Some(persistent) = &self.persistent {
                persistent.insert_batch(&warm_entries)?;
            }
            insert_many(&self.memory, &warm_entries)?;
        }
        if lazy_fills > 0
            && let Some(m) = self.metrics.as_ref()
        {
            m.add_metadb_chunk_index_cache_lazy_fills(lazy_fills);
        }

        Ok((results, candidates, skipped_remote))
    }

    /// Read immutable committed receipts for each queried chunk hash.
    ///
    /// Receipts are returned as candidates. The push planner still validates
    /// source-manifest membership, the GC registry, and canonical-origin
    /// object state before treating one as current proof.
    pub(crate) async fn get_committed_candidates_batch(
        &self,
        chunk_hashes: &[MerkleHash],
    ) -> Result<CommittedChunkCandidateBatch> {
        let mut out = CommittedChunkCandidateBatch::default();
        for batch in chunk_hashes.chunks(GET_BATCH_TIER_CHUNK_LIMIT) {
            let page = self.get_committed_candidates_page(batch).await?;
            out.placements.extend(page.placements);
            out.origin_proofs.extend(page.origin_proofs);
            out.source_anchors.extend(page.source_anchors);
        }
        Ok(out)
    }

    async fn get_committed_candidates_page(
        &self,
        chunk_hashes: &[MerkleHash],
    ) -> Result<CommittedChunkCandidateBatch> {
        let mut out = CommittedChunkCandidateBatch::default();
        if chunk_hashes.is_empty() {
            return Ok(out);
        }

        let head_keys = chunk_hashes
            .iter()
            .map(|hash| Bytes::copy_from_slice(&encode_committed_chunk_head_key(hash)))
            .collect::<Vec<_>>();
        let heads = self.db.get_batch(&head_keys).await?;
        let mut proof_ids = Vec::new();
        let mut anchor_ids = Vec::new();
        let mut seen_proofs = HashSet::new();
        let mut seen_anchors = HashSet::new();
        for (index, raw) in heads.into_iter().enumerate() {
            let placement = raw
                .map(|raw| decode_committed_placement(chunk_hashes[index], raw.as_ref(), None))
                .transpose()?;
            if let Some(placement) = placement.as_ref() {
                if seen_proofs.insert(placement.origin_proof_id) {
                    proof_ids.push(placement.origin_proof_id);
                }
                if seen_anchors.insert(placement.source_anchor_id) {
                    anchor_ids.push(placement.source_anchor_id);
                }
            }
            if let Some(placement) = placement {
                out.placements.insert(chunk_hashes[index], placement);
            }
        }

        let mut record_keys = proof_ids
            .iter()
            .map(|id| Bytes::copy_from_slice(&encode_origin_proof_key(id)))
            .collect::<Vec<_>>();
        record_keys.extend(
            anchor_ids
                .iter()
                .map(|id| Bytes::copy_from_slice(&encode_source_anchor_key(id))),
        );
        let mut record_values = self.db.get_batch(&record_keys).await?.into_iter();
        let mut proofs = HashMap::with_capacity(proof_ids.len());
        for id in proof_ids {
            let raw = record_values
                .next()
                .flatten()
                .ok_or_else(|| missing_receipt_record("origin proof", id))?;
            proofs.insert(id, decode_origin_receipt(id, raw.as_ref())?);
        }
        let mut anchors = HashMap::with_capacity(anchor_ids.len());
        for id in anchor_ids {
            let raw = record_values
                .next()
                .flatten()
                .ok_or_else(|| missing_receipt_record("source anchor", id))?;
            anchors.insert(id, decode_source_anchor(id, raw.as_ref())?);
        }

        for placement in out.placements.values() {
            if !proofs.contains_key(&placement.origin_proof_id) {
                return Err(missing_receipt_record(
                    "origin proof",
                    placement.origin_proof_id,
                ));
            }
            if !anchors.contains_key(&placement.source_anchor_id) {
                return Err(missing_receipt_record(
                    "source anchor",
                    placement.source_anchor_id,
                ));
            }
        }
        out.origin_proofs = proofs;
        out.source_anchors = anchors;
        Ok(out)
    }

    /// Read the immutable committed placements named by a staged proof.
    ///
    /// Unlike the rebuildable per-chunk head, these point reads preserve the
    /// exact proof selected during add even when another repository later
    /// publishes a newer candidate for the same chunk.
    pub(crate) async fn get_committed_candidates_by_id_batch(
        &self,
        candidates: &[(MerkleHash, [u8; 32])],
    ) -> Result<CommittedChunkCandidateBatch> {
        let mut out = CommittedChunkCandidateBatch::default();
        for batch in candidates.chunks(GET_BATCH_TIER_CHUNK_LIMIT) {
            let page = self.get_committed_candidates_by_id_page(batch).await?;
            out.placements.extend(page.placements);
            out.origin_proofs.extend(page.origin_proofs);
            out.source_anchors.extend(page.source_anchors);
        }
        Ok(out)
    }

    async fn get_committed_candidates_by_id_page(
        &self,
        candidates: &[(MerkleHash, [u8; 32])],
    ) -> Result<CommittedChunkCandidateBatch> {
        let mut out = CommittedChunkCandidateBatch::default();
        if candidates.is_empty() {
            return Ok(out);
        }
        let keys = candidates
            .iter()
            .map(|(chunk_hash, placement_id)| {
                Bytes::copy_from_slice(&encode_committed_chunk_key(chunk_hash, placement_id))
            })
            .collect::<Vec<_>>();
        let values = self.db.get_batch(&keys).await?;
        let mut proof_ids = Vec::new();
        let mut anchor_ids = Vec::new();
        let mut seen_proofs = HashSet::new();
        let mut seen_anchors = HashSet::new();
        for ((chunk_hash, placement_id), raw) in candidates.iter().zip(values) {
            let Some(raw) = raw else {
                continue;
            };
            let placement =
                decode_committed_placement(*chunk_hash, raw.as_ref(), Some(*placement_id))?;
            if seen_proofs.insert(placement.origin_proof_id) {
                proof_ids.push(placement.origin_proof_id);
            }
            if seen_anchors.insert(placement.source_anchor_id) {
                anchor_ids.push(placement.source_anchor_id);
            }
            out.placements.insert(*chunk_hash, placement);
        }

        let mut record_keys = proof_ids
            .iter()
            .map(|id| Bytes::copy_from_slice(&encode_origin_proof_key(id)))
            .collect::<Vec<_>>();
        record_keys.extend(
            anchor_ids
                .iter()
                .map(|id| Bytes::copy_from_slice(&encode_source_anchor_key(id))),
        );
        let mut record_values = self.db.get_batch(&record_keys).await?.into_iter();
        for id in proof_ids {
            let raw = record_values
                .next()
                .flatten()
                .ok_or_else(|| missing_receipt_record("origin proof", id))?;
            out.origin_proofs
                .insert(id, decode_origin_receipt(id, raw.as_ref())?);
        }
        for id in anchor_ids {
            let raw = record_values
                .next()
                .flatten()
                .ok_or_else(|| missing_receipt_record("source anchor", id))?;
            out.source_anchors
                .insert(id, decode_source_anchor(id, raw.as_ref())?);
        }
        Ok(out)
    }

    /// Persist committed chunk receipts in the canonical v1 namespace.
    pub fn save_committed_receipts(
        &self,
        txn: &mut Transaction,
        entries: &[(MerkleHash, CommittedChunkReceipt)],
    ) -> Result<()> {
        let mut heads: HashMap<MerkleHash, (u64, CommittedChunkPlacement)> = HashMap::new();
        let mut persisted_proofs = HashSet::new();
        let mut persisted_anchors = HashSet::new();
        for (chunk_hash, receipt) in entries {
            if MerkleHash::from(receipt.chunk_hash) != *chunk_hash {
                return Err(CrabError::Internal(
                    "committed chunk receipt hash does not match transaction key".to_owned(),
                ));
            }
            receipt
                .validate(receipt.committed_generation, receipt.shard_index_hash)
                .map_err(CrabError::from)?;
            let source = receipt.source_anchor();
            let placement = receipt.compact_placement();
            let proof_id = placement.origin_proof_id;
            let anchor_id = placement.source_anchor_id;
            if persisted_proofs.insert(proof_id) {
                let value = serde_json::to_vec(&receipt.origin).map_err(|error| {
                    CrabError::Internal(format!("origin proof serialize failed: {error}"))
                })?;
                txn.put(
                    DbTarget::ChunkIndex,
                    Bytes::copy_from_slice(&encode_origin_proof_key(&proof_id)),
                    Bytes::from(value),
                );
            }
            if persisted_anchors.insert(anchor_id) {
                let value = serde_json::to_vec(&source).map_err(|error| {
                    CrabError::Internal(format!("source anchor serialize failed: {error}"))
                })?;
                txn.put(
                    DbTarget::ChunkIndex,
                    Bytes::copy_from_slice(&encode_source_anchor_key(&anchor_id)),
                    Bytes::from(value),
                );
            }
            let key = encode_committed_chunk_key(chunk_hash, &placement.placement_id());
            let value = placement.encode().map_err(CrabError::from)?;
            txn.put(
                DbTarget::ChunkIndex,
                Bytes::copy_from_slice(&key),
                Bytes::copy_from_slice(&value),
            );
            let replace = heads.get(chunk_hash).is_none_or(|(generation, prior)| {
                receipt
                    .committed_generation
                    .cmp(generation)
                    .then_with(|| placement.placement_id().cmp(&prior.placement_id()))
                    .is_gt()
            });
            if replace {
                heads.insert(*chunk_hash, (receipt.committed_generation, placement));
            }
        }
        for (chunk_hash, (_, placement)) in heads {
            let value = placement.encode().map_err(CrabError::from)?;
            txn.put(
                DbTarget::ChunkIndex,
                Bytes::copy_from_slice(&encode_committed_chunk_head_key(&chunk_hash)),
                Bytes::copy_from_slice(&value),
            );
        }
        Ok(())
    }

    /// Tombstone selected immutable receipt rows after their proof is stale.
    pub fn delete_committed_receipts(
        &self,
        txn: &mut Transaction,
        entries: &[(MerkleHash, [u8; 32])],
    ) {
        for (chunk_hash, receipt_id) in entries {
            txn.delete(
                DbTarget::ChunkIndex,
                Bytes::copy_from_slice(&encode_committed_chunk_key(chunk_hash, receipt_id)),
            );
            txn.delete(
                DbTarget::ChunkIndex,
                Bytes::copy_from_slice(&encode_committed_chunk_head_key(chunk_hash)),
            );
        }
    }

    /// Record a delete into the transaction.
    #[cfg(test)]
    pub(crate) fn delete_legacy(&self, txn: &mut Transaction, chunk_hash: &MerkleHash) {
        let key = Bytes::copy_from_slice(&encode_content_key(chunk_hash));
        txn.delete(DbTarget::ChunkIndex, key);
    }

    /// Evict stale candidates from both local acceleration tiers.
    pub fn remove_local_candidates(&self, chunk_hashes: &[MerkleHash]) -> Result<()> {
        if let Some(persistent) = &self.persistent {
            persistent.remove_batch(chunk_hashes)?;
        }
        let mut memory = self.memory.lock().map_err(|_| {
            CrabError::Internal(String::from("in-memory chunk index mutex poisoned"))
        })?;
        for chunk_hash in chunk_hashes {
            memory.remove(chunk_hash);
        }
        Ok(())
    }

    /// Warm local cache tiers with a freshly-uploaded shard.
    ///
    /// Called by the push pipeline in step 9b in parallel with the
    /// remote SlateDB commit: once the shard is durable on S3, its
    /// new chunks are registered in the on-disk `PersistentChunkIndex`
    /// and the in-memory `ChunkIndex` under the shard-hash marker so
    /// the next classify_chunks round treats them as class-A without
    /// any remote reads.
    ///
    /// Failures are surfaced via [`Result`] so the caller can log
    /// them at `warn!` without aborting the push — remote state is
    /// authoritative.
    pub async fn warm_local_shard(
        &self,
        shard_hash: MerkleHash,
        entries: &[(MerkleHash, XorbRef)],
    ) -> Result<()> {
        if let Some(persistent) = &self.persistent {
            persistent.install_shard(shard_hash, entries)?;
        }
        let mut guard = self.memory.lock().map_err(|_| {
            CrabError::Internal(String::from("in-memory chunk index mutex poisoned"))
        })?;
        guard.install_shard(shard_hash, entries);
        Ok(())
    }
}

/// Bulk write-through insert. Holds the mutex once for the whole
/// batch to amortise the lock overhead when warming from a fan-out.
fn decode_committed_placement(
    chunk_hash: MerkleHash,
    value: &[u8],
    expected_receipt_id: Option<[u8; 32]>,
) -> Result<CommittedChunkPlacement> {
    let placement =
        CommittedChunkPlacement::decode(value).map_err(|error| CrabError::CorruptObject {
            path: format!("{DB_LABEL}:committed-chunk"),
            reason: format!("committed chunk placement decode failed: {error}"),
        })?;
    if MerkleHash::from(placement.chunk_hash) != chunk_hash
        || expected_receipt_id.is_some_and(|expected| placement.placement_id() != expected)
    {
        return Err(CrabError::CorruptObject {
            path: format!("{DB_LABEL}:committed-chunk"),
            reason: "committed chunk key does not match its placement".to_owned(),
        });
    }
    Ok(placement)
}

fn decode_origin_receipt(id: [u8; 32], value: &[u8]) -> Result<OriginReceipt> {
    let receipt: OriginReceipt =
        serde_json::from_slice(value).map_err(|error| CrabError::CorruptObject {
            path: format!("{DB_LABEL}:origin-proof"),
            reason: format!("origin proof decode failed: {error}"),
        })?;
    if receipt.proof_id() != id {
        return Err(CrabError::CorruptObject {
            path: format!("{DB_LABEL}:origin-proof"),
            reason: "origin proof key does not match its value".to_owned(),
        });
    }
    Ok(receipt)
}

fn decode_source_anchor(id: [u8; 32], value: &[u8]) -> Result<SourceAnchor> {
    let anchor: SourceAnchor =
        serde_json::from_slice(value).map_err(|error| CrabError::CorruptObject {
            path: format!("{DB_LABEL}:source-anchor"),
            reason: format!("source anchor decode failed: {error}"),
        })?;
    anchor.validate().map_err(CrabError::from)?;
    if anchor.anchor_id() != id {
        return Err(CrabError::CorruptObject {
            path: format!("{DB_LABEL}:source-anchor"),
            reason: "source anchor key does not match its value".to_owned(),
        });
    }
    Ok(anchor)
}

fn missing_receipt_record(kind: &str, _id: [u8; 32]) -> CrabError {
    CrabError::CorruptObject {
        path: format!("{DB_LABEL}:{kind}"),
        reason: format!("compact committed chunk references missing {kind}"),
    }
}

fn insert_many(memory: &Arc<Mutex<ChunkIndex>>, entries: &[(MerkleHash, XorbRef)]) -> Result<()> {
    let mut guard = memory
        .lock()
        .map_err(|_| CrabError::Internal(String::from("in-memory chunk index mutex poisoned")))?;
    for (hash, xorb_ref) in entries {
        guard.insert(*hash, *xorb_ref);
    }
    Ok(())
}

#[cfg(test)]
#[path = "chunk_index_tests.rs"]
mod tests;
