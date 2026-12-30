//! Bounded reads from roots authenticated by the captured checkpoint footer.
use super::*;
use crate::capsule_protocol::decode;
use crate::pages::{LAYER_READS, PageCache, PageWork};
use crab_storage::{Store, StoreLayout};
use futures_util::{StreamExt, TryStreamExt};
use std::collections::HashSet;
use std::sync::{Arc, OnceLock, Weak};
use tokio::sync::Mutex;

/// Section bytes of a complete index that stays in memory with its reader, with one bit
/// more for each object and ref. The index takes about three times as much.
const KEPT_BYTES: u64 = 512 * 1024;

/// Stored bytes of a row in the set that belongs to one closure alone.
const SET_ROW: usize = 24;

/// Captured checkpoint dictionary and ref-closure pages; retention never grants visibility.
#[derive(Debug)]
pub struct LayeredVisibilityReader {
    path: object_store::path::Path,
    range: PackRange,
    descriptor: Descriptor,
    sources: Vec<PackSourceDescriptor>,
    maximum: u64,
    cache: PageCache,
    /// Neighboring steps and their small sets share one read.
    history: PageCache,
    /// The complete index, as long as somebody uses it.
    index: Mutex<Weak<GitVisibilityIndex>>,
    /// The same one, if it is small.
    kept: OnceLock<Arc<GitVisibilityIndex>>,
}

/// One recorded move of a ref. `to` reaches all that `from` reaches, and `objects`.
#[derive(Debug, Clone)]
pub(crate) struct RecordedStep {
    pub(crate) from: [u8; 20],
    pub(crate) to: [u8; 20],
    objects: Option<PageRef>,
}

impl RecordedStep {
    /// Number of objects that only `to` reaches.
    pub(crate) fn object_count(&self) -> u64 {
        self.objects
            .as_ref()
            .map_or(0, |root| u64::from(root.count))
    }
}

impl LayeredVisibilityReader {
    pub(in crate::capsule_protocol::layered) fn new(
        layout: &StoreLayout<Store>,
        hash: &str,
        range: PackRange,
        descriptor: Descriptor,
        sources: Vec<PackSourceDescriptor>,
        maximum: u64,
    ) -> Result<Self> {
        descriptor.validate(range.length())?;
        let end = range.end()?;
        if descriptor.catalog_digest != source_catalog_digest(&sources)? {
            return Err(corrupt(
                "checkpoint visibility pages name a different source catalog",
            ));
        }
        Ok(Self {
            path: layout.capsule_checkpoint_path(hash),
            history: PageCache::for_region(range.offset()..end),
            range,
            descriptor,
            sources,
            maximum,
            cache: PageCache::default(),
            index: Mutex::default(),
            kept: OnceLock::new(),
        })
    }

    /// Return the retained dictionary count, independently of ref visibility.
    #[must_use]
    pub fn object_count(&self) -> u64 {
        u64::from(self.descriptor.object_count)
    }

    fn work(&self) -> PageWork {
        PageWork::new(self.maximum, 0)
    }

    async fn rows(
        &self,
        store: &Store,
        root: Option<&PageRef>,
        kind: Kind,
        keys: &[Vec<u8>],
        work: &mut PageWork,
    ) -> Result<Vec<Option<Vec<u8>>>> {
        let Some(root) = root else {
            return Ok(vec![None; keys.len()]);
        };
        self.cache
            .lookup(store, &self.path, 0, self.body()?, root, kind, keys, work)
            .await
    }

    /// Open the sets that the closures share, or `None` if each has its own.
    fn shared<'a>(&'a self, store: &'a Store) -> Result<Option<shared::Reader<'a>>> {
        let shared = self.descriptor.shared.as_ref();
        let (offset, bytes) = (self.range.offset(), self.descriptor.body_bytes);
        let open =
            |shared| shared::Reader::new(store, &self.path, &self.cache, offset, bytes, shared);
        shared.map(open).transpose()
    }

    fn body(&self) -> Result<std::ops::Range<u64>> {
        let start = self.range.offset();
        let end = start
            .checked_add(self.descriptor.body_bytes)
            .ok_or_else(|| corrupt("checkpoint visibility region overflows"))?;
        Ok(start..end)
    }

