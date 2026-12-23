//! Bounded reads from roots authenticated by the captured checkpoint footer.
use super::*;
use crate::pages::{PageCache, PageWork};
use crab_storage::{Store, StoreLayout};
use std::sync::{Arc, OnceLock};

/// Captured checkpoint dictionary and ref-closure pages; retention never grants visibility.
#[derive(Debug)]
pub struct LayeredVisibilityReader {
    path: object_store::path::Path,
    range: PackRange,
    descriptor: Descriptor,
    sources: Vec<PackSourceDescriptor>,
    maximum: u64,
    cache: PageCache,
    complete: OnceLock<Arc<LayeredVisibilitySnapshot>>,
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
        range.end()?;
        if descriptor.catalog_digest != source_catalog_digest(&sources)? {
            return Err(corrupt(
                "checkpoint visibility pages name a different source catalog",
            ));
        }
        Ok(Self {
            path: layout.capsule_checkpoint_path(hash),
            range,
            descriptor,
            sources,
            maximum,
            cache: PageCache::default(),
            complete: OnceLock::new(),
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
        let end = self
            .range
            .offset()
            .checked_add(self.descriptor.body_bytes)
            .ok_or_else(|| corrupt("checkpoint visibility region overflows"))?;
        self.cache
            .lookup(
                store,
                &self.path,
                0,
                self.range.offset()..end,
                root,
                kind,
                keys,
                work,
            )
            .await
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

    /// Return authenticated ref presence without loading closures or transitions.
    pub async fn refs_present(&self, store: &Store, names: &[&str]) -> Result<Vec<bool>> {
        Ok(self
            .ref_rows(store, names, &mut self.work())
            .await?
            .into_iter()
            .map(|row| row.is_some())
            .collect())
    }

    async fn dictionary(
        &self,
        store: &Store,
        oids: &[[u8; 20]],
        work: &mut PageWork,
    ) -> Result<Vec<bool>> {
        if let Some(shared) = &self.descriptor.shared {
            let positions = shared::Reader::new(
                store,
                &self.path,
                &self.cache,
                self.range.offset(),
                self.descriptor.body_bytes,
                shared,
            )?
            .positions(oids, work)
            .await?;
            if self.descriptor.member_admission {
                self.admission_members(store, &positions, work).await?;
            }
            return Ok(positions
                .into_iter()
                .map(|position| position.is_some())
                .collect());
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
                return Ok(false);
            };
            if let Some(member) = member(&value, self.descriptor.member_admission)? {
                member.validate_sources(&self.sources)?;
            }
            Ok(true)
        })
        .collect()
    }

    /// Inspect retained object presence; these results do not authorize a ref read.
    pub async fn dictionary_contains(&self, store: &Store, oids: &[[u8; 20]]) -> Result<Vec<bool>> {
        self.dictionary(store, oids, &mut self.work()).await
    }

    /// Select captured pack members without granting visibility or verifying their contents.
    pub async fn object_members(
        &self,
        store: &Store,
        oids: &[[u8; 20]],
    ) -> Result<Vec<Option<&PackMemberDescriptor>>> {
        if let Some(shared) = &self.descriptor.shared {
            if !self.descriptor.member_admission {
                return Ok(vec![None; oids.len()]);
            }
            let mut work = self.work();
            let positions = shared::Reader::new(
                store,
                &self.path,
                &self.cache,
                self.range.offset(),
                self.descriptor.body_bytes,
                shared,
            )?
            .positions(oids, &mut work)
            .await?;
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

    /// Inspect one actual ref closure, preserving requested order and absent-ref distinction.
    pub async fn contains_in_ref(
        &self,
        store: &Store,
        name: &str,
        oids: &[[u8; 20]],
    ) -> Result<Option<Vec<bool>>> {
        let mut work = self.work();
        let Some(row) = self
            .ref_rows(store, &[name], &mut work)
            .await?
            .pop()
            .flatten()
        else {
            return Ok(None);
        };
        let present = if let Some(shared) = &self.descriptor.shared {
            shared::Reader::new(
                store,
                &self.path,
                &self.cache,
                self.range.offset(),
                self.descriptor.body_bytes,
                shared,
            )?
            .lookup(row.shared.as_ref(), oids, &mut work)
            .await?
        } else {
            let keys = oids.iter().map(|oid| oid.to_vec()).collect::<Vec<_>>();
            self.rows(
                store,
                row.objects.as_ref(),
                Kind::CheckpointSets,
                &keys,
                &mut work,
            )
            .await?
            .into_iter()
            .map(|value| {
                if value.as_ref().is_some_and(|value| !value.is_empty()) {
                    return Err(corrupt("checkpoint closure row has unexpected payload"));
                }
                Ok(value.is_some())
            })
            .collect::<Result<Vec<_>>>()?
        };
        // Loaded closure hits must also belong to the retained dictionary. The
        // dictionary alone cannot grant membership in this or another ref.
        let hits = oids
            .iter()
            .zip(&present)
            .filter_map(|(oid, present)| present.then_some(*oid))
            .collect::<Vec<_>>();
        if self
            .dictionary(store, &hits, &mut work)
            .await?
            .iter()
            .any(|present| !present)
        {
            return Err(corrupt(
                "checkpoint closure escapes its retained dictionary",
            ));
        }
        Ok(Some(present))
    }

    /// Authenticate the whole captured section for explicit bulk inspection.
    pub async fn materialize(&self, store: &Store) -> Result<Arc<LayeredVisibilitySnapshot>> {
        let snapshot = self.snapshot(store).await?;
        Ok(self.complete.get_or_init(|| snapshot).clone())
    }

    /// List one ref closure in ascending order. The complete section serves it
    /// in a single read and is not retained.
    pub(crate) async fn objects_in_ref(
        &self,
        store: &Store,
        name: &str,
    ) -> Result<Option<Vec<[u8; 20]>>> {
        Ok(self.snapshot(store).await?.objects_in_ref(name))
    }

    /// Build the complete editable index without retaining it here.
    pub(crate) async fn index(&self, store: &Store) -> Result<GitVisibilityIndex> {
        let snapshot = self.snapshot(store).await?;
        let digest = snapshot.catalog_digest().to_owned();
        Arc::unwrap_or_clone(snapshot).into_index(0, &"0".repeat(64), &"0".repeat(64), &digest)
    }

    /// Read the complete section, unless [`Self::materialize`] retained it.
    async fn snapshot(&self, store: &Store) -> Result<Arc<LayeredVisibilitySnapshot>> {
        if let Some(snapshot) = self.complete.get() {
            return Ok(snapshot.clone());
        }
        if self.range.length() > self.maximum {
            return Err(corrupt(
                "complete checkpoint visibility exceeds its byte budget",
            ));
        }
        let bytes = store
            .range_get(&self.path, self.range.offset()..self.range.end()?)
            .await?;
        if blake3::hash(&bytes).to_hex().as_str() != self.range.blake3()
            || Descriptor::decode(&bytes)? != self.descriptor
        {
            return Err(corrupt(
                "checkpoint visibility section differs from captured roots",
            ));
        }
        let snapshot = LayeredVisibilitySnapshot::decode(&bytes)?;
        for member in snapshot.member_admission().unwrap_or_default() {
            member.validate_sources(&self.sources)?;
        }
        Ok(Arc::new(snapshot))
    }
}
