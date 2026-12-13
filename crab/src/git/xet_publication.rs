//! Protocol-v2 publication of external Xet xorbs and shards.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use bytes::Bytes;
use crab_staging::StagingAreaReadOnly;
use crab_xet::hash::MerkleHash;
use crab_xet::reconstruction::ChunkPlacementMap;
use crab_xet::shard::{PushShardSession, file_info_from_placements, xorb_info_from_placements};
use crab_xet::xorb::builder::{RunId, XorbBuilder, XorbResult};
use crab_xet::xorb::format::{Chunk, ChunkPlacement, MAX_XORB_SIZE, XorbRef};
use crab_xet::xorb::parser::XorbParser;
use futures_util::StreamExt;
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

use crate::core::error::{CrabError, Result, check_cancelled};
use crate::core::metrics::Metrics;

// Each task can retain a complete candidate and origin readback. Keep that
// existing payload bound even when a caller requests more network concurrency.
const MAX_IN_FLIGHT_XORBS: usize = 4;

#[derive(Debug, Clone, Default)]
pub(crate) struct XetPublicationStats {
    pub xorbs_uploaded: u64,
    pub shards_uploaded: u64,
    pub xorb_bytes_uploaded: u64,
    pub origins: HashMap<MerkleHash, crab_metadata::receipts::OriginReceipt>,
    pub pending_catalog_capsules: usize,
}

