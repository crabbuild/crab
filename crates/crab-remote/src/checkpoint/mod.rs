//! Verified Git-pack consolidation for capsule-protocol checkpoints.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Instant;

use bytes::Bytes;
use crab_git::incoming_pack::{MAX_OUTSIDE_BASES, PreparePackError};
use crab_git::pack::VerifiedPackIdentity;
use crab_git::repack::{GeometricRepackedPack, RepackSource};
use crab_metadata::capsule_protocol::{
    CapsuleGitPack, CatalogInput, LayeredCheckpoint, LayeredObjectMember,
    LayeredVisibilitySnapshot, PackLayer, PackSourceDescriptor, load_layered_checkpoint_control,
    source_catalog_digest,
};
#[cfg(test)]
use crab_metadata::capsule_protocol::{PackMemberDescriptor, PackRange, PackSourceKind};
use crab_storage::{Store, StoreLayout};
use crab_write::capsule_protocol::RootTransitionObserver;
use tokio_util::sync::CancellationToken;

use crate::prepare::BranchHistory;

mod base_verification;
use base_verification::BASE_VERIFICATION_BYTES;
mod format_upgrade;
pub use format_upgrade::upgrade_repository_format;
mod merge_plan;
use merge_plan::{
    admission_merges, maintenance_merge, merge_limit, repack_merges, room_for_full_copies,
};
mod scratch;
pub use scratch::{
    maintenance_is_due, repack_capsule_checkpoint_from_receipt_with_scratch_limit,
    repack_capsule_checkpoint_from_root_with_scratch_limit,
};
mod source_order;

const LAYERED_MAX_PHYSICAL_SOURCES: usize = 64;
// One run can expand to hundreds of local packs; bound clone/index work after roll-up.
const LAYERED_PACK_MEMBER_TARGET: usize = 8;
// Physical maintenance is bounded independently of logical checkpointing.
// The format's source-count and footer-byte bounds can require admission roll-up.
const LAYERED_SUFFIX_BYTE_BUDGET: u64 = 512 * 1024 * 1024;
// For callers that do not measure the disk behind their temporary directory.
const UNMEASURED_SCRATCH: u64 = u64::MAX;
// Each takes some room in memory, and a merge can need thousands.
const OBJECTS_READ_TOGETHER: usize = 256;

/// What the publisher of a checkpoint adds to the view that it captured.
#[derive(Clone, Copy, Default)]
pub struct Publisher<'a> {
    /// Learns of each root replacement at its exact CAS.
    pub observer: Option<&'a dyn RootTransitionObserver>,
    /// The history of a branch that one push brought. It makes maintenance publish a
    /// checkpoint, which then records some of its commits as older tips of the branch,
    /// unless that was rewritten since.
    pub history: Option<&'a BranchHistory>,
    /// Whether this publisher answers all reads of the repository. The checkpoint
    /// then leaves out hints that only clients of its own bytes use.
    pub answers_reads: bool,
}

/// Publication status and logical pack-body work completed by maintenance.
///
/// Body counts exclude metadata, sidecars, external-base resolution, readback
/// verification and transport retries. Writes count replacement bodies submitted
/// to verified immutable publication, including an already-present identical
/// object. A lost root CAS retains the work counts with `published = false`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CheckpointOutcome {
    /// Whether this pass replaced the root, independently of work already done.
    pub published: bool,
    /// Distinct selected pack bodies installed for consolidation.
    pub pack_bytes_read: u64,
    /// Replacement pack bodies submitted to verified immutable publication.
    pub pack_bytes_written: u64,
}

impl CheckpointOutcome {
    /// Combine the work of consecutive logical and physical maintenance passes.
    pub fn combine(self, next: Self) -> Result<Self, CheckpointError> {
        Ok(Self {
            published: self.published || next.published,
            pack_bytes_read: self
                .pack_bytes_read
                .checked_add(next.pack_bytes_read)
                .ok_or(CheckpointError::AccountingOverflow)?,
            pack_bytes_written: self
                .pack_bytes_written
                .checked_add(next.pack_bytes_written)
                .ok_or(CheckpointError::AccountingOverflow)?,
        })
    }
}

/// Pending publications that background maintenance folds into a checkpoint.
#[derive(Clone, Copy)]
struct Due {
    threshold: u32,
    bytes: u64,
}

impl Due {
    fn is_met(self, publications: u64, bytes: u64, has_checkpoint: bool) -> bool {
        if publications == 0 {
            return self.threshold == 0 && !has_checkpoint;
        }
        publications >= u64::from(self.threshold) || bytes >= self.bytes
    }
}

struct LayeredConsolidation {
    sources: Vec<PackSourceDescriptor>,
    member_oids: BTreeMap<String, Vec<Vec<[u8; 20]>>>,
    work: CheckpointOutcome,
}

/// Independent maintenance phases and the last successfully published inventory.
///
/// Inventory excludes concurrent ref-head changes not captured by this pass.
/// If neither phase publishes, it describes the original caller's view.
#[derive(Debug, Clone, Copy)]
pub struct MaintenanceOutcome {
    /// Logical publication, including any source-limit admission work.
    pub checkpointed: CheckpointOutcome,
    /// Independently published physical suffix replacement.
    pub repacked: CheckpointOutcome,
    /// Distinct pack bodies in this pass's resulting inventory.
    pub packs_after: usize,
    /// Total authenticated pack-body bytes in that inventory.
    pub bytes_after: u64,
}

/// One atomic interactive repack and its resulting pinned inventory.
#[derive(Debug, Clone, Copy)]
pub struct CapsuleRepackOutcome {
    /// Body work and publication status for this pass.
    pub work: CheckpointOutcome,
    /// Distinct pack bodies in the published inventory, or the input inventory on CAS loss.
    pub packs_after: usize,
    /// Authenticated pack-body bytes in that inventory.
    pub bytes_after: u64,
}

/// Logical checkpoint work and the exact immutable metadata committed by its CAS.
///
/// Retaining this receipt permits physical maintenance to reuse validated metadata.
/// Consumers must bind the checkpoint to its committed root before using it.
#[derive(Debug, Default)]
pub struct CheckpointPublication {
    /// Work completed even when a competing root replacement wins publication.
    pub work: CheckpointOutcome,
    /// The exact committed root and its complete, authenticated checkpoint.
    pub committed: Option<(
        crab_metadata::capsule_protocol::RootSnapshot,
        LayeredCheckpoint,
    )>,
}

