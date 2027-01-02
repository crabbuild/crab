use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use bytes::Bytes;
use crab_storage::{ETag, Store, StoreLayout};
use futures_util::{StreamExt, TryStreamExt};
use object_store::ObjectMeta;

use crate::capsule_protocol::{
    AcceptedPublication, CapsuleControl, CapsuleRefHead, CapsuleRun, CapsuleRunControl,
    CapsuleSectionKind, HistorySegment, HistorySegmentPointer, LayeredCheckpoint,
    MAX_CAPSULE_REF_HEADS, MAX_HISTORY_SEGMENT_BYTES, MAX_ROOT_BYTES, PointerCatalog, RootRecord,
    capsule_ref_name_key,
};
use crate::error::MetadataError;
use crate::error::Result;

use super::ref_head::HistoryPages;

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "store_ref_capture_tests.rs"]
mod ref_capture_tests;

#[cfg(test)]
#[path = "store_catalog_order_tests.rs"]
mod catalog_order_tests;

/// A verified stored root and the provider token protecting its next update.
#[derive(Debug, Clone)]
pub struct RootSnapshot {
    record: Arc<RootRecord>,
    etag: ETag,
}

impl RootSnapshot {
    fn new(record: RootRecord, etag: ETag) -> Self {
        Self {
            record: Arc::new(record),
            etag,
        }
    }

    /// Decode a root together with the provider token observed for those exact bytes.
    ///
    /// The caller supplies bytes and the token from the same authenticated read
    /// or committed CAS receipt. A historical token confers no current write authority.
    pub fn from_provider_observation(bytes: Bytes, etag: ETag) -> Result<Self> {
        Ok(Self::new(RootRecord::decode(bytes)?, etag))
    }

    /// Return the immutable generation and ref state captured by this snapshot.
    #[must_use]
    pub fn record(&self) -> &RootRecord {
        &self.record
    }

    /// Return the opaque provider token required for a root CAS update.
    #[must_use]
    pub fn etag(&self) -> &ETag {
        &self.etag
    }

    /// Bind a successful root CAS result to its exact predecessor snapshot.
    pub fn committed_successor(&self, record: RootRecord, etag: ETag) -> Result<Self> {
        self.record.root().require_current_format()?;
        let generation = self
            .record
            .root()
            .generation()
            .checked_add(1)
            .ok_or_else(|| contract_error("root generation overflowed"))?;
        if record.root().generation() != generation
            || record.root().format() != self.record.root().format()
            || record.root().parent_root_digest() != Some(self.record.digest())
            || record.root().ref_epoch() != self.record.root().ref_epoch()
        {
            return Err(contract_error(
                "committed root does not directly extend its CAS snapshot",
            ));
        }
        Ok(Self::new(record, etag))
    }

    /// Bind a checkpoint-only root replacement to its exact CAS predecessor.
    pub fn committed_checkpoint(&self, record: RootRecord, etag: ETag) -> Result<Self> {
        self.record.root().require_current_format()?;
        if record.root().generation() != self.record.root().generation()
            || record.root().format() != self.record.root().format()
            || record.root().parent_root_digest() != Some(self.record.digest())
            || record.root().repository_id() != self.record.root().repository_id()
            || record.root().ref_epoch() != self.record.root().ref_epoch()
            || record.root().refs() != self.record.root().refs()
            || record.root().peeled_refs() != self.record.root().peeled_refs()
            || record.root().head() != self.record.root().head()
            || !record.root().capsule_frontier().is_empty()
            || record.root().checkpoint().is_none()
        {
            return Err(contract_error(
                "committed checkpoint root does not replace its exact CAS snapshot",
            ));
        }
        Ok(Self::new(record, etag))
    }

    /// Bind a checkpoint that folds visible per-ref heads into a new root generation.
    pub fn committed_ref_checkpoint(&self, record: RootRecord, etag: ETag) -> Result<Self> {
        self.record.root().require_current_format()?;
        let generation = self
            .record
            .root()
            .generation()
            .checked_add(1)
            .ok_or_else(|| contract_error("root generation overflowed"))?;
        if record.root().generation() != generation
            || record.root().format() != self.record.root().format()
            || record.root().parent_root_digest() != Some(self.record.digest())
            || record.root().repository_id() != self.record.root().repository_id()
            || record.root().ref_epoch() != self.record.root().ref_epoch()
            || record.root().head() != self.record.root().head()
            || !record.root().capsule_frontier().is_empty()
            || record.root().checkpoint().is_none()
        {
            return Err(contract_error(
                "committed ref checkpoint does not extend its exact CAS snapshot",
            ));
        }
        Ok(Self::new(record, etag))
    }

    /// Bind an explicit epoch-rotating format upgrade to its exact CAS predecessor.
    pub fn committed_format_upgrade(&self, record: RootRecord, etag: ETag) -> Result<Self> {
        let before = self.record.root();
        let after = record.root();
        let generation = if after.checkpoint().is_some() {
            before
                .generation()
                .checked_add(1)
                .ok_or_else(|| contract_error("root generation overflowed"))?
        } else {
            before.generation()
        };
        if after.format() != before.format() + 1
            || after.generation() != generation
            || after.parent_root_digest() != Some(self.record.digest())
            || after.repository_id() != before.repository_id()
            || after.ref_epoch() == before.ref_epoch()
            || after.head() != before.head()
            || !after.capsule_frontier().is_empty()
            || after.gc_fence().is_some()
        {
            return Err(contract_error(
                "committed format upgrade does not replace its exact legacy snapshot",
            ));
        }
        Ok(Self::new(record, etag))
    }

    /// Bind a HEAD-only root replacement to its exact CAS predecessor.
    pub fn committed_head(&self, record: RootRecord, etag: ETag) -> Result<Self> {
        self.record.root().require_current_format()?;
        if record.root().generation() != self.record.root().generation()
            || record.root().format() != self.record.root().format()
            || record.root().parent_root_digest() != Some(self.record.digest())
            || record.root().repository_id() != self.record.root().repository_id()
            || record.root().ref_epoch() != self.record.root().ref_epoch()
            || record.root().refs() != self.record.root().refs()
            || record.root().peeled_refs() != self.record.root().peeled_refs()
            || record.root().checkpoint() != self.record.root().checkpoint()
            || record.root().history() != self.record.root().history()
            || record.root().capsule_frontier() != self.record.root().capsule_frontier()
            || record.root().compacted_ref_transactions()
                != self.record.root().compacted_ref_transactions()
            || record.root().gc_fence() != self.record.root().gc_fence()
        {
            return Err(contract_error(
                "committed HEAD root changed published repository state",
            ));
        }
        Ok(Self::new(record, etag))
    }