#[expect(
    clippy::too_many_arguments,
    reason = "publication dependencies and admission are explicit"
)]
pub(crate) async fn prepare_delta(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    base: &crab_metadata::capsule_protocol::RootSnapshot,
    pointers: &[crab_types::pointer::Pointer],
    staging: Option<&Arc<StagingAreaReadOnly>>,
    caching_store: Option<&crab_cache_store::CachingStore>,
    metrics: Option<&Metrics>,
    upload_concurrency: usize,
    publish_gc_roots: bool,
    progress: Option<&super::progress::NativePushProgress>,
    cancel: &CancellationToken,
) -> Result<(
    crab_metadata::capsule_protocol::PointerCatalog,
    XetPublicationStats,
)> {
    use crab_metadata::capsule_protocol::{
        FileCatalogEntry, PointerCatalog, ShardCatalogEntry, XorbCatalogEntry,
    };

    if pointers.is_empty() {
        return Ok((PointerCatalog::new(), XetPublicationStats::default()));
    }
    let concurrency = upload_concurrency.clamp(1, MAX_IN_FLIGHT_XORBS);
    // Xet planning needs captured catalog roots, not Git pack intake or
    // physical placement inventory. Keep capture and query budgets with metadata.
    let lookup =
        crab_metadata::capsule_protocol::load_current_publication_catalog(layout, base).await?;
    let pending_catalog_capsules = lookup.pending_capsule_count();

    let mut pointer_sizes = BTreeMap::<MerkleHash, u64>::new();
    for pointer in pointers {
        let file_hash = MerkleHash::from(pointer.file_hash);
        match pointer_sizes.insert(file_hash, pointer.size) {
            Some(previous) if previous != pointer.size => {
                return Err(CrabError::StagingCorrupt(format!(
                    "pointer file {} declares both {previous} and {} bytes",
                    file_hash.hex(),
                    pointer.size
                )));
            }
            _ => {}
        }
    }

    let file_hashes = pointer_sizes
        .keys()
        .map(|hash| hash.hex())
        .collect::<Vec<_>>();
    let base_files = lookup.files(&file_hashes).await?;
    let unresolved = pointer_sizes
        .iter()
        .filter_map(|(hash, size)| match base_files.files().get(&hash.hex()) {
            Some(entry) if entry.size() == *size => None,
            Some(entry) => Some(Err(CrabError::CorruptObject {
                path: "capsule-protocol pointer catalog".to_owned(),
                reason: format!(
                    "file {} has catalog size {}, pointer declares {size}",
                    hash.hex(),
                    entry.size()
                ),
            })),
            None => Some(Ok((*hash, *size))),
        })
        .collect::<Result<Vec<_>>>()?;
    drop(base_files);
    if unresolved.is_empty() {
        return Ok((
            PointerCatalog::new(),
            XetPublicationStats {
                pending_catalog_capsules,
                ..Default::default()
            },
        ));
    }
    let staging = staging.ok_or_else(|| {
        let (file_hash, size) = unresolved[0];
        CrabError::PointerMissingStaging {
            total: unresolved.len(),
            missing: unresolved.len(),
            example_file_hash: file_hash.hex(),
            example_size: size,
        }
    })?;

    let file_hashes = unresolved.iter().map(|(hash, _)| *hash).collect::<Vec<_>>();
    let recipes = super::push_staging::recipes_for_selected_pointers(staging, &file_hashes)?;
    let recipe_hashes = recipes
        .values()
        .flatten()
        .map(|recipe| MerkleHash::from(recipe.hash()))
        .collect::<Vec<_>>();
    let mut prepared_xorbs = staging.prepared_xorbs_for_recipes(&recipe_hashes)?;

    let mut xorb_entries = HashMap::<MerkleHash, XorbCatalogEntry>::new();
    let mut placements = ChunkPlacementMap::new();

    let mut delta = PointerCatalog::new();
    let mut shard_session = PushShardSession::new();
    let mut pending_files = Vec::with_capacity(unresolved.len());
    let mut uploaded_xorbs = HashSet::new();
    let mut origins = HashMap::new();
    let mut xorb_bytes_uploaded = 0_u64;
    let mut prepared_files = Vec::with_capacity(unresolved.len());
    let mut prepared_candidates = Vec::<crab_staging::push_plan::PlannedXorb>::new();
    let mut staged_candidates = HashMap::new();

    for (file_hash, file_size) in unresolved {
        check_cancelled(cancel)?;
        let recipe = recipes
            .get(&file_hash)
            .and_then(Option::as_ref)
            .ok_or_else(|| CrabError::PointerMissingStaging {
                total: file_hashes.len(),
                missing: 1,
                example_file_hash: file_hash.hex(),
                example_size: file_size,
            })?;
        if recipe.file_size() != file_size {
            return Err(CrabError::StagingCorrupt(format!(
                "staged recipe for file {} has {} bytes, pointer size {file_size}",
                file_hash.hex(),
                recipe.file_size(),
            )));
        }
        let mut chunks = Vec::new();
        let mut next = 0;
        while next < recipe.chunk_count() {
            let page = staging.recipe_page(recipe, next)?;
            next = page.next_occurrence();
            chunks.extend(
                page.chunks
                    .iter()
                    .map(|chunk| (chunk.chunk_hash, chunk.len)),
            );
        }
        let mut plan = crab_staging::push_plan::FilePushPlan::new_verified_recipe(recipe);
        plan.prepared_xorbs = prepared_xorbs
            .remove(&MerkleHash::from(recipe.hash()))
            .unwrap_or_default();

        // The selected immutable recipe carries the ingestion verification.
        // Inspect its remote authority without reconstructing the entire file;
        // each local or remote xorb consumed below is independently verified.
        {
            let expected_sizes = chunks.iter().copied().collect::<HashMap<_, _>>();
            let mut next_occurrence = 0_u64;
            while next_occurrence < recipe.chunk_count() {
                let page_end = next_occurrence
                    .checked_add(crab_staging::recipe::RECIPE_PAGE_ENTRIES as u64)
                    .ok_or_else(|| {
                        CrabError::StagingCorrupt(
                            "remote xorb authority page range overflowed".to_owned(),
                        )
                    })?
                    .min(recipe.chunk_count());
                for (chunk_hash, candidate) in
                    staging.recipe_remote_chunk_range(recipe, next_occurrence, page_end)?
                {
                    let expected_size = expected_sizes.get(&chunk_hash).ok_or_else(|| {
                        CrabError::StagingCorrupt(format!(
                            "remote xorb authority for chunk {} escaped file {}",
                            chunk_hash.hex(),
                            file_hash.hex()
                        ))
                    })?;
                    if u64::from(candidate.xorb_ref.uncompressed_size) != *expected_size {
                        return Err(CrabError::StagingCorrupt(format!(
                            "remote xorb authority for chunk {} has size {}, expected {}",
                            chunk_hash.hex(),
                            candidate.xorb_ref.uncompressed_size,
                            expected_size
                        )));
                    }
                    match staged_candidates.insert(chunk_hash, candidate) {
                        Some(existing) if existing != candidate => {
                            return Err(CrabError::StagingCorrupt(format!(
                                "remote xorb authority disagrees for chunk {}",
                                chunk_hash.hex()
                            )));
                        }
                        _ => {}
                    }
                }
                next_occurrence = page_end;
            }
        }
        prepared_files.push((file_hash, file_size, chunks, plan));
    }

    let mut needed_chunks = prepared_files
        .iter()
        .flat_map(|(_, _, chunks, _)| chunks.iter().map(|(hash, size)| (hash.hex(), *size)))
        .collect::<HashMap<_, _>>();
    let requested_chunks = needed_chunks.keys().cloned().collect::<Vec<_>>();
    let hinted_xorbs = staged_candidates
        .values()
        .map(|candidate| candidate.xorb_ref.xorb_hash.hex())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    // Staged IDs only narrow discovery. Current catalog recipes establish the
    // chunk positions and lengths; a staged hint cannot authorize remote bytes.
    // Reusing those recipes avoids rediscovering their chunks across every run.
    if !hinted_xorbs.is_empty() {
        let hinted = lookup.xorbs(&hinted_xorbs).await?;
        adopt_catalog_xorbs(
            &hinted,
            &mut needed_chunks,
            &mut xorb_entries,
            &mut placements,
        )?;
    }
    let hinted_catalog_chunks = placements.len();
    if !needed_chunks.is_empty() {
        let unresolved = needed_chunks.keys().cloned().collect::<Vec<_>>();
        let discovered = lookup.chunks(&unresolved).await?;
        adopt_catalog_xorbs(
            &discovered,
            &mut needed_chunks,
            &mut xorb_entries,
            &mut placements,
        )?;
    }
    drop(needed_chunks);

    // The recipe retains the exact add-time IDs. Re-read their immutable
    // records and current source roots before trusting any remote-only bytes.
    staged_candidates.retain(|hash, _| !placements.contains_key(hash));
    let planned_existing = staged_candidates.len();
    let verified_staged =
        super::chunk_reuse::revalidate_staged_remote_chunks(layout, &staged_candidates, cancel)
            .await?;
    tracing::debug!(
        planned_existing,
        hinted_catalog_chunks,
        stale_existing = planned_existing.saturating_sub(verified_staged.candidates.len()),
        global_existing = 0,
        "capsule staged remote proof adoption complete",
    );
    let reused_xorbs = verified_staged.xorbs.len();
    let requested = requested_chunks
        .iter()
        .map(String::as_str)
        .collect::<HashSet<_>>();
    for (hash, (entry, origin)) in verified_staged.xorbs {
        if xorb_entries
            .get(&hash)
            .is_some_and(|existing| existing != &entry)
        {
            return Err(CrabError::CorruptObject {
                path: layout.xorb_path(&hash).to_string(),
                reason: "verified xorb differs from the captured destination catalog".to_owned(),
            });
        }
        // The authenticated closure also proves requested chunks whose rebuildable
        // heads were absent during add. Expand only outgoing occurrences, so an
        // incomplete global index cannot force repacking the same verified bytes.
        for (index, chunk) in entry.chunks().iter().enumerate() {
            if requested.contains(chunk.hash()) {
                let chunk_hash = parse_merkle_hash(chunk.hash(), "verified catalog chunk")?;
                placements.entry(chunk_hash).or_insert(ChunkPlacement {
                    chunk_hash,
                    xorb_hash: hash,
                    chunk_index: u32::try_from(index).map_err(|_| {
                        CrabError::Internal("verified xorb has too many chunks".to_owned())
                    })?,
                    uncompressed_size: chunk.uncompressed_size(),
                });
            }
        }
        xorb_entries.insert(hash, entry);
        origins.insert(hash, origin);
    }
    let mut candidate_chunks = placements.keys().copied().collect::<HashSet<_>>();
    let mut seen_candidates = HashMap::new();
    for (_, _, _, plan) in &prepared_files {
        for planned in &plan.prepared_xorbs {
            let planned_hash = planned.hash()?;
            if let Some(existing) = seen_candidates.insert(planned_hash, planned) {
                if !planned_xorbs_match(existing, planned) {
                    return Err(CrabError::StagingCorrupt(format!(
                        "prepared xorb {} has conflicting plans",
                        planned_hash.hex()
                    )));
                }
                continue;
            }
            if xorb_entries.contains_key(&planned_hash) {
                continue;
            }
            let planned_placements = planned
                .placements
                .iter()
                .map(crab_staging::push_plan::PlannedPlacement::to_placement)
                .collect::<crab_staging::Result<Vec<_>>>()?;
            // Direct adoption is only for wholly new outgoing payloads. A
            // single missing chunk must not upload an otherwise reused xorb;
            // residual packing below reads only the still-needed chunks.
            if !planned_placements.iter().all(|placement| {
                requested.contains(placement.chunk_hash.hex().as_str())
                    && !candidate_chunks.contains(&placement.chunk_hash)
            }) {
                continue;
            }
            candidate_chunks.extend(
                planned_placements
                    .iter()
                    .map(|placement| placement.chunk_hash),
            );
            prepared_candidates.push(planned.clone());
        }
    }

    drop(requested);

    if let Some(progress) = progress {
        let bytes = prepared_candidates
            .iter()
            .map(|candidate| candidate.bytes)
            .sum();
        progress.set_upload_totals(prepared_candidates.len() as u64, bytes);
        let all_planned = prepared_files.iter().all(|(_, _, chunks, _)| {
            chunks
                .iter()
                .all(|(hash, _)| candidate_chunks.contains(hash))
        });
        if all_planned {
            progress.mark_upload_totals_final();
            progress.set_phase(super::progress::NativePushProgress::PHASE_UPLOADING);
        }
    }
    let uploads = futures_util::stream::iter(prepared_candidates.into_iter().enumerate().map(
        |(ordinal, planned)| async move {
            check_cancelled(cancel)?;
            let planned_hash = planned.hash()?;
            let path = crab_staging::push_plan::prepared_xorb_path(staging.root(), &planned_hash);
            if planned.bytes > MAX_XORB_SIZE as u64 {
                return Err(CrabError::StagingCorrupt(format!(
                    "prepared xorb {} exceeds the {} byte limit",
                    planned_hash.hex(),
                    MAX_XORB_SIZE,
                )));
            }
            // A changed or corrupt local body must fail without allocating its
            // untrusted filesystem length; verification rejects short/long reads.
            let mut bytes = Vec::new();
            tokio::fs::File::open(&path)
                .await?
                .take(planned.bytes + 1)
                .read_to_end(&mut bytes)
                .await?;
            let bytes = Bytes::from(bytes);
            let (entry, xorb_placements) =
                verify_prepared_xorb(&path, planned_hash, &planned, bytes.clone())?;
            let _upload = progress.and_then(|progress| {
                progress.track_upload(
                    super::progress::UploadKind::Xorb,
                    &planned_hash.hex(),
                    planned.bytes,
                )
            });
            let (entry, xorb_placements, created, origin) = publish_xorb_candidate(
                layout,
                caching_store,
                planned_hash,
                bytes,
                entry,
                xorb_placements,
            )
            .await?;
            let uploaded_bytes = if created { entry.encoded_size() } else { 0 };
            if let Some(progress) = progress {
                progress.finish_upload(planned.bytes, uploaded_bytes);
            }
            Ok::<_, CrabError>((
                ordinal,
                planned_hash,
                entry,
                xorb_placements,
                uploaded_bytes,
                origin,
            ))
        },
    ))
    .buffer_unordered(concurrency);
    tokio::pin!(uploads);
    let mut verified_candidates = Vec::new();
    while let Some(result) = uploads.next().await {
        verified_candidates.push(result?);
    }
    verified_candidates.sort_by_key(|(ordinal, _, _, _, _, _)| *ordinal);
    for (_, planned_hash, entry, xorb_placements, uploaded_bytes, origin) in verified_candidates {
        if let Some(origin) = origin {
            origins.insert(planned_hash, origin);
        }
        if uploaded_bytes > 0 {
            uploaded_xorbs.insert(planned_hash);
            xorb_bytes_uploaded = xorb_bytes_uploaded.saturating_add(uploaded_bytes);
            if let Some(metrics) = metrics {
                metrics.add_bytes_uploaded(uploaded_bytes);
            }
        }
        for placement in xorb_placements {
            placements.entry(placement.chunk_hash).or_insert(placement);
        }
        xorb_entries.insert(planned_hash, entry);
    }

    let mut missing = prepared_files
        .iter()
        .flat_map(|(_, _, chunks, _)| chunks.iter().map(|(hash, _)| *hash))
        .filter(|hash| !placements.contains_key(hash))
        .collect::<HashSet<_>>();
    if !missing.is_empty() {
        // The same prepared body can supply several files. Gather the whole
        // residual schedule before reading, so its verified source opens once
        // rather than once per file or fixed-size request page.
        let mut read_plan = staging.begin_coalesced_chunk_read_plan()?;
        let mut requests = Vec::with_capacity(256);
        for (ordinal, (_, _, chunks, _)) in prepared_files.iter().enumerate() {
            let context = u64::try_from(ordinal)
                .map_err(|_| CrabError::Internal("pointer file ordinal overflowed".to_owned()))?;
            for (hash, size) in chunks {
                if !missing.remove(hash) {
                    continue;
                }
                requests.push((*hash, *size, context));
                if requests.len() == 256 {
                    check_cancelled(cancel)?;
                    read_plan.append(&requests)?;
                    requests.clear();
                }
            }
        }
        read_plan.append(&requests)?;
        drop(missing);
        let mut builder = XorbBuilder::new();
        while let Some(payloads) = read_plan.read_next_bounded(256, 16 * 1024 * 1024).await? {
            check_cancelled(cancel)?;
            // Compression runs on a bounded decoded batch so ref-lease and
            // upload tasks remain schedulable while residual payloads are packed.
            let packing_cancel = cancel.clone();
            let (next_builder, completed) = tokio::task::spawn_blocking(move || {
                let mut completed = Vec::new();
                for (context, hash, data) in payloads {
                    check_cancelled(&packing_cancel)?;
                    builder.push(&Chunk { hash, data }, RunId(context))?;
                    while let Some(result) = builder.take_completed() {
                        completed.push(result);
                    }
                }
                Ok::<_, CrabError>((builder, completed))
            })
            .await
            .map_err(std::io::Error::other)??;
            builder = next_builder;
            for result in completed {
                let expected_bytes = result.bytes.len() as u64;
                let _upload = progress.and_then(|progress| {
                    progress.track_upload(
                        super::progress::UploadKind::Xorb,
                        &result.hash.hex(),
                        expected_bytes,
                    )
                });
                if let Some(progress) = progress {
                    progress.plan_upload(expected_bytes);
                }
                let uploaded_bytes = publish_built_xorb(
                    layout,
                    caching_store,
                    result,
                    &mut placements,
                    &mut xorb_entries,
                    &mut uploaded_xorbs,
                    &mut origins,
                )
                .await?;
                if let Some(progress) = progress {
                    progress.finish_upload(expected_bytes, uploaded_bytes);
                }
                xorb_bytes_uploaded = xorb_bytes_uploaded.saturating_add(uploaded_bytes);
                if let Some(metrics) = metrics {
                    metrics.add_bytes_uploaded(uploaded_bytes);
                }
            }
        }
        let finalized = tokio::task::spawn_blocking(move || builder.finalize())
            .await
            .map_err(std::io::Error::other)??;
        if let Some(progress) = progress {
            for result in &finalized {
                progress.plan_upload(result.bytes.len() as u64);
            }
            progress.mark_upload_totals_final();
            progress.set_phase(super::progress::NativePushProgress::PHASE_UPLOADING);
        }
        for result in finalized {
            let expected_bytes = result.bytes.len() as u64;
            let _upload = progress.and_then(|progress| {
                progress.track_upload(
                    super::progress::UploadKind::Xorb,
                    &result.hash.hex(),
                    expected_bytes,
                )
            });
            let uploaded_bytes = publish_built_xorb(
                layout,
                caching_store,
                result,
                &mut placements,
                &mut xorb_entries,
                &mut uploaded_xorbs,
                &mut origins,
            )
            .await?;
            if let Some(progress) = progress {
                progress.finish_upload(expected_bytes, uploaded_bytes);
            }
            xorb_bytes_uploaded = xorb_bytes_uploaded.saturating_add(uploaded_bytes);
            if let Some(metrics) = metrics {
                metrics.add_bytes_uploaded(uploaded_bytes);
            }
        }
    }

    if let Some(progress) = progress {
        progress.mark_upload_totals_final();
        progress.set_phase(super::progress::NativePushProgress::PHASE_METADATA);
    }
    for (file_hash, file_size, chunks, _) in prepared_files {
        check_cancelled(cancel)?;
        let ordered_hashes = chunks.iter().map(|(hash, _)| *hash).collect::<Vec<_>>();
        let file_info = file_info_from_placements(file_hash, &ordered_hashes, &placements)?;
        let dependency_hashes = file_info
            .segments
            .iter()
            .map(|segment| segment.xorb_hash)
            .collect::<HashSet<_>>();
        let mut dependencies = dependency_hashes
            .iter()
            .map(|hash| {
                let entry = xorb_entries.get(hash).ok_or_else(|| {
                    CrabError::Internal(format!(
                        "file {} resolved absent xorb descriptor {}",
                        file_hash.hex(),
                        hash.hex()
                    ))
                })?;
                let xorb_placements = placements_for_catalog_xorb(*hash, entry)?;
                Ok(Arc::new(xorb_info_from_placements(
                    *hash,
                    &xorb_placements,
                )?))
            })
            .collect::<Result<Vec<_>>>()?;
        dependencies.sort_by_key(|dependency| dependency.metadata.xorb_hash);
        let shard_index = shard_session.add_file_bundle(file_info, &dependencies)?;
        pending_files.push((file_hash, file_size, shard_index, dependency_hashes));
    }

    let shards = shard_session.finalize()?;
    if let Some(progress) = progress {
        progress.set_meta_total(shards.len() as u64);
    }
    let mut shard_hashes = Vec::with_capacity(shards.len());
    let mut shards_uploaded = 0_u64;
    for (bytes, hash) in &shards {
        let _upload = progress.and_then(|progress| {
            progress.track_upload(
                super::progress::UploadKind::Shard,
                &hash.hex(),
                bytes.len() as u64,
            )
        });
        let path = layout.shard_path(hash);
        let bytes = Bytes::from(bytes.clone());
        let created = layout
            .store()
            .put_if_absent_verified(&path, bytes.clone())
            .await?;
        if created {
            shards_uploaded = shards_uploaded.saturating_add(1);
        }
        if created && let Some(cache) = caching_store {
            warm_published_cache_object(cache, &path, crab_cache::CacheKey::Shard(*hash), bytes)
                .await;
        }
        shard_hashes.push(hash.hex());
        if let Some(progress) = progress {
            progress.inc_meta();
        }
    }
    // Registry partitions are monotonic. Re-registering the pinned catalog
    // would rewrite every historical partition on each push without adding
    // protection; only this transaction's candidate roots need unioning.
    if publish_gc_roots {
        crab_metadata::ref_registry::union_register_repo_shards(
            layout.store(),
            layout,
            shard_hashes.iter().cloned().collect(),
        )
        .await?;
    }

    let dependency_hashes = pending_files
        .iter()
        .flat_map(|(_, _, _, hashes)| hashes.iter().map(|hash| hash.hex()))
        .collect::<Vec<_>>();
    let base_xorbs = lookup.xorbs(&dependency_hashes).await?;
    for (hash, entry) in base_xorbs.xorbs() {
        if xorb_entries
            .get(&parse_merkle_hash(hash, "base xorb")?)
            .is_some_and(|candidate| candidate != entry)
        {
            return Err(CrabError::CorruptObject {
                path: "capsule-protocol pointer catalog".to_owned(),
                reason: format!("xorb {hash} has conflicting descriptors"),
            });
        }
    }
    let mut shard_closures = vec![HashSet::new(); shards.len()];
    for (file_hash, _, shard_index, dependency_hashes) in &pending_files {
        let closure = shard_closures.get_mut(*shard_index).ok_or_else(|| {
            CrabError::Internal(format!(
                "file {} resolved absent finalized shard {shard_index}",
                file_hash.hex()
            ))
        })?;
        closure.extend(dependency_hashes.iter().copied());
    }
    for ((shard_bytes, shard_hash), dependency_hashes) in shards.iter().zip(shard_closures) {
        let mut closure = dependency_hashes
            .into_iter()
            .map(|hash| hash.hex())
            .collect::<Vec<_>>();
        closure.sort();
        for xorb_hash in &closure {
            if base_xorbs.xorbs().contains_key(xorb_hash) {
                continue;
            }
            let hash = parse_merkle_hash(xorb_hash, "file xorb")?;
            let entry = xorb_entries.get(&hash).ok_or_else(|| {
                CrabError::Internal(format!("catalog lost xorb descriptor {xorb_hash}"))
            })?;
            delta.insert_xorb(xorb_hash.clone(), entry.clone())?;
        }
        delta.insert_shard(
            shard_hash.hex(),
            ShardCatalogEntry::new(shard_bytes.len() as u64, closure),
        )?;
    }
    for (file_hash, file_size, shard_index, _) in pending_files {
        let (_, shard_hash) = shards.get(shard_index).ok_or_else(|| {
            CrabError::Internal(format!(
                "file {} resolved absent finalized shard {shard_index}",
                file_hash.hex()
            ))
        })?;
        delta.insert_file(
            file_hash.hex(),
            FileCatalogEntry::new(file_size, shard_hash.hex()),
        )?;
    }
    tracing::debug!(
        files = delta.files().len(),
        shards = delta.shards().len(),
        xorbs = delta.xorbs().len(),
        uploaded_xorbs = uploaded_xorbs.len(),
        reused_xorbs,
        "prepared capsule-protocol pointer dependency closure"
    );
    Ok((
        delta,
        XetPublicationStats {
            xorbs_uploaded: uploaded_xorbs.len() as u64,
            shards_uploaded,
            xorb_bytes_uploaded,
            origins,
            pending_catalog_capsules,
        },
    ))
}