/// Failure while producing a complete replacement Git-pack inventory.
#[derive(Debug, thiserror::Error)]
pub enum CheckpointError {
    #[error("checkpoint pack-body accounting overflowed")]
    AccountingOverflow,
    #[error("checkpoint consolidation cancelled")]
    Cancelled,
    #[error("capsule repository read failed")]
    Read(#[source] crab_read::ReadError),
    #[error("Git pack consolidation failed")]
    Repack(#[from] crab_git::repack::RepackError),
    #[error("Git pack evidence failed")]
    Pack(#[from] crab_git::pack::PackError),
    #[error("checkpoint metadata failed")]
    Metadata(#[from] crab_metadata::error::MetadataError),
    #[error("checkpoint source inventory encoding failed")]
    SourceInventoryRecord(#[from] serde_json::Error),
    #[error("checkpoint writer admission failed")]
    Coordination(#[from] crab_coordination::CoordinationError),
    #[error("checkpoint storage failed")]
    Storage(#[from] crab_storage::StorageError),
    #[error("checkpoint publication failed")]
    Write(#[from] crab_write::WriteError),
    #[error("checkpoint file I/O failed")]
    Io(#[from] std::io::Error),
    #[error("checkpoint worker failed")]
    Worker(#[from] tokio::task::JoinError),
    #[error("temporary Git repository initialization failed: {stderr}")]
    GitInit { stderr: String },
    #[error("checkpoint output exceeds the {maximum}-byte limit")]
    OutputLimit { maximum: u64 },
    #[error(
        "checkpoint has too many pack sources ({sources}) and no neighbours fit a {maximum}-byte merge"
    )]
    Capacity { sources: usize, maximum: u64 },
    #[error("a merge must store objects in full, and {room} bytes of scratch are too few for them")]
    ScratchLimit { room: u64 },
    #[error("checkpoint pack path has no canonical content identifier: {path}")]
    InvalidPackPath { path: PathBuf },
}

impl CheckpointError {
    /// Whether the pass lacked merge capacity or scratch space.
    ///
    /// Nothing was published and stored data is intact. A retry can succeed once
    /// maintenance or an operator has made room.
    #[must_use]
    pub fn is_out_of_capacity(&self) -> bool {
        use std::io::ErrorKind::{QuotaExceeded, StorageFull};

        matches!(self, Self::Capacity { .. } | Self::ScratchLimit { .. })
            || std::iter::successors(std::error::Error::source(self), |error| error.source())
                .filter_map(|error| error.downcast_ref::<std::io::Error>())
                .any(|error| matches!(error.kind(), StorageFull | QuotaExceeded))
    }
}

impl From<crab_read::ReadError> for CheckpointError {
    fn from(error: crab_read::ReadError) -> Self {
        // Intake can cancel before the next phase check. Keep that outcome
        // recognizable by maintenance owners instead of reporting a read failure.
        match error {
            crab_read::ReadError::Cancelled => Self::Cancelled,
            other => Self::Read(other),
        }
    }
}

/// Compact a capsule repository once its immutable frontier reaches `threshold`.
///
/// The root and every ref position remain pinned through publication. A
/// concurrent root replacement is benign: its owner won publication and a
/// later maintenance pass can retry from that newer authority. Pack bodies are
/// copied only when the sources exceed the format limit. New sources then merge
/// with each other, and older packs join only if that leaves too many.
pub async fn publish_capsule_checkpoint(
    layout: &StoreLayout<Store>,
    threshold: u32,
    maximum_bytes: u64,
    cancel: &CancellationToken,
) -> Result<CheckpointOutcome, CheckpointError> {
    let publisher = Publisher::default();
    Ok(
        publish_capsule_checkpoint_observed(layout, threshold, maximum_bytes, cancel, publisher)
            .await?
            .work,
    )
}

/// Publish a logical checkpoint while retaining its exact committed metadata.
///
/// Admission, cancellation and root CAS rules match [`publish_capsule_checkpoint`].
/// A CAS loss yields no receipt; retaining metadata never confers publication authority.
/// Merges stay within `maximum_scratch_bytes`, the free space the caller can spare,
/// except those that shrink an oversized footer.
pub async fn publish_capsule_checkpoint_with_receipt(
    layout: &StoreLayout<Store>,
    threshold: u32,
    maximum_bytes: u64,
    maximum_scratch_bytes: u64,
    cancel: &CancellationToken,
) -> Result<CheckpointPublication, CheckpointError> {
    publish_due_checkpoint(
        layout,
        threshold,
        maximum_bytes,
        maximum_scratch_bytes,
        cancel,
        Publisher::default(),
    )
    .await
}

/// Publish one logical checkpoint on behalf of `publisher`.
pub async fn publish_capsule_checkpoint_observed(
    layout: &StoreLayout<Store>,
    threshold: u32,
    maximum_bytes: u64,
    cancel: &CancellationToken,
    publisher: Publisher<'_>,
) -> Result<CheckpointPublication, CheckpointError> {
    publish_due_checkpoint(
        layout,
        threshold,
        maximum_bytes,
        UNMEASURED_SCRATCH,
        cancel,
        publisher,
    )
    .await
}

async fn publish_due_checkpoint(
    layout: &StoreLayout<Store>,
    threshold: u32,
    maximum_bytes: u64,
    maximum_scratch_bytes: u64,
    cancel: &CancellationToken,
    publisher: Publisher<'_>,
) -> Result<CheckpointPublication, CheckpointError> {
    check_cancelled(cancel)?;
    let started = Instant::now();
    let root = crab_write::capsule_protocol::open_root(layout).await?;
    let (pending, _, capture) =
        crab_read::capsule_protocol::CapsuleRepositoryCapture::inspect(layout.clone(), root)
            .await?;
    check_cancelled(cancel)?;
    // Another owner may already have checkpointed the caller's backlog. Ref heads
    // bound its size from above, so rule a small one out before reading history.
    if pending < u64::from(threshold) {
        return Ok(CheckpointPublication::default());
    }
    let capture = Box::pin(capture).await?;
    check_cancelled(cancel)?;
    // The bound can overcount. Keep that same capture, but leave metadata cold
    // when its logical suffix is small.
    if capture.capsule_count()? < u64::from(threshold) {
        return Ok(CheckpointPublication::default());
    }
    let limits = crab_read::capsule_protocol::CapsuleReadLimits {
        max_capsule_bytes: maximum_bytes,
        max_frontier_bytes: maximum_bytes,
    };
    let view = capture.metadata_view(limits).await?;
    checkpoint_phase("capture", started);
    checkpoint_publication_from_view(
        layout,
        &view,
        threshold,
        maximum_bytes,
        maximum_scratch_bytes,
        cancel,
        publisher,
    )
    .await
}

/// Run logical checkpointing followed by independently pinned physical maintenance.
///
/// Background owners use this pass even below the frontier threshold so a
/// previously interrupted physical repack can finish without another push.
/// Foreground admission must call [`publish_capsule_checkpoint`] instead.
/// Merges stay within `maximum_scratch_bytes`, the free space the caller can spare,
/// except those that shrink an oversized footer.
pub async fn maintain_capsule_repository(
    layout: &StoreLayout<Store>,
    threshold: u32,
    maximum_bytes: u64,
    maximum_scratch_bytes: u64,
    cancel: &CancellationToken,
) -> Result<CheckpointOutcome, CheckpointError> {
    let due = Due {
        threshold,
        bytes: u64::MAX,
    };
    maintain_repository(
        layout,
        due,
        maximum_bytes,
        maximum_scratch_bytes,
        cancel,
        Publisher::default(),
    )
    .await
}

/// Run both phases of [`maintain_capsule_repository`] on behalf of `publisher`.
///
/// Fewer publications than `threshold` get a checkpoint once they take `due_bytes`.
/// Without it, a few large ones can grow past what this pass and readers can open.
pub async fn maintain_capsule_repository_observed(
    layout: &StoreLayout<Store>,
    threshold: u32,
    due_bytes: u64,
    maximum_bytes: u64,
    cancel: &CancellationToken,
    publisher: Publisher<'_>,
) -> Result<CheckpointOutcome, CheckpointError> {
    let due = Due {
        threshold,
        bytes: due_bytes,
    };
    maintain_repository(
        layout,
        due,
        maximum_bytes,
        UNMEASURED_SCRATCH,
        cancel,
        publisher,
    )
    .await
}

async fn maintain_repository(
    layout: &StoreLayout<Store>,
    due: Due,
    maximum_bytes: u64,
    maximum_scratch_bytes: u64,
    cancel: &CancellationToken,
    publisher: Publisher<'_>,
) -> Result<CheckpointOutcome, CheckpointError> {
    check_cancelled(cancel)?;
    let root = crab_write::capsule_protocol::open_root(layout).await?;
    let stored = root.record().root().checkpoint().cloned();
    let capture =
        crab_read::capsule_protocol::CapsuleRepositoryCapture::from_root(layout.clone(), root)
            .await?;
    check_cancelled(cancel)?;
    let activity = capture.activity()?;
    let logical_due = publisher.history.is_some()
        || due.is_met(
            activity.capsule_count(),
            activity.frontier_bytes(),
            stored.is_some(),
        );
    // Most passes have nothing to do, which refs and the checkpoint's footer
    // tell. Complete metadata lists every object that a ref reaches, so to open
    // it first would cost more after each push than the push itself.
    if !logical_due {
        let limit = merge_limit(maximum_bytes, maximum_scratch_bytes);
        let merge = match &stored {
            Some(pointer) => {
                let checkpoint = load_layered_checkpoint_control(layout, pointer).await?;
                maintenance_merge(checkpoint.sources(), limit)?
            }
            None => None,
        };
        if merge.is_none() {
            return Ok(CheckpointOutcome::default());
        }
    }
    let view = capture
        .metadata_view(crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: maximum_bytes,
            max_frontier_bytes: maximum_bytes,
        })
        .await?;
    let outcome = maintain_from_view(
        layout,
        &view,
        due,
        maximum_bytes,
        maximum_scratch_bytes,
        cancel,
        publisher,
    )
    .await?;
    outcome.checkpointed.combine(outcome.repacked)
}

/// Maintain a pinned view, retaining successful publication receipts between phases.
///
/// Each phase keeps its own root CAS. Reusing the exact committed root and
/// checkpoint avoids rereads without folding newer ref heads or trusting a
/// later, unrelated root. Uncertain publication still fails in the writer.
pub async fn maintain_capsule_repository_from_view(
    layout: &StoreLayout<Store>,
    view: &crab_read::capsule_protocol::CapsuleRepositoryView,
    threshold: u32,
    maximum_bytes: u64,
    cancel: &CancellationToken,
) -> Result<MaintenanceOutcome, CheckpointError> {
    let due = Due {
        threshold,
        bytes: u64::MAX,
    };
    maintain_from_view(
        layout,
        view,
        due,
        maximum_bytes,
        UNMEASURED_SCRATCH,
        cancel,
        Publisher::default(),
    )
    .await
}

async fn maintain_from_view(
    layout: &StoreLayout<Store>,
    view: &crab_read::capsule_protocol::CapsuleRepositoryView,
    due: Due,
    maximum_bytes: u64,
    maximum_scratch_bytes: u64,
    cancel: &CancellationToken,
    publisher: Publisher<'_>,
) -> Result<MaintenanceOutcome, CheckpointError> {
    check_cancelled(cancel)?;
    let logical_due = publisher.history.is_some()
        || due.is_met(
            view.capsule_count()?,
            view.frontier_bytes(),
            view.layered_checkpoint().is_some(),
        );
    let logical = if logical_due {
        publish_checkpoint(
            layout,
            view,
            CatalogInput::Durable(
                prepare_capsule_catalog_from_view(layout, view, maximum_bytes)
                    .await?
                    .map(Box::new),
            ),
            maximum_bytes,
            maximum_scratch_bytes,
            cancel,
            publisher,
        )
        .await?
    } else {
        CheckpointPublication::default()
    };
    check_cancelled(cancel)?;
    let limits = crab_read::capsule_protocol::CapsuleReadLimits {
        max_capsule_bytes: maximum_bytes,
        max_frontier_bytes: maximum_bytes,
    };
    let retained = logical.committed.or_else(|| {
        // Once logical publication loses its CAS, this root is already stale.
        // Keep completed work counts, but do not build another doomed replacement.
        if logical_due {
            return None;
        }
        view.layered_checkpoint()
            .map(|checkpoint| (view.root_snapshot().clone(), checkpoint.clone()))
    });
    let compacted = retained
        .map(|(root, checkpoint)| {
            crab_read::capsule_protocol::compacted_view_from_checkpoint(
                layout, root, checkpoint, limits,
            )
        })
        .transpose()?;
    let physical = match compacted.as_ref() {
        Some(compacted) => {
            repack_checkpoint_from_view(
                layout,
                compacted,
                maximum_bytes,
                maximum_scratch_bytes,
                cancel,
                // The checkpoint that this phase replaces has it already.
                Publisher {
                    history: None,
                    ..publisher
                },
            )
            .await?
        }
        None => CheckpointPublication::default(),
    };
    let published = physical
        .committed
        .map(|(root, checkpoint)| {
            crab_read::capsule_protocol::compacted_view_from_checkpoint(
                layout, root, checkpoint, limits,
            )
        })
        .transpose()?;
    let inventory = published
        .as_ref()
        .or(compacted.as_ref().filter(|_| logical.work.published))
        .unwrap_or(view);
    Ok(MaintenanceOutcome {
        checkpointed: logical.work,
        repacked: physical.work,
        packs_after: inventory.git_pack_count(),
        bytes_after: inventory.git_pack_bytes()?,
    })
}

fn repack_plan(
    view: &crab_read::capsule_protocol::CapsuleRepositoryView,
    sources: &[PackSourceDescriptor],
    maximum_bytes: u64,
) -> Result<Vec<Range<usize>>, CheckpointError> {
    repack_merges(
        sources,
        existing_sources(view),
        merge_limit(maximum_bytes, UNMEASURED_SCRATCH),
    )
}

/// Sum the compressed Git member bytes that a repack would merge, excluding sidecars.
///
/// Pass the same `maximum_bytes` as [`repack_capsule_repository_from_view`].
pub fn repack_input_bytes(
    view: &crab_read::capsule_protocol::CapsuleRepositoryView,
    maximum_bytes: u64,
) -> Result<u64, CheckpointError> {
    let sources = checkpoint_sources(view)?;
    repack_plan(view, &sources, maximum_bytes)?
        .into_iter()
        .flat_map(|range| &sources[range])
        .try_fold(0_u64, |total, source| {
            total
                .checked_add(source.compressed_bytes()?)
                .ok_or(CheckpointError::AccountingOverflow)
        })
}

/// Checkpoint and geometrically compact one pinned view with a single root CAS.
///
/// Interactive repack has one publication boundary. Background maintenance
/// retains its independently cancellable logical and physical phases.
pub async fn repack_capsule_repository_from_view(
    layout: &StoreLayout<Store>,
    view: &crab_read::capsule_protocol::CapsuleRepositoryView,
    maximum_bytes: u64,
    cancel: &CancellationToken,
) -> Result<CapsuleRepackOutcome, CheckpointError> {
    check_cancelled(cancel)?;
    let sources = checkpoint_sources(view)?;
    let merges = repack_plan(view, &sources, maximum_bytes)?;
    let logical_due = !sources.is_empty() && view.capsule_count()? > 0;
    let mut publication = CheckpointPublication::default();
    if logical_due || !merges.is_empty() {
        let catalog = prepare_capsule_catalog_from_view(layout, view, maximum_bytes).await?;
        publication = merge_and_publish(
            layout,
            view,
            sources,
            merges,
            CatalogInput::Durable(catalog.map(Box::new)),
            MergePolicy::new(maximum_bytes, UNMEASURED_SCRATCH, cancel),
            Publisher::default(),
        )
        .await?;
    }

    let limits = crab_read::capsule_protocol::CapsuleReadLimits {
        max_capsule_bytes: maximum_bytes,
        max_frontier_bytes: maximum_bytes,
    };
    let published = publication
        .committed
        .map(|(root, checkpoint)| {
            crab_read::capsule_protocol::compacted_view_from_checkpoint(
                layout, root, checkpoint, limits,
            )
        })
        .transpose()?;
    let inventory = published.as_ref().unwrap_or(view);
    Ok(CapsuleRepackOutcome {
        work: publication.work,
        packs_after: inventory.git_pack_count(),
        bytes_after: inventory.git_pack_bytes()?,
    })
}

/// Compact one already authenticated repository view when its frontier is due.
///
/// Reusing the caller's pinned view avoids a second mutable-root and ref-head
/// capture. Publication still compares against that exact root, so concurrent
/// writers either win cleanly or leave this maintenance pass as a no-op.
/// The view must retain complete pack-member admission from the metadata entry
/// point; a Git query view deliberately omits that maintenance proof.
pub async fn publish_capsule_checkpoint_from_view(
    layout: &StoreLayout<Store>,
    view: &crab_read::capsule_protocol::CapsuleRepositoryView,
    threshold: u32,
    maximum_bytes: u64,
    cancel: &CancellationToken,
) -> Result<CheckpointOutcome, CheckpointError> {
    Ok(checkpoint_publication_from_view(
        layout,
        view,
        threshold,
        maximum_bytes,
        UNMEASURED_SCRATCH,
        cancel,
        Publisher::default(),
    )
    .await?
    .work)
}

async fn checkpoint_publication_from_view(
    layout: &StoreLayout<Store>,
    view: &crab_read::capsule_protocol::CapsuleRepositoryView,
    threshold: u32,
    maximum_bytes: u64,
    maximum_scratch_bytes: u64,
    cancel: &CancellationToken,
    publisher: Publisher<'_>,
) -> Result<CheckpointPublication, CheckpointError> {
    check_cancelled(cancel)?;
    if view.capsule_count()? < u64::from(threshold) {
        return Ok(CheckpointPublication::default());
    }
    let started = Instant::now();
    let catalog = CatalogInput::Durable(
        prepare_capsule_catalog_from_view(layout, view, maximum_bytes)
            .await?
            .map(Box::new),
    );
    checkpoint_phase("catalog", started);
    // A foreground push still holds its generation and GC leases. Pin the
    // publication separately so their futures do not carry the entire root CAS.
    Box::pin(publish_checkpoint(
        layout,
        view,
        catalog,
        maximum_bytes,
        maximum_scratch_bytes,
        cancel,
        publisher,
    ))
    .await
}

/// Publish one checkpoint from a pinned view with a replacement pointer catalog.
///
/// The caller must make every external object named by `catalog` durable and
/// verify its complete dependency closure before calling. The view must retain
/// complete pack-member admission from the metadata entry point. Publication
/// retains the captured ref frontier and succeeds only against its exact root.
/// Replacement catalogs must retain every exact literal OID/length from the
/// captured view; native recipe rewrites do not change ordinary Git intent.
pub async fn publish_capsule_checkpoint_with_catalog_from_view(
    layout: &StoreLayout<Store>,
    view: &crab_read::capsule_protocol::CapsuleRepositoryView,
    catalog: crab_metadata::capsule_protocol::PointerCatalog,
    maximum_bytes: u64,
    cancel: &CancellationToken,
) -> Result<CheckpointOutcome, CheckpointError> {
    Ok(publish_checkpoint(
        layout,
        view,
        CatalogInput::New(catalog),
        maximum_bytes,
        UNMEASURED_SCRATCH,
        cancel,
        Publisher::default(),
    )
    .await?
    .work)
}

/// Publish one checkpoint with a durable catalog prepared from the same captured view.
///
/// The caller verifies the catalog's complete dependency closure and retains GC
/// admission through visibility. Reusing prepared pages avoids folding captured
/// deltas a second time; publication still compares the exact root and ref heads.
/// The replacement must retain all captured literal OID/length evidence.
pub async fn publish_capsule_checkpoint_with_catalog_root_from_view(
    layout: &StoreLayout<Store>,
    view: &crab_read::capsule_protocol::CapsuleRepositoryView,
    catalog: Option<crab_metadata::capsule_protocol::CheckpointCatalog>,
    maximum_bytes: u64,
    cancel: &CancellationToken,
) -> Result<CheckpointOutcome, CheckpointError> {
    Ok(publish_checkpoint(
        layout,
        view,
        CatalogInput::Durable(catalog.map(Box::new)),
        maximum_bytes,
        UNMEASURED_SCRATCH,
        cancel,
        Publisher::default(),
    )
    .await?
    .work)
}

/// Prepare durable catalog pages for one captured maintenance view without publishing a checkpoint.
///
/// The caller retains the view's sources under GC admission until publication.
/// New pages are verified before returning; a ref-only capture reuses its root.
pub async fn prepare_capsule_catalog_from_view(
    layout: &StoreLayout<Store>,
    view: &crab_read::capsule_protocol::CapsuleRepositoryView,
    maximum_bytes: u64,
) -> Result<Option<crab_metadata::capsule_protocol::CheckpointCatalog>, CheckpointError> {
    view.root().root().require_current_format()?;
    prepare_catalog_from_view(layout, view, maximum_bytes).await
}

async fn prepare_catalog_from_view(
    layout: &StoreLayout<Store>,
    view: &crab_read::capsule_protocol::CapsuleRepositoryView,
    maximum_bytes: u64,
) -> Result<Option<crab_metadata::capsule_protocol::CheckpointCatalog>, CheckpointError> {
    if view.has_catalog_deltas()? {
        let delta = view.visible_pointer_catalog_delta().await?;
        let existing = view
            .layered_checkpoint()
            .and_then(LayeredCheckpoint::catalog);
        let catalog = crab_metadata::capsule_protocol::fold_checkpoint_catalog(
            layout,
            existing,
            std::slice::from_ref(&delta),
            if maximum_bytes == 0 {
                u64::MAX
            } else {
                maximum_bytes
            },
        )
        .await?;
        return Ok(catalog);
    }
    // The checkpoint freezes prior replay precedence. Reuse only when every
    // newly selected control lacks a catalog delta, even if other refs moved.
    Ok(view
        .layered_checkpoint()
        .and_then(LayeredCheckpoint::catalog)
        .cloned())
}

async fn publish_checkpoint(
    layout: &StoreLayout<Store>,
    view: &crab_read::capsule_protocol::CapsuleRepositoryView,
    catalog: CatalogInput,
    maximum_bytes: u64,
    maximum_scratch_bytes: u64,
    cancel: &CancellationToken,
    publisher: Publisher<'_>,
) -> Result<CheckpointPublication, CheckpointError> {
    view.root().root().require_current_format()?;
    check_cancelled(cancel)?;
    let sources = checkpoint_sources(view)?;
    if sources.is_empty() {
        return Ok(CheckpointPublication::default());
    }
    let merges = admission_merges(
        &sources,
        existing_sources(view),
        merge_limit(maximum_bytes, maximum_scratch_bytes),
    )?;
    let policy = MergePolicy::new(maximum_bytes, maximum_scratch_bytes, cancel);
    merge_and_publish(layout, view, sources, merges, catalog, policy, publisher).await
}

/// Publish `sources` as one checkpoint after replacing each planned range.
async fn merge_and_publish(
    layout: &StoreLayout<Store>,
    view: &crab_read::capsule_protocol::CapsuleRepositoryView,
    sources: Vec<PackSourceDescriptor>,
    merges: Vec<Range<usize>>,
    catalog: CatalogInput,
    policy: MergePolicy<'_>,
    publisher: Publisher<'_>,
) -> Result<CheckpointPublication, CheckpointError> {
    view.root().root().require_current_format()?;
    let started = Instant::now();
    let merged = merge_sources(layout, view, sources, merges, policy).await?;
    let mut member_oids = view.capsule_run_member_oids().clone();
    member_oids.extend(merged.member_oids);
    checkpoint_phase("source_admission", started);
    let mut publication = publish_layered_sources(
        layout,
        view,
        merged.sources,
        member_oids,
        catalog,
        PublicationPolicy {
            maximum_bytes: policy.maximum_bytes,
            cancel: policy.cancel,
            allow_footer_consolidation: true,
            upgrade_epoch: None,
            publisher,
        },
    )
    .await?;
    publication.work = merged.work.combine(publication.work)?;
    Ok(publication)
}

/// Checkpointed sources, which [`checkpoint_sources`] lists before newer ones.
fn existing_sources(view: &crab_read::capsule_protocol::CapsuleRepositoryView) -> usize {
    view.layered_checkpoint()
        .map_or(0, |checkpoint| checkpoint.sources().len())
}

/// All sources of a view, in an order that lets neighbours merge.
///
/// The base of a delta is in the delta's own source or in an earlier one.
fn checkpoint_sources(
    view: &crab_read::capsule_protocol::CapsuleRepositoryView,
) -> Result<Vec<PackSourceDescriptor>, CheckpointError> {
    let existing = view
        .layered_checkpoint()
        .map_or(&[][..], LayeredCheckpoint::sources);
    let mut sources = unique_sources(existing.iter().chain(view.capsule_run_sources()).cloned());
    let pending = sources.split_off(existing.len());
    sources.extend(source_order::bases_first(view, pending)?);
    Ok(sources)
}

/// Keep the first entry of each source, so delta bases stay before their users.
fn unique_sources(
    sources: impl IntoIterator<Item = PackSourceDescriptor>,
) -> Vec<PackSourceDescriptor> {
    let mut listed = BTreeSet::new();
    sources
        .into_iter()
        .filter(|source| listed.insert(source.object_hash().to_owned()))
        .collect()
}

/// Repack one bounded group of neighbouring sources in a published checkpoint.
///
/// Newer per-ref heads are neither folded nor rewritten. The replacement keeps
/// the checkpoint's refs, transaction positions and history, and uses its exact
/// root CAS token. A stale root loses publication without exposing partial state.
pub async fn repack_capsule_checkpoint_from_root(
    layout: &StoreLayout<Store>,
    root: crab_metadata::capsule_protocol::RootSnapshot,
    maximum_bytes: u64,
    cancel: &CancellationToken,
) -> Result<CheckpointOutcome, CheckpointError> {
    check_cancelled(cancel)?;
    if root.record().root().checkpoint().is_none() {
        return Ok(CheckpointOutcome::default());
    }
    let view = crab_read::capsule_protocol::open_compacted_view_from_root(
        layout,
        root,
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: maximum_bytes,
            max_frontier_bytes: maximum_bytes,
        },
    )
    .await?;
    Ok(repack_checkpoint_from_view(
        layout,
        &view,
        maximum_bytes,
        UNMEASURED_SCRATCH,
        cancel,
        Publisher::default(),
    )
    .await?
    .work)
}

async fn repack_checkpoint_from_view(
    layout: &StoreLayout<Store>,
    view: &crab_read::capsule_protocol::CapsuleRepositoryView,
    maximum_bytes: u64,
    maximum_scratch_bytes: u64,
    cancel: &CancellationToken,
    publisher: Publisher<'_>,
) -> Result<CheckpointPublication, CheckpointError> {
    check_cancelled(cancel)?;
    let checkpoint = view.layered_checkpoint().ok_or_else(|| {
        layered_admission_error("physical maintenance requires a layered checkpoint")
    })?;
    let limit = merge_limit(maximum_bytes, maximum_scratch_bytes);
    let Some(merge) = maintenance_merge(checkpoint.sources(), limit)? else {
        return Ok(CheckpointPublication::default());
    };
    let publication = merge_and_publish(
        layout,
        view,
        checkpoint.sources().to_vec(),
        vec![merge],
        CatalogInput::Durable(checkpoint.catalog().cloned().map(Box::new)),
        MergePolicy::new(maximum_bytes, maximum_scratch_bytes, cancel),
        publisher,
    )
    .await;
    match publication {
        // Nothing needs this merge yet, so its packs can stay as they are.
        Err(CheckpointError::ScratchLimit { .. }) => Ok(CheckpointPublication::default()),
        publication => publication,
    }
}

struct PublicationPolicy<'a> {
    maximum_bytes: u64,
    cancel: &'a CancellationToken,
    allow_footer_consolidation: bool,
    upgrade_epoch: Option<&'a str>,
    publisher: Publisher<'a>,
}

async fn publish_layered_sources(
    layout: &StoreLayout<Store>,
    view: &crab_read::capsule_protocol::CapsuleRepositoryView,
    mut sources: Vec<PackSourceDescriptor>,
    mut member_oids: BTreeMap<String, Vec<Vec<[u8; 20]>>>,
    catalog: CatalogInput,
    policy: PublicationPolicy<'_>,
) -> Result<CheckpointPublication, CheckpointError> {
    let PublicationPolicy {
        maximum_bytes,
        cancel,
        allow_footer_consolidation,
        upgrade_epoch,
        publisher,
    } = policy;
    if upgrade_epoch.is_none() {
        view.root().root().require_current_format()?;
    }
    let started = Instant::now();
    let mut visibility_index = view.git_visibility_index().await?;
    if upgrade_epoch.is_some() {
        // The first format's steps can repeat objects that the older tip had.
        // The closure of that tip, derived from such a step, would lack them.
        visibility_index.forget_history();
    }
    if let Some(history) = publisher.history
        && !history.record(&mut visibility_index, view.refs())
    {
        tracing::info!("older tips of a rewritten branch were not recorded");
    }
    checkpoint_phase("visibility_index", started);
    let generation = view.root().root().generation();
    let root_digest = view.root().digest();
    let mut work = CheckpointOutcome::default();
    let checkpoint = loop {
        check_cancelled(cancel)?;
        let started = Instant::now();
        let catalog_digest = source_catalog_digest(&sources)?;
        let member_admission = layered_member_admission(
            &visibility_index,
            &sources,
            view.layered_checkpoint(),
            &member_oids,
        )?;
        let visibility = LayeredVisibilitySnapshot::from_index_with_member_admission(
            &visibility_index,
            &catalog_digest,
            member_admission,
        )?;
        checkpoint_phase("visibility_snapshot", started);
        let started = Instant::now();
        let checkpoint = LayeredCheckpoint::build_with_catalog(
            generation,
            root_digest,
            sources.clone(),
            catalog.clone(),
            Some(visibility),
            !publisher.answers_reads,
            view.ref_head_cache(),
            if maximum_bytes == 0 {
                u64::MAX
            } else {
                maximum_bytes
            },
        );
        checkpoint_phase("encode", started);
        match checkpoint {
            Ok(checkpoint) => break checkpoint,
            Err(crab_metadata::error::MetadataError::CheckpointFooterSize { bytes, maximum })
                if allow_footer_consolidation
                    && sources
                        .iter()
                        .map(|source| source.members().len())
                        .sum::<usize>()
                        > 1 =>
            {
                // A few member-heavy runs can exhaust the footer below its source
                // count limit. Admit the replacement before any root publication.
                let started = Instant::now();
                let limit = merge_limit(maximum_bytes, UNMEASURED_SCRATCH);
                let (merges, outside_bases) = footer_admission(&sources, bytes, maximum, limit)?;
                let policy = MergePolicy {
                    outside_bases,
                    ..MergePolicy::new(maximum_bytes, UNMEASURED_SCRATCH, cancel)
                };
                let merged = merge_sources(layout, view, sources, merges, policy).await?;
                checkpoint_phase("footer_consolidation", started);
                sources = merged.sources;
                member_oids.extend(merged.member_oids);
                work = work.combine(merged.work)?;
            }
            Err(error) => return Err(error.into()),
        }
    };
    if checkpoint.publication_metadata_bytes()? > maximum_bytes && maximum_bytes > 0 {
        return Err(CheckpointError::OutputLimit {
            maximum: maximum_bytes,
        });
    }
    check_cancelled(cancel)?;
    let started = Instant::now();
    let result = if let Some(epoch) = upgrade_epoch {
        crab_write::capsule_protocol::publish_format_upgrade_checkpoint(
            layout,
            view.root_snapshot().clone(),
            &checkpoint,
            view.refs().clone(),
            view.peeled_refs().clone(),
            view.visible_ref_transactions().clone(),
            view.capsule_run_pointers().to_vec(),
            epoch.to_owned(),
        )
        .await
    } else {
        let frontier = (!view.visible_ref_transactions().is_empty()).then(|| {
            crab_write::capsule_protocol::CheckpointFrontier {
                refs: view.refs().clone(),
                peeled_refs: view.peeled_refs().clone(),
                compacted_ref_transactions: view.visible_ref_transactions().clone(),
                capsule_runs: view.capsule_run_pointers().to_vec(),
            }
        });
        crab_write::capsule_protocol::publish_checkpoint_observed(
            layout,
            view.root_snapshot().clone(),
            &checkpoint,
            frontier,
            publisher.observer,
        )
        .await
    };
    checkpoint_phase("publish", started);
    let committed = match result {
        Ok(root) => Some((root, checkpoint)),
        Err(crab_write::WriteError::CapsuleRootChanged { .. }) => None,
        Err(error) => return Err(error.into()),
    };
    work.published = committed.is_some();
    Ok(CheckpointPublication { work, committed })
}

fn checkpoint_phase(phase: &'static str, started: Instant) {
    tracing::info!(
        phase,
        elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
        "Git checkpoint phase completed"
    );
}

/// What to merge for a smaller footer, and how many objects of other sources each result
/// may build on. `limit` bounds a source that is written again by itself.
fn footer_admission(
    sources: &[PackSourceDescriptor],
    footer_bytes: usize,
    maximum_footer_bytes: usize,
    limit: u64,
) -> Result<(Vec<Range<usize>>, usize), CheckpointError> {
    // The footer names each object that a source needs from another one, in quotes and
    // with a comma. A merge with neighbours can keep all these names.
    let mut named = Vec::new();
    for (index, source) in sources.iter().enumerate() {
        let members = source.members().iter();
        let bases = members.flat_map(|member| member.external_delta_bases());
        let bytes = bases.map(|base| base.len() + 3).sum::<usize>();
        if source.compressed_bytes()? <= limit {
            named.push((index, bytes));
        }
    }
    // The next checkpoints need room as well, or each of them would have to do this.
    let mut excess = footer_bytes.saturating_sub(maximum_footer_bytes / 2);
    let mut merges = Vec::new();
    if named.iter().map(|(_, bytes)| bytes).sum::<usize>() < excess {
        let start = footer_admission_suffix_start(sources, footer_bytes, maximum_footer_bytes)?;
        merges.push(start..sources.len());
        return Ok((merges, MAX_OUTSIDE_BASES));
    }
    // Full copies of the objects take the place of their names, one source at a time.
    named.sort_unstable_by_key(|(_, bytes)| std::cmp::Reverse(*bytes));
    for (index, bytes) in named {
        if excess == 0 {
            break;
        }
        excess = excess.saturating_sub(bytes);
        merges.push(index..index + 1);
    }
    merges.sort_unstable_by_key(|merge| merge.start);
    Ok((merges, 0))
}

fn footer_admission_suffix_start(
    sources: &[PackSourceDescriptor],
    footer_bytes: usize,
    maximum_footer_bytes: usize,
) -> Result<usize, CheckpointError> {
    let minimum = if sources
        .last()
        .is_some_and(|source| source.members().len() > 1)
    {
        sources.len().saturating_sub(1)
    } else {
        sources.len().saturating_sub(2)
    };
    let Some(start) = sources
        .iter()
        .rposition(|source| source.members().len() > 1)
    else {
        return Ok(minimum);
    };
    if start >= minimum {
        return Ok(minimum);
    }
    // A small roll-up can suffice while the singleton tail covers the excess.
    // Expand only when even removing that entire tail cannot admit the footer.
    let tail_bytes = serde_json::to_vec(&sources[start + 1..])?.len();
    if footer_bytes.saturating_sub(maximum_footer_bytes) <= tail_bytes {
        return Ok(minimum);
    }
    let bytes = sources[start..].iter().try_fold(0_u64, |total, source| {
        total
            .checked_add(source.compressed_bytes()?)
            .ok_or(CheckpointError::AccountingOverflow)
    })?;
    // Pairwise singleton roll-ups repeatedly resolve the same bases before
    // reaching a member-heavy run. Include its tail within the existing budget;
    // leave larger merges to maintenance unless minimal admission requires them.
    if bytes <= LAYERED_SUFFIX_BYTE_BUDGET {
        Ok(start)
    } else {
        Ok(minimum)
    }
}

#[derive(Clone, Copy)]
struct MergePolicy<'a> {
    maximum_bytes: u64,
    /// Free space that the caller can spare for each merge.
    scratch_bytes: u64,
    /// How many objects of other sources a merged pack may build on.
    outside_bases: usize,
    cancel: &'a CancellationToken,
}

impl<'a> MergePolicy<'a> {
    fn new(maximum_bytes: u64, scratch_bytes: u64, cancel: &'a CancellationToken) -> Self {
        Self {
            maximum_bytes,
            scratch_bytes,
            outside_bases: MAX_OUTSIDE_BASES,
            cancel,
        }
    }
}

/// Replace each range of neighbouring sources with one merged pack layer.
///
/// `merges` must be ascending and disjoint.
async fn merge_sources(
    layout: &StoreLayout<Store>,
    view: &crab_read::capsule_protocol::CapsuleRepositoryView,
    sources: Vec<PackSourceDescriptor>,
    merges: Vec<Range<usize>>,
    policy: MergePolicy<'_>,
) -> Result<LayeredConsolidation, CheckpointError> {
    let mut merged = LayeredConsolidation {
        sources,
        member_oids: BTreeMap::new(),
        work: CheckpointOutcome::default(),
    };
    // Later ranges go first, so that earlier ones keep their positions.
    for range in merges.into_iter().rev() {
        let group = merge_group(layout, view, &merged.sources[range.clone()], policy).await?;
        merged.sources.splice(range, group.sources);
        merged.member_oids.extend(group.member_oids);
        merged.work = merged.work.combine(group.work)?;
    }
    // Repeated pushes of one commit can merge into a pack that is listed already.
    merged.sources = unique_sources(merged.sources);
    Ok(merged)
}

async fn merge_group(
    layout: &StoreLayout<Store>,
    view: &crab_read::capsule_protocol::CapsuleRepositoryView,
    group: &[PackSourceDescriptor],
    policy: MergePolicy<'_>,
) -> Result<LayeredConsolidation, CheckpointError> {
    let MergePolicy {
        maximum_bytes,
        scratch_bytes,
        outside_bases,
        cancel,
    } = policy;
    // Installation can join small packs, so their files don't tell what it reads.
    let mut pack_bytes_read = 0_u64;
    let mut selected = BTreeSet::new();
    for member in group.iter().flat_map(|source| source.members()) {
        if selected.insert(member.pack().blake3().to_owned()) {
            pack_bytes_read = pack_bytes_read
                .checked_add(member.pack().length())
                .ok_or(CheckpointError::AccountingOverflow)?;
        }
    }
    if selected.is_empty() {
        return Err(CheckpointError::Repack(
            crab_git::repack::RepackError::SourceIntegrity {
                pack_id: "layered-merge".to_owned(),
                reason: "layered merge selects no packs from the source inventory".to_owned(),
            },
        ));
    }
    let mut delta_base_ids = group
        .iter()
        .flat_map(|source| source.members())
        .flat_map(|member| member.external_delta_bases())
        .map(|base| delta_base(base))
        .collect::<Result<BTreeSet<_>, _>>()?;
    check_cancelled(cancel)?;
    let workspace = tempfile::tempdir()?;
    let git_dir = workspace.path().join("repository.git");
    let init_path = git_dir.clone();
    tokio::task::spawn_blocking(move || initialize_bare_repository(&init_path)).await??;
    // Pack identities may occur in both retained and selected sources.
    // Restrict physical sources as well as members so duplicates cannot pull
    // stable bodies into maintenance or move their authenticated member slots.
    let capsules = view.repack_capsules()?;
    let installed =
        crab_read::capsule_protocol::install_layered_git_packs_from_store_sources_selected(
            group,
            &[],
            &capsules,
            layout,
            &git_dir,
            maximum_bytes,
            Some(&selected),
            cancel,
        )
        .await?;
    check_cancelled(cancel)?;
    let started = Instant::now();
    let sources_for_repack = repack_sources(installed, &mut delta_base_ids)?;
    let (mut sources_for_repack, whole) = tokio::task::spawn_blocking(move || {
        let whole = crab_git::repack::objects_to_store_whole(&sources_for_repack, outside_bases)?;
        Ok::<_, CheckpointError>((sources_for_repack, whole))
    })
    .await??;
    let whole = whole.into_iter().collect::<Vec<_>>();
    // Without them, chains of deltas would grow with every merge until no reader can
    // follow them any more, or the footer would name more bases than it has room for.
    let copies = FullCopies {
        directory: workspace.path(),
        room: room_for_full_copies(group, scratch_bytes)?,
    };
    let full_copies =
        read_objects(layout, view, &whole, Some(copies), maximum_bytes, cancel).await?;
    sources_for_repack.extend(repack_sources(full_copies, &mut delta_base_ids)?);
    // A merge keeps the streams of deltas. Re-verify the admitted sources of the bases
    // that only other packs hold in a fixed-size buffer, instead of reconstructing
    // historical objects that the merge does not consume. Bases that only pending runs
    // hold are inflated to verify them, and so are those whose sources would take more
    // reads than the merge.
    let verified_source_bytes = base_verification::verify_sources(
        layout,
        view,
        &delta_base_ids,
        pack_bytes_read.max(BASE_VERIFICATION_BYTES),
        cancel,
    )
    .await?;
    if verified_source_bytes.is_none() {
        let bases = delta_base_ids.iter().copied().collect::<Vec<_>>();
        read_objects(layout, view, &bases, None, maximum_bytes, cancel).await?;
    }
    tracing::info!(
        phase = "base_resolution",
        declared_bases = delta_base_ids.len(),
        full_copies = whole.len(),
        bytes = verified_source_bytes.unwrap_or_default(),
        elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
        "Git checkpoint phase completed"
    );
    let worker_cancel = cancel.clone();
    let packs = tokio::task::spawn_blocking(move || {
        let replacement = crab_git::repack::consolidate_committed_packs(&sources_for_repack)?;
        let mut kinds = BTreeMap::new();
        for source in &sources_for_repack {
            check_cancelled(&worker_cancel)?;
            let locations = crab_git::pack_locator::PackLocationIter::open(
                &source.index_path,
                &source.reverse_index_path,
                source.size,
            )
            .map_err(crab_git::pack::PackError::from)?;
            let metadata = std::fs::read(source.path.with_extension("kinds"))?;
            let records =
                crab_git::pack_locator::decode_pack_kind_metadata_iter(&metadata, locations)
                    .map_err(crab_git::pack::PackError::from)?;
            for record in records {
                let (oid, kind) = record.map_err(crab_git::pack::PackError::from)?;
                if kinds
                    .insert(oid, kind)
                    .is_some_and(|previous| previous != kind)
                {
                    return Err(CheckpointError::Repack(
                        crab_git::repack::RepackError::SourceIntegrity {
                            pack_id: source.canonical_id.clone(),
                            reason: format!("authenticated kinds disagree for object {oid}"),
                        },
                    ));
                }
            }
        }
        materialize_packs(replacement.packs(), &kinds, maximum_bytes, &worker_cancel)
    })
    .await??;
    check_cancelled(cancel)?;
    if packs.is_empty() {
        return Err(CheckpointError::Repack(
            crab_git::repack::RepackError::SourceIntegrity {
                pack_id: "layered-merge".to_owned(),
                reason: "layered merge produced no pack".to_owned(),
            },
        ));
    }
    let mut sources = Vec::with_capacity(packs.len());
    let mut member_oids = BTreeMap::new();
    let mut pack_bytes_written = 0_u64;
    for pack in packs {
        let (object_ids, pack_checksum) =
            crab_git::pack_locator::sorted_object_ids_from_index_bytes(pack.index_bytes())
                .map_err(|error| {
                    CheckpointError::Repack(crab_git::repack::RepackError::SourceIntegrity {
                        pack_id: pack.git_checksum().to_owned(),
                        reason: format!("replacement pack index is invalid: {error}"),
                    })
                })?;
        if object_ids.len() as u64 != pack.object_count()
            || pack_checksum.to_string() != pack.git_checksum()
        {
            return Err(CheckpointError::Repack(
                crab_git::repack::RepackError::SourceIntegrity {
                    pack_id: pack.git_checksum().to_owned(),
                    reason: "replacement pack index does not match its descriptor".to_owned(),
                },
            ));
        }
        let layer = PackLayer::build(&pack)?;
        let layer_hash = layer.hash().to_owned();
        let (store, path) = (layout.store(), layout.capsule_pack_layer_path(&layer_hash));
        store
            .put_if_absent_verified(&path, layer.bytes().clone())
            .await?;
        store.retain_local_blocks(&path, layer.bytes()).await;
        pack_bytes_written = pack_bytes_written
            .checked_add(pack.pack_size())
            .ok_or(CheckpointError::AccountingOverflow)?;
        sources.push(layer.source_descriptor()?);
        member_oids.insert(
            layer_hash,
            vec![
                object_ids
                    .into_iter()
                    .map(|object_id| {
                        object_id.as_bytes().try_into().map_err(|_| {
                            CheckpointError::Repack(
                                crab_git::repack::RepackError::SourceIntegrity {
                                    pack_id: pack.git_checksum().to_owned(),
                                    reason: "replacement pack index is not SHA-1".to_owned(),
                                },
                            )
                        })
                    })
                    .collect::<Result<Vec<[u8; 20]>, CheckpointError>>()?,
            ],
        );
    }
    Ok(LayeredConsolidation {
        sources,
        member_oids,
        work: CheckpointOutcome {
            published: false,
            pack_bytes_read,
            pack_bytes_written,
        },
    })
}

fn layered_member_admission(
    index: &crab_metadata::git_visibility::GitVisibilityIndex,
    sources: &[PackSourceDescriptor],
    existing: Option<&LayeredCheckpoint>,
    member_oids: &BTreeMap<String, Vec<Vec<[u8; 20]>>>,
) -> Result<Vec<LayeredObjectMember>, CheckpointError> {
    let mut by_oid = HashMap::<[u8; 20], LayeredObjectMember>::with_capacity(index.objects().len());
    let mut source_positions = HashMap::with_capacity(sources.len());
    for (position, source) in sources.iter().enumerate() {
        // Preserve the first matching descriptor, including on malformed input
        // that the complete checkpoint validator will subsequently reject.
        source_positions
            .entry(source.object_hash())
            .or_insert(position);
    }

    if let Some(existing) = existing
        && let Some(snapshot) = existing.visibility_ordinal_snapshot()?
        && let Some(admission) = snapshot.member_admission()
    {
        if admission.len() != snapshot.objects().len() {
            return Err(layered_admission_error(
                "existing visibility member admission count is invalid",
            ));
        }
        for (oid, member) in snapshot.objects().iter().zip(admission) {
            let old_source = existing
                .sources()
                .get(usize::from(member.source_index()))
                .ok_or_else(|| {
                    layered_admission_error("existing visibility source admission is invalid")
                })?;
            let Some(&source_index) = source_positions.get(old_source.object_hash()) else {
                continue;
            };
            if sources[source_index]
                .members()
                .get(usize::from(member.member_index()))
                .is_none()
            {
                return Err(layered_admission_error(
                    "existing visibility member admission is invalid",
                ));
            }
            let source_index = u16::try_from(source_index)
                .map_err(|_| layered_admission_error("layered source index overflows"))?;
            by_oid.insert(
                *oid,
                LayeredObjectMember::new(source_index, member.member_index()),
            );
        }
    }

    for (source_index, source) in sources.iter().enumerate() {
        let Some(members) = member_oids.get(source.object_hash()) else {
            continue;
        };
        if members.len() != source.members().len() {
            return Err(layered_admission_error(
                "source member admission count does not match its descriptor",
            ));
        }
        let source_index = u16::try_from(source_index)
            .map_err(|_| layered_admission_error("layered source index overflows"))?;
        for (member_index, object_ids) in members.iter().enumerate() {
            let descriptor = &source.members()[member_index];
            if object_ids.len() as u64 != descriptor.object_count() {
                return Err(layered_admission_error(
                    "source member object admission count does not match its descriptor",
                ));
            }
            let member_index = u16::try_from(member_index)
                .map_err(|_| layered_admission_error("layered member index overflows"))?;
            for oid in object_ids {
                // A merged group can precede retained sources that hold a newer
                // copy. Keep that copy, as reading sources in order would.
                let admitted = by_oid
                    .entry(*oid)
                    .or_insert(LayeredObjectMember::new(source_index, member_index));
                if admitted.source_index() <= source_index {
                    *admitted = LayeredObjectMember::new(source_index, member_index);
                }
            }
        }
    }

    // Lookup iteration order is irrelevant: the authenticated dictionary alone
    // determines output order, and newly admitted members still override old ones.
    index
        .objects()
        .iter()
        .map(|oid| {
            by_oid.get(oid).copied().ok_or_else(|| {
                layered_admission_error("visible Git object has no authenticated pack member")
            })
        })
        .collect()
}

/// Read the name of an object that a delta needs from another pack.
fn delta_base(oid: &str) -> Result<gix_hash::ObjectId, CheckpointError> {
    gix_hash::ObjectId::from_hex(oid.as_bytes()).map_err(|error| {
        CheckpointError::Repack(crab_git::repack::RepackError::SourceIntegrity {
            pack_id: "layered-merge".to_owned(),
            reason: format!("external REF_DELTA base is invalid: {error}"),
        })
    })
}

fn layered_admission_error(reason: impl Into<String>) -> CheckpointError {
    CheckpointError::Repack(crab_git::repack::RepackError::SourceIntegrity {
        pack_id: "layered-visibility".to_owned(),
        reason: reason.into(),
    })
}

/// Where a merge puts packs with full copies of objects.
struct FullCopies<'a> {
    directory: &'a Path,
    /// How many bytes further packs may take.
    room: u64,
}

/// Read and verify objects of the repository. Write packs with full `copies` of them if
/// these are wanted, and return where they are.
///
/// A merge of many pushes can need more objects than fit in memory together.
async fn read_objects(
    layout: &StoreLayout<Store>,
    view: &crab_read::capsule_protocol::CapsuleRepositoryView,
    mut oids: &[gix_hash::ObjectId],
    mut copies: Option<FullCopies<'_>>,
    maximum_bytes: u64,
    cancel: &CancellationToken,
) -> Result<Vec<PathBuf>, CheckpointError> {
    if oids.is_empty() {
        return Ok(Vec::new());
    }
    check_cancelled(cancel)?;
    let bucket = layout.store().bucket_identity();
    let provider = format!("{:?}:{}:{}", bucket.cloud, bucket.host, bucket.container);
    let identity =
        crab_remote_git::RepositoryIdentity::new(provider, layout.repo_prefix().to_owned(), 1)
            .map_err(|error| crab_read::ReadError::Internal(error.to_string()))?;
    let options = crab_read::upload_pack_repository_options()
        .map_err(|error| crab_read::ReadError::Internal(error.to_string()))?;
    let runtime = Arc::new(crab_remote_git::RemoteGitRuntime::default());
    let packs: crab_read::Result<_> = async {
        let repository = view
            .git_repository_from_store(
                layout.clone(),
                identity,
                runtime.clone(),
                options,
                maximum_bytes,
                cancel,
                None,
            )
            .await?;
        let operation = repository
            .operation(crab_remote_git::OperationKind::Repository, cancel)
            .await
            .map_err(|error| crab_read::ReadError::Internal(error.to_string()))?;
        let packs = async {
            let mut packs = Vec::new();
            let mut size = OBJECTS_READ_TOGETHER;
            while !oids.is_empty() {
                let (now, later) = oids.split_at(size.min(oids.len()));
                let objects = match operation.read_objects(now).await {
                    Err(error) if now.len() > 1 && error.is_short_of_memory() => {
                        size = now.len() / 2;
                        continue;
                    }
                    objects => objects?,
                };
                match pack_full_copies(now, objects, copies.as_mut()).await {
                    Ok(pack) => packs.extend(pack),
                    Err(error) => return Ok(Err(error)),
                }
                oids = later;
            }
            crab_remote_git::Result::Ok(Ok(packs))
        }
        .await;
        operation
            .finish(packs)
            .await
            .map_err(|error| crab_read::ReadError::Internal(error.to_string()))
    }
    .await;
    // This runtime has no longer-lived owner. Finish/drop the context before
    // draining its tracked work, including when opening or reading failed.
    runtime.shutdown().await;
    packs?
}

/// Check that `objects` are those with the names `oids`, and pack full copies of them.
async fn pack_full_copies(
    oids: &[gix_hash::ObjectId],
    objects: Vec<crab_remote_git::RemoteGitObject>,
    copies: Option<&mut FullCopies<'_>>,
) -> Result<Option<PathBuf>, CheckpointError> {
    if !objects.iter().map(|object| &object.oid).eq(oids) {
        return Err(CheckpointError::Repack(
            crab_git::repack::RepackError::SourceIntegrity {
                pack_id: "layered-merge".to_owned(),
                reason: "a read for the merge returned the wrong object set".to_owned(),
            },
        ));
    }
    let Some(copies) = copies else {
        return Ok(None);
    };
    let (directory, room) = (copies.directory.to_owned(), copies.room);
    let packed = tokio::task::spawn_blocking(move || {
        let objects = objects.into_iter();
        let objects = objects.map(|object| (object.kind, object.data));
        crab_git::repack::pack_full_copies(objects, &directory, room)
    });
    let pack = packed.await?.map_err(|error| match error {
        crab_git::repack::RepackError::FullCopies(PreparePackError::Limit) => {
            CheckpointError::ScratchLimit { room }
        }
        error => error.into(),
    })?;
    copies.room = room.saturating_sub(std::fs::metadata(&pack)?.len());
    Ok(Some(pack))
}

fn repack_sources(
    installed: Vec<PathBuf>,
    external_bases: &mut BTreeSet<gix_hash::ObjectId>,
) -> Result<Vec<RepackSource>, CheckpointError> {
    let mut unique = BTreeSet::new();
    let mut sources = Vec::new();
    for path in installed {
        if !unique.insert(path.clone()) {
            continue;
        }
        let canonical_id = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(|stem| stem.strip_prefix("pack-"))
            .filter(|id| !id.is_empty())
            .ok_or_else(|| CheckpointError::InvalidPackPath { path: path.clone() })?
            .to_owned();
        let size = std::fs::metadata(&path)?.len();
        let index_path = path.with_extension("idx");
        let reverse_index_path = path.with_extension("rev");
        let locations =
            crab_git::pack_locator::PackLocationIter::open(&index_path, &reverse_index_path, size)
                .map_err(crab_git::pack::PackError::from)?;
        let content_hash = blake3::Hash::from_hex(&canonical_id)
            .map_err(|_| CheckpointError::InvalidPackPath { path: path.clone() })?;
        let git_sha1 = locations
            .pack_checksum()
            .as_bytes()
            .try_into()
            .map_err(|_| CheckpointError::InvalidPackPath { path: path.clone() })?;
        for oid in locations.sorted_object_ids() {
            external_bases.remove(&oid);
        }
        sources.push(RepackSource {
            canonical_id,
            path,
            index_path,
            reverse_index_path,
            size,
            object_count: locations.object_count(),
            verified_identity: Some(VerifiedPackIdentity {
                git_sha1,
                content_hash: *content_hash.as_bytes(),
            }),
        });
    }
    Ok(sources)
}

fn materialize_packs(
    generated: &[GeometricRepackedPack],
    kinds: &BTreeMap<gix_hash::ObjectId, gix_object::Kind>,
    maximum: u64,
    cancel: &CancellationToken,
) -> Result<Vec<CapsuleGitPack>, CheckpointError> {
    let mut total = 0_u64;
    let mut packs = Vec::with_capacity(generated.len());
    for generated in generated {
        check_cancelled(cancel)?;
        let locations = crab_git::pack_locator::PackLocationIter::open(
            generated.index_path(),
            generated.reverse_index_path(),
            generated.pack_size,
        )
        .map_err(crab_git::pack::PackError::from)?;
        let locations = locations
            .collect::<Result<Vec<_>, _>>()
            .map_err(crab_git::pack::PackError::from)?;
        let object_ids = locations
            .iter()
            .map(|location| location.oid)
            .collect::<Vec<_>>();
        let ordered_kinds = object_ids
            .iter()
            .map(|oid| {
                kinds.get(oid).copied().ok_or_else(|| {
                    CheckpointError::Repack(crab_git::repack::RepackError::SourceIntegrity {
                        pack_id: generated.pack_id.clone(),
                        reason: format!("authenticated source kinds omitted object {oid}"),
                    })
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let checksum =
            gix_hash::ObjectId::from_hex(generated.git_sha1.as_bytes()).map_err(|error| {
                crab_git::pack::PackError::ObjectKindQuery {
                    path: generated.pack_path().to_owned(),
                    detail: format!("generated pack checksum is invalid: {error}"),
                }
            })?;
        let locator_entries = ordered_kinds
            .iter()
            .zip(&locations)
            .map(|(kind, location)| {
                (
                    *kind,
                    generated.external_delta_bases().get(&location.oid).copied(),
                )
            })
            .collect::<Vec<_>>();
        let locator = crab_git::pack_locator::encode_pack_kind_metadata_with_external_deltas(
            checksum,
            &locator_entries,
        )
        .map_err(crab_git::pack::PackError::from)?;
        let pack = std::fs::read(generated.pack_path())?;
        let index = std::fs::read(generated.index_path())?;
        let reverse = std::fs::read(generated.reverse_index_path())?;
        for length in [pack.len(), index.len(), reverse.len(), locator.len()] {
            total = total
                .checked_add(u64::try_from(length).unwrap_or(u64::MAX))
                .ok_or(CheckpointError::OutputLimit { maximum })?;
            if maximum > 0 && total > maximum {
                return Err(CheckpointError::OutputLimit { maximum });
            }
        }
        let external_delta_bases = generated
            .external_delta_bases()
            .values()
            .map(ToString::to_string)
            .collect::<BTreeSet<_>>();
        packs.push(CapsuleGitPack::new_with_external_delta_bases(
            Bytes::from(pack),
            Bytes::from(index),
            Bytes::from(reverse),
            Bytes::from(locator),
            generated.git_sha1.clone(),
            generated.object_count,
            external_delta_bases.into_iter().collect(),
        )?);
    }
    Ok(packs)
}

fn initialize_bare_repository(path: &Path) -> Result<(), CheckpointError> {
    let mut command = Command::new("git");
    command.args(["init", "--bare", "--quiet"]).arg(path);
    for variable in [
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_CONFIG",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_OBJECT_DIRECTORY",
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
    ] {
        command.env_remove(variable);
    }
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0");
    let output = command.output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(CheckpointError::GitInit {
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        })
    }
}

fn check_cancelled(cancel: &CancellationToken) -> Result<(), CheckpointError> {
    if cancel.is_cancelled() {
        Err(CheckpointError::Cancelled)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
