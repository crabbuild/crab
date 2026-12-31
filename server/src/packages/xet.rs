use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    sync::Arc,
};

use bytes::Bytes;
use crab_storage::{StorageError, Store, store::StorageByteStream};
use crab_xet::{
    chunker::GearChunker,
    hash::MerkleHash,
    reconstruction::FileTermBuilder,
    xorb::{
        builder::{AdaptiveCompression, CompressionPolicy, RunId, XorbBuilder, XorbResult},
        format::{Chunk, ChunkMeta, ChunkPlacement, FOOTER_SIZE},
        parser::{decode_chunk_range_bytes, xorb_chunks_from_metadata, xorb_metadata_region},
    },
};
use futures_util::{StreamExt, TryStreamExt};
use object_store::path::Path as ObjectPath;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{RwLock, mpsc};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::storage::{MAX_BLOB_BYTES, PackageStorageError, hex_lower};
use crate::cells::package_registry::blobs::BlobStorageKind;

pub(crate) const DEFAULT_XET_MIN_BLOB_BYTES: u64 = 16 * 1024 * 1024;
const MAX_READ_SUBWINDOW_CHUNKS: usize = 128;
const READ_PREFETCH_CONCURRENCY: usize = 4;
const WRITE_XORB_CONCURRENCY: usize = 4;
const CHUNK_BATCH_CHANNEL_CAP: usize = 8;
const XORB_UPLOAD_CHANNEL_CAP: usize = 3;

