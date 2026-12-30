//! Authenticated bounded point and set reads with two-way ordinal identity checks.
use super::*;
use crate::pages::{PageCache, PageWork};
use crab_storage::Store;
use object_store::path::Path;
use std::collections::HashSet;

/// Stored bytes of a row that binds an object to its position, either way.
pub(crate) const OID_ROW: usize = 28;

/// The same of a chunk in the pool.
const CHUNK_ROW: usize = 8 + VISIBILITY_CHUNK_BYTES;

/// Whether to read a whole tree of `total` rows for `count` of them.
///
/// Hashes scatter, so each row that is looked up alone costs about one page. One pass
/// takes a few large reads, and no more time once there are as many pages as that.
pub(crate) fn reads_whole_tree(count: usize, total: usize, row_bytes: usize) -> bool {
    count.saturating_mul(56 * 1024) > total.saturating_mul(row_bytes)
}

pub(crate) struct Reader<'a> {
    store: &'a Store,
    path: &'a Path,
    cache: &'a PageCache,
    source: std::ops::Range<u64>,
    descriptor: &'a Descriptor,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(
        store: &'a Store,
        path: &'a Path,
        cache: &'a PageCache,
        offset: u64,
        body_bytes: u64,
        descriptor: &'a Descriptor,
    ) -> Result<Self> {
        descriptor.validate(body_bytes)?;
        let end = offset
            .checked_add(body_bytes)
            .ok_or_else(|| corrupt("shared visibility region overflows"))?;
        Ok(Self {
            store,
            path,
            cache,
            source: offset..end,
            descriptor,
        })
    }

    async fn rows(
        &self,
        root: Option<&PageRef>,
        kind: Kind,
        keys: &[Vec<u8>],
        work: &mut PageWork,
    ) -> Result<Vec<Option<Vec<u8>>>> {
        match root {
            Some(root) => {
                self.cache
                    .lookup(
                        self.store,
                        self.path,
                        0,
                        self.source.clone(),
                        root,
                        kind,
                        keys,
                        work,
                    )
                    .await
            }
            None => Ok(vec![None; keys.len()]),
        }
    }

    async fn visit(
        &self,
        roots: &[&PageRef],
        kind: Kind,
        work: &mut PageWork,
        visit: impl FnMut(usize, &[u8], &[u8]) -> Result<()>,
    ) -> Result<()> {
        let (cache, source) = (self.cache, self.source.clone());
        cache
            .visit(self.store, self.path, 0, source, roots, kind, work, visit)
            .await
    }

    pub(crate) async fn positions(
        &self,
        oids: &[[u8; 20]],
        work: &mut PageWork,
    ) -> Result<Vec<Option<u32>>> {
        let keys = oids.iter().map(|oid| oid.to_vec()).collect::<Vec<_>>();
        let rows = self
            .rows(
                self.descriptor.dictionary.as_ref(),
                Kind::VisibilityDictionary,
                &keys,
                work,
            )
            .await?;
        let positions = rows
            .into_iter()
            .map(|value| {
                value
                    .map(|value| {
                        let position = ordinal(&value)?;
                        if position as usize >= self.descriptor.object_count() {
                            return Err(corrupt("forward visibility ordinal exceeds dictionary"));
                        }
                        Ok(position)
                    })
                    .transpose()
            })
            .collect::<Result<Vec<_>>>()?;
        let keys = positions
            .iter()
            .flatten()
            .map(|position| position.to_be_bytes().to_vec())
            .collect::<Vec<_>>();
        let reverse = self
            .rows(
                self.descriptor.ordinals.as_ref(),
                Kind::VisibilityOrdinals,
                &keys,
                work,
            )
            .await?;
        for ((oid, _), value) in oids
            .iter()
            .zip(&positions)
            .filter(|(_, position)| position.is_some())
            .zip(reverse)
        {
            if value.as_deref() != Some(oid.as_slice()) {
                return Err(corrupt("visibility ordinal does not bind its exact OID"));
            }
        }
        Ok(positions)
    }

    async fn oids(&self, positions: &[u32], work: &mut PageWork) -> Result<Vec<[u8; 20]>> {
        let keys = positions
            .iter()
            .map(|position| position.to_be_bytes().to_vec())
            .collect::<Vec<_>>();
        let rows = self
            .rows(
                self.descriptor.ordinals.as_ref(),
                Kind::VisibilityOrdinals,
                &keys,
                work,
            )
            .await?;
        let oids = rows
            .into_iter()
            .map(|value| {
                value
                    .ok_or_else(|| corrupt("required reverse visibility ordinal is absent"))?
                    .try_into()
                    .map_err(|_| corrupt("reverse visibility OID has wrong length"))
            })
            .collect::<Result<Vec<[u8; 20]>>>()?;
        let keys = oids.iter().map(|oid| oid.to_vec()).collect::<Vec<_>>();
        let rows = self
            .rows(
                self.descriptor.dictionary.as_ref(),
                Kind::VisibilityDictionary,
                &keys,
                work,
            )
            .await?;
        for (position, value) in positions.iter().zip(rows) {
            if value.as_deref() != Some(position.to_be_bytes().as_slice()) {
                return Err(corrupt(
                    "reverse visibility OID does not bind its exact ordinal",
                ));
            }
        }
        Ok(oids)
    }

    /// Take the OIDs at many ascending `positions` from one pass over each tree.
    async fn many_oids(&self, positions: &[u32], work: &mut PageWork) -> Result<Vec<[u8; 20]>> {
        let mut forward = Vec::with_capacity(positions.len());
        let mut reverse = Vec::with_capacity(positions.len());
        let mut shared_work = work.clone();
        let dictionary = self.descriptor.dictionary.iter().collect::<Vec<_>>();
        let ordinals = self.descriptor.ordinals.iter().collect::<Vec<_>>();
        futures_util::future::try_join(
            self.visit(
                &dictionary,
                Kind::VisibilityDictionary,
                work,
                |_, oid, position| take(positions, &mut forward, position, oid),
            ),
            self.visit(
                &ordinals,
                Kind::VisibilityOrdinals,
                &mut shared_work,
                |_, position, oid| take(positions, &mut reverse, position, oid),
            ),
        )
        .await?;
        if reverse.len() != positions.len() || forward != reverse {
            return Err(corrupt(
                "reverse visibility OID does not bind its exact ordinal",
            ));
        }
        Ok(reverse)
    }

    async fn pool(
        &self,
        ids: BTreeSet<u32>,
        work: &mut PageWork,
    ) -> Result<BTreeMap<u32, [u8; VISIBILITY_CHUNK_BYTES]>> {
        let keys = ids
            .iter()
            .map(|id| id.to_be_bytes().to_vec())
            .collect::<Vec<_>>();
        let rows = self
            .rows(
                self.descriptor.chunks.as_ref(),
                Kind::VisibilityChunkPool,
                &keys,
                work,
            )
            .await?;
        ids.into_iter()
            .zip(rows)
            .map(|(id, value)| {
                Ok((
                    id,
                    value
                        .ok_or_else(|| corrupt("required visibility chunk is absent"))?
                        .try_into()
                        .map_err(|_| corrupt("visibility chunk has wrong width"))?,
                ))
            })
            .collect()
    }

    pub(crate) async fn lookup(
        &self,
        root: Option<&SetRoot>,
        oids: &[[u8; 20]],
        work: &mut PageWork,
    ) -> Result<Vec<bool>> {
        let Some(root) = root else {
            return Ok(vec![false; oids.len()]);
        };
        root.validate(self.descriptor, self.source.end - self.source.start)?;
        let positions = self.positions(oids, work).await?;
        match root.encoding {
            Encoding::Sparse => {
                let keys = positions
                    .iter()
                    .flatten()
                    .map(|position| position.to_be_bytes().to_vec())
                    .collect::<Vec<_>>();
                let values = self
                    .rows(Some(&root.root), Kind::VisibilitySparseSet, &keys, work)
                    .await?;
                let mut values = values.into_iter();
                positions
                    .into_iter()
                    .map(|position| match position {
                        None => Ok(false),
                        Some(_) => match values.next().expect("one sparse result per ordinal") {
                            None => Ok(false),
                            Some(value) if value.is_empty() => Ok(true),
                            _ => Err(corrupt("sparse visibility row has payload")),
                        },
                    })
                    .collect()
            }
            Encoding::Bitmap => {
                // Deduplicate table and pool keys before reading large values. Repeated
                // wants must not expand a shared1KiB table once per requested OID.
                let blocks = positions
                    .iter()
                    .flatten()
                    .map(|position| *position as usize / CHUNK_BITS / TABLE_SLOTS)
                    .collect::<BTreeSet<_>>();
                let keys = blocks
                    .iter()
                    .map(|block| (*block as u32).to_be_bytes().to_vec())
                    .collect::<Vec<_>>();
                let values = self
                    .rows(Some(&root.root), Kind::VisibilitySetChunks, &keys, work)
                    .await?;
                let tables = blocks
                    .into_iter()
                    .zip(values)
                    .map(|(block, value)| {
                        Ok((
                            block,
                            table_ids(
                                self.descriptor,
                                block,
                                &value.ok_or_else(|| {
                                    corrupt("required visibility chunk block is absent")
                                })?,
                            )?,
                        ))
                    })
                    .collect::<Result<BTreeMap<_, _>>>()?;
                let ids = positions
                    .iter()
                    .flatten()
                    .map(|position| {
                        let chunk = *position as usize / CHUNK_BITS;
                        tables[&(chunk / TABLE_SLOTS)][chunk % TABLE_SLOTS]
                    })
                    .collect();
                let pool = self.pool(ids, work).await?;
                positions
                    .into_iter()
                    .map(|position| {
                        let Some(position) = position else {
                            return Ok(false);
                        };
                        let position = position as usize;
                        let chunk_index = position / CHUNK_BITS;
                        let chunk =
                            &pool[&tables[&(chunk_index / TABLE_SLOTS)][chunk_index % TABLE_SLOTS]];
                        validate_chunk(self.descriptor, chunk_index, chunk)?;
                        Ok(chunk[position % CHUNK_BITS / 8] & (1 << (position % 8)) != 0)
                    })
                    .collect()
            }
        }
    }

    /// List what any of some sets holds, in ascending order. Each one comes with objects
    /// that do not count as its own.
    pub(crate) async fn objects<'s>(
        &self,
        sets: impl IntoIterator<Item = (&'s SetRoot, HashSet<[u8; 20]>)>,
        work: &mut PageWork,
    ) -> Result<Vec<[u8; 20]>> {
        let slots = vec![true; self.descriptor.slots()];
        let union = self.union(sets, &slots, work).await?;
        let mut positions = Vec::new();
        for (index, byte) in union.as_flattened().iter().enumerate() {
            let mut bits = *byte;
            while bits != 0 {
                positions.push((index * 8 + bits.trailing_zeros() as usize) as u32);
                bits &= bits - 1;
            }
        }
        if reads_whole_tree(positions.len(), self.descriptor.object_count(), OID_ROW) {
            return self.many_oids(&positions, work).await;
        }
        self.oids(&positions, work).await
    }

    /// Tell which of the objects at `positions` any of some sets holds, in the same order.
    /// Each set comes with objects that do not count as its own.
    pub(crate) async fn contains_in_any<'s>(
        &self,
        sets: impl IntoIterator<Item = (&'s SetRoot, HashSet<[u8; 20]>)>,
        positions: &[u32],
        work: &mut PageWork,
    ) -> Result<Vec<bool>> {
        let mut slots = vec![false; self.descriptor.slots()];
        for position in positions {
            let slot = slots.get_mut(place(*position).0);
            *slot.ok_or_else(|| corrupt("visibility ordinal exceeds dictionary"))? = true;
        }
        let union = self.union(sets, &slots, work).await?;
        let is_held = |position: &u32| {
            let (chunk, bit) = place(*position);
            union[chunk][bit / 8] & (1 << (bit % 8)) != 0
        };
        Ok(positions.iter().map(is_held).collect())
    }

    /// Read what some sets hold together, as one chunk for each slot of the dictionary.
    /// Each set comes with objects that do not count as its own.
    ///
    /// Only the chunks at the true `slots` are sure to be complete.
    async fn union<'s>(
        &self,
        sets: impl IntoIterator<Item = (&'s SetRoot, HashSet<[u8; 20]>)>,
        slots: &[bool],
        work: &mut PageWork,
    ) -> Result<Vec<[u8; VISIBILITY_CHUNK_BYTES]>> {
        let mut sets = sets.into_iter().collect::<Vec<_>>();
        for (set, _) in &sets {
            set.validate(self.descriptor, self.source.end - self.source.start)?;
        }
        // Trees that lie side by side share reads. Of equal sets, one counts for all if
        // nothing is taken from it.
        sets.sort_by_key(|(set, without)| (set.root.offset, without.len()));
        sets.dedup_by(|next, kept| next.0 == kept.0 && kept.1.is_empty());
        let without = sets.iter().flat_map(|(_, without)| without.iter().copied());
        let without = self.positions(&without.collect::<Vec<_>>(), work).await?;
        let mut without = without.into_iter();
        let sets = sets.into_iter().map(|(set, objects)| Listed {
            set,
            without: without.by_ref().take(objects.len()).flatten().collect(),
        });
        let (sparse, bitmaps) = sets.partition(|listed| listed.set.encoding == Encoding::Sparse);
        let mut union = vec![[0; VISIBILITY_CHUNK_BYTES]; self.descriptor.slots()];
        self.add_sparse(sparse, &mut union, work).await?;
        self.add_bitmaps(bitmaps, slots, &mut union, work).await?;
        Ok(union)
    }

    async fn add_sparse(
        &self,
        sets: Vec<Listed<'_>>,
        union: &mut [[u8; VISIBILITY_CHUNK_BYTES]],
        work: &mut PageWork,
    ) -> Result<()> {
        let roots = sets.iter().map(|listed| &listed.set.root);
        let roots = roots.collect::<Vec<_>>();
        self.visit(
            &roots,
            Kind::VisibilitySparseSet,
            work,
            |set, key, value| {
                let position = ordinal(key)?;
                if !value.is_empty() || position as usize >= self.descriptor.object_count() {
                    return Err(corrupt("sparse visibility row is invalid"));
                }
                if !sets[set].without.contains(&position) {
                    let (chunk, bit) = place(position);
                    union[chunk][bit / 8] |= 1 << (bit % 8);
                }
                Ok(())
            },
        )
        .await
    }

    async fn add_bitmaps(
        &self,
        sets: Vec<Listed<'_>>,
        slots: &[bool],
        union: &mut [[u8; VISIBILITY_CHUNK_BYTES]],
        work: &mut PageWork,
    ) -> Result<()> {
        let roots = sets.iter().map(|listed| &listed.set.root);
        let roots = roots.collect::<Vec<_>>();
        // Which chunk of the pool stands at which asked place of each set.
        let mut uses = Vec::new();
        let mut places = 0;
        self.visit(
            &roots,
            Kind::VisibilitySetChunks,
            work,
            |set, key, value| {
                let block = ordinal(key)?;
                let ids = table_ids(self.descriptor, block as usize, value)?;
                places += ids.len();
                let ids = ids.into_iter().zip(block * TABLE_SLOTS as u32..);
                let asked = ids.filter(|(_, slot)| slots[*slot as usize]);
                uses.extend(asked.map(|(id, slot)| (id, slot, set as u32)));
                Ok(())
            },
        )
        .await?;
        if places != sets.len() * union.len() {
            return Err(corrupt("visibility chunk sequence is incomplete"));
        }
        uses.sort_unstable();
        let mut counts = vec![0; sets.len()];
        let mut open = uses.iter().peekable();
        let mut add = |id: u32, chunk: &[u8; VISIBILITY_CHUNK_BYTES]| -> Result<()> {
            let count = chunk.iter().map(|byte| byte.count_ones()).sum::<u32>();
            while let Some(&(_, slot, set)) = open.next_if(|used| used.0 == id) {
                let (slot, set) = (slot as usize, set as usize);
                validate_chunk(self.descriptor, slot, chunk)?;
                counts[set] += count;
                let mut chunk = *chunk;
                let positions = (slot * CHUNK_BITS) as u32..((slot + 1) * CHUNK_BITS) as u32;
                for position in sets[set].without.range(positions) {
                    let (_, bit) = place(*position);
                    chunk[bit / 8] &= !(1 << (bit % 8));
                }
                for (byte, added) in union[slot].iter_mut().zip(chunk) {
                    *byte |= added;
                }
            }
            Ok(())
        };
        let ids = uses.iter().map(|used| used.0).collect::<BTreeSet<_>>();
        if reads_whole_tree(ids.len(), self.descriptor.chunk_count(), CHUNK_ROW) {
            let pool = self.descriptor.chunks.iter().collect::<Vec<_>>();
            self.visit(&pool, Kind::VisibilityChunkPool, work, |_, id, chunk| {
                let chunk = chunk.try_into();
                let chunk = chunk.map_err(|_| corrupt("visibility chunk has wrong width"))?;
                add(ordinal(id)?, chunk)
            })
            .await?;
        } else {
            for (id, chunk) in self.pool(ids, work).await? {
                add(id, &chunk)?;
            }
        }
        let is_whole = slots.iter().all(|is_asked| *is_asked);
        let mut sets = sets.iter().zip(counts);
        let differs = |(listed, count): (&Listed<'_>, u32)| listed.set.count != count;
        if open.next().is_some() || (is_whole && sets.any(differs)) {
            return Err(corrupt("visibility bits differ from advertised count"));
        }
        Ok(())
    }
}