fn adopt_catalog_xorbs(
    catalog: &crab_metadata::capsule_protocol::PointerCatalog,
    needed: &mut HashMap<String, u64>,
    entries: &mut HashMap<MerkleHash, crab_metadata::capsule_protocol::XorbCatalogEntry>,
    placements: &mut ChunkPlacementMap,
) -> Result<()> {
    for (hash, entry) in catalog.xorbs() {
        if needed.is_empty() {
            break;
        }
        let xorb_hash = parse_merkle_hash(hash, "catalog xorb")?;
        let mut selected = false;
        for (index, chunk) in entry.chunks().iter().enumerate() {
            let Some(expected_size) = needed.remove(chunk.hash()) else {
                continue;
            };
            if u64::from(chunk.uncompressed_size()) != expected_size {
                return Err(CrabError::CorruptObject {
                    path: "capsule-protocol pointer catalog".to_owned(),
                    reason: format!(
                        "chunk {} has catalog size {}, recipe declares {expected_size}",
                        chunk.hash(),
                        chunk.uncompressed_size()
                    ),
                });
            }
            let chunk_hash = parse_merkle_hash(chunk.hash(), "catalog chunk")?;
            placements.insert(
                chunk_hash,
                ChunkPlacement {
                    chunk_hash,
                    xorb_hash,
                    chunk_index: u32::try_from(index).map_err(|_| {
                        CrabError::Internal("catalog xorb has too many chunks".to_owned())
                    })?,
                    uncompressed_size: chunk.uncompressed_size(),
                },
            );
            selected = true;
        }
        if selected {
            entries.insert(xorb_hash, entry.clone());
        }
    }
    Ok(())
}