#[cfg(test)]
#[derive(Debug, Clone, Default)]
pub(crate) struct XetIngestStats {
    pub total_chunks: u64,
    pub reused_chunks: u64,
    pub reused_bytes: u64,
    pub new_chunks: u64,
    pub new_xorbs: u64,
    pub xorb_bytes_written: u64,
    pub recipe_bytes_written: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XetBlobRecipe {
    pub version: u32,
    pub digest: String,
    pub size: u64,
    pub locator_id: Uuid,
    pub storage_generation: u64,
    pub terms: Vec<XetRecipeTerm>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XetRecipeTerm {
    pub xorb_hash_hex: String,
    pub chunk_start: u32,
    pub chunk_end: u32,
    pub byte_offset: u64,
    pub unpacked_bytes: u64,
    pub xorb_byte_start: u64,
    pub xorb_byte_end: u64,
}

#[derive(Default)]
struct RegistryXetIndex {
    known_chunks: HashMap<MerkleHash, ChunkPlacement>,
    xorb_metas: HashMap<MerkleHash, Arc<Vec<ChunkMeta>>>,
}

type SharedRegistryXetIndex = Arc<RwLock<RegistryXetIndex>>;

#[derive(Default)]
pub(crate) struct XetCoordinator {
    registries: RwLock<HashMap<(Uuid, u64), SharedRegistryXetIndex>>,
    #[cfg(test)]
    last_stats: std::sync::Mutex<Option<XetIngestStats>>,
}

impl XetCoordinator {
    async fn registry_index(
        &self,
        registry_id: Uuid,
        storage_generation: u64,
    ) -> SharedRegistryXetIndex {
        let key = (registry_id, storage_generation);
        {
            let guard = self.registries.read().await;
            if let Some(existing) = guard.get(&key) {
                return Arc::clone(existing);
            }
        }
        let mut guard = self.registries.write().await;
        Arc::clone(
            guard
                .entry(key)
                .or_insert_with(|| Arc::new(RwLock::new(RegistryXetIndex::default()))),
        )
    }

    #[cfg(test)]
    pub(crate) async fn clear_caches(&self) {
        self.registries.write().await.clear();
        if let Ok(mut guard) = self.last_stats.lock() {
            *guard = None;
        }
    }

    #[cfg(test)]
    pub(crate) fn last_stats(&self) -> Option<XetIngestStats> {
        self.last_stats.lock().ok().and_then(|guard| guard.clone())
    }

    #[cfg(test)]
    fn record_stats(&self, stats: XetIngestStats) {
        if let Ok(mut guard) = self.last_stats.lock() {
            *guard = Some(stats);
        }
    }
}

pub(crate) fn xorb_path(
    prefix: &str,
    registry_id: Uuid,
    storage_generation: u64,
    xorb_hash_hex: &str,
) -> ObjectPath {
    ObjectPath::from(format!(
        "{prefix}/.crab/packages/{}/g{storage_generation}/xet/xorbs/{xorb_hash_hex}",
        registry_id.simple(),
    ))
}

pub(crate) fn recipe_path(
    prefix: &str,
    registry_id: Uuid,
    storage_generation: u64,
    locator_id: Uuid,
) -> ObjectPath {
    ObjectPath::from(format!(
        "{prefix}/.crab/packages/{}/g{storage_generation}/xet/recipes/{}",
        registry_id.simple(),
        locator_id.simple(),
    ))
}

struct PreparedXorbUpload {
    xorb: XorbResult,
    metas: Vec<ChunkMeta>,
}

struct ChunkWorkerSummary {
    digest: String,
    sha256_bytes: [u8; 32],
    size: u64,
    ordered_chunks: Vec<MerkleHash>,
    new_placements: Vec<ChunkPlacement>,
    new_xorb_metas: Vec<(MerkleHash, Vec<ChunkMeta>)>,
    reused_chunks: u64,
    reused_bytes: u64,
    new_chunks: u64,
}

#[expect(
    clippy::too_many_arguments,
    reason = "streaming Xet ingest takes store, registry coordinate, prefix chunks, and remaining stream"
)]
pub(crate) async fn ingest_xet_stream<S>(
    store: &Store,
    prefix: &str,
    coordinator: &XetCoordinator,
    cancel: &CancellationToken,
    registry_id: Uuid,
    storage_generation: u64,
    initial_batches: Vec<Bytes>,
    remaining: S,
    expected_digest: Option<&str>,
) -> Result<super::storage::StagedObject, PackageStorageError>
where
    S: futures_util::Stream<Item = std::result::Result<Bytes, PackageStorageError>> + Send + Unpin,
{
    if cancel.is_cancelled() {
        return Err(PackageStorageError::Cancelled);
    }
    let reg_index = coordinator
        .registry_index(registry_id, storage_generation)
        .await;
    let known_snapshot: HashMap<MerkleHash, ChunkPlacement> = {
        let guard = reg_index.read().await;
        guard.known_chunks.clone()
    };

    let (batch_tx, mut batch_rx) = mpsc::channel::<Bytes>(CHUNK_BATCH_CHANNEL_CAP);
    let (xorb_tx, mut xorb_rx) = mpsc::channel::<PreparedXorbUpload>(XORB_UPLOAD_CHANNEL_CAP);

    let known_for_worker = Arc::new(known_snapshot);
    let known_lookup = Arc::clone(&known_for_worker);
    let cancel_worker = cancel.clone();

    let worker =
        tokio::task::spawn_blocking(move || -> Result<ChunkWorkerSummary, PackageStorageError> {
            let mut sha = Sha256::new();
            let mut size: u64 = 0;
            let mut chunker = GearChunker::new();
            let mut builder = XorbBuilder::with_policy(
                Arc::new(AdaptiveCompression::default()) as Arc<dyn CompressionPolicy>
            );
            let mut ordered_chunks = Vec::new();
            let mut new_placements = Vec::new();
            let mut new_xorb_metas = Vec::new();
            let mut in_stream_packed = HashSet::new();
            let mut reused_chunks: u64 = 0;
            let mut reused_bytes: u64 = 0;
            let mut new_chunks: u64 = 0;

            let mut process_chunk =
                |raw_chunk: crab_xet::chunker::Chunk| -> Result<(), PackageStorageError> {
                    let chunk_len = raw_chunk.data.len() as u64;
                    let hash = MerkleHash::from(<[u8; 32]>::from(raw_chunk.hash));
                    ordered_chunks.push(hash);

                    if known_lookup.contains_key(&hash) || in_stream_packed.contains(&hash) {
                        reused_chunks += 1;
                        reused_bytes += chunk_len;
                        return Ok(());
                    }

                    let chunk = Chunk {
                        hash,
                        data: raw_chunk.data,
                    };
                    builder
                        .push(&chunk, RunId(1))
                        .map_err(map_xet_storage_err)?;
                    in_stream_packed.insert(hash);
                    new_chunks += 1;

                    while let Some(xorb) = builder.take_completed() {
                        let prepared = prepare_xorb_upload(xorb)?;
                        new_placements.extend(prepared.xorb.placements.iter().cloned());
                        new_xorb_metas.push((prepared.xorb.hash, prepared.metas.clone()));
                        if xorb_tx.blocking_send(prepared).is_err() {
                            return Err(PackageStorageError::Cancelled);
                        }
                    }
                    Ok(())
                };

            while let Some(buf) = batch_rx.blocking_recv() {
                if cancel_worker.is_cancelled() {
                    return Err(PackageStorageError::Cancelled);
                }
                if buf.is_empty() {
                    continue;
                }
                size = size
                    .checked_add(buf.len() as u64)
                    .ok_or(PackageStorageError::TooLarge {
                        limit: MAX_BLOB_BYTES,
                    })?;
                if size > MAX_BLOB_BYTES {
                    return Err(PackageStorageError::TooLarge {
                        limit: MAX_BLOB_BYTES,
                    });
                }
                sha.update(&buf);
                for c in chunker.feed_bytes(&buf) {
                    process_chunk(c)?;
                }
            }
            if let Some(last) = chunker.finalize() {
                process_chunk(last)?;
            }
            for xorb in builder.finalize().map_err(map_xet_storage_err)? {
                let prepared = prepare_xorb_upload(xorb)?;
                new_placements.extend(prepared.xorb.placements.iter().cloned());
                new_xorb_metas.push((prepared.xorb.hash, prepared.metas.clone()));
                if xorb_tx.blocking_send(prepared).is_err() {
                    return Err(PackageStorageError::Cancelled);
                }
            }
            drop(xorb_tx);

            let sha_bytes: [u8; 32] = sha.finalize().into();
            let digest = format!("sha256:{}", hex_lower(&sha_bytes));
            Ok(ChunkWorkerSummary {
                digest,
                sha256_bytes: sha_bytes,
                size,
                ordered_chunks,
                new_placements,
                new_xorb_metas,
                reused_chunks,
                reused_bytes,
                new_chunks,
            })
        });

    // Drive Stage 1 (feed incoming bytes to chunker) and Stage 3 (upload completed xorbs concurrently).
    // Moving `batch_tx` into `feeder` ensures channel closure triggers Stage 2 finalization once
    // all bytes are sent, and `try_join!` aborts the peer branch promptly on any upload/stream error.
    let feeder =
        async move {
            let mut fed_bytes: u64 = 0;
            for batch in initial_batches {
                if batch.is_empty() {
                    continue;
                }
                fed_bytes = fed_bytes.checked_add(batch.len() as u64).ok_or(
                    PackageStorageError::TooLarge {
                        limit: MAX_BLOB_BYTES,
                    },
                )?;
                if fed_bytes > MAX_BLOB_BYTES {
                    return Err(PackageStorageError::TooLarge {
                        limit: MAX_BLOB_BYTES,
                    });
                }
                batch_tx
                    .send(batch)
                    .await
                    .map_err(|_| PackageStorageError::Cancelled)?;
            }
            let mut stream = remaining;
            while let Some(chunk_res) = stream.next().await {
                if cancel.is_cancelled() {
                    return Err(PackageStorageError::Cancelled);
                }
                let chunk = chunk_res?;
                if chunk.is_empty() {
                    continue;
                }
                fed_bytes = fed_bytes.checked_add(chunk.len() as u64).ok_or(
                    PackageStorageError::TooLarge {
                        limit: MAX_BLOB_BYTES,
                    },
                )?;
                if fed_bytes > MAX_BLOB_BYTES {
                    return Err(PackageStorageError::TooLarge {
                        limit: MAX_BLOB_BYTES,
                    });
                }
                batch_tx
                    .send(chunk)
                    .await
                    .map_err(|_| PackageStorageError::Cancelled)?;
            }
            drop(batch_tx);
            Ok::<(), PackageStorageError>(())
        };

    let uploader = async {
        let mut join_set: JoinSet<Result<(u64, u64), PackageStorageError>> = JoinSet::new();
        let mut uploaded_xorbs = 0_u64;
        let mut uploaded_bytes = 0_u64;

        while let Some(prepared) = xorb_rx.recv().await {
            if cancel.is_cancelled() {
                return Err(PackageStorageError::Cancelled);
            }
            while join_set.len() >= WRITE_XORB_CONCURRENCY {
                if let Some(res) = join_set.join_next().await {
                    let (count, bytes) = res.map_err(|_| PackageStorageError::Busy)??;
                    uploaded_xorbs += count;
                    uploaded_bytes += bytes;
                }
            }
            let store = store.clone();
            let path = xorb_path(
                prefix,
                registry_id,
                storage_generation,
                &prepared.xorb.hash.hex(),
            );
            let bytes = prepared.xorb.bytes;
            join_set.spawn(async move {
                let len = bytes.len() as u64;
                match store.create_strict(&path, bytes).await {
                    Ok(()) => Ok((1, len)),
                    Err(StorageError::StateConflict { .. }) => Ok((0, 0)),
                    Err(err) => Err(PackageStorageError::Storage(err)),
                }
            });
        }
        while let Some(res) = join_set.join_next().await {
            let (count, bytes) = res.map_err(|_| PackageStorageError::Busy)??;
            uploaded_xorbs += count;
            uploaded_bytes += bytes;
        }
        Ok::<(u64, u64), PackageStorageError>((uploaded_xorbs, uploaded_bytes))
    };

    let ((), (new_xorbs, xorb_bytes_written)) = tokio::try_join!(feeder, uploader)?;
    let summary = worker.await.map_err(|_| PackageStorageError::Busy)??;

    if let Some(expected) = expected_digest
        && expected != summary.digest
    {
        return Err(PackageStorageError::DigestMismatch {
            expected: expected.to_owned(),
            actual: summary.digest,
        });
    }

    // Build coalesced reconstruction terms covering every chunk occurrence in order.
    let mut combined_placements = known_for_worker.as_ref().clone();
    for placement in &summary.new_placements {
        combined_placements
            .entry(placement.chunk_hash)
            .or_insert_with(|| placement.clone());
    }
    let mut combined_metas: HashMap<MerkleHash, Vec<ChunkMeta>> = {
        let guard = reg_index.read().await;
        summary
            .ordered_chunks
            .iter()
            .filter_map(|chunk| combined_placements.get(chunk).map(|p| p.xorb_hash))
            .filter_map(|xh| {
                guard
                    .xorb_metas
                    .get(&xh)
                    .map(|arc_metas| (xh, arc_metas.as_ref().clone()))
            })
            .collect()
    };
    for (xh, metas) in &summary.new_xorb_metas {
        combined_metas.insert(*xh, metas.clone());
    }

    let mut term_builder = FileTermBuilder::new();
    for chunk_hash in &summary.ordered_chunks {
        term_builder
            .push(*chunk_hash, &combined_placements)
            .map_err(map_xet_storage_err)?;
    }
    let file_hash = MerkleHash::from(summary.sha256_bytes);
    let file_terms = term_builder
        .finish(&file_hash, summary.ordered_chunks.len() as u64)
        .map_err(map_xet_storage_err)?;

    let mut recipe_terms = Vec::with_capacity(file_terms.len());
    let mut byte_offset = 0_u64;
    for term in file_terms {
        let metas = match combined_metas.get(&term.xorb_hash) {
            Some(metas) => metas.clone(),
            None => {
                load_xorb_metas(
                    store,
                    prefix,
                    registry_id,
                    storage_generation,
                    &term.xorb_hash.hex(),
                )
                .await?
            }
        };
        let first_idx = term.chunk_start as usize;
        let last_idx =
            term.chunk_end
                .checked_sub(1)
                .ok_or_else(|| map_xet_storage_err_msg("empty file term"))? as usize;
        let first_meta = metas
            .get(first_idx)
            .ok_or_else(|| map_xet_storage_err_msg("xorb chunk start out of range"))?;
        let last_meta = metas
            .get(last_idx)
            .ok_or_else(|| map_xet_storage_err_msg("xorb chunk end out of range"))?;
        let xorb_byte_start = u64::from(first_meta.offset);
        let xorb_byte_end =
            u64::from(last_meta.offset).saturating_add(u64::from(last_meta.compressed_len));
        let unpacked_bytes = u64::from(term.unpacked_bytes);
        recipe_terms.push(XetRecipeTerm {
            xorb_hash_hex: term.xorb_hash.hex(),
            chunk_start: term.chunk_start,
            chunk_end: term.chunk_end,
            byte_offset,
            unpacked_bytes,
            xorb_byte_start,
            xorb_byte_end,
        });
        byte_offset = byte_offset.saturating_add(unpacked_bytes);
    }

    if byte_offset != summary.size {
        return Err(PackageStorageError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "xet recipe byte length {byte_offset} != blob size {}",
                summary.size
            ),
        )));
    }

    let locator_id = Uuid::now_v7();
    let recipe = XetBlobRecipe {
        version: 1,
        digest: summary.digest.clone(),
        size: summary.size,
        locator_id,
        storage_generation,
        terms: recipe_terms,
    };
    let recipe_bytes = Bytes::from(
        serde_json::to_vec(&recipe)
            .map_err(|err| PackageStorageError::Io(std::io::Error::other(err)))?,
    );
    let recipe_len = recipe_bytes.len() as u64;
    let rpath = recipe_path(prefix, registry_id, storage_generation, locator_id);
    store.create_strict(&rpath, recipe_bytes).await?;

    // Publish newly committed placements and xorb chunk metadata to the registry index only after recipe commit.
    {
        let mut guard = reg_index.write().await;
        for placement in summary.new_placements {
            guard
                .known_chunks
                .entry(placement.chunk_hash)
                .or_insert(placement);
        }
        for (xh, metas) in summary.new_xorb_metas {
            guard.xorb_metas.insert(xh, Arc::new(metas));
        }
    }

    tracing::debug!(
        digest = %summary.digest,
        total_chunks = summary.ordered_chunks.len(),
        reused_chunks = summary.reused_chunks,
        reused_bytes = summary.reused_bytes,
        new_chunks = summary.new_chunks,
        new_xorbs,
        xorb_bytes_written,
        recipe_bytes_written = recipe_len,
        "committed xet oci blob"
    );
    #[cfg(test)]
    coordinator.record_stats(XetIngestStats {
        total_chunks: summary.ordered_chunks.len() as u64,
        reused_chunks: summary.reused_chunks,
        reused_bytes: summary.reused_bytes,
        new_chunks: summary.new_chunks,
        new_xorbs,
        xorb_bytes_written,
        recipe_bytes_written: recipe_len,
    });

    Ok(super::storage::StagedObject {
        locator_id,
        digest: summary.digest,
        size: summary.size,
        storage_kind: BlobStorageKind::Xet,
    })
}