    /// Bind a GC fence transition that preserves all logical repository state.
    pub fn committed_maintenance(&self, record: RootRecord, etag: ETag) -> Result<Self> {
        self.record.root().require_current_format()?;
        if record.root().generation() != self.record.root().generation()
            || record.root().format() != self.record.root().format()
            || record.root().parent_root_digest() != Some(self.record.digest())
            || record.root().repository_id() != self.record.root().repository_id()
            || record.root().ref_epoch() != self.record.root().ref_epoch()
            || record.root().refs() != self.record.root().refs()
            || record.root().peeled_refs() != self.record.root().peeled_refs()
            || record.root().head() != self.record.root().head()
            || record.root().checkpoint() != self.record.root().checkpoint()
            || record.root().history() != self.record.root().history()
            || record.root().capsule_frontier() != self.record.root().capsule_frontier()
            || record.root().compacted_ref_transactions()
                != self.record.root().compacted_ref_transactions()
        {
            return Err(contract_error(
                "committed maintenance root changed logical repository state",
            ));
        }
        Ok(Self::new(record, etag))
    }

    /// Bind a fenced history-frontier replacement to its exact CAS predecessor.
    pub fn committed_history(&self, record: RootRecord, etag: ETag) -> Result<Self> {
        self.record.root().require_current_format()?;
        if self.record.root().gc_fence().is_none()
            || record.root().generation() != self.record.root().generation()
            || record.root().format() != self.record.root().format()
            || record.root().parent_root_digest() != Some(self.record.digest())
            || record.root().repository_id() != self.record.root().repository_id()
            || record.root().ref_epoch() != self.record.root().ref_epoch()
            || record.root().refs() != self.record.root().refs()
            || record.root().peeled_refs() != self.record.root().peeled_refs()
            || record.root().head() != self.record.root().head()
            || record.root().checkpoint() != self.record.root().checkpoint()
            || record.root().history() == self.record.root().history()
            || record.root().capsule_frontier() != self.record.root().capsule_frontier()
            || record.root().compacted_ref_transactions()
                != self.record.root().compacted_ref_transactions()
            || record.root().gc_fence() != self.record.root().gc_fence()
        {
            return Err(contract_error(
                "committed history root changed non-history repository state",
            ));
        }
        Ok(Self::new(record, etag))
    }

    /// Bind a restore fence that preserves state while retiring old ref heads.
    pub fn committed_restore_fence(&self, record: RootRecord, etag: ETag) -> Result<Self> {
        self.record.root().require_current_format()?;
        if record.root().generation() != self.record.root().generation()
            || record.root().format() != self.record.root().format()
            || record.root().parent_root_digest() != Some(self.record.digest())
            || record.root().repository_id() != self.record.root().repository_id()
            || record.root().ref_epoch() == self.record.root().ref_epoch()
            || record.root().refs() != self.record.root().refs()
            || record.root().peeled_refs() != self.record.root().peeled_refs()
            || record.root().head() != self.record.root().head()
            || record.root().checkpoint() != self.record.root().checkpoint()
            || record.root().history() != self.record.root().history()
            || !record.root().capsule_frontier().is_empty()
            || !record.root().compacted_ref_transactions().is_empty()
            || record.root().gc_fence().is_none()
        {
            return Err(contract_error(
                "committed restore fence changed repository state",
            ));
        }
        Ok(Self::new(record, etag))
    }

    /// Bind an atomic historical restore to its fenced CAS predecessor.
    pub fn committed_restore(&self, record: RootRecord, etag: ETag) -> Result<Self> {
        self.record.root().require_current_format()?;
        let generation = self
            .record
            .root()
            .generation()
            .checked_add(1)
            .ok_or_else(|| contract_error("root generation overflowed"))?;
        if self.record.root().gc_fence().is_none()
            || record.root().generation() != generation
            || record.root().format() != self.record.root().format()
            || record.root().parent_root_digest() != Some(self.record.digest())
            || record.root().repository_id() != self.record.root().repository_id()
            || record.root().ref_epoch() != self.record.root().ref_epoch()
            || record.root().checkpoint().is_none()
            || record.root().history() != self.record.root().history()
            || !record.root().capsule_frontier().is_empty()
            || !record.root().compacted_ref_transactions().is_empty()
            || record.root().gc_fence() != self.record.root().gc_fence()
        {
            return Err(contract_error(
                "committed restore does not replace its exact fenced snapshot",
            ));
        }
        Ok(Self::new(record, etag))
    }
}

/// Create the first root at an empty v2 publication key.
pub async fn create_root(router: &StoreLayout<Store>, record: RootRecord) -> Result<RootSnapshot> {
    record.root().require_current_format()?;
    if record.root().generation() != 0 {
        return Err(contract_error(
            "initial stored root must be generation zero",
        ));
    }
    let etag = router
        .store()
        .create_strict_with_etag(&router.capsule_root_path(), record.bytes().clone())
        .await?;
    Ok(RootSnapshot::new(record, etag))
}

/// Load and verify the single root used by readers and publication CAS.
pub async fn load_root(router: &StoreLayout<Store>) -> Result<RootSnapshot> {
    let (bytes, etag) = router
        .store()
        .get_with_etag_bounded(&router.capsule_root_path(), MAX_ROOT_BYTES)
        .await?;
    RootSnapshot::from_provider_observation(bytes, etag)
}

/// Load and verify one immutable history segment against its authenticated pointer.
pub async fn load_history_segment(
    router: &StoreLayout<Store>,
    pointer: &HistorySegmentPointer,
) -> Result<HistorySegment> {
    let path = router.capsule_history_segment_path(pointer.hash());
    if pointer.size() > MAX_HISTORY_SEGMENT_BYTES {
        return Err(corrupt(&path, "history segment exceeds format byte bounds"));
    }
    router
        .store()
        .read_verified(&path, pointer.size(), None, |bytes| async {
            let segment = HistorySegment::decode(bytes)?;
            let actual = segment.pointer()?;
            if &actual != pointer {
                return Err(corrupt(
                    &path,
                    "history segment does not match its authenticated pointer",
                ));
            }
            Ok(segment)
        })
        .await
}

/// Load an authenticated newest-to-oldest history chain within caller bounds.
pub async fn load_history_chain(
    router: &StoreLayout<Store>,
    newest: &HistorySegmentPointer,
    max_segments: usize,
    max_bytes: u64,
) -> Result<Vec<HistorySegment>> {
    if max_segments == 0 || max_bytes == 0 {
        return Err(contract_error("history chain bounds must be non-zero"));
    }
    let mut pointer = Some(newest.clone());
    let mut hashes = BTreeSet::new();
    let mut total_bytes = 0_u64;
    let mut segments = Vec::new();
    while let Some(current) = pointer {
        if segments.len() == max_segments {
            return Err(contract_error("history chain exceeds its segment limit"));
        }
        if !hashes.insert(current.hash().to_owned()) {
            return Err(contract_error("history chain is cyclic"));
        }
        total_bytes = total_bytes
            .checked_add(current.size())
            .ok_or_else(|| contract_error("history chain byte count overflowed"))?;
        if total_bytes > max_bytes {
            return Err(contract_error("history chain exceeds its byte limit"));
        }
        let segment = load_history_segment(router, &current).await?;
        pointer = segment.previous().cloned();
        segments.push(segment);
    }
    Ok(segments)
}