    async fn ref_rows(
        &self,
        store: &Store,
        names: &[&str],
        work: &mut PageWork,
    ) -> Result<Vec<Option<RefRow>>> {
        for name in names {
            validate_visibility_ref(name)?;
        }
        let keys = names
            .iter()
            .map(|name| blake3::hash(name.as_bytes()).as_bytes().to_vec())
            .collect::<Vec<_>>();
        self.rows(
            store,
            self.descriptor.refs.as_ref(),
            Kind::CheckpointRefs,
            &keys,
            work,
        )
        .await?
        .into_iter()
        .zip(keys)
        .zip(names)
        .map(|((value, key), name)| {
            let row = value
                .map(|value| RefRow::decode(&key, &value, &self.descriptor))
                .transpose()?;
            if row.as_ref().is_some_and(|row| row.name != *name) {
                return Err(corrupt("checkpoint ref name hash collides"));
            }
            Ok(row)
        })
        .collect()
    }

    /// Count the objects in each ref's closure without loading closures or transitions.
    /// An absent ref has no count.
    pub async fn object_counts(&self, store: &Store, names: &[&str]) -> Result<Vec<Option<u64>>> {
        let rows = self.ref_rows(store, names, &mut self.work()).await?;
        let count = |row: RefRow| {
            let shared = row.shared.map(|set| set.count);
            let count = shared.or(row.objects.map(|root| root.count));
            u64::from(count.unwrap_or_default())
        };
        Ok(rows.into_iter().map(|row| row.map(count)).collect())
    }

    async fn dictionary(
        &self,
        store: &Store,
        oids: &[[u8; 20]],
        work: &mut PageWork,
    ) -> Result<Vec<Option<u32>>> {
        if let Some(shared) = self.shared(store)? {
            return shared.positions(oids, work).await;
        }
        let keys = oids.iter().map(|oid| oid.to_vec()).collect::<Vec<_>>();
        self.rows(
            store,
            self.descriptor.objects.as_ref(),
            Kind::CheckpointObjects,
            &keys,
            work,
        )
        .await?
        .into_iter()
        .map(|value| {
            let Some(value) = value else {
                return Ok(None);
            };
            if let Some(member) = member(&value, self.descriptor.member_admission)? {
                member.validate_sources(&self.sources)?;
            }
            Ok(Some(0))
        })
        .collect()
    }

    /// Find objects in the retained dictionary, in requested order.
    ///
    /// An object there need not be visible. Its ordinal is meant for
    /// [`Self::contains_in_refs`]. If each closure has a set of its own, all have 0.
    pub(crate) async fn ordinals(
        &self,
        store: &Store,
        oids: &[[u8; 20]],
    ) -> Result<Vec<Option<u32>>> {
        self.dictionary(store, oids, &mut self.work()).await
    }

    /// Select captured pack members without granting visibility or verifying their contents.
    pub async fn object_members(
        &self,
        store: &Store,
        oids: &[[u8; 20]],
    ) -> Result<Vec<Option<&PackMemberDescriptor>>> {
        if let Some(shared) = self.shared(store)? {
            if !self.descriptor.member_admission {
                return Ok(vec![None; oids.len()]);
            }
            let mut work = self.work();
            let positions = shared.positions(oids, &mut work).await?;
            return self.admission_members(store, &positions, &mut work).await;
        }
        let keys = oids.iter().map(|oid| oid.to_vec()).collect::<Vec<_>>();
        self.rows(
            store,
            self.descriptor.objects.as_ref(),
            Kind::CheckpointObjects,
            &keys,
            &mut self.work(),
        )
        .await?
        .into_iter()
        .map(|value| {
            let Some(admitted) = value
                .map(|value| member(&value, self.descriptor.member_admission))
                .transpose()?
                .flatten()
            else {
                return Ok(None);
            };
            admitted.validate_sources(&self.sources)?;
            Ok(Some(
                &self.sources[usize::from(admitted.source_index())].members()
                    [usize::from(admitted.member_index())],
            ))
        })
        .collect()
    }