pub(crate) async fn read_xet_blob(
    store: &Store,
    prefix: &str,
    coordinator: &XetCoordinator,
    registry_id: Uuid,
    storage_generation: u64,
    locator_id: Uuid,
    range: Option<Range<u64>>,
) -> Result<(u64, Range<u64>, StorageByteStream), PackageStorageError> {
    let rpath = recipe_path(prefix, registry_id, storage_generation, locator_id);
    let (raw_recipe, _) = store
        .get_with_etag_bounded(&rpath, 64 * 1024 * 1024)
        .await
        .map_err(|err| match err {
            StorageError::NotFound { .. } => PackageStorageError::NotFound,
            other => PackageStorageError::Storage(other),
        })?;
    let recipe: XetBlobRecipe = serde_json::from_slice(&raw_recipe).map_err(|err| {
        PackageStorageError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, err))
    })?;

    let total = recipe.size;
    let actual_range = range.unwrap_or(0..total);
    if actual_range.start >= actual_range.end || actual_range.start >= total {
        let empty = futures_util::stream::empty::<crab_storage::Result<Bytes>>();
        return Ok((total, actual_range.clone(), Box::pin(empty)));
    }

    let reg_index = coordinator
        .registry_index(registry_id, storage_generation)
        .await;
    let windows = build_read_windows(
        store,
        prefix,
        &reg_index,
        registry_id,
        storage_generation,
        &recipe.terms,
        &actual_range,
    )
    .await?;

    let store_owned = store.clone();
    let prefix_owned = prefix.to_owned();
    let stream = futures_util::stream::iter(windows)
        .map(move |window| {
            let store = store_owned.clone();
            let prefix = prefix_owned.clone();
            async move {
                read_and_decode_window(&store, &prefix, registry_id, storage_generation, window)
                    .await
            }
        })
        .buffered(READ_PREFETCH_CONCURRENCY)
        .map_err(|err| StorageError::CorruptObject {
            path: "xet-blob".to_owned(),
            reason: err.to_string(),
        });

    Ok((total, actual_range, Box::pin(stream)))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct XetRecipeSummary {
    pub version: u32,
    pub total_bytes: u64,
    pub chunk_count: u64,
    pub term_count: usize,
    pub unique_xorbs: usize,
    pub packed_bytes: u64,
}