/// Load and verify a checkpoint's visibility body and external catalog commitment.
///
/// Catalog pages remain cold until lookup or explicit full materialization.
pub async fn load_layered_checkpoint(
    router: &StoreLayout<Store>,
    pointer: &super::CheckpointPointer,
    maximum_bytes: u64,
) -> Result<LayeredCheckpoint> {
    let format_limit = super::layered::checkpoint_maximum_bytes(pointer.format())
        .ok_or_else(|| contract_error("checkpoint pointer format is unsupported"))?;
    let checkpoint_limit = maximum_bytes.min(format_limit);
    if pointer.size() > checkpoint_limit {
        return Err(MetadataError::CheckpointSize {
            bytes: pointer.size(),
            maximum: checkpoint_limit,
        });
    }
    let path = router.capsule_checkpoint_path(pointer.hash());
    let (bytes, _) = router
        .store()
        .get_with_etag_bounded(&path, pointer.size())
        .await?;
    let pointer = pointer.clone();
    super::decode::run(move || {
        let checkpoint = LayeredCheckpoint::decode(bytes)?;
        if !checkpoint.matches_pointer(&pointer)? {
            return Err(corrupt(
                &path,
                "layered checkpoint does not match its authenticated pointer",
            ));
        }
        let total = checkpoint.encoded_metadata_bytes()?;
        if total > maximum_bytes {
            return Err(MetadataError::CheckpointSize {
                bytes: total,
                maximum: maximum_bytes,
            });
        }
        Ok(checkpoint)
    })
    .await
}

/// Load and authenticate only the footer of one layered checkpoint.
pub async fn load_layered_checkpoint_control(
    router: &StoreLayout<Store>,
    pointer: &super::CheckpointPointer,
) -> Result<LayeredCheckpoint> {
    let format_limit = super::layered::checkpoint_maximum_bytes(pointer.format())
        .ok_or_else(|| contract_error("checkpoint pointer format is unsupported"))?;
    super::root::validate_checkpoint_pointer(pointer)?;
    if pointer.size() > format_limit
        || pointer.control_size() > super::layered::MAX_CHECKPOINT_FOOTER_BYTES as u64 + 48
    {
        return Err(corrupt(
            &router.capsule_checkpoint_path(pointer.hash()),
            "checkpoint control exceeds format byte bounds",
        ));
    }
    // A checkpoint without catalog or visibility sections is entirely footer.
    // Its valid control range starts at zero; only an empty range is invalid.
    if pointer.control_size() == 0 {
        return Err(corrupt(
            &router.capsule_checkpoint_path(pointer.hash()),
            "layered checkpoint pointer does not name a control suffix",
        ));
    }
    let path = router.capsule_checkpoint_path(pointer.hash());
    router
        .store()
        .read_verified(
            &path,
            pointer.size(),
            Some(pointer.control_offset()..pointer.size()),
            |bytes| async {
                let checkpoint = LayeredCheckpoint::decode_control(
                    bytes,
                    pointer.size(),
                    pointer.control_offset(),
                    pointer.hash(),
                    pointer.footer_hash(),
                )?;
                if !checkpoint.matches_pointer(pointer)? {
                    return Err(corrupt(
                        &path,
                        "layered checkpoint control does not match its authenticated pointer",
                    ));
                }
                Ok(checkpoint)
            },
        )
        .await
}

/// Load and verify one immutable capsule run against its authenticated pointer.
pub async fn load_capsule_run(
    router: &StoreLayout<Store>,
    pointer: &super::CapsulePointer,
) -> Result<CapsuleRun> {
    load_run(router, pointer).await
}

/// Load one run's authenticated footer and control sections without reading its Git payload.
pub async fn load_capsule_run_control(
    router: &StoreLayout<Store>,
    pointer: &super::CapsulePointer,
) -> Result<(CapsuleRunControl, Vec<CapsuleControl>)> {
    let control = load_run_suffix(router, pointer).await?;
    let path = router.capsule_path(pointer.hash());
    let detached = load_detached_control_sections(router, &path, pointer.size(), &control).await?;
    super::decode::run(move || {
        let capsules = control.materialize_capsules_with_external_controls(&detached)?;
        Ok((control, capsules))
    })
    .await
}

async fn load_run_suffix(
    router: &StoreLayout<Store>,
    pointer: &super::CapsulePointer,
) -> Result<CapsuleRunControl> {
    super::root::validate_capsule_pointer(pointer)?;
    router
        .retain_capsule(pointer.hash(), pointer.size())
        .await?;
    let path = router.capsule_path(pointer.hash());
    router
        .store()
        .read_verified(
            &path,
            pointer.size(),
            Some(pointer.control_offset()..pointer.size()),
            |suffix| async {
                if suffix.len() as u64 != pointer.control_size() {
                    return Err(corrupt(&path, "capsule control read is truncated"));
                }
                let control = CapsuleRunControl::decode_suffix(
                    suffix,
                    pointer.size(),
                    pointer.hash(),
                    pointer.level(),
                    pointer.transaction_ids(),
                    pointer.newest_base_root_digest(),
                )?;
                if control.footer_hash() != pointer.footer_hash() {
                    return Err(corrupt(
                        &path,
                        "capsule pointer footer hash does not match the authenticated run suffix",
                    ));
                }
                Ok(control)
            },
        )
        .await
}

/// Authenticate a small leaf's complete placement hints while keeping visibility paged.
/// The caller admits the aggregate suffix bytes before starting concurrent reads.
pub async fn load_capsule_run_fetch_control(
    router: &StoreLayout<Store>,
    pointer: &super::CapsulePointer,
) -> Result<(CapsuleRunControl, Vec<CapsuleControl>)> {
    if pointer.level() != 0 || pointer.control_size() > crate::pages::READ_AHEAD_BYTES {
        return load_capsule_run_git_control(router, pointer).await;
    }
    let control = load_run_suffix(router, pointer).await?;
    if let Some(admission) = control.admission() {
        // Full admission decoding verifies canonical counts. Bind them to
        // the pack directory too, just as the paged count reader does.
        let mut counts = vec![0_u64; control.git_packs().len()];
        for (_, members) in admission.entries() {
            for &member in members {
                counts[member as usize] += 1;
            }
        }
        if counts
            .iter()
            .zip(control.git_packs())
            .any(|(count, pack)| *count != pack.object_count())
        {
            return Err(corrupt(
                &router.capsule_path(pointer.hash()),
                "capsule member counts do not match its authenticated pack directory",
            ));
        }
    }
    let capsules = control.materialize_capsules_with_paged_visibility(router, None)?;
    Ok((control, capsules))
}

/// Load complete reference controls while validating admission counts through authenticated pages.
///
/// OID admission stays undecoded; large admission regions remain paged.
/// Reference reconciliation still validates complete visibility edits.
pub async fn load_capsule_run_git_control(
    router: &StoreLayout<Store>,
    pointer: &super::CapsulePointer,
) -> Result<(CapsuleRunControl, Vec<CapsuleControl>)> {
    load_run_git_control(router, pointer, None).await
}

