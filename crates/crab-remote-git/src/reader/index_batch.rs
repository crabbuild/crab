use super::*;
use crate::runtime::{PackIndexBatchFlightKey, PackIndexCacheKey, PackIndexes};

const MAX_INDEXES_PER_WINDOW: usize = 256;

// Inputs are sorted by object ID; requested positions retain caller order and
// duplicates. Index positions refer only to the already verified index.
pub(super) fn visit_index_matches<T: Ord>(
    requested: &[(T, usize)],
    indexed: &[T],
    cancellation: &CancellationToken,
    mut visit: impl FnMut(usize, usize) -> Result<()>,
) -> Result<()> {
    check_cancelled(cancellation)?;
    // Small frontier members must not each scan the full response OID set;
    // conversely, a point read must not scan a large stable pack's index.
    if requested.len() <= indexed.len() {
        for (oid, position) in requested {
            check_cancelled(cancellation)?;
            if let Ok(index_position) = indexed.binary_search(oid) {
                visit(*position, index_position)?;
            }
        }
    } else {
        for (index_position, oid) in indexed.iter().enumerate() {
            check_cancelled(cancellation)?;
            let start = requested.partition_point(|(requested, _)| requested < oid);
            for (_, position) in requested[start..]
                .iter()
                .take_while(|(requested, _)| requested == oid)
            {
                check_cancelled(cancellation)?;
                visit(*position, index_position)?;
            }
        }
    }
    Ok(())
}

pub(super) enum PackIndexRead {
    Individual(MerkleHash),
    Window(IndexWindow),
}

pub(super) struct IndexWindow {
    path: ObjectPath,
    source_size: Option<u64>,
    range: std::ops::Range<u64>,
    extra_bytes: u64,
    members: Vec<(GitPackInventoryEntry, RemoteGitSidecarRange)>,
}

impl RemoteGitReader {
    pub(super) async fn plan_pack_index_reads(
        &self,
        inventory: &HashMap<MerkleHash, GitPackInventoryEntry>,
        cancellation: &CancellationToken,
    ) -> Result<Vec<PackIndexRead>> {
        let mut reads = Vec::new();
        let mut by_source = std::collections::BTreeMap::<ObjectPath, Vec<_>>::new();
        let mut pack_ids = inventory.keys().copied().collect::<Vec<_>>();
        pack_ids.sort_unstable();
        for pack_id in pack_ids {
            check_cancelled(cancellation)?;
            let key = PackIndexCacheKey::new(&self.identity, pack_id);
            if self
                .runtime
                .cached_pack_index(&key, self.limits.max_pack_index_bytes)
                .await
                .is_some()
            {
                reads.push(PackIndexRead::Individual(pack_id));
                continue;
            }
            let Some(source) = self.pack_source(&pack_id) else {
                reads.push(PackIndexRead::Individual(pack_id));
                continue;
            };
            let (Some(path), Some(lazy)) = (&source.path, &source.lazy_index) else {
                reads.push(PackIndexRead::Individual(pack_id));
                continue;
            };
            check_limit(
                "pack index bytes",
                lazy.index.length,
                self.limits.max_pack_index_bytes,
            )?;
            by_source.entry(path.clone()).or_default().push((
                inventory[&pack_id],
                lazy.index.clone(),
                lazy.source_size,
            ));
        }
        for (path, mut members) in by_source {
            members.sort_unstable_by_key(|(entry, index, _)| (index.offset, entry.pack_id));
            let mut current: Option<IndexWindow> = None;
            for (entry, index, source_size) in members {
                let start = index.offset;
                let end = start.checked_add(index.length).ok_or(Error::Corrupt {
                    stage: CorruptionStage::PackIndex,
                })?;
                let can_extend = current.as_ref().is_some_and(|window| {
                    start
                        <= window
                            .range
                            .end
                            .saturating_add(MAX_COALESCED_SOURCE_GAP_BYTES)
                        && window.range.end.max(end).saturating_sub(window.range.start)
                            <= MAX_COALESCED_SOURCE_RANGE_BYTES
                        && window
                            .extra_bytes
                            .saturating_add(start.saturating_sub(window.range.end))
                            <= MAX_COALESCED_SOURCE_EXTRA_BYTES
                        && window.members.len() < MAX_INDEXES_PER_WINDOW
                });
                if let Some(window) = current.as_mut().filter(|_| can_extend) {
                    window.extra_bytes = window
                        .extra_bytes
                        .saturating_add(start.saturating_sub(window.range.end));
                    window.range.end = window.range.end.max(end);
                    // Exact CDN Content-Range needs one agreed total for the object.
                    window.source_size = window.source_size.filter(|size| *size == source_size);
                    window.members.push((entry, index));
                } else {
                    if let Some(window) = current.take() {
                        reads.push(PackIndexRead::Window(window));
                    }
                    current = Some(IndexWindow {
                        path: path.clone(),
                        source_size: Some(source_size),
                        range: start..end,
                        extra_bytes: 0,
                        members: vec![(entry, index)],
                    });
                }
            }
            if let Some(window) = current {
                reads.push(PackIndexRead::Window(window));
            }
        }
        Ok(reads)
    }