pub(crate) async fn read_recipe_summary(
    store: &Store,
    prefix: &str,
    registry_id: Uuid,
    storage_generation: u64,
    locator_id: Uuid,
) -> Result<XetRecipeSummary, PackageStorageError> {
    let rpath = recipe_path(prefix, registry_id, storage_generation, locator_id);
    let (raw_recipe, _) = store
        .get_with_etag_bounded(&rpath, 64 * 1024 * 1024)
        .await
        .map_err(|err| match err {
            StorageError::NotFound { .. } => PackageStorageError::NotFound,
            other => PackageStorageError::Storage(other),
        })?;
    let recipe: XetBlobRecipe = serde_json::from_slice(&raw_recipe).map_err(|err| {
        PackageStorageError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, err))
    })?;
    let mut unique_xorbs = std::collections::HashSet::new();
    let mut chunk_count = 0_u64;
    let mut packed_bytes = 0_u64;
    for term in &recipe.terms {
        unique_xorbs.insert(term.xorb_hash_hex.as_str());
        chunk_count =
            chunk_count.saturating_add(u64::from(term.chunk_end.saturating_sub(term.chunk_start)));
        packed_bytes =
            packed_bytes.saturating_add(term.xorb_byte_end.saturating_sub(term.xorb_byte_start));
    }
    Ok(XetRecipeSummary {
        version: recipe.version,
        total_bytes: recipe.size,
        chunk_count,
        term_count: recipe.terms.len(),
        unique_xorbs: unique_xorbs.len(),
        packed_bytes,
    })
}