// Catalog capture can coalesce small visibility bodies within admitted headroom.
// Git reconciliation may group dense tip proofs. Both paths keep Git
// payloads cold and authenticate each selected page.
pub(super) async fn load_run_git_control(
    router: &StoreLayout<Store>,
    pointer: &super::CapsulePointer,
    read_ahead: Option<&std::sync::atomic::AtomicU64>,
) -> Result<(CapsuleRunControl, Vec<CapsuleControl>)> {
    super::root::validate_capsule_pointer(pointer)?;
    router
        .retain_capsule(pointer.hash(), pointer.size())
        .await?;
    let path = router.capsule_path(pointer.hash());
    // A publication leaf can share one control read with its small admission
    // pages. Compacted histories retain selected-member paging.
    let control = if pointer.level() == 0
        && pointer.control_size() <= crate::pages::READ_AHEAD_BYTES
    {
        let start = pointer.control_offset();
        let path = &path;
        router
            .store()
            .read_verified(
                path,
                pointer.size(),
                Some(start..pointer.size()),
                |body| async move {
                    if body.len() as u64 != pointer.control_size() {
                        return Err(corrupt(path, "capsule control read is truncated"));
                    }
                    let trailer_start = body
                        .len()
                        .saturating_sub(CapsuleRunControl::trailer_bytes() as usize);
                    let range = CapsuleRunControl::footer_range(&body[trailer_start..], pointer)?;
                    let offset = (range.start - start) as usize;
                    let control = CapsuleRunControl::decode_footer(body.slice(offset..), pointer)?;
                    verify_run_admission(router, path, &control, Some(body.slice(..offset)))
                        .await?;
                    Ok(control)
                },
            )
            .await?
    } else {
        let start = pointer
            .size()
            .checked_sub(CapsuleRunControl::trailer_bytes())
            .ok_or_else(|| corrupt(&path, "capsule run is shorter than its trailer"))?;
        let range = router
            .store()
            .read_retained(&path, start..pointer.size(), |trailer| async move {
                CapsuleRunControl::footer_range(&trailer, pointer)
            })
            .await?;
        let control = router
            .store()
            .read_verified(&path, pointer.size(), Some(range), |footer| async {
                CapsuleRunControl::decode_footer(footer, pointer)
            })
            .await?;
        verify_run_admission(router, &path, &control, None).await?;
        control
    };
    // A rejected edge response must not consume the caller's visibility headroom.
    let capsules = control.materialize_capsules_with_paged_visibility(router, read_ahead)?;
    Ok((control, capsules))
}

async fn verify_run_admission(
    router: &StoreLayout<Store>,
    path: &object_store::path::Path,
    control: &CapsuleRunControl,
    prefetched: Option<bytes::Bytes>,
) -> Result<()> {
    if let Some(mut reader) =
        control.admission_reader(router, super::run::MAX_RUN_FOOTER_BYTES as u64)?
    {
        if let Some(body) = prefetched {
            reader.prefetch(body)?;
        }
        let counts = reader.counts(router.store()).await?;
        if counts.len() != control.git_packs().len()
            || counts
                .iter()
                .zip(control.git_packs())
                .any(|(count, member)| *count != member.object_count())
        {
            return Err(corrupt(
                path,
                "capsule member counts do not match its authenticated pack directory",
            ));
        }
    }
    Ok(())
}

async fn load_detached_control_sections(
    router: &StoreLayout<Store>,
    path: &object_store::path::Path,
    source_size: u64,
    control: &CapsuleRunControl,
) -> Result<BTreeMap<(String, CapsuleSectionKind), bytes::Bytes>> {
    let ranges = control
        .capsule_locations()
        .iter()
        .flat_map(|location| location.detached_controls())
        .collect::<Vec<_>>();
    futures_util::stream::iter(ranges.into_iter().map(|(hash, kind, range)| async move {
        let end = range
            .offset()
            .checked_add(range.length())
            .ok_or_else(|| corrupt(path, "detached capsule control range overflows"))?;
        let bytes = router
            .store()
            .read_verified(path, source_size, Some(range.offset()..end), |bytes| {
                let range = &range;
                async move {
                    if bytes.len() as u64 != range.length()
                        || blake3::hash(&bytes).to_hex().as_str() != range.blake3()
                    {
                        return Err(corrupt(
                            path,
                            "detached capsule control range does not match its commitment",
                        ));
                    }
                    Ok(bytes)
                }
            })
            .await?;
        Ok(((hash, kind), bytes))
    }))
    .buffer_unordered(8)
    .try_collect()
    .await
}

/// Load the complete authenticated pointer catalog named by one v2 root.
pub async fn load_pointer_catalog(router: &StoreLayout<Store>) -> Result<PointerCatalog> {
    let snapshot = load_root(router).await?;
    load_pointer_catalog_from_root(router, &snapshot).await
}

/// Load the complete pointer catalog from an already verified v2 root.
pub async fn load_pointer_catalog_from_root(
    router: &StoreLayout<Store>,
    snapshot: &RootSnapshot,
) -> Result<PointerCatalog> {
    super::catalog_capture::materialize_from_root(router, snapshot).await
}

/// Capture one stable, epoch-filtered ref-head view and its committed activations.
///
/// Rejects mismatched object identities, activation records and uncommitted base
/// heads. Concurrent changes retry with bounded backoff on a Tokio runtime.
pub async fn capture_ref_heads(
    router: &StoreLayout<Store>,
    root: &super::RepositoryRoot,
) -> Result<(Vec<CapsuleRefHead>, BTreeSet<String>)> {
    // Read-only callers need heads and activations without retaining provider
    // receipts. Both APIs share capture and authority validation.
    let snapshot = capture_ref_head_snapshot(router, root).await?;
    Ok(snapshot.into_heads())
}

/// Load individually observed ref heads for push discovery.
///
/// This is not a stable reader snapshot. Publishers must resolve activations,
/// re-read edited heads, validate expected old values and publish through CAS.
pub async fn load_ref_heads_for_push(
    router: &StoreLayout<Store>,
    root: &super::RepositoryRoot,
) -> Result<Vec<CapsuleRefHead>> {
    let origin = super::ref_head::cache::origin(router);
    let (cached, objects) = futures_util::try_join!(
        load_checkpoint_ref_heads(router, root, origin.as_deref()),
        list_ref_head_objects(router),
    )?;
    let scope = origin.map(|_| ref_head_scope(root));
    Ok(load_ref_head_bodies(router, &objects, &cached, scope, None)
        .await?
        .into_iter()
        .map(|(_, head, _)| head)
        .collect())
}

/// Stable ref-head bodies and provider tokens; activation outcomes are never persisted.
///
/// Snapshots that follow each other share every head that did not move.
pub struct RefHeadSnapshot {
    heads: Vec<Arc<CapsuleRefHead>>,
    active: Arc<BTreeSet<String>>,
    identities: Vec<ETag>,
    repository_id: String,
    ref_epoch: String,
    origin: Option<String>,
    /// Digest of the listing behind this snapshot, if an equal one proves it current.
    listed: Option<[u8; 32]>,
}

