use std::collections::{HashMap, HashSet};

use crab_metadata::git_object_locator::{GitObjectKind, GitObjectLocator};
use gix_hash::ObjectId;

use super::{OperationContext, TrackedLocatorSession, batch_concurrency};
use crate::budget::PackReadAhead;
use crate::reader::SCAN_BLOCK_BYTES;
use crate::runtime::{ObjectCacheKey, PACK_WINDOW_BYTES};
use crate::{
    BlobMetadata, BudgetDimension, ContentClassification, EntryKind, EntryMode, Error, Result,
    TreeEntry,
};

impl OperationContext {
    pub(crate) async fn directory_content(
        &self,
        entries: Vec<TreeEntry>,
    ) -> Result<Vec<(TreeEntry, Option<BlobMetadata>)>> {
        self.ensure_active()?;
        self.check_read_authority().await?;
        let blobs = entries
            .iter()
            .filter(|entry| matches!(entry.kind, EntryKind::Blob | EntryKind::Symlink));
        self.charge(
            BudgetDimension::LogicalObjects,
            blobs.clone().count() as u64,
        )
        .await?;
        let state = &self.state;
        let key = |oid| ObjectCacheKey::new(&state.identity, state.generation, oid);
        let mut seen = HashSet::new();
        let mut metadata = HashMap::new();
        let mut missing = Vec::new();
        for entry in blobs {
            if !seen.insert(entry.oid) {
                continue;
            }
            if let Some(blob) = state.runtime.cached_blob_metadata(&key(entry.oid)) {
                metadata.insert(entry.oid, blob);
            } else {
                missing.push(entry.oid);
            }
        }
        let mut evicted = 0;
        for batch in missing.chunks(256) {
            for blob in self.directory_blobs(batch).await? {
                evicted += state.runtime.insert_blob_metadata(key(blob.oid), blob);
                metadata.insert(blob.oid, blob);
            }
        }
        state
            .runtime
            .record_directory_cache(seen.len() - missing.len(), missing.len(), evicted);
        // Only representation facts are shared. A symlink can have the exact
        // OID of a pointer, and literal intent belongs to the active capture.
        let mut selected = Vec::new();
        for entry in &entries {
            if !matches!(entry.kind, EntryKind::Blob | EntryKind::Symlink) {
                continue;
            }
            let mut blob = *metadata.get(&entry.oid).ok_or(Error::InternalInvariant {
                invariant: "directory batch omitted a blob",
            })?;
            blob.mode = entry.mode;
            blob.kind = entry.kind;
            if entry.kind == EntryKind::Symlink {
                blob.classification = ContentClassification::OrdinaryGit;
                blob.logical_size = Some(blob.git_size);
            }
            selected.push(blob);
        }
        self.apply_pointer_intent(&mut selected).await?;
        self.ensure_active()?;
        self.check_read_authority().await?;
        let mut selected = selected.into_iter();
        Ok(entries
            .into_iter()
            .map(|entry| {
                let blob = match entry.kind {
                    EntryKind::Blob | EntryKind::Symlink => selected.next(),
                    _ => None,
                };
                (entry, blob)
            })
            .collect())
    }

