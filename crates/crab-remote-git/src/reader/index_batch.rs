use super::*;
use crate::runtime::{PackIndexBatchFlightKey, PackIndexCacheKey, PackIndexes};

const MAX_INDEXES_PER_WINDOW: usize = 256;

/// Packs whose resident indexes a lookup searches before a checkpoint's pages.
const LARGEST_PACKS: usize = 32;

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

/// Locations of one batch of objects, filled index by index.
pub(super) struct BatchLookup {
    sorted: Vec<(gix_hash::ObjectId, usize)>,
    lookups: Vec<GitObjectLookup>,
    remaining: usize,
}

impl BatchLookup {
    pub(super) fn new(requested: &[[u8; 20]]) -> Result<Self> {
        let mut sorted = Vec::new();
        sorted
            .try_reserve_exact(requested.len())
            .map_err(|source| Error::Allocation {
                requested: requested
                    .len()
                    .saturating_mul(std::mem::size_of::<(gix_hash::ObjectId, usize)>()),
                source,
            })?;
        sorted.extend(
            requested
                .iter()
                .enumerate()
                .map(|(position, oid)| (gix_hash::ObjectId::from(*oid), position)),
        );
        sorted.sort_unstable();
        Ok(Self {
            sorted,
            lookups: vec![GitObjectLookup::Miss; requested.len()],
            remaining: requested.len(),
        })
    }

    /// Whether every object has a location that needs no other pack.
    pub(super) fn is_complete(&self) -> bool {
        self.remaining == 0
    }

    pub(super) fn into_lookups(self) -> Vec<GitObjectLookup> {
        self.lookups
    }

    /// Take the locations that this index has for objects still open.
    ///
    /// The outcome does not depend on the order of the indexes, except for which
    /// of several self-contained copies it names.
    pub(super) fn visit(
        &mut self,
        pack_id: MerkleHash,
        index: &PackIndex,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        let Self {
            sorted,
            lookups,
            remaining,
        } = self;
        // A large index after small frontier members should probe only
        // unresolved requests. Compact lazily so small members do not each
        // rescan the complete batch just to discard resolved positions.
        if *remaining < sorted.len() && index.object_ids.len() >= *remaining {
            sorted.retain(|(_, position)| !is_self_contained(&lookups[*position]));
        }
        visit_index_matches(
            sorted,
            &index.object_ids,
            cancellation,
            |position, index_position| {
                if is_self_contained(&lookups[position]) {
                    return Ok(());
                }
                let object_id = index.object_ids[index_position];
                let location = index.location_at(index_position)?;
                let delta_base_oid = index
                    .external_delta_base(&object_id)
                    .map(|base| base.as_bytes().try_into())
                    .transpose()
                    .map_err(|_| Error::UnsupportedObjectFormat)?;
                let candidate = GitObjectLocator {
                    // Pack indexes provide a complete immutable location but
                    // not the catalog's dense ordinal. Batch object reads use
                    // only the location; catalog APIs continue to use the
                    // authoritative locator session.
                    ordinal: 0,
                    pack_id,
                    location,
                    metadata: crab_metadata::git_object_locator::GitObjectMetadata {
                        delta_base_oid,
                        ..Default::default()
                    },
                };
                let replace = match lookups[position] {
                    GitObjectLookup::Miss => true,
                    GitObjectLookup::Hit(existing) => {
                        delta_base_oid.is_none()
                            || (existing.metadata.delta_base_oid.is_some()
                                && pack_id < existing.pack_id)
                    }
                    GitObjectLookup::Corrupt => false,
                };
                if replace {
                    if delta_base_oid.is_none() {
                        *remaining = remaining.saturating_sub(1);
                    }
                    lookups[position] = GitObjectLookup::Hit(candidate);
                }
                Ok(())
            },
        )
    }
}

fn is_self_contained(lookup: &GitObjectLookup) -> bool {
    matches!(lookup, GitObjectLookup::Hit(locator) if locator.metadata.delta_base_oid.is_none())
}

/// Positions and IDs of the objects that still lack a location.
pub(super) fn misses(
    lookups: &[GitObjectLookup],
    requested: &[[u8; 20]],
) -> (Vec<usize>, Vec<[u8; 20]>) {
    let lookups = lookups.iter().zip(requested).enumerate();
    lookups
        .filter(|(_, (lookup, _))| matches!(lookup, GitObjectLookup::Miss))
        .map(|(position, (_, oid))| (position, *oid))
        .unzip()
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
    /// Locate missing objects in the largest packs whose indexes are in memory.
    ///
    /// Reads nothing. An entry whose delta base is in another pack stays open,
    /// because only the checkpoint names copies that never need each other.
    pub(super) async fn fill_from_resident_indexes(
        &self,
        lookups: &mut [GitObjectLookup],
        requested: &[[u8; 20]],
        cancellation: &CancellationToken,
    ) -> Result<()> {
        let (positions, missing) = misses(lookups, requested);
        let mut found = BatchLookup::new(&missing)?;
        for pack in self.largest_packs() {
            if found.is_complete() {
                break;
            }
            let key = PackIndexCacheKey::new(&self.identity, pack.pack_id);
            let maximum = self.limits.max_pack_index_bytes;
            if let Some(index) = self.runtime.resident_pack_index(&key, maximum) {
                found.visit(pack.pack_id, &index, cancellation)?;
            }
        }
        for (position, lookup) in positions.into_iter().zip(found.into_lookups()) {
            if is_self_contained(&lookup) {
                lookups[position] = lookup;
            }
        }
        Ok(())
    }

    fn largest_packs(&self) -> &[GitPackInventoryEntry] {
        self.largest_packs.get_or_init(|| {
            let packs = self.inventory.unlisted().values().copied();
            let mut packs = packs.collect::<Vec<_>>();
            packs.sort_unstable_by_key(|pack| std::cmp::Reverse(pack.object_count));
            packs.truncate(LARGEST_PACKS);
            packs
        })
    }

    /// Join the reads of indexes that lie next to each other in one object.
    pub(super) fn plan_pack_index_reads(
        &self,
        packs: Vec<GitPackInventoryEntry>,
        cancellation: &CancellationToken,
    ) -> Result<Vec<PackIndexRead>> {
        let mut reads = Vec::new();
        let mut by_source = std::collections::BTreeMap::<ObjectPath, Vec<_>>::new();
        for pack in packs {
            check_cancelled(cancellation)?;
            let pack_id = pack.pack_id;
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
            let member = (pack, lazy.index.clone(), lazy.source_size);
            by_source.entry(path.clone()).or_default().push(member);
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
                    let size = window.range.end.saturating_sub(window.range.start);
                    let indexes = runtime
                        .run_sized(size, &cancellation, move || {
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