/// A set to list, and the positions of objects that do not count as its own.
struct Listed<'a> {
    set: &'a SetRoot,
    without: BTreeSet<u32>,
}

/// The chunk that holds the bit of the object at `position`, and the place in there.
fn place(position: u32) -> (usize, usize) {
    let position = position as usize;
    (position / CHUNK_BITS, position % CHUNK_BITS)
}

/// Add `oid` to the ones that were found, if it stands at the next one of `positions`.
fn take(positions: &[u32], found: &mut Vec<[u8; 20]>, position: &[u8], oid: &[u8]) -> Result<()> {
    if positions.get(found.len()) == Some(&ordinal(position)?) {
        let oid = oid.try_into();
        found.push(oid.map_err(|_| corrupt("visibility OID has wrong length"))?);
    }
    Ok(())
}

fn validate_chunk(
    descriptor: &Descriptor,
    index: usize,
    chunk: &[u8; VISIBILITY_CHUNK_BYTES],
) -> Result<()> {
    let remainder = descriptor.object_count() % CHUNK_BITS;
    if index >= descriptor.slots() {
        return Err(corrupt("visibility chunk ordinal exceeds dictionary"));
    }
    if remainder != 0 && index + 1 == descriptor.slots() {
        let byte = remainder / 8;
        let bits = remainder % 8;
        if (bits != 0 && chunk[byte] >> bits != 0)
            || chunk[byte + usize::from(bits != 0)..]
                .iter()
                .any(|byte| *byte != 0)
        {
            return Err(corrupt("visibility chunk has nonzero dictionary padding"));
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "reader_tests.rs"]
mod tests;