/// The ref-head objects of one repository, as its origin listed them.
pub struct RefHeadListing(Vec<ObjectMeta>);

impl RefHeadListing {
    /// List the ref heads at `router`. This can overlap the read of the root.
    pub async fn read(router: &StoreLayout<Store>) -> Result<Self> {
        list_ref_head_objects(router).await.map(Self)
    }

    /// Return a complete listing or decline once the caller's head budget is exceeded.
    pub async fn read_bounded(router: &StoreLayout<Store>, limit: usize) -> Result<Option<Self>> {
        let prefix = router.capsule_ref_heads_prefix();
        let limit = limit.min(MAX_CAPSULE_REF_HEADS);
        let Some(mut objects) = router.store().list_prefix_bounded(&prefix, limit).await? else {
            return Ok(None);
        };
        objects.sort_unstable_by(|left, right| left.location.cmp(&right.location));
        Ok(Some(Self(objects)))
    }
}

impl RefHeadSnapshot {
    /// Capture the refs of `root`, starting from a `listing` of the same origin.
    ///
    /// The snapshot rests on another listing that begins after this call, so `listing`
    /// can be older than `root`.
    pub async fn capture_listed(
        router: &StoreLayout<Store>,
        root: &super::RepositoryRoot,
        listing: RefHeadListing,
        recent: Option<&CommittedActivations>,
    ) -> Result<Self> {
        capture_ref_head_snapshot_inner(router, root, None, recent, Some(listing))
            .await?
            .resolve_history(router, root)
            .await
    }

    /// Whether `listing` proves that no ref moved since this capture.
    ///
    /// Both must come from the same origin, under the same root.
    #[must_use]
    pub fn is_current(&self, listing: &RefHeadListing) -> bool {
        self.listed.is_some() && self.listed == listing_digest(&listing.0)
    }

    /// Identify the captured heads only when every body has a strong identity
    /// and every referenced activation has committed. Compare within one
    /// placement and root. This does not establish freshness or retain sources.
    #[must_use]
    pub fn settled_listing_digest(&self) -> Option<[u8; 32]> {
        self.listed
    }

    /// Capture physical heads and activation outcomes for tip advertisement only.
    /// Resolve history on this same origin and root before reading objects.
    pub async fn capture_for_advertisement(
        router: &StoreLayout<Store>,
        root: &super::RepositoryRoot,
    ) -> Result<Self> {
        capture_ref_head_snapshot_inner(router, root, None, None, None).await
    }

    /// Load the visible immutable pages without repeating mutable discovery.
    pub async fn resolve_history(
        mut self,
        router: &StoreLayout<Store>,
        root: &super::RepositoryRoot,
    ) -> Result<Self> {
        let active = &self.active;
        let mut incomplete = Vec::new();
        for head in &mut self.heads {
            if head.lacks_history(root, active)? {
                incomplete.push(Arc::make_mut(head));
            }
        }
        // Each page of a ref names the one before it. Other refs need not wait for them.
        let pages = HistoryPages::default();
        futures_util::stream::iter(incomplete.into_iter().map(Ok))
            .try_for_each_concurrent(32, |head| {
                head.resolve_history_through(&pages, router, root, active)
            })
            .await?;
        Ok(self)
    }

    fn into_heads(self) -> (Vec<CapsuleRefHead>, BTreeSet<String>) {
        let heads = self.heads.into_iter().map(Arc::unwrap_or_clone);
        (heads.collect(), Arc::unwrap_or_clone(self.active))
    }

    /// Layer publications that a durable log accepted before the origin shows them.
    ///
    /// Supply `accepted` in log order. Each ref joins its chain at the transaction
    /// this capture shows, which skips entries the origin already holds. Fails if
    /// a ref shows a transaction outside its chain: something else moved it.
    pub fn with_accepted<'a>(
        &self,
        root: &super::RepositoryRoot,
        accepted: impl IntoIterator<Item = &'a AcceptedPublication>,
    ) -> Result<Self> {
        let mut heads = self.heads.clone();
        let mut unjoined = BTreeSet::new();
        for publication in accepted {
            if publication.ref_epoch != self.ref_epoch {
                return Err(contract_error(
                    "accepted publication belongs to another ref epoch",
                ));
            }
            let transaction = publication.transaction_id()?;
            for moved in &publication.refs {
                let name = moved.name.as_str();
                let position = heads.binary_search_by(|head| head.ref_name().cmp(name));
                let previous = position
                    .ok()
                    .map(|index| heads[index].visible(&self.active));
                let shown = previous.and_then(|state| state.transaction_id());
                if shown == Some(transaction) {
                    unjoined.remove(name);
                } else if shown == moved.predecessor.as_deref() {
                    let next = CapsuleRefHead::accepted(root, previous, publication, moved)?;
                    unjoined.remove(name);
                    match position {
                        Ok(index) => heads[index] = Arc::new(next),
                        Err(index) => heads.insert(index, Arc::new(next)),
                    }
                } else {
                    unjoined.insert(name);
                }
            }
        }
        if let Some(name) = unjoined.first() {
            return Err(contract_error(format!(
                "origin moved {name} outside its accepted publications"
            )));
        }
        Ok(Self {
            heads,
            active: Arc::clone(&self.active),
            repository_id: self.repository_id.clone(),
            ref_epoch: self.ref_epoch.clone(),
            // Accepted heads have no provider identity to bind a body cache.
            identities: Vec::new(),
            origin: None,
            listed: None,
        })
    }

    /// Return the validated current-epoch heads in canonical ref-name order.
    #[must_use]
    pub fn heads(&self) -> &[Arc<CapsuleRefHead>] {
        &self.heads
    }

    /// Refs that moved since `earlier`, a capture of the same root.
    ///
    /// `None` unless every ref only extended the history that `earlier` shows.
    /// Read the whole capture then, which also names what is wrong with it.
    #[must_use]
    pub fn extended_since<'a>(
        &'a self,
        earlier: &Self,
        root: &super::RepositoryRoot,
    ) -> Option<Vec<super::ExtendedRef<'a>>> {
        if self.active != earlier.active || self.ref_epoch != earlier.ref_epoch {
            return None;
        }
        let mut shown = earlier.heads.iter().peekable();
        let mut extended = Vec::new();
        for head in &self.heads {
            let previous = shown.next_if(|previous| {
                Arc::ptr_eq(previous, head) || previous.ref_name() == head.ref_name()
            });
            if previous.is_some_and(|previous| Arc::ptr_eq(previous, head)) {
                continue;
            }
            let state = head.visible(&self.active);
            let previous = previous.map(|head| head.visible(&self.active));
            if previous != Some(state) {
                extended.push(super::ExtendedRef::new(
                    root,
                    head.ref_name(),
                    previous,
                    state,
                )?);
            }
        }
        // Both lists are in name order, so a head that vanished is still waiting here.
        shown.next().is_none().then_some(extended)
    }

    /// Return freshly resolved committed activations for this capture only.
    #[must_use]
    pub fn active(&self) -> &BTreeSet<String> {
        &self.active
    }

    /// Encode a bounded checkpoint cache without preserving activation outcomes.
    pub fn checkpoint_cache(&self) -> Result<Option<super::RefHeadCache>> {
        let Some(origin) = &self.origin else {
            return Ok(None);
        };
        super::RefHeadCache::capture(
            origin.clone(),
            &self.repository_id,
            &self.ref_epoch,
            self.heads
                .iter()
                .zip(&self.identities)
                .map(|(head, identity)| {
                    (
                        head.as_ref(),
                        identity.e_tag.as_deref(),
                        identity.version.as_deref(),
                    )
                }),
        )
    }
}