    async fn directory_blobs(&self, oids: &[ObjectId]) -> Result<Vec<BlobMetadata>> {
        let reader = self.state.reader.as_ref().ok_or(Error::EmptyRepository)?;
        let session = self
            .session
            .as_ref()
            .and_then(TrackedLocatorSession::session)
            .ok_or(Error::InternalInvariant {
                invariant: "non-empty operation has no locator session",
            })?;
        let locators = self.lookup_packed_entry_locators(oids).await?;
        let mut sized = Vec::with_capacity(oids.len());
        let mut missing = Vec::new();
        for (&oid, locator) in oids.iter().zip(locators) {
            match (locator.metadata.kind, locator.metadata.logical_size) {
                (Some(GitObjectKind::Blob), Some(size)) => sized.push((oid, locator, size)),
                _ => missing.push((oid, locator)),
            }
        }
        // A cold page can need dozens of descriptors. Let the first miss fill
        // just the windows also needed by this page, within normal admission.
        missing.sort_unstable_by_key(|(_, l)| (l.pack_id, l.location.pack_offset));
        let mut budget = self.budget.clone();
        for group in missing.chunk_by(|(_, left), (_, right)| {
            adjacent_windows(left, right)
                && left.location.pack_offset / SCAN_BLOCK_BYTES
                    == right.location.pack_offset / SCAN_BLOCK_BYTES
        }) {
            let first = group[0].1;
            let last = group[group.len() - 1].1.location;
            let start = first.location.pack_offset;
            let block_end = (start / SCAN_BLOCK_BYTES + 1).saturating_mul(SCAN_BLOCK_BYTES);
            let end = last
                .pack_offset
                .saturating_add(last.entry_len)
                .div_ceil(PACK_WINDOW_BYTES)
                .saturating_mul(PACK_WINDOW_BYTES);
            budget.read_ahead = Some(PackReadAhead::Directory {
                pack: first.pack_id,
                offsets: start..end.min(block_end),
            });
            for &(oid, locator) in group {
                self.ensure_active()?;
                let descriptor = reader
                    .metadata_at_locator(session, oid, locator, &budget, &self.cancellation)
                    .await?;
                if descriptor.kind != gix_object::Kind::Blob {
                    return Err(Error::ObjectKind {
                        oid,
                        expected: gix_object::Kind::Blob,
                        actual: descriptor.kind,
                    });
                }
                sized.push((oid, locator, descriptor.size));
            }
        }
        let mut result = Vec::with_capacity(oids.len());
        let mut small = Vec::new();
        for (oid, locator, size) in sized {
            self.ensure_active()?;
            if size > crab_git::MAX_LFS_POINTER_SIZE as u64 {
                result.push(BlobMetadata {
                    oid,
                    git_size: size,
                    logical_size: Some(size),
                    mode: EntryMode::Regular,
                    kind: EntryKind::Blob,
                    classification: ContentClassification::OrdinaryGit,
                });
            } else if self.object_limits().max_object_bytes < crab_git::MAX_LFS_POINTER_SIZE as u64
            {
                // Metadata inspection allows a pointer even under smaller payload limits.
                let object = self.read_small_metadata_object(oid).await?;
                result.push(crate::objects::parse_blob(object, EntryMode::Regular)?.metadata);
            } else {
                small.push((oid, locator));
            }
        }
        self.charge(BudgetDimension::LogicalObjects, small.len() as u64)
            .await?;
        let concurrency = batch_concurrency(
            self.state.runtime.options(),
            self.object_limits(),
            self.limits,
        );
        // A sparse page can straddle large files. Keep the bulk range planner
        // from fetching a whole gap again after descriptor reads warmed both ends.
        small.sort_unstable_by_key(|(_, locator)| (locator.pack_id, locator.location.pack_offset));
        for group in small.chunk_by(|(_, left), (_, right)| adjacent_windows(left, right)) {
            let (oids, locations): (Vec<_>, Vec<_>) = group.iter().copied().unzip();
            let objects = Box::pin(reader.read_verified_packed_batch(
                session,
                &oids,
                &locations,
                concurrency,
                &self.budget,
                &self.cancellation,
            ))
            .await?;
            for object in objects {
                result.push(crate::objects::parse_blob(object, EntryMode::Regular)?.metadata);
            }
        }
        Ok(result)
    }
}

fn adjacent_windows(left: &GitObjectLocator, right: &GitObjectLocator) -> bool {
    let end = left
        .location
        .pack_offset
        .saturating_add(left.location.entry_len);
    left.pack_id == right.pack_id
        && right.location.pack_offset / PACK_WINDOW_BYTES <= end.div_ceil(PACK_WINDOW_BYTES)
}