    async fn admission_members(
        &self,
        store: &Store,
        positions: &[Option<u32>],
        work: &mut PageWork,
    ) -> Result<Vec<Option<&PackMemberDescriptor>>> {
        let blocks = positions
            .iter()
            .flatten()
            .map(|position| *position as usize / ADMISSION_CHUNK_OBJECTS)
            .collect::<std::collections::BTreeSet<_>>();
        let keys = blocks
            .iter()
            .map(|block| (*block as u32).to_be_bytes().to_vec())
            .collect::<Vec<_>>();
        let rows = self
            .rows(
                store,
                self.descriptor.objects.as_ref(),
                Kind::CheckpointAdmissionChunks,
                &keys,
                work,
            )
            .await?;
        let chunks = blocks
            .into_iter()
            .zip(rows)
            .map(|(block, value)| {
                let value =
                    value.ok_or_else(|| corrupt("checkpoint admission chunk is missing"))?;
                admission_chunk(&self.descriptor, block, &value)?;
                Ok((block, value))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        positions
            .iter()
            .map(|position| {
                let Some(position) = position else {
                    return Ok(None);
                };
                let position = *position as usize;
                let bytes = &chunks[&(position / ADMISSION_CHUNK_OBJECTS)];
                let offset = (position % ADMISSION_CHUNK_OBJECTS) * 4;
                let member = member(&bytes[offset..offset + 4], true)?.expect("admitted member");
                member.validate_sources(&self.sources)?;
                Ok(Some(
                    &self.sources[usize::from(member.source_index())].members()
                        [usize::from(member.member_index())],
                ))
            })
            .collect()
    }

    /// Tell which objects any of some refs' closures holds, in requested order. Each name
    /// comes with objects that do not count as its own, and each object with its ordinal
    /// from [`Self::ordinals`].
    ///
    /// The number of reads that follow one another hardly grows with that of the refs.
    pub(crate) async fn contains_in_refs(
        &self,
        store: &Store,
        refs: Vec<(&str, HashSet<[u8; 20]>)>,
        objects: &[([u8; 20], u32)],
    ) -> Result<Vec<bool>> {
        let mut work = self.work();
        let (names, without): (Vec<_>, Vec<_>) = refs.into_iter().unzip();
        let rows = self.captured_rows(store, &names, &mut work).await?;
        if let Some(shared) = self.shared(store)? {
            let sets = rows.iter().zip(without);
            let sets = sets.filter_map(|(row, without)| Some((row.shared.as_ref()?, without)));
            let ordinals = objects.iter().map(|(_, ordinal)| *ordinal);
            let ordinals = ordinals.collect::<Vec<_>>();
            return shared.contains_in_any(sets, &ordinals, &mut work).await;
        }
        let asked = objects.iter().map(|(oid, _)| *oid);
        let asked = asked.collect::<HashSet<_>>();
        let mut held = HashSet::new();
        let roots = rows.iter().filter_map(|row| row.objects.as_ref());
        let total = roots.map(|root| root.count as usize).sum();
        let lookups = asked.len().saturating_mul(rows.len());
        if shared::reads_whole_tree(lookups, total, SET_ROW) {
            let add = |oid| {
                if asked.contains(&oid) {
                    held.insert(oid);
                }
            };
            self.visit_sets(store, &rows, &without, &mut work, add)
                .await?;
        } else {
            let lookups = rows.iter().zip(&without).map(|(row, without)| {
                let keys = asked.iter().filter(|oid| !without.contains(*oid));
                let keys = keys.map(|oid| oid.to_vec()).collect::<Vec<_>>();
                let mut work = work.clone();
                async move {
                    let (root, kind) = (row.objects.as_ref(), Kind::CheckpointSets);
                    let found = self.rows(store, root, kind, &keys, &mut work).await?;
                    let found = keys.iter().zip(found);
                    let found = found.filter_map(|(oid, value)| Some(set_object(oid, &value?)));
                    found.collect::<Result<Vec<_>>>()
                }
            });
            let lookups = futures_util::stream::iter(lookups.collect::<Vec<_>>());
            let mut lookups = lookups.buffer_unordered(LAYER_READS);
            while let Some(found) = lookups.try_next().await? {
                held.extend(found);
            }
        }
        Ok(objects.iter().map(|(oid, _)| held.contains(oid)).collect())
    }

    /// Show what each of some refs holds in a set of its own, except for the objects that
    /// do not count there.
    async fn visit_sets(
        &self,
        store: &Store,
        rows: &[RefRow],
        without: &[HashSet<[u8; 20]>],
        work: &mut PageWork,
        mut show: impl FnMut([u8; 20]),
    ) -> Result<()> {
        let sets = rows.iter().zip(without);
        let sets = sets.filter_map(|(row, without)| Some((row.objects.as_ref()?, without)));
        let mut sets = sets.collect::<Vec<_>>();
        // Trees that lie side by side share reads.
        sets.sort_by_key(|(root, _)| root.offset);
        let (roots, without): (Vec<_>, Vec<_>) = sets.into_iter().unzip();
        let visit = |set: usize, oid: &[u8], value: &[u8]| {
            let oid = set_object(oid, value)?;
            if !without[set].contains(&oid) {
                show(oid);
            }
            Ok(())
        };
        self.visit(store, &roots, Kind::CheckpointSets, work, visit)
            .await
    }

    /// Read the rows of refs that this checkpoint was captured with.
    async fn captured_rows(
        &self,
        store: &Store,
        names: &[&str],
        work: &mut PageWork,
    ) -> Result<Vec<RefRow>> {
        let rows = self.ref_rows(store, names, work).await?.into_iter();
        let rows = rows.collect::<Option<Vec<_>>>();
        rows.ok_or_else(|| corrupt("captured initial ref is absent"))
    }

    /// List the recorded steps of one ref from its newest backwards, without
    /// the first `skip` and at most `limit`.
    pub(crate) async fn recorded_steps(
        &self,
        store: &Store,
        name: &str,
        skip: u32,
        limit: u32,
    ) -> Result<Vec<RecordedStep>> {
        let mut work = self.work();
        let row = self.ref_rows(store, &[name], &mut work).await?.pop();
        let Some(root) = row.flatten().and_then(|row| row.history) else {
            return Ok(Vec::new());
        };
        let end = root.count.saturating_sub(skip);
        let keys = (end.saturating_sub(limit)..end)
            .rev()
            .map(|position| position.to_be_bytes().to_vec())
            .collect::<Vec<_>>();
        let kind = Kind::CheckpointTransitions;
        let rows = self
            .history
            .lookup(
                store,
                &self.path,
                0,
                self.body()?,
                &root,
                kind,
                &keys,
                &mut work,
            )
            .await?;
        rows.into_iter()
            .map(|row| {
                let row = row.ok_or_else(|| corrupt("checkpoint transition is absent"))?;
                let row: TransitionRow = serde_json::from_slice(&row)
                    .map_err(|source| MetadataError::CapsuleVisibilityRecord { source })?;
                validate_root(
                    row.objects.as_ref(),
                    Kind::CheckpointSets,
                    self.descriptor.body_bytes,
                    u64::from(self.descriptor.object_count),
                )?;
                Ok(RecordedStep {
                    from: row.from,
                    to: row.to,
                    objects: row.objects,
                })
            })
            .collect()
    }

    /// List the objects that one recorded step added, in ascending order.
    pub(crate) async fn recorded_objects(
        &self,
        store: &Store,
        step: &RecordedStep,
    ) -> Result<Vec<[u8; 20]>> {
        let Some(root) = &step.objects else {
            return Ok(Vec::new());
        };
        let (body, kind) = (self.body()?, Kind::CheckpointSets);
        let mut objects = Vec::with_capacity(root.count as usize);
        let add = |_, oid: &[u8], value: &[u8]| {
            objects.push(set_object(oid, value)?);
            Ok(())
        };
        let mut work = self.work();
        self.history
            .visit(store, &self.path, 0, body, &[root], kind, &mut work, add)
            .await?;
        Ok(objects)
    }

    /// List what the closures of some refs hold together, in ascending order. Each name
    /// comes with objects that do not count as its own.
    ///
    /// This reads the pages of those closures and of the dictionary, but no other ref's.
    pub(crate) async fn objects_in_refs(
        &self,
        store: &Store,
        refs: Vec<(&str, HashSet<[u8; 20]>)>,
    ) -> Result<Vec<[u8; 20]>> {
        let mut work = self.work();
        let (names, without): (Vec<_>, Vec<_>) = refs.into_iter().unzip();
        let rows = self.captured_rows(store, &names, &mut work).await?;
        if let Some(shared) = self.shared(store)? {
            let sets = rows.iter().zip(without);
            let sets = sets.filter_map(|(row, without)| Some((row.shared.as_ref()?, without)));
            return shared.objects(sets, &mut work).await;
        }
        let mut objects = Vec::new();
        let add = |oid| objects.push(oid);
        self.visit_sets(store, &rows, &without, &mut work, add)
            .await?;
        objects.sort();
        objects.dedup();
        self.prove_retained(store, &objects, &mut work).await?;
        Ok(objects)
    }

    /// Check that the dictionary holds all of these ascending `objects` of a closure.
    async fn prove_retained(
        &self,
        store: &Store,
        objects: &[[u8; 20]],
        work: &mut PageWork,
    ) -> Result<()> {
        let mut found = 0;
        let total = self.descriptor.object_count as usize;
        match &self.descriptor.objects {
            Some(root) if shared::reads_whole_tree(objects.len(), total, shared::OID_ROW) => {
                let find = |_, oid: &[u8], value: &[u8]| {
                    if objects.get(found).is_some_and(|object| object == oid) {
                        if let Some(member) = member(value, self.descriptor.member_admission)? {
                            member.validate_sources(&self.sources)?;
                        }
                        found += 1;
                    }
                    Ok(())
                };
                self.visit(store, &[root], Kind::CheckpointObjects, work, find)
                    .await?;
            }
            _ => {
                let retained = self.dictionary(store, objects, work).await?;
                found = retained.into_iter().flatten().count();
            }
        }
        if found != objects.len() {
            return Err(corrupt(
                "checkpoint closure escapes its retained dictionary",
            ));
        }
        Ok(())
    }

    async fn visit(
        &self,
        store: &Store,
        roots: &[&PageRef],
        kind: Kind,
        work: &mut PageWork,
        visit: impl FnMut(usize, &[u8], &[u8]) -> Result<()>,
    ) -> Result<()> {
        let body = self.body()?;
        self.cache
            .visit(store, &self.path, 0, body, roots, kind, work, visit)
            .await
    }

    /// Build the complete index for bulk inspection, or share the one of other callers.
    ///
    /// A large one takes much more memory than the pages of a few closures, and a view
    /// can stay in memory for long. So only a small one stays here once nobody uses it.
    pub async fn index(&self, store: &Store) -> Result<Arc<GitVisibilityIndex>> {
        // Whoever comes while it is built waits here for the same one.
        let mut shared = self.index.lock().await;
        if let Some(index) = shared.upgrade() {
            return Ok(index);
        }
        let snapshot = self.snapshot(store).await?;
        let index = decode::run(move || {
            let digest = snapshot.catalog_digest().to_owned();
            let none = "0".repeat(64);
            snapshot.into_index(0, &none, &none, &digest)
        });
        let index = Arc::new(index.await?);
        *shared = Arc::downgrade(&index);
        let refs = self.descriptor.refs.as_ref();
        let refs = refs.map_or(0, |refs| u64::from(refs.count));
        if self.range.length() + refs * self.object_count() / 8 <= KEPT_BYTES {
            self.kept.get_or_init(|| Arc::clone(&index));
        }
        Ok(index)
    }

    /// Read and authenticate the complete section.
    pub(super) async fn snapshot(&self, store: &Store) -> Result<LayeredVisibilitySnapshot> {
        if self.range.length() > self.maximum {
            return Err(corrupt(
                "complete checkpoint visibility exceeds its byte budget",
            ));
        }
        let section = self.range.offset()..self.range.end()?;
        let bytes = store
            .range_get_immutable(&self.path, section.clone())
            .await?;
        let (range, descriptor) = (self.range.clone(), self.descriptor.clone());
        let snapshot = decode::run(move || {
            if blake3::hash(&bytes).to_hex().as_str() != range.blake3()
                || Descriptor::decode(&bytes)? != descriptor
            {
                return Err(corrupt(
                    "checkpoint visibility section differs from captured roots",
                ));
            }
            LayeredVisibilitySnapshot::decode(&bytes)
        });
        let snapshot = snapshot
            .await
            .inspect_err(|_| store.drop_local_blocks(&self.path, &section))?;
        for member in snapshot.member_admission().unwrap_or_default() {
            member.validate_sources(&self.sources)?;
        }
        Ok(snapshot)
    }
}

/// Decode one row of a set of objects.
fn set_object(oid: &[u8], value: &[u8]) -> Result<[u8; 20]> {
    let oid = oid.try_into().ok().filter(|_| value.is_empty());
    oid.ok_or_else(|| corrupt("checkpoint object set has an invalid row"))
}