/// Capture a stable inventory, reusing only bodies with matching physical identities.
pub async fn capture_ref_head_snapshot(
    router: &StoreLayout<Store>,
    root: &super::RepositoryRoot,
) -> Result<RefHeadSnapshot> {
    RefHeadSnapshot::capture_for_advertisement(router, root)
        .await?
        .resolve_history(router, root)
        .await
}

/// Advertise stable ref values without walking the immutable history of every branch.
pub async fn capture_ref_tips(
    router: &StoreLayout<Store>,
    root: &super::RepositoryRoot,
) -> Result<super::RefTips> {
    let snapshot = capture_ref_head_snapshot_inner(router, root, None, None, None).await?;
    super::materialize_ref_tips(root, &snapshot.heads, &snapshot.active)
}

/// Bounded owner projection of terminal transactions. Hints never supply data.
#[derive(Default)]
pub struct CommittedActivations(tokio::sync::watch::Sender<Option<Selection>>);

struct Selection {
    layout: StoreLayout<Store>,
    entries: BTreeMap<String, Arc<tokio::sync::Mutex<Option<super::CapsuleTransactionRecord>>>>,
    // Only the last locally confirmed CAS also proves the immutable marker.
    published: Option<(String, super::CapsuleTransactionRecord)>,
}

impl Selection {
    fn matches(&self, layout: &StoreLayout<Store>) -> bool {
        self.layout.repo_prefix() == layout.repo_prefix()
            && Arc::ptr_eq(self.layout.store().inner(), layout.store().inner())
    }
}

impl CommittedActivations {
    /// Limit reuse to recent decisions from this exact physical repository.
    pub fn select(&self, layout: &StoreLayout<Store>, recent: Vec<String>) {
        self.0.send_modify(|state| {
            let mut entries = BTreeMap::new();
            let old = state.as_mut().filter(|old| old.matches(layout));
            let mut published = None;
            if let Some(old) = old {
                published = old.published.take();
                for id in recent.into_iter().take(64) {
                    let entry = old.entries.remove(&id).unwrap_or_default();
                    entries.insert(id, entry);
                }
            } else {
                entries.extend(recent.into_iter().take(64).map(|id| (id, Arc::default())));
            }
            *state = Some(Selection {
                layout: layout.clone(),
                published: published
                    .filter(|(_, record)| entries.contains_key(record.activation_id())),
                entries,
            });
        });
    }

    /// Retain the exact terminal record after a successful provider CAS, matching
    /// immutable marker and ref epoch check. Never supply a pending Cell decision.
    pub fn record_published(
        &self,
        layout: &StoreLayout<Store>,
        root: &super::RepositoryRoot,
        record: super::CapsuleTransactionRecord,
    ) {
        if record.status() != super::CapsuleTransactionStatus::Committed {
            return;
        }
        let published = Some((root.ref_epoch().to_owned(), record));
        self.0.send_modify(|state| {
            if let Some(selection) = state.as_mut().filter(|entry| entry.matches(layout)) {
                selection.published = published;
            } else {
                *state = Some(Selection {
                    layout: layout.clone(),
                    entries: BTreeMap::new(),
                    published,
                });
            }
        });
    }

    /// Match a freshly read predecessor to a commit with both storage proofs.
    /// This never supplies the ref head or its conditional write token.
    pub fn confirms(&self, layout: &StoreLayout<Store>, head: &CapsuleRefHead) -> bool {
        let Some(id) = head.prepared_activation_id() else {
            return false;
        };
        self.0
            .borrow()
            .as_ref()
            .filter(|selection| selection.matches(layout))
            .and_then(|selection| selection.published.as_ref())
            .is_some_and(|(epoch, record)| {
                epoch == head.ref_epoch()
                    && record.activation_id() == id
                    && head
                        .visible(&BTreeSet::from([id.to_owned()]))
                        .transaction_id()
                        .is_some_and(|transaction| record.matches_ref(head.ref_name(), transaction))
            })
    }

    /// Capture fresh ref inventories, reusing only previously verified commits.
    pub async fn capture(
        &self,
        layout: &StoreLayout<Store>,
        root: &super::RepositoryRoot,
    ) -> Result<RefHeadSnapshot> {
        capture_ref_head_snapshot_inner(layout, root, None, Some(self), None)
            .await?
            .resolve_history(layout, root)
            .await
    }
}

/// Capture refs with a cumulative body-read budget and no checkpoint-cache reads.
///
/// Limits cover physical heads and referenced activation records across all retries.
/// This observational read performs no admission, repair, or immutable payload reads.
pub async fn capture_ref_heads_bounded(
    router: &StoreLayout<Store>,
    root: &super::RepositoryRoot,
    max_heads: usize,
    max_body_bytes: u64,
) -> Result<(Vec<CapsuleRefHead>, BTreeSet<String>)> {
    let budget = RefCaptureBudget {
        max_heads,
        remaining: std::sync::atomic::AtomicU64::new(max_body_bytes),
    };
    let snapshot = capture_ref_head_snapshot_inner(router, root, Some(&budget), None, None).await?;
    Ok(snapshot.into_heads())
}

struct RefCaptureBudget {
    max_heads: usize,
    remaining: std::sync::atomic::AtomicU64,
}