async fn publish_built_xorb(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    caching_store: Option<&crab_cache_store::CachingStore>,
    result: XorbResult,
    placements: &mut ChunkPlacementMap,
    xorb_entries: &mut HashMap<MerkleHash, crab_metadata::capsule_protocol::XorbCatalogEntry>,
    uploaded_xorbs: &mut HashSet<MerkleHash>,
    origins: &mut HashMap<MerkleHash, crab_metadata::receipts::OriginReceipt>,
) -> Result<u64> {
    let encoded_size = result.bytes.len() as u64;
    let body_digest = blake3::hash(&result.bytes).to_hex().to_string();
    let entry = catalog_xorb_entry(result.bytes.len() as u64, body_digest, &result.placements)?;
    let (entry, xorb_placements, created, origin) = publish_xorb_candidate(
        layout,
        caching_store,
        result.hash,
        result.bytes,
        entry,
        result.placements,
    )
    .await?;
    if let Some(origin) = origin {
        origins.insert(result.hash, origin);
    }
    if created {
        uploaded_xorbs.insert(result.hash);
    }
    for placement in xorb_placements {
        placements.entry(placement.chunk_hash).or_insert(placement);
    }
    xorb_entries.insert(result.hash, entry);
    Ok(if created { encoded_size } else { 0 })
}

