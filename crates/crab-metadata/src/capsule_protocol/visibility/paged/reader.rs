//! Requested visibility changes from one authenticated embedded section.
use super::*;
use crate::pages::{PageCache, PageWork};
use crab_storage::{Store, StoreLayout};

/// Change to an object's membership in one ref closure; never standalone authorization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisibilityChange {
    Added,
    Removed,
}

/// Bounded lookups captured from a capsule run's authenticated visibility descriptor.
#[derive(Debug)]
pub struct CapsuleVisibilityReader {
    path: object_store::path::Path,
    offset: u64,
    descriptor: Descriptor,
    maximum: u64,
    length: u64,
    hash: String,
    prefetch_tips: bool,
    complete: std::sync::OnceLock<std::sync::Arc<CapsuleVisibilityDelta>>,
    cache: std::sync::Arc<PageCache>,
}

impl CapsuleVisibilityReader {
    pub(crate) fn new(
        layout: &StoreLayout<Store>,
        run_hash: &str,
        range: &super::super::super::PackRange,
        descriptor: Descriptor,
        maximum: u64,
        cache: std::sync::Arc<PageCache>,
    ) -> Result<Self> {
        descriptor.validate_region(range.length())?;
        range
            .offset()
            .checked_add(range.length())
            .ok_or_else(|| corrupt("visibility source span overflows"))?;
        Ok(Self {
            path: layout.capsule_path(run_hash),
            offset: range.offset(),
            descriptor,
            maximum,
            length: range.length(),
            hash: range.blake3().to_owned(),
            prefetch_tips: false,
            complete: std::sync::OnceLock::new(),
            cache,
        })
    }

    /// Return the exact number of ref headers advertised by this captured descriptor.
    pub fn ref_count(&self) -> u32 {
        self.descriptor.refs.count
    }

    pub(crate) fn coalesce_tips(&mut self) {
        // A shared tip can probe three 8 KiB leaves (dictionary, reverse
        // ordinal and bitmap). Keep sparse histories on exact page reads.
        let bytes = self.descriptor.body_bytes;
        self.prefetch_tips = self.descriptor.shared.is_some()
            && self.ref_count() >= 16
            && bytes <= self.maximum.min(PageCache::MAX_SCAN_BYTES)
            && bytes <= u64::from(self.ref_count()) * (3 * SHARED_LEAF_BYTES as u64);
    }

    pub(crate) fn tip_scan(self: &std::sync::Arc<Self>) -> std::sync::Arc<Self> {
        if !self.prefetch_tips {
            return self.clone();
        }
        // Construction checked this span. Never pin the scan buffer in
        // retained per-ref layers or widen their later point lookups.
        let region = self.offset..self.offset + self.descriptor.body_bytes;
        std::sync::Arc::new(Self {
            path: self.path.clone(),
            offset: self.offset,
            descriptor: self.descriptor.clone(),
            maximum: self.maximum,
            length: self.length,
            hash: self.hash.clone(),
            prefetch_tips: false,
            complete: std::sync::OnceLock::new(),
            cache: std::sync::Arc::new(PageCache::for_scan(region)),
        })
    }

    pub(crate) fn coalesce_small_edit(&mut self, headroom: &std::sync::atomic::AtomicU64) {
        use std::sync::atomic::Ordering::Relaxed;

        let bytes = self.descriptor.body_bytes;
        // Coalesce at most two 8 KiB point leaves. Larger edits keep selected
        // paging instead of charging unrelated changes to every captured tip.
        // Reserve headroom before I/O; page admission and hashes still apply.
        if self.ref_count() == 1
            && bytes <= (crate::pages::TARGET_BYTES / 2) as u64
            && bytes <= self.maximum
            && headroom
                .try_update(Relaxed, Relaxed, |remaining| remaining.checked_sub(bytes))
                .is_ok()
        {
            self.cache =
                std::sync::Arc::new(PageCache::for_region(self.offset..self.offset + bytes));
        }
    }