impl RefCaptureBudget {
    fn remaining(&self) -> u64 {
        self.remaining.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn consume(&self, bytes: u64) -> Result<()> {
        self.remaining
            .try_update(
                std::sync::atomic::Ordering::Relaxed,
                std::sync::atomic::Ordering::Relaxed,
                |remaining| remaining.checked_sub(bytes),
            )
            .map(|_| ())
            .map_err(|_| contract_error("capsule ref capture body budget exceeded"))
    }
}

async fn capture_ref_head_snapshot_inner(
    router: &StoreLayout<Store>,
    root: &super::RepositoryRoot,
    budget: Option<&RefCaptureBudget>,
    recent: Option<&CommittedActivations>,
    listed: Option<RefHeadListing>,
) -> Result<RefHeadSnapshot> {
    // A checkpoint, retained GET or preceding attempt can supply a body. The
    // fresh listing must still identify it before reuse. Empty tokens
    // and S3's mutable null version do not identify content; always GET those
    // bodies again unless an ETag identifies them. Preparing transactions must always be read again.
    let origin = super::ref_head::cache::origin(router);
    // Diagnostics deliberately use physical heads; the derived checkpoint cache
    // would consume an immutable payload outside their explicit control budget.
    // Bodies are reused only when the listing names the same identity, so the
    // cache read can overlap the first listing instead of adding a round trip.
    let (mut previous, mut before) = futures_util::try_join!(
        async {
            match budget {
                Some(_) => Ok(BTreeMap::new()),
                None => load_checkpoint_ref_heads(router, root, origin.as_deref()).await,
            }
        },
        async {
            match listed {
                Some(RefHeadListing(objects)) => Ok(objects),
                None => list_ref_head_objects_bounded(router, budget).await,
            }
        },
    )?;
    let scope = origin
        .as_ref()
        .filter(|_| budget.is_none())
        .map(|_| ref_head_scope(root));
    for attempt in 0_u32..32 {
        // Independent writers need not settle within eight short probes. Keep
        // a finite retry bound and reuse the preceding final inventory; success
        // still needs matching identities and freshly resolved activations.
        if attempt > 0 {
            let delay = std::time::Duration::from_millis(10_u64 << (attempt - 1).min(4));
            tokio::time::sleep(delay).await;
        }
        let loaded = load_ref_head_bodies(router, &before, &previous, scope, budget).await?;
        let matched = loaded
            .iter()
            .all(|(object, _, etag)| listed_version_matches(object, etag));
        previous = loaded
            .into_iter()
            .map(|(object, head, etag)| (object.location, (head, etag)))
            .collect();
        if !matched {
            before = list_ref_head_objects_bounded(router, budget).await?;
            continue;
        }
        // Restore retires old ref heads without deleting them. Filter before
        // resolving activations: retired records cannot authorize catalog data
        // or require dependencies that no longer belong to this root's epoch.
        let mut heads = previous
            .values()
            .map(|(head, _)| head)
            .filter(|head| head.ref_epoch() == root.ref_epoch())
            .cloned()
            .collect::<Vec<_>>();
        heads.sort_unstable_by(|left, right| left.ref_name().cmp(right.ref_name()));
        let active = resolve_referenced_activations_inner(router, &heads, budget, recent).await?;
        let after = list_ref_head_objects_bounded(router, budget).await?;
        if before != after {
            before = after;
            continue;
        }
        for head in &heads {
            let visible = head.visible(&active);
            let base_oid = root.refs().get(head.ref_name()).map(String::as_str);
            if visible.transaction_id().is_none() && visible.oid() != base_oid {
                return Err(corrupt(
                    &router.capsule_ref_head_path(&capsule_ref_name_key(head.ref_name())),
                    "capsule ref head without a transaction differs from the compacted root",
                ));
            }
        }
        let identities = heads
            .iter()
            .map(|head| {
                previous
                    .remove(&router.capsule_ref_head_path(&capsule_ref_name_key(head.ref_name())))
                    .map(|(_, identity)| identity)
                    .ok_or_else(|| contract_error("captured head has no provider receipt"))
            })
            .collect::<Result<Vec<_>>>()?;
        // A committed activation stays committed. Any other can still change without
        // its head, so only a new capture tells what it became.
        let is_settled = heads
            .iter()
            .filter_map(CapsuleRefHead::prepared_activation_id)
            .all(|id| active.contains(id));
        return Ok(RefHeadSnapshot {
            heads: heads.into_iter().map(Arc::new).collect(),
            active: Arc::new(active),
            identities,
            repository_id: root.repository_id().to_owned(),
            ref_epoch: root.ref_epoch().to_owned(),
            origin,
            listed: listing_digest(&before).filter(|_| is_settled),
        });
    }
    Err(contract_error(
        "capsule ref snapshot changed during every bounded capture attempt",
    ))
}

type RefHeadBodies = BTreeMap<object_store::path::Path, (CapsuleRefHead, ETag)>;

async fn load_checkpoint_ref_heads(
    router: &StoreLayout<Store>,
    root: &super::RepositoryRoot,
    origin: Option<&str>,
) -> Result<RefHeadBodies> {
    let cached = match (
        root.checkpoint()
            .and_then(|pointer| pointer.ref_heads.as_ref()),
        origin,
    ) {
        (Some(cache), Some(origin)) if cache.origin == origin => {
            let checkpoint = root
                .checkpoint()
                .ok_or_else(|| contract_error("ref-head cache has no checkpoint"))?;
            cache.validate(checkpoint.control_offset())?;
            let range = &cache.range;
            router
                .store()
                .read_retained(
                    &router.capsule_checkpoint_path(checkpoint.hash()),
                    range.offset()..range.offset() + range.length(),
                    |bytes| async move { cache.verify(bytes) },
                )
                .await?
                .heads(router, root)?
        }
        _ => BTreeMap::new(),
    };
    Ok(cached)
}

// The transport and path are bound by Store. Separate the same physical
// keys across repository replacement and restore, even with coincident tokens.
fn ref_head_scope(root: &super::RepositoryRoot) -> [u8; 32] {
    let mut hash = blake3::Hasher::new_derive_key("crab ref head capture v1");
    hash.update(root.repository_id().as_bytes());
    hash.update(root.ref_epoch().as_bytes());
    *hash.finalize().as_bytes()
}

async fn load_ref_head_bodies(
    router: &StoreLayout<Store>,
    objects: &[ObjectMeta],
    cached: &RefHeadBodies,
    scope: Option<[u8; 32]>,
    budget: Option<&RefCaptureBudget>,
) -> Result<Vec<(ObjectMeta, CapsuleRefHead, ETag)>> {
    futures_util::stream::iter(objects.iter().cloned().map(|object| {
        let identified = super::ref_head::cache::identifies_body(
            object.e_tag.as_deref(),
            object.version.as_deref(),
        );
        let cached = cached
            .get(&object.location)
            .filter(|(_, etag)| identified && listed_version_matches(&object, etag))
            .cloned();
        async move {
            let decode = |bytes: &[u8]| {
                let head = CapsuleRefHead::decode(bytes)?;
                if router.capsule_ref_head_path(&capsule_ref_name_key(head.ref_name()))
                    != object.location
                {
                    return Err(corrupt(
                        &object.location,
                        "capsule ref-head key does not match its ref name",
                    ));
                }
                Ok(head)
            };
            let store = router.store();
            let (head, etag) = if let Some(cached) = cached {
                cached
            } else if let Some(budget) = budget {
                budget.consume(object.size)?;
                let (bytes, etag) = store
                    .get_with_etag_bounded(&object.location, object.size)
                    .await?;
                (decode(&bytes)?, etag)
            } else if let Some(scope) = scope.filter(|_| identified) {
                store
                    .read_retained_body(
                        &object.location,
                        scope,
                        |size, etag| size == object.size && listed_version_matches(&object, etag),
                        decode,
                    )
                    .await?
            } else {
                let (bytes, etag) = store.get_with_etag(&object.location).await?;
                (decode(&bytes)?, etag)
            };
            Ok((object, head, etag))
        }
    }))
    .buffer_unordered(32)
    .try_collect()
    .await
}

async fn list_ref_head_objects(router: &StoreLayout<Store>) -> Result<Vec<ObjectMeta>> {
    list_ref_head_objects_bounded(router, None).await
}

async fn list_ref_head_objects_bounded(
    router: &StoreLayout<Store>,
    budget: Option<&RefCaptureBudget>,
) -> Result<Vec<ObjectMeta>> {
    let limit = budget.map_or(MAX_CAPSULE_REF_HEADS, |budget| budget.max_heads);
    RefHeadListing::read_bounded(router, limit)
        .await?
        .map(|listing| listing.0)
        .ok_or_else(|| contract_error("capsule ref-head limit exceeded"))
}

/// Identify a listing whose objects all name their bodies.
///
/// Every write of a ref head has its own transaction, so no head returns to an earlier
/// body. Equal listings therefore show that nothing changed between them, even if their
/// pages were read at different times.
fn listing_digest(objects: &[ObjectMeta]) -> Option<[u8; 32]> {
    let mut hash = blake3::Hasher::new_derive_key("crab ref head listing v1");
    for object in objects {
        let (etag, version) = (object.e_tag.as_deref(), object.version.as_deref());
        if !super::ref_head::cache::identifies_body(etag, version) {
            return None;
        }
        for part in [Some(object.location.as_ref()), etag, version] {
            hash.update(
                &part
                    .map_or(u64::MAX, |part| part.len() as u64)
                    .to_le_bytes(),
            );
            hash.update(part.unwrap_or_default().as_bytes());
        }
    }
    Some(*hash.finalize().as_bytes())
}

fn listed_version_matches(object: &ObjectMeta, etag: &ETag) -> bool {
    object
        .e_tag
        .as_ref()
        .is_none_or(|listed| etag.e_tag.as_ref() == Some(listed))
        && object
            .version
            .as_ref()
            .is_none_or(|listed| etag.version.as_ref() == Some(listed))
}

/// Validate referenced activation records and select those committed for these heads.
///
/// Callers filter retired epochs before resolving activations so stale heads
/// cannot introduce authority or demand retired dependencies.
pub async fn resolve_referenced_activations(
    router: &StoreLayout<Store>,
    heads: &[CapsuleRefHead],
) -> Result<BTreeSet<String>> {
    resolve_referenced_activations_inner(router, heads, None, None).await
}

async fn resolve_referenced_activations_inner(
    router: &StoreLayout<Store>,
    heads: &[CapsuleRefHead],
    budget: Option<&RefCaptureBudget>,
    recent: Option<&CommittedActivations>,
) -> Result<BTreeSet<String>> {
    let referenced = heads
        .iter()
        .filter_map(CapsuleRefHead::prepared_activation_id)
        .map(str::to_owned)
        .collect::<BTreeSet<_>>();
    futures_util::stream::iter(referenced.into_iter().map(|activation_id| async move {
        let path = router.capsule_transaction_path(&activation_id);
        // A cache hit still needs to match every currently listed ref. Neither
        // the Cell hint nor an old head grants membership in a group.
        let (published, slot) = recent
            .and_then(|selected| {
                let selection = selected.0.borrow();
                let selection = selection
                    .as_ref()
                    .filter(|selection| selection.matches(router))?;
                let published = selection
                    .published
                    .as_ref()
                    .filter(|(epoch, record)| {
                        record.activation_id() == activation_id
                            && heads.first().is_some_and(|head| head.ref_epoch() == epoch)
                    })
                    .map(|(_, record)| record.clone());
                Some((published, selection.entries.get(&activation_id).cloned()))
            })
            .unwrap_or_default();
        // Advertisements and validations can race the first origin read.
        // Serialize only this activation. A cancelled or preparing read leaves
        // the slot empty so the next reader consults storage again.
        let mut slot = match &slot {
            Some(slot) => Some(slot.lock().await),
            None => None,
        };
        let record = if let Some(record) = published {
            record
        } else if let Some(record) = slot.as_deref().and_then(Option::as_ref) {
            record.clone()
        } else {
            let (body, _) = router
                .store()
                .get_with_etag_bounded(
                    &path,
                    budget.map_or(super::MAX_CAPSULE_TRANSACTION_RECORD_BYTES, |budget| {
                        budget
                            .remaining()
                            .min(super::MAX_CAPSULE_TRANSACTION_RECORD_BYTES)
                    }),
                )
                .await?;
            if let Some(budget) = budget {
                budget.consume(body.len() as u64)?;
            }
            super::CapsuleTransactionRecord::decode(&body)?
        };
        if record.activation_id() != activation_id {
            return Err(corrupt(
                &path,
                "transaction record does not match its activation key",
            ));
        }
        if heads.iter().any(|head| {
            head.prepared_activation_id() == Some(activation_id.as_str())
                && head
                    .visible(&BTreeSet::from([activation_id.clone()]))
                    .transaction_id()
                    .is_none_or(|id| !record.matches_ref(head.ref_name(), id))
        }) {
            return Err(corrupt(
                &path,
                "transaction record does not match its prepared ref heads",
            ));
        }
        let committed = record.status() == super::CapsuleTransactionStatus::Committed;
        if committed && let Some(slot) = slot.as_deref_mut() {
            slot.get_or_insert(record);
        }
        Ok::<_, MetadataError>((activation_id, committed))
    }))
    .buffer_unordered(if budget.is_some() { 1 } else { 32 })
    .try_filter_map(
        |(activation_id, committed)| async move { Ok(committed.then_some(activation_id)) },
    )
    .try_collect()
    .await
}

async fn load_run(
    router: &StoreLayout<Store>,
    pointer: &super::CapsulePointer,
) -> Result<CapsuleRun> {
    super::root::validate_capsule_pointer(pointer)?;
    let path = router.capsule_path(pointer.hash());
    // Complete views still need resident capsule bytes. Keep their transport
    // on the shared range engine so a large seed cannot serialize the clone.
    let bytes = router
        .store()
        .get_immutable_bounded(&path, pointer.size())
        .await?;
    let pointer = pointer.clone();
    super::decode::run(move || {
        let run = CapsuleRun::decode(bytes)?;
        if run.hash() != pointer.hash()
            || run.bytes().len() as u64 != pointer.size()
            || run.level() != pointer.level()
            || run.transaction_ids() != pointer.transaction_ids()
            || run.newest_base_root_digest() != pointer.newest_base_root_digest()
            || run.control_offset() != pointer.control_offset()
            || run.control_size() != pointer.control_size()
            || run.footer_hash() != pointer.footer_hash()
        {
            return Err(corrupt(
                &path,
                "capsule run does not match its authenticated pointer",
            ));
        }
        Ok(run)
    })
    .await
}

fn corrupt(path: &object_store::path::Path, reason: impl Into<String>) -> MetadataError {
    MetadataError::CorruptObject {
        path: path.to_string(),
        reason: reason.into(),
    }
}

fn contract_error(reason: impl Into<String>) -> crate::error::MetadataError {
    crate::error::MetadataError::CapsuleContract {
        record: "stored root",
        reason: reason.into(),
    }
}