async fn publish_xorb_candidate(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    caching_store: Option<&crab_cache_store::CachingStore>,
    xorb_hash: MerkleHash,
    bytes: Bytes,
    local_entry: crab_metadata::capsule_protocol::XorbCatalogEntry,
    local_placements: Vec<ChunkPlacement>,
) -> Result<(
    crab_metadata::capsule_protocol::XorbCatalogEntry,
    Vec<ChunkPlacement>,
    bool,
    Option<crab_metadata::receipts::OriginReceipt>,
)> {
    let path = layout.xorb_path(&xorb_hash);
    let staged = layout.store().staging_write_prefix().is_some();
    let expected_refs = local_placements
        .iter()
        .map(|placement| {
            (
                placement.chunk_hash,
                XorbRef {
                    xorb_hash,
                    chunk_index: placement.chunk_index,
                    uncompressed_size: placement.uncompressed_size,
                },
            )
        })
        .collect::<HashMap<_, _>>();
    let cache_has_candidate = match caching_store {
        Some(cache) => {
            cache
                .local_cache()
                .contains_verified(&crab_cache::CacheKey::Xorb(xorb_hash))
                .await
                || cache_service_has_candidate_xorb(
                    cache,
                    layout.repo_prefix(),
                    xorb_hash,
                    &local_placements,
                )
                .await
        }
        None => false,
    };
    if cache_has_candidate || staged {
        match layout
            .store()
            .get_with_etag_bounded(&path, MAX_XORB_SIZE as u64)
            .await
        {
            Ok((existing, identity)) => {
                let verified = verify_external_xorb(
                    &path,
                    xorb_hash,
                    &expected_refs,
                    existing,
                    identity,
                )?
                .ok_or_else(|| CrabError::CorruptObject {
                    path: path.to_string(),
                    reason: format!(
                        "existing xorb {} does not authenticate as the requested logical content",
                        xorb_hash.hex()
                    ),
                })?;
                return Ok((verified.1, verified.2, false, Some(verified.3)));
            }
            Err(crab_storage::StorageError::NotFound { .. }) => {}
            Err(error) => return Err(error.into()),
        }
    }
    if staged {
        // Protected clients may only write their session prefix. Reuse the
        // canonical encoding above when present; otherwise record verified
        // staged bytes for service-owned promotion before ref publication.
        let created = layout.store().put_if_absent_verified(&path, bytes).await?;
        return Ok((local_entry, local_placements, created, None));
    }
    let cache_bytes = caching_store.map(|_| bytes.clone());
    // Local builder/prepared verification already authenticated these bytes.
    // Carry the payload digest with the exact immutable PUT/readback identity.
    let payload_digest = XorbParser::parse(bytes.clone())?.payload_digest();
    match layout
        .store()
        .create_or_read_immutable(&path, bytes, MAX_XORB_SIZE as u64)
        .await?
    {
        crab_storage::ImmutableCreateOutcome::Created(identity) => {
            if let (Some(cache), Some(bytes)) = (caching_store, cache_bytes) {
                warm_published_cache_object(
                    cache,
                    &path,
                    crab_cache::CacheKey::Xorb(xorb_hash),
                    bytes,
                )
                .await;
            }
            let origin = crab_metadata::receipts::OriginReceipt::new(
                "canonical-origin".to_owned(),
                path.to_string(),
                xorb_hash.into(),
                payload_digest,
                local_entry.encoded_size(),
                identity.e_tag,
                identity.version,
            );
            Ok((local_entry, local_placements, true, Some(origin)))
        }
        crab_storage::ImmutableCreateOutcome::Existing {
            bytes: existing,
            identity,
        } => {
            let verified = verify_external_xorb(
                &path,
                xorb_hash,
                &expected_refs,
                existing,
                identity,
            )?
            .ok_or_else(|| CrabError::CorruptObject {
                path: path.to_string(),
                reason: format!(
                    "existing xorb {} does not authenticate as the requested logical content",
                    xorb_hash.hex()
                ),
            })?;
            Ok((verified.1, verified.2, false, Some(verified.3)))
        }
    }
}