struct ReadWindow {
    xorb_hash_hex: String,
    metas: Vec<ChunkMeta>,
    xorb_range: Range<u64>,
    slice_start: usize,
    slice_end: usize,
}

async fn build_read_windows(
    store: &Store,
    prefix: &str,
    reg_index: &Arc<RwLock<RegistryXetIndex>>,
    registry_id: Uuid,
    storage_generation: u64,
    terms: &[XetRecipeTerm],
    req: &Range<u64>,
) -> Result<Vec<ReadWindow>, PackageStorageError> {
    let mut cached_metas: HashMap<String, Arc<Vec<ChunkMeta>>> = HashMap::new();
    let mut windows = Vec::new();

    for term in terms {
        let term_start = term.byte_offset;
        let term_end = term_start.saturating_add(term.unpacked_bytes);
        if term_end <= req.start || term_start >= req.end {
            continue;
        }
        let xorb_hash = parse_merkle_hex(&term.xorb_hash_hex)?;
        let all_metas = if let Some(found) = cached_metas.get(&term.xorb_hash_hex) {
            Arc::clone(found)
        } else {
            let maybe = {
                let guard = reg_index.read().await;
                guard.xorb_metas.get(&xorb_hash).cloned()
            };
            let loaded = match maybe {
                Some(hit) => hit,
                None => {
                    let parsed = Arc::new(
                        load_xorb_metas(
                            store,
                            prefix,
                            registry_id,
                            storage_generation,
                            &term.xorb_hash_hex,
                        )
                        .await?,
                    );
                    reg_index
                        .write()
                        .await
                        .xorb_metas
                        .insert(xorb_hash, Arc::clone(&parsed));
                    parsed
                }
            };
            cached_metas.insert(term.xorb_hash_hex.clone(), Arc::clone(&loaded));
            loaded
        };

        let term_slice = all_metas
            .get(term.chunk_start as usize..term.chunk_end as usize)
            .ok_or_else(|| map_xet_storage_err_msg("recipe chunk bounds outside xorb metadata"))?;

        // Find exact sub-range of chunks inside `term_slice` intersecting `req`.
        let mut cursor = term_start;
        let mut sub_chunks: Vec<(usize, u64, u64)> = Vec::new();
        for (idx, meta) in term_slice.iter().enumerate() {
            let chunk_start = cursor;
            let chunk_end = chunk_start.saturating_add(u64::from(meta.uncompressed_len));
            cursor = chunk_end;
            if chunk_end <= req.start {
                continue;
            }
            if chunk_start >= req.end {
                break;
            }
            sub_chunks.push((idx, chunk_start, chunk_end));
        }

        for chunk_group in sub_chunks.chunks(MAX_READ_SUBWINDOW_CHUNKS) {
            let Some(&(first_idx, group_start_offset, _)) = chunk_group.first() else {
                continue;
            };
            let Some(&(last_idx, _, group_end_offset)) = chunk_group.last() else {
                continue;
            };
            let metas_slice = term_slice[first_idx..=last_idx].to_vec();
            let first_meta = &metas_slice[0];
            let last_meta = &metas_slice[metas_slice.len() - 1];
            let xorb_range = u64::from(first_meta.offset)
                ..u64::from(last_meta.offset).saturating_add(u64::from(last_meta.compressed_len));
            let slice_start = req.start.saturating_sub(group_start_offset) as usize;
            let slice_end =
                (req.end.min(group_end_offset)).saturating_sub(group_start_offset) as usize;
            windows.push(ReadWindow {
                xorb_hash_hex: term.xorb_hash_hex.clone(),
                metas: metas_slice,
                xorb_range,
                slice_start,
                slice_end,
            });
        }
    }

    Ok(windows)
}