    pub(crate) fn coalesce_transition(&mut self, remaining: &mut u64) {
        // Include the descriptor so the later full-section hash check can
        // reuse the header read. Keep large edits paged.
        if self.length <= (crate::pages::TARGET_BYTES / 2) as u64
            && self.length <= self.maximum.min(*remaining)
        {
            *remaining -= self.length;
            self.cache = std::sync::Arc::new(PageCache::for_region(
                self.offset..self.offset + self.length,
            ));
        }
    }

    /// Read only scalar edit metadata, preserving requested ref order and authenticated misses.
    pub async fn headers(
        &self,
        store: &Store,
        names: &[&str],
    ) -> Result<Vec<Option<VisibilityEditHeader>>> {
        let mut work = PageWork::new(self.maximum, 0);
        self.read_headers(store, names, &mut work).await
    }

    async fn read_headers(
        &self,
        store: &Store,
        names: &[&str],
        work: &mut PageWork,
    ) -> Result<Vec<Option<VisibilityEditHeader>>> {
        if names
            .iter()
            .any(|name| !name.starts_with("refs/") || !valid_ref_name(name))
        {
            return Err(contract_error("visibility lookup ref name is invalid"));
        }
        let keys = names
            .iter()
            .map(|name| blake3::hash(name.as_bytes()).as_bytes().to_vec())
            .collect::<Vec<_>>();
        self.rows(
            store,
            &self.descriptor.refs,
            Kind::VisibilityRefs,
            &keys,
            work,
        )
        .await?
        .into_iter()
        .zip(keys)
        .zip(names)
        .map(|((value, key), name)| {
            let row = value
                .map(|bytes| VisibilityEditHeader::decode(&key, &bytes, &self.descriptor))
                .transpose()?;
            if row.as_ref().is_some_and(|row| row.name != *name) {
                return Err(corrupt("visibility lookup ref hash collides"));
            }
            if let Some(header) = &row {
                self.prime_roots(header)?;
            }
            Ok(row)
        })
        .collect()
    }

    /// Inspect one actual edit set through bounded authenticated pages.
    pub async fn objects(
        &self,
        store: &Store,
        name: &str,
        direction: VisibilityChange,
    ) -> Result<Vec<[u8; 20]>> {
        let mut work = PageWork::new(self.maximum, 0);
        let row = self
            .read_headers(store, &[name], &mut work)
            .await?
            .pop()
            .flatten()
            .ok_or_else(|| corrupt("required visibility ref is absent"))?;
        self.set(store, &row, direction, &mut work).await
    }

    /// Read one change set of an edit whose header came from this reader.
    pub(crate) async fn changed(
        &self,
        store: &Store,
        header: &VisibilityEditHeader,
        direction: VisibilityChange,
    ) -> Result<Vec<[u8; 20]>> {
        self.set(
            store,
            header,
            direction,
            &mut PageWork::new(self.maximum, 0),
        )
        .await
    }

    async fn set(
        &self,
        store: &Store,
        row: &VisibilityEditHeader,
        direction: VisibilityChange,
        work: &mut PageWork,
    ) -> Result<Vec<[u8; 20]>> {
        if let (Some(descriptor), Some(sets)) = (&self.descriptor.shared, &row.shared) {
            let reader = shared::Reader::new(
                store,
                &self.path,
                &self.cache,
                self.offset,
                self.descriptor.body_bytes,
                descriptor,
            )?;
            return reader
                .objects(
                    match direction {
                        VisibilityChange::Added => sets.added.as_ref(),
                        VisibilityChange::Removed => sets.removed.as_ref(),
                    },
                    work,
                )
                .await;
        }
        let root = match direction {
            VisibilityChange::Added => &row.added,
            VisibilityChange::Removed => &row.removed,
        };
        let Some(root) = root else {
            return Ok(Vec::new());
        };
        let end = self
            .offset
            .checked_add(self.descriptor.body_bytes)
            .ok_or_else(|| corrupt("visibility body span overflows"))?;
        // Reconciliation retains these readers for closure queries. Whole-set
        // inspection must not populate every long-lived point cache; reuse warm
        // pages and read-ahead boundaries only for this scan.
        self.cache
            .fork()?
            .scan(
                store,
                &self.path,
                0,
                self.offset..end,
                root,
                Kind::VisibilityChanges,
                work,
            )
            .await?
            .into_iter()
            .map(|(oid, value)| {
                if !value.is_empty() {
                    return Err(corrupt("visibility object row has unexpected payload"));
                }
                oid.try_into()
                    .map_err(|_| corrupt("visibility OID has invalid length"))
            })
            .collect()
    }