async fn warm_published_cache_object(
    cache: &crab_cache_store::CachingStore,
    path: &object_store::path::Path,
    key: crab_cache::CacheKey,
    bytes: Bytes,
) {
    if let Err(error) = cache.local_cache().put_bytes(&key, bytes.clone()).await {
        tracing::warn!(
            path = %path,
            error = %error,
            "published immutable object could not be installed in the local cache"
        );
    }
    if let Err(error) = cache.warm_remote_only(path, bytes).await {
        tracing::warn!(
            path = %path,
            error = %error,
            "published immutable object could not be warmed in the cache service"
        );
    }
}

async fn cache_service_has_candidate_xorb(
    cache: &crab_cache_store::CachingStore,
    repo_prefix: &str,
    expected_xorb: MerkleHash,
    placements: &[ChunkPlacement],
) -> bool {
    if placements.is_empty() {
        return false;
    }
    let chunk_hashes = placements
        .iter()
        .map(|placement| <MerkleHash as Into<[u8; 32]>>::into(placement.chunk_hash))
        .collect::<Vec<_>>();
    let result = match cache.dedup_query(repo_prefix, &chunk_hashes).await {
        Ok(result) => result,
        Err(error) => {
            tracing::warn!(
                repo_prefix,
                error = %error,
                "cache service xorb lookup failed; using conditional origin publication"
            );
            return false;
        }
    };
    if !result.unknown.is_empty() || result.known.len() != placements.len() {
        return false;
    }

    let mut matches = vec![false; placements.len()];
    for known in result.known {
        let Some(expected) = placements.get(known.index) else {
            return false;
        };
        let Ok(actual_xorb) = MerkleHash::from_hex(&known.xorb_hash) else {
            return false;
        };
        if !known.cache_verified
            || actual_xorb != expected_xorb
            || known.chunk_index != expected.chunk_index
            || known.length != expected.uncompressed_size
            || matches[known.index]
        {
            return false;
        }
        matches[known.index] = true;
    }
    matches.into_iter().all(|matched| matched)
}