async fn read_and_decode_window(
    store: &Store,
    prefix: &str,
    registry_id: Uuid,
    storage_generation: u64,
    window: ReadWindow,
) -> Result<Bytes, PackageStorageError> {
    let path = xorb_path(
        prefix,
        registry_id,
        storage_generation,
        &window.xorb_hash_hex,
    );
    let payload = store
        .range_get(&path, window.xorb_range)
        .await
        .map_err(|err| match err {
            StorageError::NotFound { .. } => PackageStorageError::NotFound,
            other => PackageStorageError::Storage(other),
        })?;
    let metas = window.metas;
    let slice_start = window.slice_start;
    let slice_end = window.slice_end;
    tokio::task::spawn_blocking(move || {
        let (decoded, _) =
            decode_chunk_range_bytes(&metas, payload).map_err(map_xet_storage_err)?;
        if slice_end > decoded.len() || slice_start > slice_end {
            return Err(map_xet_storage_err_msg("decoded xorb slice out of bounds"));
        }
        Ok(decoded.slice(slice_start..slice_end))
    })
    .await
    .map_err(|_| PackageStorageError::Busy)?
}

pub(crate) async fn delete_recipe_best_effort(
    store: &Store,
    prefix: &str,
    registry_id: Uuid,
    storage_generation: u64,
    locator_id: Uuid,
) {
    let path = recipe_path(prefix, registry_id, storage_generation, locator_id);
    let _ = store.delete(&path).await;
}