    /// Authenticate and materialize the complete captured delta for bulk inspection.
    ///
    /// Views can stay in memory for long, so only a small delta stays in this reader.
    pub async fn materialize(
        &self,
        store: &Store,
    ) -> Result<std::sync::Arc<CapsuleVisibilityDelta>> {
        if self.length > self.maximum {
            return Err(corrupt("complete visibility exceeds its byte limit"));
        }
        if let Some(delta) = self.complete.get() {
            return Ok(delta.clone());
        }
        let end = self
            .offset
            .checked_add(self.length)
            .ok_or_else(|| corrupt("visibility source span overflows"))?;
        // Bulk transitions share encoded pool blocks with point proofs. Reusing
        // transport bytes must still pass the full section hash and decoder below.
        let delta = self
            .cache
            .read_verified(store, &self.path, self.offset..end, self.maximum, |bytes| {
                let hash = self.hash.clone();
                let descriptor = self.descriptor.clone();
                crate::capsule_protocol::decode::run(move || {
                    if blake3::hash(&bytes).to_hex().as_str() != hash
                        || Descriptor::decode(&bytes)? != descriptor
                    {
                        return Err(corrupt(
                            "visibility section differs from its captured descriptor",
                        ));
                    }
                    CapsuleVisibilityDelta::decode(&bytes).map(std::sync::Arc::new)
                })
            })
            .await?;
        if self.length > (crate::pages::TARGET_BYTES / 2) as u64 {
            return Ok(delta);
        }
        Ok(self.complete.get_or_init(|| delta).clone())
    }