fn planned_xorbs_match(
    left: &crab_staging::push_plan::PlannedXorb,
    right: &crab_staging::push_plan::PlannedXorb,
) -> bool {
    left.hash == right.hash
        && left.payload_hash == right.payload_hash
        && left.bytes == right.bytes
        && left.upload == right.upload
        && left.placements.len() == right.placements.len()
        && left
            .placements
            .iter()
            .zip(&right.placements)
            .all(|(left, right)| {
                left.chunk_hash == right.chunk_hash
                    && left.xorb_hash == right.xorb_hash
                    && left.chunk_index == right.chunk_index
                    && left.uncompressed_size == right.uncompressed_size
            })
}

fn verify_external_xorb(
    path: &object_store::path::Path,
    expected_hash: MerkleHash,
    expected_refs: &HashMap<MerkleHash, XorbRef>,
    bytes: Bytes,
    identity: crab_storage::ETag,
) -> Result<
    Option<(
        MerkleHash,
        crab_metadata::capsule_protocol::XorbCatalogEntry,
        Vec<ChunkPlacement>,
        crab_metadata::receipts::OriginReceipt,
    )>,
> {
    let encoded_size = bytes.len() as u64;
    let body_digest = blake3::hash(&bytes).to_hex().to_string();
    let parser = match XorbParser::parse(bytes) {
        Ok(parser) if parser.hash() == expected_hash => parser,
        Ok(parser) => {
            tracing::warn!(
                expected = %expected_hash.hex(),
                actual = %parser.hash().hex(),
                path = %path,
                "ignored stale remote xorb authority with the wrong identity"
            );
            return Ok(None);
        }
        Err(error) => {
            tracing::warn!(
                expected = %expected_hash.hex(),
                path = %path,
                error = %error,
                "ignored corrupt remote xorb authority"
            );
            return Ok(None);
        }
    };
    if let Err(error) = parser
        .verify_payload_digest()
        .and_then(|()| parser.verify_all_chunks())
    {
        tracing::warn!(
            expected = %expected_hash.hex(),
            path = %path,
            error = %error,
            "ignored remote xorb authority that failed payload verification"
        );
        return Ok(None);
    }

    let mut xorb_placements = Vec::with_capacity(parser.num_chunks() as usize);
    for index in 0..parser.num_chunks() {
        let chunk = parser.chunk_meta(index)?;
        xorb_placements.push(ChunkPlacement {
            chunk_hash: chunk.hash,
            xorb_hash: expected_hash,
            chunk_index: index,
            uncompressed_size: chunk.uncompressed_len,
        });
    }
    for (chunk_hash, expected_ref) in expected_refs {
        let Some(actual) = xorb_placements.get(expected_ref.chunk_index as usize) else {
            tracing::warn!(
                xorb_hash = %expected_hash.hex(),
                chunk_hash = %chunk_hash.hex(),
                chunk_index = expected_ref.chunk_index,
                "ignored remote xorb authority with an out-of-range placement"
            );
            return Ok(None);
        };
        if expected_ref.xorb_hash != expected_hash
            || actual.chunk_hash != *chunk_hash
            || actual.uncompressed_size != expected_ref.uncompressed_size
        {
            tracing::warn!(
                xorb_hash = %expected_hash.hex(),
                chunk_hash = %chunk_hash.hex(),
                chunk_index = expected_ref.chunk_index,
                "ignored remote xorb authority with a mismatched placement"
            );
            return Ok(None);
        }
    }
    let entry = catalog_xorb_entry(encoded_size, body_digest, &xorb_placements)?;
    let origin = crab_metadata::receipts::OriginReceipt::new(
        "canonical-origin".to_owned(),
        path.to_string(),
        expected_hash.into(),
        parser.payload_digest(),
        encoded_size,
        identity.e_tag,
        identity.version,
    );
    Ok(Some((expected_hash, entry, xorb_placements, origin)))
}