fn prepare_xorb_upload(xorb: XorbResult) -> Result<PreparedXorbUpload, PackageStorageError> {
    let len = xorb.bytes.len();
    if len < FOOTER_SIZE {
        return Err(map_xet_storage_err_msg(
            "serialized xorb smaller than footer",
        ));
    }
    let footer_start = len - FOOTER_SIZE;
    let footer = &xorb.bytes[footer_start..];
    let region = xorb_metadata_region(len, footer).map_err(map_xet_storage_err)?;
    let metadata = xorb
        .bytes
        .get(region.offset..footer_start)
        .ok_or_else(|| map_xet_storage_err_msg("xorb metadata bounds invalid"))?;
    let (metas, parsed_hash) =
        xorb_chunks_from_metadata(len, footer, metadata).map_err(map_xet_storage_err)?;
    if parsed_hash != xorb.hash {
        return Err(map_xet_storage_err_msg("xorb hash mismatch in metadata"));
    }
    Ok(PreparedXorbUpload { xorb, metas })
}

async fn load_xorb_metas(
    store: &Store,
    prefix: &str,
    registry_id: Uuid,
    storage_generation: u64,
    xorb_hash_hex: &str,
) -> Result<Vec<ChunkMeta>, PackageStorageError> {
    let path = xorb_path(prefix, registry_id, storage_generation, xorb_hash_hex);
    let obj_meta = store.head(&path).await?;
    let len = usize::try_from(obj_meta.size)
        .map_err(|_| map_xet_storage_err_msg("xorb size overflow"))?;
    if len < FOOTER_SIZE {
        return Err(map_xet_storage_err_msg("xorb smaller than footer"));
    }
    let footer_start = (len - FOOTER_SIZE) as u64;
    let footer = store.range_get(&path, footer_start..obj_meta.size).await?;
    let region = xorb_metadata_region(len, &footer).map_err(map_xet_storage_err)?;
    let metadata = store
        .range_get(&path, region.offset as u64..footer_start)
        .await?;
    let (metas, _) =
        xorb_chunks_from_metadata(len, &footer, &metadata).map_err(map_xet_storage_err)?;
    Ok(metas)
}

fn parse_merkle_hex(hex_str: &str) -> Result<MerkleHash, PackageStorageError> {
    MerkleHash::from_hex(hex_str)
        .map_err(|_| map_xet_storage_err_msg("invalid xorb merkle hash in recipe"))
}

fn map_xet_storage_err(err: crab_xet::error::XetError) -> PackageStorageError {
    PackageStorageError::Io(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        err.to_string(),
    ))
}

fn map_xet_storage_err_msg(msg: &str) -> PackageStorageError {
    PackageStorageError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, msg))
}