    /// Return requested changes in input order, or an authenticated absent-ref result.
    ///
    /// OID misses remain distinct from missing refs. Requested output, cached and
    /// fetched pages share one work budget.
    pub async fn lookup(
        &self,
        store: &Store,
        ref_name: &str,
        oids: &[[u8; 20]],
    ) -> Result<Option<Vec<Option<VisibilityChange>>>> {
        if !ref_name.starts_with("refs/") || !valid_ref_name(ref_name) {
            return Err(contract_error("visibility lookup ref name is invalid"));
        }
        let mut work = PageWork::new(self.maximum, 0);
        let key = blake3::hash(ref_name.as_bytes()).as_bytes().to_vec();
        let mut rows = self
            .rows(
                store,
                &self.descriptor.refs,
                Kind::VisibilityRefs,
                std::slice::from_ref(&key),
                &mut work,
            )
            .await?;
        let Some(value) = rows.remove(0) else {
            return Ok(None);
        };
        let row = VisibilityEditHeader::decode(&key, &value, &self.descriptor)?;
        if row.name != ref_name {
            return Err(corrupt("visibility lookup ref hash collides"));
        }
        self.prime_roots(&row)?;
        // Page-key deduplication cannot account for duplicate output rows.
        // Admit logical query work before either encoding allocates its results.
        let bytes = (oids.len() as u64)
            .checked_mul(64)
            .ok_or_else(|| corrupt("visibility query materialization overflows"))?;
        work.admit_materialized(bytes)?;
        if let (Some(descriptor), Some(sets)) = (&self.descriptor.shared, &row.shared) {
            let reader = shared::Reader::new(
                store,
                &self.path,
                &self.cache,
                self.offset,
                self.descriptor.body_bytes,
                descriptor,
            )?;
            let mut requested = oids.to_vec();
            if row.replaces {
                requested.push(decode_oid(&row.new_oid)?);
            }
            let added = reader
                .lookup(sets.added.as_ref(), &requested, &mut work)
                .await?;
            let removed = reader
                .lookup(sets.removed.as_ref(), &requested, &mut work)
                .await?;
            let changes = added
                .into_iter()
                .zip(removed)
                .map(|(added, removed)| match (added, removed) {
                    (true, true) => Err(corrupt("visibility object has conflicting sets")),
                    (true, false) => Ok(Some(VisibilityChange::Added)),
                    (false, true) => Ok(Some(VisibilityChange::Removed)),
                    (false, false) => Ok(None),
                })
                .collect::<Result<Vec<_>>>()?;
            if row.replaces && changes.last() != Some(&Some(VisibilityChange::Added)) {
                return Err(corrupt("replacement visibility does not admit its new tip"));
            }
            return Ok(Some(changes.into_iter().take(oids.len()).collect()));
        }
        let mut keys = oids.iter().map(|oid| oid.to_vec()).collect::<Vec<_>>();
        if row.replaces {
            keys.push(decode_oid(&row.new_oid)?.to_vec());
        }
        // Separate authenticated sets give each direction an exact count. A loaded
        // OID present in both is malformed evidence, never an implicit precedence.
        let added = match &row.added {
            Some(root) => {
                self.rows(store, root, Kind::VisibilityChanges, &keys, &mut work)
                    .await?
            }
            None => vec![None; keys.len()],
        };
        let removed = match &row.removed {
            Some(root) => {
                self.rows(store, root, Kind::VisibilityChanges, &keys, &mut work)
                    .await?
            }
            None => vec![None; keys.len()],
        };
        let changes = added
            .into_iter()
            .zip(removed)
            .map(|(added, removed)| match (added, removed) {
                (None, None) => Ok(None),
                (Some(value), None) if value.is_empty() => Ok(Some(VisibilityChange::Added)),
                (None, Some(value)) if value.is_empty() => Ok(Some(VisibilityChange::Removed)),
                _ => Err(corrupt(
                    "visibility object has conflicting sets or unexpected payload",
                )),
            })
            .collect::<Result<Vec<_>>>()?;
        if row.replaces && changes.last() != Some(&Some(VisibilityChange::Added)) {
            return Err(corrupt("replacement visibility does not admit its new tip"));
        }
        Ok(Some(changes.into_iter().take(oids.len()).collect()))
    }

    fn prime_roots(&self, row: &VisibilityEditHeader) -> Result<()> {
        // Authenticated header bytes seed the existing page cache. Lookups still
        // traverse and admit every root and child through the canonical reader.
        let end = self
            .offset
            .checked_add(self.descriptor.body_bytes)
            .ok_or_else(|| corrupt("visibility body span overflows"))?;
        for (root, bytes) in [
            (&row.added, &row.inline_added_root),
            (&row.removed, &row.inline_removed_root),
        ] {
            if let (Some(root), Some(bytes)) = (root, bytes) {
                self.cache.prime(
                    &self.path,
                    0,
                    self.offset..end,
                    root,
                    Kind::VisibilityChanges,
                    bytes,
                )?;
            }
        }
        Ok(())
    }

    async fn rows(
        &self,
        store: &Store,
        root: &PageRef,
        kind: Kind,
        keys: &[Vec<u8>],
        work: &mut PageWork,
    ) -> Result<Vec<Option<Vec<u8>>>> {
        let end = self
            .offset
            .checked_add(self.descriptor.body_bytes)
            .ok_or_else(|| corrupt("visibility body span overflows"))?;
        self.cache
            .lookup(
                store,
                &self.path,
                0,
                self.offset..end,
                root,
                kind,
                keys,
                work,
            )
            .await
    }
}

impl PartialEq for CapsuleVisibilityReader {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path
            && self.offset == other.offset
            && self.length == other.length
            && self.hash == other.hash
            && self.descriptor == other.descriptor
    }
}

impl Eq for CapsuleVisibilityReader {}

#[cfg(test)]
#[path = "reader_point_tests.rs"]
mod point_tests;

#[cfg(test)]
#[path = "reader_tests.rs"]
mod tests;