    pub(super) async fn load_pack_index_read(
        &self,
        read: PackIndexRead,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<PackIndexes> {
        let window = match read {
            PackIndexRead::Individual(pack_id) => {
                let index = self.load_pack_index(pack_id, budget, cancellation).await?;
                return Ok(vec![(pack_id, index)]);
            }
            PackIndexRead::Window(window) if window.members.len() == 1 => {
                let pack_id = window.members[0].0.pack_id;
                let index = self.load_pack_index(pack_id, budget, cancellation).await?;
                return Ok(vec![(pack_id, index)]);
            }
            PackIndexRead::Window(window) => window,
        };
        // The flight binds both the immutable location and all member proofs;
        // another snapshot cannot reuse a producer for different descriptors.
        let mut digest = blake3::Hasher::new();
        digest.update(&(window.path.as_ref().len() as u64).to_le_bytes());
        digest.update(window.path.as_ref().as_bytes());
        digest.update(&window.source_size.unwrap_or(0).to_le_bytes());
        for (entry, range) in &window.members {
            digest.update(entry.pack_id.hex().as_bytes());
            digest.update(&entry.object_count.to_le_bytes());
            digest.update(&entry.pack_size.to_le_bytes());
            digest.update(&range.offset.to_le_bytes());
            digest.update(&range.length.to_le_bytes());
            digest.update(range.blake3.as_bytes());
        }
        let key = PackIndexBatchFlightKey::new(
            &self.identity,
            *digest.finalize().as_bytes(),
            self.limits.max_pack_index_bytes,
        );
        let runtime = self.runtime.clone();
        let store = self.store.clone();
        let identity = self.identity.clone();
        let maximum = self.limits.max_pack_index_bytes;
        self.runtime
            .load_pack_indexes_singleflight(
                key,
                cancellation,
                budget,
                move |cancellation, budget| async move {
                    check_cancelled(&cancellation)?;
                    let mut cached = Vec::with_capacity(window.members.len());
                    for (entry, _) in &window.members {
                        let key = PackIndexCacheKey::new(&identity, entry.pack_id);
                        if let Some(index) = runtime.cached_pack_index(&key, maximum).await {
                            cached.push((entry.pack_id, index));
                        }
                    }
                    if cached.len() == window.members.len() {
                        return Ok(cached);
                    }
                    drop(cached);
                    let window = Arc::new(window);
                    let committed = window.clone();
                    let verified = read_index_window_from_store(
                        &store,
                        &runtime,
                        &window.path,
                        window.source_size,
                        window.range.clone(),
                        budget,
                        &cancellation,
                        move |bytes, cancel| {
                            committed
                                .members
                                .iter()
                                .map(|(_, range)| {
                                    verified_lazy_sidecar(
                                        &bytes,
                                        committed.range.start,
                                        range,
                                        cancel,
                                    )
                                })
                                .collect::<Result<Vec<_>>>()
                        },
                    )
                    .await?;
                    let mut reservations = Vec::with_capacity(window.members.len());
                    for (entry, _) in &window.members {
                        reservations.push(
                            runtime
                                .reserve_bytes(pack_index_allocation(*entry, None)?)
                                .await?,
                        );
                    }
                    let token = cancellation.clone();
                    let indexes = runtime
                        .run_cpu(&cancellation, move || {
                            window
                                .members
                                .iter()
                                .zip(verified)
                                .zip(reservations)
                                .map(|(((entry, _), index), memory)| {
                                    check_cancelled(&token)?;
                                    let parsed = parse_pack_index(
                                        entry.pack_id,
                                        *entry,
                                        index,
                                        None,
                                        &token,
                                        memory,
                                    )?;
                                    Ok((entry.pack_id, Arc::new(parsed)))
                                })
                                .collect::<Result<PackIndexes>>()
                        })
                        .await?;
                    Ok(indexes)
                },
            )
            .await
    }
}

#[cfg(test)]
#[path = "index_batch_tests.rs"]
mod tests;