fn verify_prepared_xorb(
    path: &Path,
    expected_hash: MerkleHash,
    planned: &crab_staging::push_plan::PlannedXorb,
    bytes: Bytes,
) -> Result<(
    crab_metadata::capsule_protocol::XorbCatalogEntry,
    Vec<ChunkPlacement>,
)> {
    if bytes.len() as u64 != planned.bytes {
        return Err(CrabError::StagingCorrupt(format!(
            "prepared xorb {} at {} has {} bytes, plan declares {}",
            expected_hash.hex(),
            path.display(),
            bytes.len(),
            planned.bytes
        )));
    }
    let body_digest = blake3::hash(&bytes).to_hex().to_string();
    if body_digest != planned.payload_hash {
        return Err(CrabError::StagingCorrupt(format!(
            "prepared xorb {} body digest does not match its plan",
            expected_hash.hex()
        )));
    }
    let parser = XorbParser::parse(bytes)?;
    if parser.hash() != expected_hash {
        return Err(CrabError::StagingCorrupt(format!(
            "prepared xorb {} parses as {}",
            expected_hash.hex(),
            parser.hash().hex()
        )));
    }
    parser.verify_payload_digest()?;
    parser.verify_all_chunks()?;
    let mut placements = Vec::with_capacity(parser.num_chunks() as usize);
    for index in 0..parser.num_chunks() {
        let chunk = parser.chunk_meta(index)?;
        placements.push(ChunkPlacement {
            chunk_hash: chunk.hash,
            xorb_hash: expected_hash,
            chunk_index: index,
            uncompressed_size: chunk.uncompressed_len,
        });
    }
    let planned_placements = planned
        .placements
        .iter()
        .map(crab_staging::push_plan::PlannedPlacement::to_placement)
        .collect::<crab_staging::Result<Vec<_>>>()?;
    if planned_placements.len() != placements.len()
        || planned_placements
            .iter()
            .zip(&placements)
            .any(|(left, right)| {
                left.chunk_hash != right.chunk_hash
                    || left.xorb_hash != right.xorb_hash
                    || left.chunk_index != right.chunk_index
                    || left.uncompressed_size != right.uncompressed_size
            })
    {
        return Err(CrabError::StagingCorrupt(format!(
            "prepared xorb {} placements do not match its body",
            expected_hash.hex()
        )));
    }
    Ok((
        catalog_xorb_entry(planned.bytes, body_digest, &placements)?,
        placements,
    ))
}

fn catalog_xorb_entry(
    encoded_size: u64,
    body_digest: String,
    placements: &[ChunkPlacement],
) -> Result<crab_metadata::capsule_protocol::XorbCatalogEntry> {
    let mut ordered = placements.iter().collect::<Vec<_>>();
    ordered.sort_by_key(|placement| placement.chunk_index);
    for (index, placement) in ordered.iter().enumerate() {
        if placement.chunk_index
            != u32::try_from(index).map_err(|_| {
                CrabError::Internal("xorb placement index cannot be represented".to_owned())
            })?
        {
            return Err(CrabError::StagingCorrupt(format!(
                "xorb {} placements are not dense",
                placement.xorb_hash.hex()
            )));
        }
    }
    Ok(crab_metadata::capsule_protocol::XorbCatalogEntry::new(
        encoded_size,
        body_digest,
        ordered
            .into_iter()
            .map(|placement| {
                crab_metadata::capsule_protocol::XorbChunkEntry::new(
                    placement.chunk_hash.hex(),
                    placement.uncompressed_size,
                )
            })
            .collect(),
    ))
}

fn placements_for_catalog_xorb(
    xorb_hash: MerkleHash,
    entry: &crab_metadata::capsule_protocol::XorbCatalogEntry,
) -> Result<Vec<ChunkPlacement>> {
    #[cfg(test)]
    tests::EXPANDED_CATALOG_CHUNKS.with(|count| count.set(count.get() + entry.chunks().len()));
    entry
        .chunks()
        .iter()
        .enumerate()
        .map(|(index, chunk)| {
            Ok(ChunkPlacement {
                chunk_hash: parse_merkle_hash(chunk.hash(), "catalog chunk")?,
                xorb_hash,
                chunk_index: u32::try_from(index).map_err(|_| {
                    CrabError::Internal("catalog xorb has too many chunks".to_owned())
                })?,
                uncompressed_size: chunk.uncompressed_size(),
            })
        })
        .collect()
}

fn parse_merkle_hash(value: &str, label: &str) -> Result<MerkleHash> {
    MerkleHash::from_hex(value).map_err(|error| CrabError::CorruptObject {
        path: "capsule-protocol pointer catalog".to_owned(),
        reason: format!("invalid {label} hash {value}: {error}"),
    })
}

#[cfg(test)]
#[path = "xet_publication_tests.rs"]
mod tests;
