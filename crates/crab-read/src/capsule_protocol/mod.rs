//! Verified loading of one capsule-protocol root and its bounded capsule frontier.

use bytes::Bytes;
#[cfg(feature = "hydration")]
use crab_metadata::capsule_protocol::visibility_object_set_digest;
use crab_metadata::capsule_protocol::{
    AcceptedPublication, Capsule, CapsuleControl, CapsulePointer, CapsuleRun, CapsuleRunControl,
    CapturedVisibility, CheckpointPointer, LayeredCheckpoint, PackMemberDescriptor, PackRange,
    PackSourceDescriptor, PackSourceKind, PointerCatalog, PointerCatalogAssembly, RefHeadCache,
    RefHeadListing, RefHeadSnapshot, RootRecord, RootSnapshot, VisibilityReconciliation,
    VisibleRefHeads, apply_transaction_visibility_index, borrowed_tips, capture_ref_head_snapshot,
    capture_ref_tips, load_root, resolve_referenced_activations, visibility_is_ready,
};
use crab_metadata::capsule_protocol::{
    materialize_visible_ref_heads, order_ref_controls, refs_before, select_ref_control_frontiers,
    select_ref_journal_controls,
};
use crab_metadata::git_object_locator::GitObjectLocator;
use crab_metadata::shared_collections::{SharedList, SharedMap};
use crab_remote_git::PackInventory;
use crab_storage::{PendingObjects, Store, StoreLayout};
use crab_xet::hash::MerkleHash;
use futures_util::{StreamExt, TryStreamExt};
use gix_hash::ObjectId;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, hash_map};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use tokio_util::sync::CancellationToken;

use crate::{ReadError, Result};

mod packs;
use packs::{objects_by_member, placed_packs, with_later_runs};
mod payload;
use payload::{GitPackBody, LayeredPayloadRead, SectionKind, fetch_layered_payload_windows};

#[cfg(feature = "hydration")]
mod dependency;
#[cfg(feature = "hydration")]
pub use dependency::{
    verify_captured_installed_pointer_bytes, verify_installed_catalog_dependencies,
    verify_installed_dependencies, verify_reachable_dependencies,
};

#[cfg(all(test, feature = "hydration"))]
mod visibility_tests;

#[cfg(test)]
mod intake_tests;

#[cfg(test)]
mod staging_tests;

const LAYERED_SIDECAR_COALESCE_GAP_BYTES: u64 = 64 * 1024;
const LAYERED_SIDECAR_MAX_EXTRA_BYTES: u64 = 4 * 1024 * 1024;
const LAYERED_SIDECAR_MAX_WINDOW_BYTES: u64 = 16 * 1024 * 1024;
const LAYERED_PACK_MAX_WINDOW_BYTES: u64 = 64 * 1024 * 1024;
const LAYERED_FULL_MAX_WINDOW_BYTES: u64 = 64 * 1024 * 1024;
const LAYERED_SIDECAR_READ_CONCURRENCY: usize = 8;
// Per-ref frontiers are bounded individually, but their union grows with the
// team. Bound active run loads instead of launching every history at once.
// Buffered futures own their pointers/controls to keep public reads Send.
const CAPSULE_FRONTIER_READ_CONCURRENCY: usize = 32;
const REPACK_INLINE_FRONTIER_MAX_BYTES: u64 = 64 * 1024;
// A view lists what small pushes hold, so lookups read only the indexes they
// need. Thousands can precede a checkpoint, so bound the objects listed for each.
const MAX_LISTED_OBJECTS: usize = 1_024;

/// Caller-owned memory admission for one capsule-protocol repository view.
#[derive(Debug, Clone, Copy)]
pub struct CapsuleReadLimits {
    /// Largest individual capsule body accepted by this reader.
    pub max_capsule_bytes: u64,
    /// Largest aggregate capsule frontier accepted by this reader.
    pub max_frontier_bytes: u64,
}

/// Bounds for a complete reachable dependency proof of one capsule view.
#[derive(Debug, Clone, Copy)]
pub struct CapsuleDependencyLimits {
    /// Largest aggregate source-body or Git-pack intake in each verification phase.
    /// Zero disables the byte ceiling.
    pub max_git_bytes: u64,
    /// Bounds for the complete reachable Git pointer scan.
    pub pointer_scan: crab_git::walk::PointerScanLimits,
}

/// Counts returned by a complete reachable dependency proof.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapsuleDependencyProof {
    /// File recipes authenticated by the complete pointer catalog.
    pub catalog_files: u64,
    /// Shard bodies authenticated and hash-verified by the proof.
    pub catalog_shards: u64,
    /// Xorb bodies authenticated and hash-verified by the proof.
    pub catalog_xorbs: u64,
    /// Logical shard/xorb body reads for catalog verification, excluding recipe reads and retries.
    pub catalog_objects_read: u64,
    /// Encoded bytes of all distinct, verified catalog shard and xorb bodies.
    pub catalog_payload_bytes: u64,
    /// Distinct durable checkpoint catalog objects authenticated by this proof.
    /// Assembled inputs and captures without such a source contribute zero.
    pub checkpoint_catalog_objects: u64,
    /// Encoded bytes of those objects, excluding embedded run catalogs and payload bodies.
    pub checkpoint_catalog_bytes: u64,
    /// Reachable Crab pointer blobs whose complete file bytes were verified.
    pub reachable_crab_pointers: u64,
    /// Distinct reachable LFS bodies read and hash-verified from origin.
    pub reachable_lfs_objects: u64,
    /// Total declared bytes of those distinct, verified LFS bodies.
    pub reachable_lfs_bytes: u64,
}

/// One physical repository root and its transaction-consistent ref heads.
///
/// Retain this capture when changing read detail after discovery: reopening
/// mutable heads could replace the refs already advertised to a client.
pub struct CapsuleRepositoryCapture {
    layout: StoreLayout<Store>,
    root: crab_metadata::capsule_protocol::RootSnapshot,
    heads: Arc<RefHeadSnapshot>,
}

impl CapsuleRepositoryCapture {
    /// Advertise current tips and defer immutable history until Git requests objects.
    /// The future owns the exact physical heads, activation decisions and origin.
    pub async fn advertise(
        layout: StoreLayout<Store>,
        root: crab_metadata::capsule_protocol::RootSnapshot,
    ) -> Result<(CapsuleRefView, impl Future<Output = Result<Self>>)> {
        let heads = RefHeadSnapshot::capture_for_advertisement(&layout, root.record().root())
            .await
            .map_err(metadata_control_error)?;
        let visible = crab_metadata::capsule_protocol::materialize_ref_tips(
            root.record().root(),
            heads.heads(),
            heads.active(),
        )
        .map_err(metadata_control_error)?;
        let refs = CapsuleRefView::from_tips(root.clone(), visible);
        Ok((refs, async move {
            let heads = heads
                .resolve_history(&layout, root.record().root())
                .await
                .map_err(metadata_control_error)?;
            Ok(Self {
                layout,
                root,
                heads: Arc::new(heads),
            })
        }))
    }

    /// Inspect a repack candidate. The future opens the complete view to repack.
    pub async fn inspect_repack(
        layout: StoreLayout<Store>,
        root: crab_metadata::capsule_protocol::RootSnapshot,
        limits: CapsuleReadLimits,
    ) -> Result<(
        u64,
        BTreeMap<String, String>,
        impl Future<Output = Result<CapsuleRepositoryView>>,
    )> {
        let (pending, transactions, capture) = Self::inspect(layout, root).await?;
        Ok((pending, transactions, async move {
            let capture = capture.await?;
            capture
                .control_view(limits, ControlRead::Repack, None)
                .await
        }))
    }

    /// Capture visible transactions and estimate outstanding leaves before resolving history.
    /// Shared transactions and racing checkpoints can overcount, so the estimate can
    /// rule maintenance out but not in. Only the returned future supplies the
    /// verified capture for that decision.
    pub async fn inspect(
        layout: StoreLayout<Store>,
        root: crab_metadata::capsule_protocol::RootSnapshot,
    ) -> Result<(
        u64,
        BTreeMap<String, String>,
        impl Future<Output = Result<Self>>,
    )> {
        let base = root.record().root();
        let heads = RefHeadSnapshot::capture_for_advertisement(&layout, base)
            .await
            .map_err(metadata_control_error)?;
        let tips = crab_metadata::capsule_protocol::materialize_ref_tips(
            base,
            heads.heads(),
            heads.active(),
        )
        .map_err(metadata_control_error)?;
        let mut pending = base
            .capsule_frontier()
            .iter()
            .map(|pointer| u64::from(pointer.capsule_count()))
            .sum::<u64>();
        for head in heads.heads() {
            let state = head.visible(heads.active());
            let checkpoint = base.compacted_ref_transactions().get(head.ref_name());
            if state.transaction_id() != checkpoint.map(String::as_str) {
                pending = pending.saturating_add(state.linked_leaf_hint());
            }
        }
        Ok((pending, tips.transactions, async move {
            let heads = heads
                .resolve_history(&layout, root.record().root())
                .await
                .map_err(metadata_control_error)?;
            Ok(Self {
                layout,
                root,
                heads: Arc::new(heads),
            })
        }))
    }

    /// Capture stable ref heads belonging to this authenticated root and origin.
    pub async fn from_root(
        layout: StoreLayout<Store>,
        root: crab_metadata::capsule_protocol::RootSnapshot,
    ) -> Result<Self> {
        Self::capture(layout, root, None).await
    }

    /// Capture current origin heads with optional reuse of proven terminal transactions.
    pub async fn capture(
        layout: StoreLayout<Store>,
        root: crab_metadata::capsule_protocol::RootSnapshot,
        recent: Option<&crab_metadata::capsule_protocol::CommittedActivations>,
    ) -> Result<Self> {
        let heads = match recent {
            Some(recent) => recent.capture(&layout, root.record().root()).await?,
            None => capture_ref_head_snapshot(&layout, root.record().root()).await?,
        };
        Ok(Self {
            layout,
            root,
            heads: Arc::new(heads),
        })
    }

    /// Capture the root and refs that this repository has now.
    ///
    /// One round trip answers if neither changed since `earlier`, which must be a
    /// capture of this repository from the same origin.
    pub async fn current(
        layout: StoreLayout<Store>,
        earlier: Option<&Self>,
        recent: Option<&crab_metadata::capsule_protocol::CommittedActivations>,
    ) -> Result<Self> {
        let (root, listing) = tokio::try_join!(
            crab_metadata::capsule_protocol::load_root(&layout),
            RefHeadListing::read(&layout),
        )
        .map_err(metadata_control_error)?;
        let unchanged = earlier.filter(|earlier| {
            earlier.root.record().digest() == root.record().digest()
                && earlier.heads.is_current(&listing)
        });
        let heads = match unchanged {
            // Neither ever returns to an earlier state, so both still held when the
            // first of these two requests was answered.
            Some(earlier) => Arc::clone(&earlier.heads),
            None => Arc::new(
                RefHeadSnapshot::capture_listed(&layout, root.record().root(), listing, recent)
                    .await
                    .map_err(metadata_control_error)?,
            ),
        };
        Ok(Self {
            layout,
            root,
            heads,
        })
    }

    /// Whether both captures show the same root and refs.
    ///
    /// Only captures that share their heads count, as [`Self::current`] leaves them.
    #[must_use]
    pub fn shows_the_same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.heads, &other.heads)
            && self.root.record().digest() == other.root.record().digest()
    }

    /// Show heads that a durable log accepted before this origin holds them.
    ///
    /// This capture's store must also serve the accepted leaves. Supply every
    /// entry the origin may still lack, in log order.
    pub async fn with_accepted(
        &self,
        accepted: impl IntoIterator<Item = &AcceptedPublication>,
    ) -> Result<Self> {
        let root = self.root.record().root();
        let heads = self
            .heads
            .with_accepted(root, accepted)
            .map_err(metadata_control_error)?
            .resolve_history(&self.layout, root)
            .await
            .map_err(metadata_control_error)?;
        Ok(Self {
            layout: self.layout.clone(),
            root: self.root.clone(),
            heads: Arc::new(heads),
        })
    }

    /// Return the physical origin retained with this capture.
    #[must_use]
    pub fn layout(&self) -> &StoreLayout<Store> {
        &self.layout
    }

    /// Read immutable payloads through another layout of the same repository.
    /// Accepted leaves that this capture names stay readable there.
    #[must_use]
    pub fn with_layout(&self, layout: StoreLayout<Store>) -> Self {
        let layout = match self.layout.store().pending_objects() {
            Some(pending) => layout.with_pending_objects(pending),
            None => layout,
        };
        Self {
            layout,
            root: self.root.clone(),
            heads: Arc::clone(&self.heads),
        }
    }

    /// Return the authoritative root captured with these heads.
    #[must_use]
    pub fn root_snapshot(&self) -> &crab_metadata::capsule_protocol::RootSnapshot {
        &self.root
    }

    /// Return one captured head with only its verified visible state.
    /// A ref that exists only in the root has no head.
    pub fn committed_ref_head(
        &self,
        name: &str,
    ) -> Result<Option<crab_metadata::capsule_protocol::CapsuleRefHead>> {
        let heads = self.heads.heads();
        let Ok(index) = heads.binary_search_by(|head| head.ref_name().cmp(name)) else {
            return Ok(None);
        };
        let head = &heads[index];
        head.commit(head.visible(self.heads.active()).clone())
            .map(Some)
            .map_err(metadata_control_error)
    }

    /// Object that one captured ref names, found without materializing the others.
    #[must_use]
    pub fn tip(&self, name: &str) -> Option<&str> {
        let root = self.root.record().root();
        let heads = self.heads.heads();
        let head = heads
            .binary_search_by(|head| head.ref_name().cmp(name))
            .ok();
        let state = head.map(|index| heads[index].visible(self.heads.active()));
        let compacted = root.compacted_ref_transactions().get(name);
        match state {
            Some(state) if state.transaction_id() != compacted.map(String::as_str) => state.oid(),
            _ => root.refs().get(name).map(String::as_str),
        }
    }

    /// Return the captured ref heads with only their verified visible state.
    /// These heads can be retained without depending on mutable activation records.
    pub fn committed_ref_heads(
        &self,
    ) -> impl ExactSizeIterator<Item = Result<crab_metadata::capsule_protocol::CapsuleRefHead>> + '_
    {
        committed_heads(&self.heads)
    }

    /// Inspect the captured root and visible refs without loading immutable bodies.
    pub fn activity(&self) -> Result<CapsuleRepositoryActivity> {
        captured_activity(&self.root, &self.heads)
    }

    fn visible(&self) -> Result<VisibleRefHeads> {
        materialize_visible_ref_heads(
            self.root.record().root(),
            self.heads.heads(),
            self.heads.active(),
        )
        .map_err(metadata_control_error)
    }

    /// Count distinct uncheckpointed transactions without loading immutable bodies.
    pub fn capsule_count(&self) -> Result<u64> {
        Ok(self.visible()?.capsule_count)
    }

    /// Whether this capture may admit a direct layered cold clone.
    ///
    /// A negative answer selects complete fetch admission without opening a
    /// discarded control view. A positive answer still requires every existing
    /// pack descriptor, visibility and dependency check.
    #[must_use]
    pub fn may_have_layered_cold_clone_packs(&self) -> bool {
        may_have_layered_cold_clone_packs(
            self.root.record().root(),
            self.heads.heads(),
            self.heads.active(),
        )
    }

    /// Materialize payload-free refs from the captured heads.
    pub fn ref_view(&self) -> Result<CapsuleRefView> {
        let tips = crab_metadata::capsule_protocol::materialize_ref_tips(
            self.root.record().root(),
            self.heads.heads(),
            self.heads.active(),
        )
        .map_err(metadata_control_error)?;
        Ok(CapsuleRefView::from_tips(self.root.clone(), tips))
    }

    /// Materialize only `names`, as [`open_ref_view_from_root_for_refs`] does.
    pub fn selected_ref_view(&self, names: &BTreeSet<String>) -> Result<CapsuleRefView> {
        let mut view = self.ref_view()?;
        view.refs.retain(|name, _| names.contains(name));
        view.peeled_refs.retain(|name, _| names.contains(name));
        view.visible_ref_transactions
            .retain(|name, _| names.contains(name));
        Ok(view)
    }

    /// Open checkpoint footer and run controls without recapturing mutable refs.
    pub async fn layered_control_view(
        &self,
        limits: CapsuleReadLimits,
    ) -> Result<CapsuleRepositoryView> {
        self.control_view(limits, ControlRead::Fetch, None).await
    }

    /// Open ordinary wire-fetch controls with object sets deferred until selected.
    ///
    /// Only advertised-tip planning may use this view. Complete visibility and
    /// catalog consumers must use [`Self::metadata_view`] instead.
    pub async fn tip_bound_control_view(
        &self,
        limits: CapsuleReadLimits,
    ) -> Result<CapsuleRepositoryView> {
        self.control_view(limits, ControlRead::TipBoundFetch, None)
            .await
    }

    /// Open Git visibility controls from these same heads, deferring paged OID reads.
    pub async fn git_view(&self, limits: CapsuleReadLimits) -> Result<CapsuleRepositoryView> {
        self.control_view(limits, ControlRead::Git, None).await
    }

    /// Open the Git view of these heads by continuing an earlier Git view.
    ///
    /// A checkpoint or run that both views name is not read again. Under the
    /// same root, only transactions that `previous` lacks are ordered and
    /// applied. Refs and closures equal those of [`Self::git_view`];
    /// independent transactions can have another valid order. The new view reads
    /// through the layout of this capture. A view of another kind or repository
    /// supplies nothing, and neither does one that keeps other accepted leaves
    /// than this capture. A view without any read only what the origin has, so
    /// every capture can continue it.
    pub async fn git_view_after(
        &self,
        previous: &CapsuleRepositoryView,
        limits: CapsuleReadLimits,
    ) -> Result<CapsuleRepositoryView> {
        let previous = Some(previous).filter(|view| {
            let layout = view.metadata_layout.as_ref();
            view.paged_visibility.is_some()
                && layout.is_some_and(|layout| layout.repo_prefix() == self.layout.repo_prefix())
                && (view.pending.is_none()
                    || view.pending.as_ref() == self.layout.store().pending_objects())
        });
        if let Some(previous) = previous
            && let Some(view) = self.extend_git_view(previous, limits).await?
        {
            return Ok(view);
        }
        self.control_view(limits, ControlRead::Git, previous).await
    }

    /// Open complete metadata without Git bodies or a second ref-head capture.
    pub async fn metadata_view(&self, limits: CapsuleReadLimits) -> Result<CapsuleRepositoryView> {
        self.control_view(limits, ControlRead::Complete, None).await
    }

    /// Open complete metadata for an owned Git visibility transfer.
    ///
    /// This preserves complete validation and the captured ref state while
    /// moving the decoded checkpoint proof into reconciliation. Maintenance
    /// readers use [`Self::metadata_view`] to retain that proof for later joins.
    pub async fn owned_git_metadata_view(
        &self,
        limits: CapsuleReadLimits,
    ) -> Result<CapsuleRepositoryView> {
        self.control_view(limits, ControlRead::CompleteForGit, None)
            .await
    }

    async fn control_view(
        &self,
        limits: CapsuleReadLimits,
        read: ControlRead,
        previous: Option<&CapsuleRepositoryView>,
    ) -> Result<CapsuleRepositoryView> {
        let mut view = assemble_layered_control_view(
            &self.layout,
            self.root.clone(),
            limits,
            self.visible()?,
            read,
            previous,
        )
        .await?;
        match read {
            ControlRead::Complete | ControlRead::CompleteForGit | ControlRead::Repack => {
                view.ref_head_cache = self.checkpoint_cache().await?;
            }
            ControlRead::Git => view.git_heads = Some(Arc::clone(&self.heads)),
            ControlRead::Fetch | ControlRead::TipBoundFetch => {}
        }
        Ok(view)
    }

    /// Continue `previous` when its refs only gained runs, at the cost of those runs.
    ///
    /// `None` leaves every other change to the complete assembly, which also
    /// names what is wrong with a capture.
    async fn extend_git_view(
        &self,
        previous: &CapsuleRepositoryView,
        limits: CapsuleReadLimits,
    ) -> Result<Option<CapsuleRepositoryView>> {
        let root = self.root.record().root();
        let (Some(shown), Some(closures)) = (&previous.git_heads, &previous.paged_visibility)
        else {
            return Ok(None);
        };
        if previous.root.record().digest() != self.root.record().digest()
            || !root.capsule_frontier().is_empty()
        {
            return Ok(None);
        }
        let Some(moved) = self.heads.extended_since(shown, root) else {
            return Ok(None);
        };
        let mut added = Vec::new();
        let mut hashes = BTreeMap::new();
        let mut capsule_run_hashes = previous.capsule_run_hashes.clone();
        for pointer in moved.iter().flat_map(|moved| moved.added) {
            // A push of several refs puts its run behind each of them.
            match hashes.insert(pointer.hash(), pointer) {
                None => added.push(pointer.clone()),
                Some(known) if known == pointer => continue,
                Some(_) => return Ok(None),
            }
            if capsule_run_hashes.insert(run_hash(pointer)?, ()).is_some() {
                return Ok(None);
            }
        }
        let frontier_bytes = admit_frontier(previous.frontier_bytes, &added, limits)?;
        let capsule_run_pointers = appended(&previous.capsule_run_pointers, added.iter().cloned());
        let runs = futures_util::stream::iter(
            added
                .into_iter()
                .map(|pointer| OpenedRun::load_for_git(&self.layout, pointer)),
        )
        .buffered(CAPSULE_FRONTIER_READ_CONCURRENCY)
        .map_ok(Arc::new)
        .try_collect::<Vec<_>>()
        .await?;

        let mut required = BTreeSet::new();
        let mut predecessors = BTreeMap::<_, BTreeSet<_>>::new();
        for moved in &moved {
            let ids = moved.transactions().collect::<Vec<_>>();
            for pair in ids.windows(2) {
                predecessors
                    .entry(pair[1].to_owned())
                    .or_default()
                    .insert(pair[0].to_owned());
            }
            required.extend(ids);
        }
        let mut journal = BTreeMap::new();
        for control in runs.iter().flat_map(|run| &run.capsules) {
            let id = control.transaction_id();
            if required.contains(id) && journal.insert(id.to_owned(), control.clone()).is_some() {
                return Ok(None);
            }
        }
        let mut refs = previous.refs.clone();
        let mut peeled_refs = previous.peeled_refs.clone();
        let closures = closures.for_store(self.layout.store().clone());
        let mut visibility = VisibilityReconciliation::Paged(Arc::new(closures));
        let controls = order_ref_controls(
            &mut refs,
            &mut peeled_refs,
            &mut visibility,
            &predecessors,
            journal,
        )
        .await
        .map_err(metadata_control_error)?;
        let VisibilityReconciliation::Paged(closures) = visibility else {
            return Err(ReadError::internal("paged visibility changed its form"));
        };
        // Every ref matched its head before, so only these can differ now.
        let states = moved
            .iter()
            .map(|moved| (moved.name, moved.state))
            .collect::<BTreeMap<_, _>>();
        let is_shown = |name: &str| {
            let (oid, peeled) = match states.get(name) {
                Some(state) => (state.oid(), state.peeled_oid()),
                None => (
                    previous.refs.get(name).map(String::as_str),
                    previous.peeled_refs.get(name).map(String::as_str),
                ),
            };
            refs.get(name).map(String::as_str) == oid
                && peeled_refs.get(name).map(String::as_str) == peeled
        };
        let edits = controls
            .iter()
            .flat_map(|control| control.transaction().edits());
        if !edits.map(|edit| edit.ref_name()).all(is_shown) || !states.keys().copied().all(is_shown)
        {
            return Err(corrupt_path(
                "capsule-protocol ref heads",
                "materialized capsules do not match visible ref-head state",
            ));
        }

        let mut visible_ref_transactions = previous.visible_ref_transactions.clone();
        let mut ref_capsule_counts = previous.ref_capsule_counts.clone();
        let mut ref_frontier_bytes = previous.ref_frontier_bytes.clone();
        for moved in &moved {
            let added = moved.added.iter().map(CapsulePointer::size).sum::<u64>();
            if let Some(id) = moved.state.transaction_id() {
                visible_ref_transactions.insert(moved.name.to_owned(), id.to_owned());
            }
            ref_capsule_counts.insert(moved.name.to_owned(), moved.pending);
            *ref_frontier_bytes.entry(moved.name.to_owned()).or_default() += added;
        }
        let mut catalog_sources = previous.catalog_sources.clone();
        if let Some(sources) = &mut catalog_sources {
            for run in &runs {
                sources.extend(run.control.catalog_source(&self.layout)?);
            }
        }
        let git_packs = match previous.git_packs.get() {
            Some(known) => with_later_runs(known, &self.layout, &runs)?.map(Arc::new),
            None => None,
        };
        let sources = runs.iter().filter_map(|run| run.source.as_ref());
        Ok(Some(CapsuleRepositoryView {
            root: self.root.clone(),
            ref_head_cache: None,
            browse_indexes: None,
            checkpoint: previous.checkpoint.clone(),
            checkpoint_visibility: previous.checkpoint_visibility.clone(),
            reconciled_visibility: None,
            paged_visibility: Some(closures),
            capsules: Vec::new(),
            pending_capsule_count: previous.pending_capsule_count + controls.len() as u64,
            capsule_controls: appended(&previous.capsule_controls, controls),
            tip_bound_transitions: Arc::clone(&previous.tip_bound_transitions),
            metadata_layout: Some(self.layout.clone()),
            pending: self.layout.store().pending_objects().cloned(),
            git_heads: Some(Arc::clone(&self.heads)),
            git_packs: git_packs.map_or_else(OnceLock::new, OnceLock::from),
            refs,
            peeled_refs,
            visible_ref_transactions,
            ref_capsule_counts,
            ref_frontier_bytes,
            frontier_bytes,
            capsule_run_pointers,
            capsule_run_hashes,
            capsule_run_sources: appended(
                &previous.capsule_run_sources,
                sources.clone().map(|(source, _)| source.clone()),
            ),
            catalog_sources,
            capsule_run_bytes: BTreeMap::new(),
            capsule_run_indexes: appended(
                &previous.capsule_run_indexes,
                sources.map(|(_, indexes)| Arc::clone(indexes)),
            ),
            capsule_runs: appended(&previous.capsule_runs, runs.iter().cloned()),
            capsule_run_member_oids: Arc::clone(&previous.capsule_run_member_oids),
            frontier_object_admission: Arc::clone(&previous.frontier_object_admission),
        }))
    }

    async fn full_view(
        &self,
        limits: CapsuleReadLimits,
        load: CheckpointLoad,
    ) -> Result<CapsuleRepositoryView> {
        let visible = self.visible()?;
        let mut view =
            assemble_view(&self.layout, self.root.clone(), limits, visible, load).await?;
        view.ref_head_cache = self.checkpoint_cache().await?;
        Ok(view)
    }

    async fn checkpoint_cache(
        &self,
    ) -> Result<Option<crab_metadata::capsule_protocol::RefHeadCache>> {
        // Encoding/compression is bounded CPU work. Pin only immutable capture
        // data so cancellation can release the view without invalidating a worker.
        let heads = Arc::clone(&self.heads);
        tokio::task::spawn_blocking(move || heads.checkpoint_cache())
            .await
            .map_err(ReadError::RefHeadCacheTask)?
            .map_err(ReadError::from)
    }
}

/// Add to a copy of `known`.
fn appended<T: Clone>(known: &SharedList<T>, added: impl IntoIterator<Item = T>) -> SharedList<T> {
    let mut list = known.clone();
    list.extend(added);
    list
}

fn run_hash(pointer: &CapsulePointer) -> Result<MerkleHash> {
    MerkleHash::from_hex(pointer.hash())
        .map_err(|error| corrupt_path("capsule run pointer", error.to_string()))
}

fn run_hashes(pointers: &[CapsulePointer]) -> Result<SharedMap<MerkleHash, ()>> {
    let hashes = pointers.iter().map(|pointer| Ok((run_hash(pointer)?, ())));
    hashes.collect()
}

fn may_have_layered_cold_clone_packs(
    root: &crab_metadata::capsule_protocol::RepositoryRoot,
    heads: &[impl std::borrow::Borrow<crab_metadata::capsule_protocol::CapsuleRefHead>],
    active: &BTreeSet<String>,
) -> bool {
    if root.checkpoint().is_none() {
        return true;
    }
    // Validated positions bind the newest frontier transaction. A newer
    // visible position leaves a suffix that checkpoint packs cannot cover.
    root.capsule_frontier().is_empty()
        && heads.iter().map(std::borrow::Borrow::borrow).all(|head| {
            head.visible(active)
                .transaction_id()
                .is_none_or(|transaction| {
                    root.compacted_ref_transactions()
                        .get(head.ref_name())
                        .is_some_and(|compacted| compacted == transaction)
                })
        })
}

/// One decoded capsule run of a captured frontier.
///
/// Its pointer authenticates everything here, so views of one repository share
/// it instead of reading and checking the run again.
struct OpenedRun {
    pointer: CapsulePointer,
    control: CapsuleRunControl,
    capsules: Vec<CapsuleControl>,
    /// The run's Git packs and the index range to read for each. Ref-only runs have none.
    source: Option<(PackSourceDescriptor, Arc<[PackRange]>)>,
    /// Every object of each pack, which Git views keep for small runs.
    objects: Option<Vec<Vec<[u8; 20]>>>,
}

impl OpenedRun {
    fn new(
        pointer: CapsulePointer,
        control: CapsuleRunControl,
        capsules: Vec<CapsuleControl>,
    ) -> Result<Self> {
        // Validate the source boundary only when this run contributes Git members.
        let source = if control.git_packs().is_empty() {
            None
        } else {
            Some((
                control.source_descriptor()?,
                control.git_index_ranges()?.into(),
            ))
        };
        Ok(Self {
            pointer,
            control,
            capsules,
            source,
            objects: None,
        })
    }

    async fn load_for_git(router: &StoreLayout<Store>, pointer: CapsulePointer) -> Result<Self> {
        let (mut control, mut capsules) =
            crab_metadata::capsule_protocol::load_capsule_run_fetch_control(router, &pointer)
                .await
                .map_err(metadata_control_error)?;
        // Ordering the pending transactions needs the evidence of each. Runs load at
        // once, so that pass would otherwise make these requests one after another.
        if let [capsule] = capsules.as_mut_slice() {
            capsule.coalesce_transition(&mut pointer.size());
        }
        for capsule in &capsules {
            let headers = capsule.paged_visibility_headers(router.store());
            headers.await.map_err(metadata_control_error)?;
        }
        // Decoded admission takes several times the space of the lists.
        let admission = control.take_admission();
        let maximum = capsules.len().saturating_mul(MAX_LISTED_OBJECTS);
        let objects = admission
            .filter(|admission| admission.entries().count() <= maximum)
            .map(|admission| objects_by_member(&admission, control.git_packs().len()))
            .transpose()?;
        Ok(Self {
            objects,
            ..Self::new(pointer, control, capsules)?
        })
    }
}

/// One authenticated repository root and every post-checkpoint capsule it names.
///
/// Every push continues the last Git view, so each list that gains an item with a push
/// shares its earlier ones.
#[derive(Clone)]
pub struct CapsuleRepositoryView {
    root: crab_metadata::capsule_protocol::RootSnapshot,
    ref_head_cache: Option<RefHeadCache>,
    browse_indexes: Option<crab_metadata::capsule_protocol::BrowseIndexes>,
    checkpoint: Option<Arc<LayeredCheckpoint>>,
    checkpoint_visibility: Option<Arc<crab_metadata::capsule_protocol::LayeredVisibilityReader>>,
    // Complete opening already reconciles every transaction. Keep that immutable
    // result so maintenance does not replay the entire history a second time.
    reconciled_visibility: Option<Arc<crab_metadata::git_visibility::GitVisibilityIndex>>,
    // Git opening reconciles the same transactions against checkpoint pages.
    paged_visibility: Option<Arc<CapturedVisibility>>,
    capsules: Vec<Capsule>,
    capsule_controls: SharedList<CapsuleControl>,
    tip_bound_transitions: Arc<CapsuleTipBoundTransitions>,
    metadata_layout: Option<StoreLayout<Store>>,
    /// Accepted leaves that this view names and the origin may lack.
    pending: Option<PendingObjects>,
    // The heads that a Git view shows. A later one continues from them.
    git_heads: Option<Arc<RefHeadSnapshot>>,
    // Built when a repository is first opened from this view.
    git_packs: OnceLock<Arc<PackInventory>>,
    // Decoded runs in frontier order. They supply the transitions that opening
    // left out, and a later Git view continues from them.
    capsule_runs: SharedList<Arc<OpenedRun>>,
    refs: BTreeMap<String, String>,
    peeled_refs: BTreeMap<String, String>,
    visible_ref_transactions: BTreeMap<String, String>,
    ref_capsule_counts: BTreeMap<String, u32>,
    ref_frontier_bytes: BTreeMap<String, u64>,
    pending_capsule_count: u64,
    /// The size of all runs together.
    frontier_bytes: u64,
    capsule_run_pointers: SharedList<CapsulePointer>,
    /// The runs that `capsule_run_pointers` lists.
    capsule_run_hashes: SharedMap<MerkleHash, ()>,
    capsule_run_sources: SharedList<PackSourceDescriptor>,
    // Fetch-only captures omit reconciled logical deltas. Distinguish that
    // state from a proven empty suffix so catalog absence cannot hide data.
    catalog_sources: Option<SharedList<crab_metadata::capsule_protocol::RunCatalogSource>>,
    capsule_run_bytes: BTreeMap<String, Bytes>,
    // The index range to read for each member of `capsule_run_sources`.
    capsule_run_indexes: SharedList<Arc<[PackRange]>>,
    // Fetch and integrity callers clone captured views. Share these immutable
    // tables so each clone does not copy the complete team placement inventory.
    capsule_run_member_oids: Arc<BTreeMap<String, Vec<Vec<[u8; 20]>>>>,
    frontier_object_admission: Arc<BTreeMap<[u8; 20], BTreeSet<String>>>,
}

impl std::fmt::Debug for CapsuleRepositoryView {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Captured transports may contain credentials; diagnostics expose identity only.
        formatter
            .debug_struct("CapsuleRepositoryView")
            .field("root_digest", &self.root.record().digest())
            .field("ref_count", &self.refs.len())
            .field("frontier_count", &self.capsule_run_pointers.len())
            .finish_non_exhaustive()
    }
}

/// One complete layered Git pack that can be copied directly to a clone.
///
/// This is admitted only for a cold, unfiltered clone whose authenticated view
/// contains only self-contained members. Consumers must verify the streamed
/// bytes; the wire layer additionally requires exactly one member.
#[derive(Debug, Clone)]
pub struct LayeredColdClonePack {
    /// Immutable source object containing the pack body.
    pub source_path: object_store::path::Path,
    /// Byte range of the complete Git pack in `source_path`.
    pub pack_range: std::ops::Range<u64>,
    /// Authenticated BLAKE3 identity of the pack body.
    pub content_hash: String,
    /// Git SHA-1 trailer committed by the pack descriptor.
    pub git_checksum: String,
    /// Object count committed by the pack descriptor.
    pub object_count: u64,
}

/// Installed pack paths and connectivity evidence verified from their indexes.
#[derive(Debug)]
pub struct InstalledGitPacks {
    /// Canonical pack files now present in the destination object database.
    pub paths: Vec<PathBuf>,
    /// The installed index union exactly matches the authenticated visible closure.
    pub complete_visibility: bool,
}

/// One authenticated per-ref visibility transition available to an ordinary fetch.
///
/// The object sets are derived from the capsule's signed visibility edit. They
/// are an optimization hint only: callers must still require an exact
/// old-tip-to-new-tip chain and fall back to graph traversal when that chain is
/// unavailable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapsuleVisibilityTransition {
    /// Authenticated closure base, possibly borrowed from another ref at creation.
    pub old_oid: Option<ObjectId>,
    /// Ref tip made visible by this transition.
    pub new_oid: ObjectId,
    /// Objects added to the prior ref closure.
    pub added: crab_metadata::git_visibility::GitVisibilityObjects,
    /// Objects removed from the prior ref closure.
    pub removed: crab_metadata::git_visibility::GitVisibilityObjects,
}

/// Authenticated transition history grouped by ref name.
pub type CapsuleTipBoundTransitions = BTreeMap<String, Vec<CapsuleVisibilityTransition>>;

fn visibility_index_for_checkpoint(
    checkpoint: Option<&LayeredCheckpoint>,
) -> Result<crab_metadata::git_visibility::GitVisibilityIndex> {
    let empty = || {
        crab_metadata::git_visibility::GitVisibilityIndex::new(
            0,
            "",
            "0".repeat(64),
            BTreeMap::new(),
        )
    };
    match checkpoint {
        Some(checkpoint) => Ok(checkpoint
            .visibility_index(0, &"0".repeat(64), &"0".repeat(64))?
            .unwrap_or(empty()?)),
        None => Ok(empty()?),
    }
}

/// One authenticated root and its transaction-consistent mutable ref state.
///
/// This view intentionally excludes checkpoint and capsule payloads. Writers
/// may use it for ref policy and expected-old validation, but consumers of Git
/// objects or pointer catalogs must open a [`CapsuleRepositoryView`].
#[derive(Debug, Clone)]
pub struct CapsuleRefView {
    root: crab_metadata::capsule_protocol::RootSnapshot,
    refs: BTreeMap<String, String>,
    peeled_refs: BTreeMap<String, String>,
    visible_ref_transactions: BTreeMap<String, String>,
    push_ref_head_bases: BTreeMap<String, Option<(Bytes, crab_storage::ETag)>>,
}

impl CapsuleRefView {
    fn from_tips(
        root: crab_metadata::capsule_protocol::RootSnapshot,
        tips: crab_metadata::capsule_protocol::RefTips,
    ) -> Self {
        Self {
            root,
            refs: tips.refs,
            peeled_refs: tips.peeled_refs,
            visible_ref_transactions: tips.transactions,
            push_ref_head_bases: BTreeMap::new(),
        }
    }

    /// Return the authoritative repository root captured with this ref state.
    #[must_use]
    pub fn root_snapshot(&self) -> &crab_metadata::capsule_protocol::RootSnapshot {
        &self.root
    }

    /// Return refs materialized from the compacted root and captured heads.
    #[must_use]
    pub fn refs(&self) -> &BTreeMap<String, String> {
        &self.refs
    }

    /// Return peeled refs materialized from the same captured heads.
    #[must_use]
    pub fn peeled_refs(&self) -> &BTreeMap<String, String> {
        &self.peeled_refs
    }

    /// Return the transaction identity visible at each captured ref.
    #[must_use]
    pub fn visible_ref_transactions(&self) -> &BTreeMap<String, String> {
        &self.visible_ref_transactions
    }

    /// Return captured ref-head bodies and CAS versions from a push admission view.
    #[must_use]
    pub fn push_ref_head_bases(&self) -> &BTreeMap<String, Option<(Bytes, crab_storage::ETag)>> {
        &self.push_ref_head_bases
    }

    /// Return the symbolic HEAD target owned by the compacted root.
    #[must_use]
    pub fn head(&self) -> &str {
        self.root.record().root().head()
    }
}

impl From<CapsuleRepositoryView> for CapsuleRefView {
    fn from(view: CapsuleRepositoryView) -> Self {
        Self {
            root: view.root,
            refs: view.refs,
            peeled_refs: view.peeled_refs,
            visible_ref_transactions: view.visible_ref_transactions,
            push_ref_head_bases: BTreeMap::new(),
        }
    }
}

/// Payload-free fingerprint used by background maintenance polling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapsuleRepositoryActivity {
    state_digest: String,
    capsule_count: u64,
    frontier_bytes: u64,
    ref_count: u64,
}

impl CapsuleRepositoryActivity {
    /// Return the digest covering the root and every visible per-ref position.
    #[must_use]
    pub fn state_digest(&self) -> &str {
        &self.state_digest
    }

    /// Return distinct logical capsules not covered by the captured checkpoint.
    #[must_use]
    pub const fn capsule_count(&self) -> u64 {
        self.capsule_count
    }

    /// Return the physical bytes of all runs that the checkpoint does not hold.
    #[must_use]
    pub const fn frontier_bytes(&self) -> u64 {
        self.frontier_bytes
    }

    /// Return the number of refs in the transaction-consistent view.
    #[must_use]
    pub const fn ref_count(&self) -> u64 {
        self.ref_count
    }
}

fn committed_heads(
    heads: &RefHeadSnapshot,
) -> impl ExactSizeIterator<Item = Result<crab_metadata::capsule_protocol::CapsuleRefHead>> + '_ {
    heads.heads().iter().map(|head| {
        head.commit(head.visible(heads.active()).clone())
            .map_err(metadata_control_error)
    })
}

impl CapsuleRepositoryView {
    /// Whether this capture can read owner-local leaves, even after their refs are installed.
    ///
    /// A published run can contain multiple leaves without publishing each leaf at
    /// its original path. A peer cannot assume it can reopen this view by root.
    #[must_use]
    pub fn has_pending_overlay(&self) -> bool {
        self.pending.is_some()
    }

    /// Identify the same settled Git capture within a repository placement.
    /// Equality does not authorize a fetch or protect its sources against GC.
    #[must_use]
    pub fn git_capture_digest(&self) -> Option<[u8; 32]> {
        if self.has_pending_overlay() || self.root().root().gc_fence().is_some() {
            return None;
        }
        // A prepared head can become visible without changing its body. Only
        // settled listings bind every activation as well as the physical heads.
        let listing = self.git_heads.as_ref()?.settled_listing_digest()?;
        let mut hash = blake3::Hasher::new_derive_key("crab settled git capture v1");
        hash.update(self.root().digest().as_bytes());
        hash.update(&listing);
        Some(*hash.finalize().as_bytes())
    }

    /// Export only the visible states of a settled Git capture, without direct grants.
    /// The caller must retain the immutable sources before dispatching these heads.
    pub fn git_committed_heads(
        &self,
    ) -> Option<
        impl ExactSizeIterator<Item = Result<crab_metadata::capsule_protocol::CapsuleRefHead>> + '_,
    > {
        self.git_capture_digest()?;
        Some(committed_heads(self.git_heads.as_ref()?))
    }

    /// Revalidate a selected Git view against its own origin without opening newer refs.
    /// Observe both GC domains before this check and validate them after registering
    /// the exact view. A previous sweep may have retired an older listed tip.
    pub async fn git_capture_is_current(
        &self,
        origin: &StoreLayout<Store>,
        max_heads: usize,
    ) -> Result<bool> {
        let Some(heads) = &self.git_heads else {
            return Ok(false);
        };
        if self.git_capture_digest().is_none() || heads.heads().len() > max_heads {
            return Ok(false);
        }
        let (root, listed) = tokio::try_join!(
            load_root(origin),
            RefHeadListing::read_bounded(origin, max_heads),
        )
        .map_err(metadata_control_error)?;
        Ok(root.record().digest() == self.root().digest()
            && listed.is_some_and(|listing| heads.is_current(&listing)))
    }

    /// Return bounded provider receipts captured with this complete metadata view.
    #[must_use]
    pub fn ref_head_cache(&self) -> Option<&RefHeadCache> {
        self.ref_head_cache.as_ref()
    }

    /// Return the authoritative repository generation and ref state.
    #[must_use]
    pub fn root(&self) -> &RootRecord {
        self.root.record()
    }

    /// Return the provider CAS token bound to the loaded root.
    #[must_use]
    pub fn root_snapshot(&self) -> &crab_metadata::capsule_protocol::RootSnapshot {
        &self.root
    }

    /// Return the metadata-only layered checkpoint, when this view names one.
    #[must_use]
    pub fn layered_checkpoint(&self) -> Option<&LayeredCheckpoint> {
        self.checkpoint.as_deref()
    }

    /// Return every verified post-checkpoint capsule in publication order.
    #[must_use]
    pub fn capsules(&self) -> &[Capsule] {
        &self.capsules
    }

    /// Reuse complete tiny frontier runs during selected-pack maintenance.
    ///
    /// Larger retained fetch runs stay at their authenticated origins for
    /// maintenance. This bounds additional decoding across the whole frontier,
    /// while existing selected-member validation still checks every payload.
    pub fn repack_capsules(&self) -> Result<std::borrow::Cow<'_, [Capsule]>> {
        let retained_bytes = self
            .capsule_run_bytes
            .values()
            .try_fold(0_usize, |total, bytes| total.checked_add(bytes.len()));
        if self.capsule_run_bytes.is_empty()
            || retained_bytes.is_none_or(|bytes| bytes > REPACK_INLINE_FRONTIER_MAX_BYTES as usize)
            || self
                .capsule_run_pointers
                .iter()
                .any(|pointer| !self.capsule_run_bytes.contains_key(pointer.hash()))
        {
            return Ok(std::borrow::Cow::Borrowed(&self.capsules));
        }
        let mut capsules = self.capsules.clone();
        for bytes in self.capsule_run_bytes.values() {
            let run = CapsuleRun::decode(bytes.clone())?;
            capsules.extend_from_slice(run.capsules());
        }
        Ok(std::borrow::Cow::Owned(capsules))
    }

    /// Return authenticated control-only capsules loaded for a layered view.
    #[must_use]
    pub fn capsule_controls(&self) -> &[CapsuleControl] {
        self.capsule_controls.as_slice()
    }

    /// Return the refs materialized from the compacted root and per-ref heads.
    #[must_use]
    pub fn refs(&self) -> &BTreeMap<String, String> {
        &self.refs
    }

    /// Return the peeled refs materialized from the same stable view.
    #[must_use]
    pub fn peeled_refs(&self) -> &BTreeMap<String, String> {
        &self.peeled_refs
    }

    /// Return the symbolic HEAD target owned by the compacted control root.
    #[must_use]
    pub fn head(&self) -> &str {
        self.root.record().root().head()
    }

    /// Return the visible per-ref transaction positions captured by this view.
    #[must_use]
    pub fn visible_ref_transactions(&self) -> &BTreeMap<String, String> {
        &self.visible_ref_transactions
    }

    /// Return the post-checkpoint capsule count for one independently mutable ref.
    #[must_use]
    pub fn ref_capsule_count(&self, ref_name: &str) -> u32 {
        self.ref_capsule_counts
            .get(ref_name)
            .copied()
            .unwrap_or_default()
    }

    /// Return the physical run bytes retained by one captured ref frontier.
    #[must_use]
    pub fn ref_frontier_bytes(&self, ref_name: &str) -> u64 {
        self.ref_frontier_bytes
            .get(ref_name)
            .copied()
            .unwrap_or_default()
    }

    /// Return the physical bytes of all runs that the checkpoint does not hold.
    #[must_use]
    pub const fn frontier_bytes(&self) -> u64 {
        self.frontier_bytes
    }

    /// Return every immutable capsule run reachable from this exact view.
    #[must_use]
    pub fn capsule_run_pointers(&self) -> &[CapsulePointer] {
        self.capsule_run_pointers.as_slice()
    }

    /// Return the authenticated physical sources for the visible capsule runs.
    #[must_use]
    pub fn capsule_run_sources(&self) -> &[PackSourceDescriptor] {
        self.capsule_run_sources.as_slice()
    }

    /// Return the verified sorted object IDs for each capsule-run pack member.
    ///
    /// The map is populated only for complete views, where run bodies are
    /// already authenticated in memory. Control-only fetch views rely on the
    /// checkpoint's ordinal admission proof instead.
    #[must_use]
    pub fn capsule_run_member_oids(&self) -> &BTreeMap<String, Vec<Vec<[u8; 20]>>> {
        &self.capsule_run_member_oids
    }

    /// Return exact frontier object-to-source-member candidates derived from
    /// authenticated visibility deltas.
    #[must_use]
    pub fn frontier_object_admission(&self) -> &BTreeMap<[u8; 20], BTreeSet<String>> {
        &self.frontier_object_admission
    }

    /// Return authenticated visibility transitions for requested captured refs.
    ///
    /// This is used only to avoid re-walking a known ref update. The returned
    /// transitions remain bound to the loaded root and controls; a consumer
    /// must not use a partial chain as an authorization proof.
    pub async fn tip_bound_transitions(
        &self,
        ref_names: &[String],
    ) -> Result<CapsuleTipBoundTransitions> {
        let names = ref_names
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        let mut transitions = self
            .tip_bound_transitions
            .iter()
            .filter(|(name, _)| names.contains(name.as_str()))
            .map(|(name, values)| (name.clone(), values.clone()))
            .collect::<CapsuleTipBoundTransitions>();
        // Transaction headers already authenticate which refs a control edits.
        // Keep unrelated histories cold; selected sections still receive their
        // complete hash, edit and object-set validation before supplying hints.
        let selected = self
            .capsule_runs
            .iter()
            .flat_map(|run| &run.capsules)
            .filter(|control| {
                control
                    .transaction()
                    .edits()
                    .iter()
                    .any(|edit| names.contains(edit.ref_name()))
            })
            .cloned()
            .collect::<Vec<_>>();
        let controls =
            if let Some(layout) = &self.metadata_layout {
                futures_util::stream::iter(selected.into_iter().map(|control| async move {
                    control.materialize_visibility(layout.store()).await
                }))
                .buffered(CAPSULE_FRONTIER_READ_CONCURRENCY)
                .try_collect::<Vec<_>>()
                .await?
            } else {
                // Footer views already retain complete authenticated controls. Keep
                // their shared sets compact until the planner selects a have-to-want chain.
                selected
            };
        for (name, values) in build_tip_bound_transitions(&[], &controls)? {
            if names.contains(name.as_str()) {
                transitions.entry(name).or_default().extend(values);
            }
        }
        Ok(transitions)
    }

    /// Admit the complete layered cold-clone pack set for this exact view.
    ///
    /// The classic remote-helper fetch contract can install several immutable
    /// packs directly into the local object database. Protocol-v2's wire
    /// response still uses the singular member method below, because its
    /// `packfile` response cannot concatenate multiple complete packs.
    pub fn layered_cold_clone_packs(
        &self,
        layout: &StoreLayout<Store>,
        max_bytes: u64,
    ) -> Result<Option<Vec<LayeredColdClonePack>>> {
        let Some(sources) = self.layered_cold_clone_sources() else {
            return Ok(None);
        };

        let mut total_pack_bytes = 0_u64;
        let mut packs = Vec::new();
        for source in sources {
            let source_path = match source.kind() {
                PackSourceKind::CapsuleRun => layout.capsule_path(source.object_hash()),
                PackSourceKind::PackLayer => layout.capsule_pack_layer_path(source.object_hash()),
            };
            for member in source.members() {
                // A direct install preserves the immutable pack bytes exactly;
                // an external delta base would require response-pack repair or
                // a separately proven local base, so fail closed here.
                if !member.external_delta_bases().is_empty() {
                    return Ok(None);
                }
                let pack_end = member
                    .pack()
                    .offset()
                    .checked_add(member.pack().length())
                    .ok_or_else(|| corrupt_path("layered cold clone", "pack range overflowed"))?;
                if pack_end > source.object_size() {
                    return Err(corrupt_path(
                        "layered cold clone",
                        "pack range exceeds its authenticated source",
                    ));
                }
                total_pack_bytes = total_pack_bytes
                    .checked_add(member.pack().length())
                    .ok_or_else(|| {
                        corrupt_path("layered cold clone", "pack byte count overflowed")
                    })?;
                if max_bytes > 0 && total_pack_bytes > max_bytes {
                    return Ok(None);
                }
                packs.push(LayeredColdClonePack {
                    source_path: source_path.clone(),
                    pack_range: member.pack().offset()..pack_end,
                    content_hash: member.pack().blake3().to_owned(),
                    git_checksum: member.git_checksum().to_owned(),
                    object_count: member.object_count(),
                });
            }
        }
        if packs.is_empty() {
            return Ok(None);
        }
        Ok(Some(packs))
    }

    /// Admit the one-pack cold-clone fast path for protocol-v2's wire format.
    pub fn layered_cold_clone_pack(
        &self,
        layout: &StoreLayout<Store>,
        max_bytes: u64,
    ) -> Result<Option<LayeredColdClonePack>> {
        let Some(mut packs) = self.layered_cold_clone_packs(layout, max_bytes)? else {
            return Ok(None);
        };
        if packs.len() != 1 {
            return Ok(None);
        }
        Ok(packs.pop())
    }

    fn layered_cold_clone_sources(&self) -> Option<&[PackSourceDescriptor]> {
        if let Some(checkpoint) = self.layered_checkpoint() {
            // Footer-only views omit capsule controls, but their ref positions
            // still expose newer transactions. Installing only checkpoint
            // sources must not discard that newer frontier.
            return (self.capsules.is_empty()
                && self.capsule_controls.is_empty()
                && self.root.record().root().capsule_frontier().is_empty()
                && self.ref_capsule_counts.values().all(|count| *count == 0))
            .then(|| checkpoint.sources());
        }
        (self.checkpoint.is_none()
            && self.capsules.is_empty()
            && self.capsule_controls.is_empty()
            && self.capsule_run_pointers.len() == 1
            && self.capsule_run_sources.len() == 1)
            .then(|| self.capsule_run_sources())
    }

    #[cfg(feature = "hydration")]
    fn verify_cold_clone_visibility(&self, object_ids: &[[u8; 20]]) -> Result<bool> {
        for tip in self.refs.values().chain(self.peeled_refs.values()) {
            let oid = ObjectId::from_hex(tip.as_bytes())
                .map_err(|_| corrupt_path("layered cold clone", "ref tip is not SHA-1"))?;
            let oid: [u8; 20] = oid
                .as_bytes()
                .try_into()
                .map_err(|_| corrupt_path("layered cold clone", "ref tip is not SHA-1"))?;
            if object_ids.binary_search(&oid).is_err() {
                return Err(corrupt_path(
                    "layered cold clone",
                    "authenticated ref tip is absent from the downloaded pack indexes",
                ));
            }
        }
        if let Some(checkpoint) = self.layered_checkpoint() {
            let Some(expected) = checkpoint.cold_clone_object_set_digest() else {
                return Ok(false);
            };
            // Physical packs may retain unreachable objects. That is not an
            // exact-closure proof; the caller must run native connectivity.
            if checkpoint.cold_clone_object_count() != u64::try_from(object_ids.len()).ok() {
                return Ok(false);
            }
            if visibility_object_set_digest(object_ids) != expected {
                return Err(corrupt_path(
                    "layered cold clone",
                    "pack index union does not match the authenticated visibility proof",
                ));
            }
            return Ok(true);
        }
        if object_ids.len() != self.frontier_object_admission.len() {
            return Ok(false);
        }
        if !object_ids.iter().eq(self.frontier_object_admission.keys()) {
            return Err(corrupt_path(
                "layered cold clone",
                "pack index union does not match authenticated run admission",
            ));
        }
        Ok(true)
    }

    /// Return the distinct logical capsules not covered by the captured checkpoint.
    pub fn capsule_count(&self) -> Result<u64> {
        Ok(self.pending_capsule_count)
    }

    /// Return the number of Git packs authenticated by this exact view.
    #[must_use]
    pub fn git_pack_count(&self) -> usize {
        self.source_pack_members().count()
    }

    /// Return the total authenticated Git pack-body bytes in this exact view.
    pub fn git_pack_bytes(&self) -> Result<u64> {
        self.source_pack_members().try_fold(0_u64, |total, pack| {
            total
                .checked_add(pack.pack().length())
                .ok_or_else(|| ReadError::internal("capsule Git pack byte total overflowed"))
        })
    }

    /// Return the total Git objects declared by the authenticated pack inventory.
    pub fn git_object_count(&self) -> Result<u64> {
        self.source_pack_members().try_fold(0_u64, |total, pack| {
            total
                .checked_add(pack.object_count())
                .ok_or_else(|| ReadError::internal("capsule Git object count overflowed"))
        })
    }

    /// Return a digest that changes with the root or any visible per-ref position.
    #[must_use]
    pub fn state_digest(&self) -> String {
        state_digest(self.root.record(), &self.visible_ref_transactions)
    }

    /// Return derived indexes bound to this view's exact visible state.
    #[must_use]
    pub fn browse_indexes(&self) -> Option<&crab_metadata::capsule_protocol::BrowseIndexes> {
        self.browse_indexes.as_ref()
    }

    /// Attach derived indexes only when they name this exact captured state.
    ///
    /// Stale records are ignored. Open the result with `git_repository_from_store`;
    /// the explicit private-store reader cannot load origin index objects.
    #[must_use]
    pub fn with_browse_indexes(
        mut self,
        indexes: Option<crab_metadata::capsule_protocol::BrowseIndexes>,
    ) -> Self {
        self.browse_indexes = indexes.filter(|value| value.state_digest() == self.state_digest());
        self
    }

    /// Construct complete physical lookup pages from the captured source inventory.
    ///
    /// The caller holds generation/GC ownership and publishes readiness only after the upload,
    /// which proves the stored bytes.
    pub async fn build_object_index(
        &self,
        layout: &StoreLayout<Store>,
        max_bytes: u64,
        cancel: &CancellationToken,
    ) -> Result<crab_metadata::git_object_locator::PagedGitObjectIndexWrite> {
        self.build_object_index_with_commits(layout, max_bytes, cancel)
            .await
            .map(|(write, _)| write)
    }

    /// Construct physical lookup pages and return commit candidates in pack order.
    ///
    /// The caller holds generation/GC ownership and publishes readiness only after the upload,
    /// which proves the stored bytes.
    pub async fn build_object_index_with_commits(
        &self,
        layout: &StoreLayout<Store>,
        max_bytes: u64,
        cancel: &CancellationToken,
    ) -> Result<(
        crab_metadata::git_object_locator::PagedGitObjectIndexWrite,
        Vec<[u8; 20]>,
    )> {
        let layout = &self.readable(layout);
        let placed = placed_packs(self.pack_sources())?;
        let inventory = placed.iter().map(|pack| pack.entry()).collect::<Vec<_>>();
        let members = placed
            .iter()
            .map(|pack| pack.read(layout))
            .collect::<Vec<_>>();
        let entries = physical_locators_for_members(&members, layout, max_bytes, cancel).await?;
        let snapshot = self.git_snapshot()?;
        let worker_cancel = cancel.clone();
        let (write, commits) = tokio::task::spawn_blocking(move || {
            if worker_cancel.is_cancelled() {
                return Err(ReadError::Cancelled);
            }
            let mut commits = entries
                .iter()
                .filter(|(_, locator)| {
                    locator.metadata.kind
                        == Some(crab_metadata::git_object_locator::GitObjectKind::Commit)
                })
                .map(|(oid, locator)| (locator.pack_id, locator.location.pack_offset, *oid))
                .collect::<Vec<_>>();
            commits.sort_unstable();
            let mut seen = HashSet::new();
            let commits = commits
                .into_iter()
                .filter_map(|(_, _, oid)| seen.insert(oid).then_some(oid))
                .collect();
            let write = crab_metadata::git_object_locator::PagedGitObjectIndexWrite::build(
                &snapshot.manifest_etag,
                &snapshot.manifest,
                &inventory,
                &entries,
            )?;
            Ok((write, commits))
        })
        .await
        .map_err(|error| ReadError::Io(std::io::Error::other(error)))??;
        if cancel.is_cancelled() {
            return Err(ReadError::Cancelled);
        }
        if max_bytes > 0 && write.body_bytes() > max_bytes {
            return Err(ReadError::CapsuleReadLimit {
                resource: "physical Git index output",
                maximum: max_bytes,
            });
        }
        Ok((write, commits))
    }

    /// Capture the exact Git state for derived indexes without reading or writing v1 metadata.
    ///
    /// The synthetic ETag binds visible per-ref positions, not only the root.
    /// It is a snapshot identity, never an object-store CAS token.
    pub fn git_snapshot(&self) -> Result<crab_metadata::manifest_store::RepositorySnapshot> {
        let packs = self.git_pack_manifest_entries()?;
        let manifest = self.git_manifest(&packs)?;
        let state_digest = self.state_digest();
        Ok(crab_metadata::manifest_store::RepositorySnapshot {
            layout: crab_metadata::layout_descriptor::LayoutDescriptor::canonical(),
            manifest: manifest.clone(),
            manifest_etag: state_digest.clone(),
            journal: crab_metadata::ref_journal::RefJournalSnapshot {
                refs: manifest.refs,
                peeled_refs: manifest.peeled_refs,
                head: manifest.head,
                packs,
                shards: Vec::new(),
                transactions: Vec::new(),
                ordered_edits: Vec::new(),
                visible_heads: BTreeMap::new(),
                state_digest,
            },
        })
    }

    /// Capture batched catalog lookup against this view's checkpoint and selected deltas.
    ///
    /// Checkpoint and run pages stay cold until selected dependency queries;
    /// exact logical-capsule order excludes unrelated physical run occurrences.
    /// Fetch-only captures return `ReadError::IncompleteCatalogView`.
    pub fn pointer_catalog_lookup(
        &self,
        layout: &StoreLayout<Store>,
        maximum: u64,
    ) -> Result<crab_metadata::capsule_protocol::PointerCatalogLookup> {
        let sources = self
            .catalog_sources
            .as_ref()
            .ok_or(ReadError::IncompleteCatalogView)?;
        let lookup = self
            .checkpoint
            .as_ref()
            .map(|checkpoint| checkpoint.pointer_catalog_lookup(layout, maximum))
            .transpose()?
            .unwrap_or_else(|| {
                crab_metadata::capsule_protocol::PointerCatalogLookup::empty(maximum)
            });
        // Without a run catalog there is no row to put in publication order.
        let order = if sources.is_empty() {
            Vec::new()
        } else {
            let capsules = self.capsules.iter().map(Capsule::hash);
            let controls = self.capsule_controls.iter().map(CapsuleControl::hash);
            capsules.chain(controls).map(str::to_owned).collect()
        };
        Ok(lookup
            .with_run_sources(sources.iter().cloned().collect(), &order)?
            .with_pending_objects(self.pending.clone()))
    }

    /// `layout` with the accepted leaves that this view names and the origin may lack.
    fn readable(&self, layout: &StoreLayout<Store>) -> StoreLayout<Store> {
        match &self.pending {
            Some(pending) => layout.with_pending_objects(pending),
            None => layout.clone(),
        }
    }

    /// Report authenticated catalog deltas not yet folded into the checkpoint.
    pub fn has_catalog_deltas(&self) -> Result<bool> {
        self.catalog_sources
            .as_ref()
            .ok_or(ReadError::IncompleteCatalogView)?;
        Ok(self.capsules.iter().any(|capsule| {
            capsule.sections().iter().any(|section| {
                section.kind() == crab_metadata::capsule_protocol::CapsuleSectionKind::CatalogDelta
            })
        }) || self
            .capsule_controls
            .iter()
            .any(CapsuleControl::has_catalog_delta))
    }

    /// Merge selected publication deltas in capture order without loading the checkpoint catalog.
    ///
    /// Dependencies may belong to the checkpoint. Fetch-only captures remain incomplete.
    pub async fn visible_pointer_catalog_delta(&self) -> Result<PointerCatalog> {
        self.catalog_sources
            .as_ref()
            .ok_or(ReadError::IncompleteCatalogView)?;
        let mut catalog = PointerCatalogAssembly::new(PointerCatalog::new());
        for capsule in &self.capsules {
            if let Some(delta) = capsule.pointer_catalog_delta()? {
                catalog.apply(&delta)?;
            }
        }
        for capsule in self.capsule_controls() {
            let layout = self.metadata_layout.as_ref().ok_or_else(|| {
                ReadError::internal("catalog materialization has no captured origin")
            })?;
            if let Some(delta) = capsule.materialize_catalog(layout.store()).await? {
                catalog.apply(&delta)?;
            }
        }
        Ok(catalog.finish_delta()?)
    }

    /// Materialize the complete generation-pinned external pointer catalog.
    ///
    /// Fetch-only captures return `ReadError::IncompleteCatalogView`.
    pub async fn pointer_catalog(&self) -> Result<PointerCatalog> {
        self.catalog_sources
            .as_ref()
            .ok_or(ReadError::IncompleteCatalogView)?;
        let base_catalog = match self.checkpoint.as_ref() {
            Some(checkpoint) => {
                let layout = self.metadata_layout.as_ref().ok_or_else(|| {
                    ReadError::internal("catalog materialization has no captured origin")
                })?;
                checkpoint
                    .pointer_catalog_from_store(
                        layout,
                        crab_metadata::capsule_protocol::MAX_CATALOG_BYTES,
                    )
                    .await?
            }
            None => PointerCatalog::new(),
        };
        let mut catalog = PointerCatalogAssembly::new(base_catalog);
        catalog.apply(&self.visible_pointer_catalog_delta().await?)?;
        Ok(catalog.finish()?)
    }

    /// Collect complete captured shard roots without retaining the merged catalog.
    pub async fn pointer_catalog_shard_hashes(&self) -> Result<Vec<String>> {
        Ok(self
            .pointer_catalog_inspection()
            .await?
            .into_shard_hashes()
            .await?)
    }

    /// Validate the complete captured catalog before streaming its external object descriptors.
    ///
    /// Fetch-only captures remain incomplete. Retain captured origin sources
    /// through construction, then await the cursor's `finish` on every returned path.
    pub async fn pointer_catalog_inspection(
        &self,
    ) -> Result<crab_metadata::capsule_protocol::PointerCatalogInspection> {
        self.catalog_sources
            .as_ref()
            .ok_or(ReadError::IncompleteCatalogView)?;
        let layout = self
            .metadata_layout
            .as_ref()
            .ok_or_else(|| ReadError::internal("catalog inspection has no captured origin"))?;
        Ok(crab_metadata::capsule_protocol::inspect_pointer_catalog(
            layout,
            self.layered_checkpoint()
                .and_then(LayeredCheckpoint::catalog),
            &self.capsules,
            self.capsule_controls(),
            crab_metadata::capsule_protocol::MAX_CATALOG_BYTES,
        )
        .await?)
    }

    /// Open the authenticated embedded Git packs as a filesystem-free repository.
    ///
    /// The returned handle is pinned to this exact root and uses a private
    /// in-memory object store. This lets protocol-v2 upload-pack reuse the
    /// bounded remote Git reader without publishing legacy manifests or pack
    /// sidecars alongside the capsule protocol.
    pub async fn git_repository(
        &self,
        identity: crab_remote_git::RepositoryIdentity,
        runtime: Arc<crab_remote_git::RemoteGitRuntime>,
        options: crab_remote_git::RepositoryOptions,
        max_input_bytes: u64,
        cancellation: &CancellationToken,
    ) -> Result<crab_remote_git::RemoteGitRepository> {
        if cancellation.is_cancelled() {
            return Err(ReadError::Cancelled);
        }
        if self.browse_indexes.is_some() {
            return Err(ReadError::internal(
                "browse indexes require the origin-backed Git reader",
            ));
        }
        let workspace = tempfile::tempdir()?;
        let installed = install_git_packs(self, workspace.path(), max_input_bytes).await?;
        let artifacts = self
            .capsules
            .iter()
            .cloned()
            .flat_map(|capsule| {
                let descriptors = capsule.git_packs().to_vec();
                descriptors.into_iter().map(move |descriptor| {
                    capsule
                        .section_bytes(descriptor.locator_section())
                        .map_err(ReadError::from)
                })
            })
            .collect::<Result<Vec<_>>>()?;
        if installed.len() != artifacts.len() {
            return Err(ReadError::internal(
                "capsule Git installation changed descriptor cardinality",
            ));
        }

        let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
        let layout = StoreLayout::new(store.clone(), "capsule-snapshot".to_owned());
        let mut inline_locators = std::collections::HashMap::new();
        for (pack_path, locator_bytes) in installed.into_iter().zip(artifacts) {
            if cancellation.is_cancelled() {
                return Err(ReadError::Cancelled);
            }
            let pack = Bytes::from(tokio::fs::read(&pack_path).await?);
            let index = Bytes::from(tokio::fs::read(pack_path.with_extension("idx")).await?);
            let reverse = Bytes::from(tokio::fs::read(pack_path.with_extension("rev")).await?);
            let pack_id = blake3::hash(&pack).to_hex().to_string();
            let locations = crab_git::pack_locator::PackLocationIter::open(
                &pack_path.with_extension("idx"),
                &pack_path.with_extension("rev"),
                pack.len() as u64,
            )
            .map_err(|error| corrupt_path("capsule Git locator", error.to_string()))?;
            let locator_entries =
                crab_git::pack_locator::decode_pack_kind_metadata_with_external_deltas(
                    &locator_bytes,
                    locations,
                )
                .map_err(|error| corrupt_path("capsule Git locator", error.to_string()))?;
            let locator_locations = crab_git::pack_locator::PackLocationIter::open(
                &pack_path.with_extension("idx"),
                &pack_path.with_extension("rev"),
                pack.len() as u64,
            )
            .map_err(|error| corrupt_path("capsule Git locator", error.to_string()))?;
            let locator_pack_id = crab_xet::hash::MerkleHash::from_hex(&pack_id)
                .map_err(|error| corrupt_path("capsule Git locator", error.to_string()))?;
            for (ordinal, ((oid, kind, delta_base_oid), location)) in locator_entries
                .into_iter()
                .zip(locator_locations)
                .enumerate()
            {
                let location = location
                    .map_err(|error| corrupt_path("capsule Git locator", error.to_string()))?;
                let oid_bytes = oid
                    .as_bytes()
                    .try_into()
                    .map_err(|_| ReadError::internal("capsule Git locator is not SHA-1"))?;
                let ordinal = u32::try_from(ordinal)
                    .map_err(|_| ReadError::internal("capsule Git locator ordinal overflowed"))?;
                let kind = match kind {
                    gix_object::Kind::Commit => {
                        crab_metadata::git_object_locator::GitObjectKind::Commit
                    }
                    gix_object::Kind::Tree => {
                        crab_metadata::git_object_locator::GitObjectKind::Tree
                    }
                    gix_object::Kind::Blob => {
                        crab_metadata::git_object_locator::GitObjectKind::Blob
                    }
                    gix_object::Kind::Tag => crab_metadata::git_object_locator::GitObjectKind::Tag,
                };
                inline_locators.insert(
                    oid_bytes,
                    crab_metadata::git_object_locator::GitObjectLocator {
                        ordinal,
                        pack_id: locator_pack_id,
                        location: crab_metadata::git_object_locator::GitObjectLocation {
                            pack_offset: location.pack_offset,
                            entry_len: location.entry_len,
                            crc32: location.crc32,
                        },
                        metadata: crab_metadata::git_object_locator::GitObjectMetadata {
                            kind: Some(kind),
                            logical_size: None,
                            delta_base_oid: delta_base_oid
                                .map(|oid| oid.as_bytes().try_into())
                                .transpose()
                                .map_err(|_| {
                                    ReadError::internal("capsule Git delta base is not SHA-1")
                                })?,
                        },
                    },
                );
            }
            let pack_object = layout.pack_path(&pack_id);
            let index_object = layout.pack_index_path(&pack_id);
            let reverse_object = layout.pack_reverse_index_path(&pack_id);
            tokio::try_join!(
                store.put(&pack_object, pack.clone()),
                store.put(&index_object, index),
                store.put(&reverse_object, reverse),
            )?;
        }

        let mut packs = PackInventory::default();
        for pack in placed_packs(self.pack_sources())? {
            packs.add(pack.entry(), None)?;
        }
        let mut lookup_sources =
            crab_remote_git::SnapshotLookupSources::default().with_inline_locators(inline_locators);
        if self.catalog_sources.is_some() {
            let catalog = self.pointer_catalog().await?;
            let root = crab_metadata::capsule_protocol::fold_checkpoint_catalog(
                &layout,
                None,
                &[catalog],
                max_input_bytes,
            )
            .await?;
            let lookup = root
                .as_ref()
                .map(|root| root.lookup(&layout, max_input_bytes))
                .transpose()?
                .unwrap_or_else(|| {
                    crab_metadata::capsule_protocol::PointerCatalogLookup::empty(max_input_bytes)
                });
            lookup_sources = lookup_sources.with_pointer_catalog(lookup);
        } else if self.root().root().format() >= 2 {
            lookup_sources = lookup_sources.without_pointer_intent();
        }
        crab_remote_git::RemoteGitRepository::from_captured(
            layout,
            self.captured_repository(Arc::new(packs), None)?,
            identity,
            runtime,
            options,
            lookup_sources,
            cancellation,
            None,
        )
        .await
        .map_err(Into::into)
    }

    /// Open authenticated layered sources or an uncheckpointed capsule frontier.
    ///
    /// Optional opening admission shares capture bounds with derived graph reads;
    /// it is released after opening and never retained by later Git operations.
    pub async fn git_repository_from_store(
        &self,
        layout: crab_storage::StoreLayout<crab_storage::Store>,
        identity: crab_remote_git::RepositoryIdentity,
        runtime: Arc<crab_remote_git::RemoteGitRuntime>,
        options: crab_remote_git::RepositoryOptions,
        max_input_bytes: u64,
        cancellation: &CancellationToken,
        opening_admission: Option<Arc<dyn crab_storage::ReadAdmission>>,
    ) -> Result<crab_remote_git::RemoteGitRepository> {
        if cancellation.is_cancelled() {
            return Err(ReadError::Cancelled);
        }
        let layout = self.readable(&layout);
        // Only this opening's admission may bound startup reads. Captured views
        // can outlive their original request; retaining that token in index
        // origins would cancel later operations on an otherwise valid view.
        let metadata_layout = match opening_admission.as_ref() {
            Some(admission) => StoreLayout::with_global_prefix(
                layout
                    .store()
                    .clone()
                    .with_read_admission(admission.clone()),
                layout.repo_prefix().to_owned(),
                layout.global_prefix().to_owned(),
            ),
            None => layout.clone(),
        };
        // Sealing a manifest hashes every ref and pack. Only indexes name it.
        let snapshot = self
            .browse_indexes
            .is_some()
            .then(|| self.git_snapshot())
            .transpose()?;
        let index_hash = self
            .browse_indexes
            .as_ref()
            .and_then(|indexes| indexes.object_index_hash());
        let object_index = match snapshot.as_ref().zip(index_hash) {
            Some((snapshot, hash)) => Some(tokio::select! {
                biased;
                () = cancellation.cancelled() => return Err(ReadError::Cancelled),
                result = crab_metadata::git_object_locator::PagedGitObjectIndex::load(
                    metadata_layout.store(), &layout, hash, &snapshot.manifest_etag, &snapshot.manifest,
                    options.object_limits().max_pack_index_bytes,
                ) => result?,
            }),
            None => None,
        };
        let checkpoint = self.layered_checkpoint();
        // The runs hold these packs, so only larger runs need their exact sum.
        if checkpoint.is_none()
            && max_input_bytes > 0
            && self.frontier_bytes > max_input_bytes
            && self.git_pack_bytes()? > max_input_bytes
        {
            return Err(ReadError::CapsuleReadLimit {
                resource: "Git pack intake",
                maximum: max_input_bytes,
            });
        }
        // Keep the supplied origin even before the first checkpoint. Derived
        // indexes and placement checks must not switch to a private store.
        let mut packs = self.git_packs(&layout)?;
        let mut inline_locators = HashMap::new();
        if object_index.is_none()
            && let Some(checkpoint) = checkpoint.filter(|value| !value.is_control_only())
        {
            // Ordinary readers keep the large visibility body cold and ask its
            // pages. Maintenance and strict readers loaded it, and it places
            // every object that some ref shows in one pack of the checkpoint.
            if let Some(snapshot) = checkpoint.visibility_ordinal_snapshot()?
                && let Some(admission) = snapshot.member_admission()
            {
                let mut members = Vec::with_capacity(checkpoint.source_count());
                for source in checkpoint.sources() {
                    let ids = source.members().iter().map(|member| {
                        crab_xet::hash::MerkleHash::from_hex(member.pack().blake3())
                            .map_err(|error| corrupt_path("layered visibility", error.to_string()))
                    });
                    members.push(ids.collect::<Result<Vec<_>>>()?);
                }
                let mut placements = Vec::with_capacity(admission.len());
                for (oid, member) in snapshot.objects().iter().zip(admission) {
                    let pack_id = members
                        .get(usize::from(member.source_index()))
                        .and_then(|source| source.get(usize::from(member.member_index())))
                        .ok_or_else(|| {
                            corrupt_path("layered visibility", "pack admission is out of bounds")
                        })?;
                    placements.push((*oid, *pack_id));
                }
                Arc::make_mut(&mut packs).place(placements)?;
            }
            // Later runs stay admitted at opening. Older packs use the
            // placements above and lazy verified indexes instead of reloading
            // the complete sidecar inventory for each base read.
            let members = placed_packs(self.run_pack_sources())?
                .iter()
                .map(|pack| pack.read(&layout))
                .collect::<Vec<_>>();
            if !members.is_empty() {
                let locators = physical_locators_for_members(
                    &members,
                    &metadata_layout,
                    max_input_bytes,
                    cancellation,
                );
                add_locators(&mut inline_locators, locators.await?);
            }
        }
        // Complete bounded frontiers reuse authenticated resident bytes;
        // checkpoint and larger-frontier sources stay lazy.
        if !self.capsule_run_bytes.is_empty() {
            let packs = Arc::make_mut(&mut packs);
            for pack in placed_packs(self.run_pack_sources())? {
                if let Some(bytes) = self.capsule_run_bytes.get(pack.source.object_hash()) {
                    packs.bind(&pack.pack_id, pack.resident(bytes)?)?;
                }
            }
        }
        let mut materialized_packs = BTreeSet::new();
        for capsule in &self.capsules {
            let workspace = tempfile::tempdir()?;
            for descriptor in capsule.git_packs() {
                let pack = capsule.section_bytes(descriptor.pack_section())?;
                let pack_size = pack.len() as u64;
                let pack_id =
                    crab_xet::hash::MerkleHash::from_hex(blake3::hash(&pack).to_hex().as_ref())
                        .map_err(|error| corrupt_path("capsule Git pack", error.to_string()))?;
                if !materialized_packs.insert(pack_id) {
                    continue;
                }
                let index = capsule.section_bytes(descriptor.index_section())?;
                let reverse = capsule.section_bytes(descriptor.reverse_index_section())?;
                let locator = capsule.section_bytes(descriptor.locator_section())?;
                let index_path =
                    workspace
                        .path()
                        .join(format!("{}-{}.idx", pack_id, descriptor.pack_section()));
                let reverse_path =
                    workspace
                        .path()
                        .join(format!("{}-{}.rev", pack_id, descriptor.pack_section()));
                std::fs::write(&index_path, &index)?;
                std::fs::write(&reverse_path, &reverse)?;
                let locations = crab_git::pack_locator::PackLocationIter::open(
                    &index_path,
                    &reverse_path,
                    pack_size,
                )
                .map_err(|error| corrupt_path("capsule Git locator", error.to_string()))?;
                if locations.object_count() != descriptor.object_count()
                    || locations.pack_checksum().to_string() != descriptor.git_checksum()
                {
                    return Err(corrupt_path(
                        "capsule Git locator",
                        "capsule pack descriptor does not match its authenticated index",
                    ));
                }
                crab_git::pack_locator::validate_pack_kind_metadata(
                    &locator,
                    locations.pack_checksum(),
                    locations.object_count(),
                )
                .map_err(|error| corrupt_path("capsule Git locator", error.to_string()))?;
                let locators = inline_locators_for_pack(
                    descriptor.object_count(),
                    descriptor.git_checksum(),
                    pack_id,
                    &index_path,
                    &reverse_path,
                    &locator,
                    pack.len() as u64,
                )?;
                add_locators(&mut inline_locators, locators);
                // A complete capsule already authenticates these bytes. Reuse
                // them instead of downloading the same source through the
                // origin retained for metadata and non-materialized packs.
                let source = crab_remote_git::RemoteGitPackSource::inline(
                    pack,
                    index,
                    reverse,
                    Some(locator),
                )?;
                Arc::make_mut(&mut packs).bind(&pack_id, source)?;
            }
        }
        let mut lookup_sources =
            crab_remote_git::SnapshotLookupSources::default().with_inline_locators(inline_locators);
        if self.catalog_sources.is_some() {
            lookup_sources = lookup_sources
                .with_pointer_catalog(self.pointer_catalog_lookup(&layout, max_input_bytes)?);
        } else if self.root().root().format() >= 2 {
            lookup_sources = lookup_sources.without_pointer_intent();
        }
        if let Some(index) = object_index {
            lookup_sources = lookup_sources.with_object_index(index);
        }
        if let Some(admission) = &self.checkpoint_visibility {
            lookup_sources = lookup_sources.with_checkpoint_admission(Arc::clone(admission));
        }
        crab_remote_git::RemoteGitRepository::from_captured(
            layout,
            self.captured_repository(packs, snapshot.as_ref())?,
            identity,
            runtime,
            options,
            lookup_sources,
            cancellation,
            opening_admission,
        )
        .await
        .map_err(Into::into)
    }

    fn captured_repository<'a>(
        &self,
        packs: Arc<PackInventory>,
        snapshot: Option<&'a crab_metadata::manifest_store::RepositorySnapshot>,
    ) -> Result<crab_remote_git::CapturedRepository<'a>> {
        Ok(crab_remote_git::CapturedRepository {
            digest: self.state_digest(),
            generation: self.root().root().generation(),
            refs: crab_remote_git::RepositoryRefs::from_maps(
                self.head(),
                &self.refs,
                &self.peeled_refs,
            )?,
            packs,
            snapshot,
        })
    }

    /// Share the closures of this view's refs for membership questions.
    ///
    /// A Git view answers from checkpoint pages and its reconciled changes, so
    /// its cost follows the questions. Other views copy their complete index.
    pub async fn git_visibility(&self) -> Result<VisibilityReconciliation> {
        let Some(closures) = &self.paged_visibility else {
            return self
                .git_visibility_index()
                .await
                .map(VisibilityReconciliation::Complete);
        };
        let closures = VisibilityReconciliation::Paged(Arc::clone(closures));
        if !closures.covers(&self.refs) {
            return Err(corrupt_path(
                "capsule Git visibility",
                "reconciled visibility does not cover the pinned root",
            ));
        }
        Ok(closures)
    }

    /// Materialize the complete view-bound Git visibility proof.
    pub async fn git_visibility_index(
        &self,
    ) -> Result<crab_metadata::git_visibility::GitVisibilityIndex> {
        let mut index = match (
            &self.reconciled_visibility,
            &self.checkpoint_visibility,
            &self.metadata_layout,
        ) {
            (Some(index), _, _) => (**index).clone(),
            (None, Some(reader), Some(layout)) => {
                Arc::unwrap_or_clone(reader.index(layout.store()).await?)
            }
            _ => visibility_index_for_checkpoint(self.layered_checkpoint())?,
        };

        if self.reconciled_visibility.is_none() {
            let mut transactions = Vec::new();
            let mut borrowed = BTreeSet::new();
            for capsule in &self.capsules {
                borrowed.extend(borrowed_tips(capsule.visibility_delta()?.as_ref())?);
                transactions.push(capsule.transaction()?);
            }
            let controls = match &self.metadata_layout {
                // A control keeps the evidence that it read, so reading all of it
                // before any use holds no more memory.
                Some(layout) => {
                    let controls = self.capsule_controls().iter().cloned();
                    futures_util::stream::iter(controls.map(|control| async move {
                        control.materialize_visibility(layout.store()).await
                    }))
                    .buffered(CAPSULE_FRONTIER_READ_CONCURRENCY)
                    .try_collect::<Vec<_>>()
                    .await?
                }
                None => self.capsule_controls().to_vec(),
            };
            for control in &controls {
                borrowed.extend(borrowed_tips(control.visibility_delta()?)?);
            }
            let transactions = transactions
                .iter()
                .chain(controls.iter().map(CapsuleControl::transaction));
            index.keep_bases(borrowed, &refs_before(&self.refs, transactions))?;
            for capsule in &self.capsules {
                apply_capsule_visibility_index(capsule, &mut index)?;
            }
            // An empty index takes the shared dictionary of its first transaction as
            // it is. The objects of all others come in at once.
            let (first, rest) = controls.split_at(controls.len().min(1));
            for control in first {
                apply_capsule_control_visibility_index(control, &mut index)?;
            }
            let mut edits = Vec::new();
            for control in rest {
                if let Some(delta) = control.visibility_delta()? {
                    edits.extend(delta.edits().values());
                }
            }
            index.admit_objects(edits)?;
            for control in rest {
                apply_capsule_control_visibility_index(control, &mut index)?;
            }
            index.drop_bases();
        }
        self.bind_git_visibility_index(index)
    }

    fn bind_git_visibility_index(
        &self,
        mut index: crab_metadata::git_visibility::GitVisibilityIndex,
    ) -> Result<crab_metadata::git_visibility::GitVisibilityIndex> {
        let packs = self.git_pack_manifest_entries()?;
        let manifest = self.git_manifest(&packs)?;
        if index.ref_count() != manifest.refs.len()
            || manifest
                .refs
                .iter()
                .any(|(name, tip)| !index.contains_hex_in_ref(name, tip))
            || manifest
                .peeled_refs
                .iter()
                .any(|(name, peeled)| !index.contains_hex_in_ref(name, peeled))
        {
            return Err(corrupt_path(
                "capsule Git visibility",
                "materialized visibility does not cover the pinned root",
            ));
        }
        index.bind_identity(
            manifest.generation,
            &manifest.pack_index_hash,
            &manifest.git_validation_digest,
        )?;
        Ok(index)
    }

    /// Transfer a reconciled visibility proof to a caller that owns this view.
    ///
    /// Shared views retain independent proofs. Later reads reconstruct the same
    /// captured state when its reconciled cache has been transferred. A complete
    /// checkpoint becomes a footer with authenticated paged lookup, so opening
    /// the physical repository need not retain a second decoded visibility body.
    pub async fn take_git_visibility_index(
        &mut self,
    ) -> Result<crab_metadata::git_visibility::GitVisibilityIndex> {
        let Some(index) = self.reconciled_visibility.take() else {
            return self.git_visibility_index().await;
        };
        let index = Arc::try_unwrap(index).unwrap_or_else(|shared| (*shared).clone());
        let index = self.bind_git_visibility_index(index)?;
        if let (Some(layout), Some(checkpoint)) = (&self.metadata_layout, &self.checkpoint)
            && !checkpoint.is_control_only()
        {
            let maximum = self
                .root
                .record()
                .root()
                .checkpoint()
                .ok_or_else(|| ReadError::internal("checkpoint view has no root pointer"))?
                .size();
            if let Some(reader) = checkpoint.visibility_reader(layout, maximum)? {
                self.checkpoint_visibility = Some(Arc::new(reader));
                self.checkpoint = self.checkpoint.take().map(|checkpoint| {
                    Arc::new(Arc::unwrap_or_clone(checkpoint).into_control_only())
                });
            }
        }
        Ok(index)
    }

    /// Materialize visibility after one candidate capsule without publishing it.
    pub async fn candidate_git_visibility(
        &self,
        candidate: &Capsule,
    ) -> Result<BTreeMap<String, Vec<String>>> {
        let mut index = self.git_visibility_index().await?;
        let delta = candidate.visibility_delta()?;
        self.extend_git_visibility(&mut index, &candidate.transaction()?, delta.as_ref())?;
        Ok(index.ref_closures())
    }

    /// Apply a transaction that is not published yet to this view's complete `index`.
    pub fn extend_git_visibility(
        &self,
        index: &mut crab_metadata::git_visibility::GitVisibilityIndex,
        transaction: &crab_metadata::capsule_protocol::CapsuleTransaction,
        delta: Option<&crab_metadata::capsule_protocol::CapsuleVisibilityDelta>,
    ) -> Result<()> {
        let borrowed = borrowed_tips(delta)?;
        index.keep_bases(borrowed.into_iter().collect(), &self.refs)?;
        let is_ready = visibility_is_ready(transaction, delta, &self.refs, index);
        if !is_ready.map_err(metadata_control_error)? {
            return Err(corrupt_path(
                "candidate capsule Git visibility",
                "candidate does not extend the pinned repository view",
            ));
        }
        apply_transaction_visibility_index(transaction, delta, index)
            .map_err(metadata_control_error)?;
        index.drop_bases();
        Ok(())
    }

    fn git_pack_manifest_entries(
        &self,
    ) -> Result<Vec<crab_metadata::manifests::PackManifestEntry>> {
        let mut entries = placed_packs(self.pack_sources())?
            .iter()
            .map(|pack| crab_metadata::manifests::PackManifestEntry::from(pack.entry()))
            .collect::<Vec<_>>();
        // Snapshot and reader identities must bind the same physical inventory
        // regardless of source order.
        entries.sort_unstable_by(|left, right| left.pack_id.cmp(&right.pack_id));
        Ok(entries)
    }

    fn source_pack_members(&self) -> impl Iterator<Item = &PackMemberDescriptor> {
        // A frontier run can also belong to the checkpoint. Count each physical
        // source once, but include new runs in both metrics and visibility identity.
        let mut sources = BTreeSet::new();
        // Every read mode authenticates these descriptors. Footer-only views
        // have no materialized capsules, even before the first checkpoint.
        self.checkpoint
            .iter()
            .flat_map(|checkpoint| checkpoint.sources())
            .chain(self.capsule_run_sources.iter())
            .filter(move |source| sources.insert(source.object_hash()))
            .flat_map(PackSourceDescriptor::members)
    }

    fn git_manifest(
        &self,
        packs: &[crab_metadata::manifests::PackManifestEntry],
    ) -> Result<crab_metadata::manifests::Manifest> {
        let mut manifest = crab_metadata::manifests::Manifest::for_git_state(
            self.head(),
            self.root().root().generation(),
            self.refs.clone(),
            self.peeled_refs.clone(),
            packs,
        )?;
        if let Some(indexes) = &self.browse_indexes {
            manifest.commit_graph_hash = Some(indexes.commit_graph_hash().to_owned());
            manifest.path_state_hash = indexes.path_state_hash().map(str::to_owned);
        }
        Ok(manifest)
    }
}

fn tip_bound_transition_endpoints(
    transaction: &crab_metadata::capsule_protocol::CapsuleTransaction,
    ref_name: &str,
    edit: &crab_metadata::git_visibility::GitVisibilityEdit,
) -> Result<(Option<ObjectId>, ObjectId)> {
    let transaction_edit = transaction
        .edits()
        .iter()
        .find(|candidate| candidate.ref_name() == ref_name)
        .ok_or_else(|| {
            corrupt_path(
                "capsule Git visibility",
                "visibility transition has no matching ref edit",
            )
        })?;
    // Evidence can start at another ref's tip. Ordering and visibility
    // application already authenticate that base, and a chain of steps joins
    // only at equal tips.
    if !edit.extends(transaction_edit.expected_old())
        || transaction_edit.new_oid() != Some(edit.new_oid.as_str())
    {
        return Err(corrupt_path(
            "capsule Git visibility",
            "visibility transition does not match its ref edit",
        ));
    }
    let parse_oid = |value: &str| {
        ObjectId::from_hex(value.as_bytes()).map_err(|_| {
            corrupt_path(
                "capsule Git visibility",
                "visibility transition contains an invalid object ID",
            )
        })
    };
    let old_oid = edit.old_oid.as_deref().map(parse_oid).transpose()?;
    let new_oid = parse_oid(&edit.new_oid)?;
    Ok((old_oid, new_oid))
}

fn append_tip_bound_transitions(
    output: &mut CapsuleTipBoundTransitions,
    transaction: &crab_metadata::capsule_protocol::CapsuleTransaction,
    delta: &crab_metadata::capsule_protocol::CapsuleVisibilityDelta,
) -> Result<()> {
    for (ref_name, edit) in delta.edits() {
        let (old_oid, new_oid) = tip_bound_transition_endpoints(transaction, ref_name, edit)?;
        output
            .entry(ref_name.clone())
            .or_default()
            .push(CapsuleVisibilityTransition {
                old_oid,
                new_oid,
                added: edit.added.clone(),
                removed: edit.removed.clone(),
            });
    }
    Ok(())
}

fn append_checkpoint_tip_bound_transitions(
    output: &mut CapsuleTipBoundTransitions,
    history: &BTreeMap<
        String,
        Vec<crab_metadata::git_visibility::GitVisibilityCheckpointTransition>,
    >,
) -> Result<()> {
    for (ref_name, transitions) in history {
        let output_transitions = output.entry(ref_name.clone()).or_default();
        for transition in transitions {
            let parse_oid = |value: &str| {
                ObjectId::from_hex(value.as_bytes()).map_err(|_| {
                    corrupt_path(
                        "capsule Git visibility",
                        "checkpoint visibility transition contains an invalid object ID",
                    )
                })
            };
            output_transitions.push(CapsuleVisibilityTransition {
                old_oid: Some(parse_oid(&transition.from_oid)?),
                new_oid: parse_oid(&transition.to_oid)?,
                added: transition.objects.clone().into(),
                removed: Default::default(),
            });
        }
    }
    Ok(())
}

fn build_tip_bound_transitions(
    capsules: &[Capsule],
    controls: &[CapsuleControl],
) -> Result<CapsuleTipBoundTransitions> {
    let mut transitions = BTreeMap::new();
    let mut seen_transactions = BTreeSet::new();
    for capsule in capsules {
        let transaction_id = capsule.transaction_id().to_owned();
        if !seen_transactions.insert(transaction_id) {
            continue;
        }
        let transaction = capsule.transaction()?;
        if let Some(delta) = capsule.visibility_delta()? {
            append_tip_bound_transitions(&mut transitions, &transaction, &delta)?;
        }
    }
    for capsule in controls {
        if !seen_transactions.insert(capsule.transaction_id().to_owned()) {
            continue;
        }
        if let Some(delta) = capsule.visibility_delta()? {
            append_tip_bound_transitions(&mut transitions, capsule.transaction(), delta)?;
        }
    }
    Ok(transitions)
}

/// Install every capsule Git pack into a local Git object database.
///
/// Pack bodies, indexes, reverse indexes, and locator metadata are validated
/// as one descriptor before any new pack becomes visible in the destination.
pub async fn install_git_packs(
    view: &CapsuleRepositoryView,
    git_dir: &Path,
    max_input_bytes: u64,
) -> Result<Vec<PathBuf>> {
    install_git_packs_with_candidates(view, &[], git_dir, max_input_bytes).await
}

/// Install the pinned view plus additional verified candidate capsules.
///
/// The caller must separately bind each candidate transaction to the pinned
/// root. Pack intake and the aggregate byte limit cover both base and candidate
/// data before anything becomes visible in the destination object database.
pub async fn install_git_packs_with_candidates(
    view: &CapsuleRepositoryView,
    candidates: &[Capsule],
    git_dir: &Path,
    max_input_bytes: u64,
) -> Result<Vec<PathBuf>> {
    if view.layered_checkpoint().is_some() {
        return Err(ReadError::internal(
            "layered checkpoint sources require object-store-backed installation",
        ));
    }
    let capsules = view.capsules.clone();
    let candidates = candidates.to_vec();
    let mut payloads = Vec::new();
    for capsule in capsules.into_iter().chain(candidates) {
        for payload in payloads_from_capsule(capsule)? {
            add_git_pack_payload(&mut payloads, payload)?;
        }
    }
    install_git_pack_payloads(git_dir, payloads, max_input_bytes, true).await
}

#[derive(Debug, Clone)]
struct GitPackPayload {
    pack: Option<GitPackBody>,
    index: Bytes,
    reverse_index: Bytes,
    locator: Bytes,
    verified_identity: Option<crab_git::pack::VerifiedPackIdentity>,
    content_hash: String,
    git_checksum: String,
    object_count: u64,
    external_delta_bases: Vec<String>,
}

fn payloads_from_capsule(capsule: Capsule) -> Result<Vec<GitPackPayload>> {
    let descriptors = capsule.git_packs().to_vec();
    descriptors
        .into_iter()
        .map(|descriptor| {
            let pack = capsule.section_bytes(descriptor.pack_section())?;
            let index = capsule.section_bytes(descriptor.index_section())?;
            let reverse_index = capsule.section_bytes(descriptor.reverse_index_section())?;
            let locator = capsule.section_bytes(descriptor.locator_section())?;
            let content_hash = blake3::hash(&pack).to_hex().to_string();
            Ok(GitPackPayload {
                pack: Some(GitPackBody::Resident(pack)),
                index,
                reverse_index,
                locator,
                verified_identity: None,
                content_hash,
                git_checksum: descriptor.git_checksum().to_owned(),
                object_count: descriptor.object_count(),
                external_delta_bases: descriptor.external_delta_bases().to_vec(),
            })
        })
        .collect()
}

async fn install_git_pack_payloads(
    git_dir: impl Into<PathBuf>,
    payloads: Vec<GitPackPayload>,
    max_input_bytes: u64,
    native_repository: bool,
) -> Result<Vec<PathBuf>> {
    let git_dir = git_dir.into();
    tokio::task::spawn_blocking(move || {
        let pack_dir = git_dir.join("objects").join("pack");
        std::fs::create_dir_all(&pack_dir)?;
        // Admit the complete batch before publishing any pack or kind sidecar;
        // a later over-budget member must not leave an installed prefix.
        let total = payloads
            .iter()
            .filter_map(|payload| payload.pack.as_ref())
            .try_fold(0_u64, |total, pack| {
                total.checked_add(pack.len()).ok_or_else(|| {
                    ReadError::internal("capsule-protocol Git intake size overflowed")
                })
            })?;
        if max_input_bytes > 0 && total > max_input_bytes {
            return Err(ReadError::CapsuleReadLimit {
                resource: "Git pack intake",
                maximum: max_input_bytes,
            });
        }
        let payloads = if native_repository {
            payloads
        } else {
            join_resident_payloads(payloads)?
        };
        // One private directory per batch. Each immutable inode needs a unique
        // name because installed packs can remain hard-linked after staging.
        let staging = tempfile::Builder::new()
            .prefix(".crab-capsule-pack-")
            .tempdir_in(&pack_dir)?;
        let mut packs = Vec::with_capacity(payloads.len());
        let mut thin = Vec::new();
        for (slot, payload) in payloads.iter().enumerate() {
            let staged = staging.path().join(slot.to_string());
            let pack = CheckedPack::open(payload, &pack_dir, &staged)?;
            if !native_repository || payload.external_delta_bases.is_empty() {
                packs.push(pack);
            } else if pack.is_installed {
                return Err(corrupt_path(
                    "capsule Git pack",
                    "a thin source pack cannot be reused as a native Git pack",
                ));
            } else {
                thin.push(pack.source);
            }
        }
        // Git looks for the base of a delta only in the pack of that delta. Prove that
        // every base is there before the first pack is installed.
        let joined = staging.path().join("joined.pack");
        let indexes = packs.iter().map(|pack| &pack.locations);
        let completed =
            crab_git::repack::join_thin_packs(&indexes.collect::<Vec<_>>(), &thin, &joined)
                .map_err(|error| corrupt_path("capsule Git pack", error.to_string()))?;
        let mut installed = Vec::with_capacity(packs.len() + 1);
        for pack in &packs {
            if !native_repository {
                // Maintenance preserves authenticated kinds alongside its raw
                // packs; querying Git would reinflate historical delta chains.
                let name = format!("pack-{}.kinds", pack.payload.content_hash);
                std::fs::write(pack_dir.join(name), &pack.payload.locator)?;
            }
            installed.push(pack.install(&pack_dir, max_input_bytes)?);
        }
        if let Some(objects) = completed {
            // The batch was admitted above, and longer names of bases can add a few bytes.
            let completed = crab_git::pack::install_thin_pack_with_content_identity(
                &pack_dir, &joined, &installed, 0, &objects,
            )?;
            installed.push(completed.pack_path);
        }
        Ok(installed)
    })
    .await
    .map_err(|error| ReadError::Internal(format!("capsule pack install worker failed: {error}")))?
}

/// A pack whose files agree with its descriptor.
struct CheckedPack<'a> {
    payload: &'a GitPackPayload,
    source: crab_git::repack::RepackSource,
    locations: crab_git::pack_locator::PackLocationIter,
    is_installed: bool,
}

impl<'a> CheckedPack<'a> {
    /// Check the files of a pack, which are put at `staged` unless they are installed.
    fn open(payload: &'a GitPackPayload, pack_dir: &Path, staged: &Path) -> Result<Self> {
        let installed = installed_files(pack_dir, &payload.content_hash);
        // Complete capsule views may carry bodies already installed by a
        // previous read. Reuse only after the existing hash/sidecar checks;
        // receipt of the same payload is not a destination conflict.
        let is_installed = installed.iter().all(|path| path.exists());
        let [path, index_path, reverse_index_path] = if is_installed {
            check_installed_files(payload, &installed)?;
            installed
        } else {
            let body = payload.pack.as_ref().ok_or_else(|| {
                corrupt_path(
                    "capsule Git pack",
                    "checkpoint pack disappeared before its range was installed",
                )
            })?;
            let index_path = staged.with_extension("idx");
            let reverse_index_path = staged.with_extension("rev");
            std::fs::write(&index_path, &payload.index)?;
            std::fs::write(&reverse_index_path, &payload.reverse_index)?;
            let path = body.materialize(staged.with_extension("pack"))?;
            [path, index_path, reverse_index_path]
        };
        let size = std::fs::metadata(&path)?.len();
        let invalid = |reason: String| corrupt_path("capsule Git locator", reason);
        let locations =
            crab_git::pack_locator::PackLocationIter::open(&index_path, &reverse_index_path, size)
                .map_err(|error| invalid(error.to_string()))?;
        let checksum = locations.pack_checksum();
        if locations.object_count() != payload.object_count
            || checksum.to_string() != payload.git_checksum
        {
            return Err(invalid(
                "pack descriptor does not match its index".to_owned(),
            ));
        }
        if let Some(identity) = &payload.verified_identity
            && identity.git_sha1.as_slice() != checksum.as_bytes()
        {
            return Err(invalid(
                "verified body differs from the pack index".to_owned(),
            ));
        }
        let kinds = crab_git::pack_locator::decode_pack_kind_metadata_records(
            &payload.locator,
            checksum,
            payload.object_count,
        )
        .map_err(|error| invalid(error.to_string()))?;
        let bases = kinds
            .into_iter()
            .filter_map(|(_, base)| base.map(|oid| oid.to_string()))
            .collect::<BTreeSet<_>>();
        if !bases
            .iter()
            .eq(payload.external_delta_bases.iter().collect::<BTreeSet<_>>())
        {
            return Err(invalid(
                "external bases disagree with the authenticated descriptor".to_owned(),
            ));
        }
        Ok(Self {
            payload,
            source: crab_git::repack::RepackSource {
                canonical_id: payload.content_hash.clone(),
                path,
                index_path,
                reverse_index_path,
                size,
                object_count: payload.object_count,
                verified_identity: payload.verified_identity,
            },
            locations,
            is_installed,
        })
    }

    /// Install the pack as it is and return its path.
    fn install(&self, pack_dir: &Path, max_input_bytes: u64) -> Result<PathBuf> {
        let source = &self.source;
        if self.is_installed {
            // The pack body and all Git sidecars were authenticated above.
            // Avoid calling the installer again: its existing-pack path
            // would perform a second full SHA-1 scan of this immutable
            // content-addressed file on every incremental fetch.
            return Ok(source.path.clone());
        }
        let invalid = |reason: String| corrupt_path("capsule Git pack", reason);
        if installed_files(pack_dir, &source.canonical_id)
            .iter()
            .any(|path| path.exists())
        {
            return Err(invalid(
                "pack installation destination already exists with different contents".to_owned(),
            ));
        }
        // The same private sidecars were checked before. Resident capsule bodies
        // still need the full installer check.
        let installed = if let Some(identity) = source.verified_identity {
            crab_git::pack::install_pack_files_from_paths_with_verified_sidecars(
                pack_dir,
                &source.path,
                &source.index_path,
                &source.reverse_index_path,
                &source.canonical_id,
                max_input_bytes,
                source.object_count,
                identity,
            )
        } else {
            crab_git::pack::install_pack_files_from_paths(
                pack_dir,
                &source.path,
                &source.index_path,
                &source.reverse_index_path,
                &source.canonical_id,
                max_input_bytes,
                source.object_count,
            )
        }
        .map_err(|error| invalid(error.to_string()))?;
        if installed.git_sha1 != self.payload.git_checksum {
            return Err(invalid(
                "installed pack checksum does not match its descriptor".to_owned(),
            ));
        }
        Ok(installed.pack_path)
    }
}

/// Where a pack, its index and its reverse index are once they are installed.
fn installed_files(pack_dir: &Path, content_hash: &str) -> [PathBuf; 3] {
    ["pack", "idx", "rev"].map(|kind| pack_dir.join(format!("pack-{content_hash}.{kind}")))
}

/// Check that installed files hold what `payload` describes.
fn check_installed_files(payload: &GitPackPayload, installed: &[PathBuf; 3]) -> Result<()> {
    let [pack, index, reverse_index] = installed;
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(std::fs::File::open(pack)?)?;
    if hasher.finalize().to_hex().as_str() != payload.content_hash {
        return Err(corrupt_path(
            "capsule Git pack",
            "local checkpoint pack content hash does not match its authenticated section",
        ));
    }
    if std::fs::read(index)? != payload.index.as_ref()
        || std::fs::read(reverse_index)? != payload.reverse_index.as_ref()
    {
        return Err(corrupt_path(
            "capsule Git pack",
            "local checkpoint sidecar does not match its authenticated section",
        ));
    }
    Ok(())
}

/// Join the packs that are in memory, so that maintenance installs one for all of them.
///
/// It would otherwise create, link and remove several files for each push.
fn join_resident_payloads(mut payloads: Vec<GitPackPayload>) -> Result<Vec<GitPackPayload>> {
    let resident = payloads.iter().filter_map(|payload| {
        let Some(GitPackBody::Resident(pack)) = &payload.pack else {
            return None;
        };
        Some(crab_git::repack::JoinSource {
            id: &payload.content_hash,
            git_checksum: &payload.git_checksum,
            object_count: payload.object_count,
            pack,
            index: &payload.index,
            reverse_index: &payload.reverse_index,
            kinds: &payload.locator,
        })
    });
    let joined = crab_git::repack::join_packs(&resident.collect::<Vec<_>>())
        .map_err(|error| corrupt_path("capsule Git pack", error.to_string()))?;
    // The joined pack would need full copies of some objects. The merge reads these, so
    // it gets every pack as it is.
    let Some(joined) = joined else {
        return Ok(payloads);
    };
    payloads.retain(|payload| !matches!(payload.pack, Some(GitPackBody::Resident(_))));
    payloads.push(GitPackPayload {
        pack: Some(GitPackBody::Resident(joined.pack)),
        index: joined.index,
        reverse_index: joined.reverse_index,
        locator: joined.kinds,
        verified_identity: Some(joined.identity),
        content_hash: blake3::Hash::from_bytes(joined.identity.content_hash)
            .to_hex()
            .to_string(),
        git_checksum: ObjectId::from(joined.identity.git_sha1).to_string(),
        object_count: joined.object_count,
        external_delta_bases: joined
            .external_delta_bases
            .iter()
            .map(ToString::to_string)
            .collect(),
    });
    Ok(payloads)
}

/// Install packs from a view, range-reading only bodies that are absent from
/// the destination Git object database.
///
/// The layout owns the selected origin; a cache never changes read authority.
/// Signal cancellation and await completion so file and blocking installers drain
/// before private staging is removed. Already verified local packs may remain.
#[cfg(feature = "hydration")]
pub async fn install_git_packs_from_store(
    view: &CapsuleRepositoryView,
    router: &StoreLayout<Store>,
    git_dir: &Path,
    max_input_bytes: u64,
    cache: Option<&crab_cache_store::CachingStore>,
    cancel: &CancellationToken,
) -> Result<InstalledGitPacks> {
    install_git_packs_with_candidates_from_store(
        view,
        &[],
        router,
        git_dir,
        max_input_bytes,
        cache,
        cancel,
    )
    .await
}

/// Install a captured origin-backed view and verified candidate capsules together.
///
/// Candidates must be bound to the captured root by the caller. Base and candidate
/// packs share intake limits and can hold each other's delta bases; no catalog bodies are
/// read.
#[cfg(feature = "hydration")]
pub async fn install_git_packs_with_candidates_from_store(
    view: &CapsuleRepositoryView,
    candidates: &[Capsule],
    router: &StoreLayout<Store>,
    git_dir: &Path,
    max_input_bytes: u64,
    cache: Option<&crab_cache_store::CachingStore>,
    cancel: &CancellationToken,
) -> Result<InstalledGitPacks> {
    if cancel.is_cancelled() {
        return Err(ReadError::Cancelled);
    }
    // The cold-clone proof covers only the captured view. Candidate packs must
    // join the same intake and proof of delta bases before anything is installed.
    if candidates.is_empty()
        && let Some(installed) = install_layered_cold_clone_packs_from_store(
            view,
            router,
            git_dir,
            max_input_bytes,
            cache,
            cancel,
        )
        .await?
    {
        return Ok(installed);
    }
    if view.layered_checkpoint().is_some()
        || (view.capsules.is_empty() && !view.capsule_run_sources.is_empty())
        || !candidates.is_empty()
    {
        let capsules = view
            .capsules
            .iter()
            .chain(candidates)
            .cloned()
            .collect::<Vec<_>>();
        // Metadata views expose authenticated source ranges before the first
        // checkpoint too. Installing only resident capsules would drop their packs.
        let sources = view
            .layered_checkpoint()
            .map_or(&[][..], LayeredCheckpoint::sources);
        let paths = install_layered_git_packs_from_store_selected_with_sources(
            sources,
            view.capsule_run_sources(),
            &capsules,
            router,
            git_dir,
            max_input_bytes,
            LayeredInstallSelection::Native,
            cancel,
        )
        .await?
        .ok_or_else(|| ReadError::internal("native layered pack installation was not eligible"))?;
        if cancel.is_cancelled() {
            return Err(ReadError::Cancelled);
        }
        return Ok(InstalledGitPacks {
            paths,
            complete_visibility: false,
        });
    }
    let paths = install_git_packs(view, git_dir, max_input_bytes).await?;
    if cancel.is_cancelled() {
        return Err(ReadError::Cancelled);
    }
    Ok(InstalledGitPacks {
        paths,
        complete_visibility: false,
    })
}

#[cfg(feature = "hydration")]
struct StagedColdClonePack {
    pack_path: PathBuf,
    index_path: PathBuf,
    reverse_path: PathBuf,
    canonical_name: String,
    object_count: u64,
    identity: crab_git::pack::VerifiedPackIdentity,
}

#[cfg(feature = "hydration")]
fn cold_clone_sidecar_range(member: &PackMemberDescriptor) -> Result<std::ops::Range<u64>> {
    let start = member
        .index()
        .offset()
        .min(member.reverse_index().offset())
        .min(member.locator().offset());
    [member.index(), member.reverse_index(), member.locator()]
        .into_iter()
        .try_fold(start..start, |range, sidecar| {
            let end = sidecar
                .offset()
                .checked_add(sidecar.length())
                .ok_or_else(|| corrupt_path("layered cold clone", "sidecar range overflowed"))?;
            Ok(range.start..range.end.max(end))
        })
}

#[cfg(feature = "hydration")]
async fn install_layered_cold_clone_packs_from_store(
    view: &CapsuleRepositoryView,
    router: &StoreLayout<Store>,
    git_dir: &Path,
    max_input_bytes: u64,
    cache: Option<&crab_cache_store::CachingStore>,
    cancel: &CancellationToken,
) -> Result<Option<InstalledGitPacks>> {
    let started = std::time::Instant::now();
    let Some(admitted) = view.layered_cold_clone_packs(router, max_input_bytes)? else {
        return Ok(None);
    };
    let sources = view
        .layered_cold_clone_sources()
        .ok_or_else(|| ReadError::internal("layered cold clone has no sources"))?;
    let read_bytes = sources
        .iter()
        .flat_map(|source| source.members())
        .try_fold(0_u64, |total, member| {
            let sidecars = cold_clone_sidecar_range(member)?;
            total
                .checked_add(member.pack().length())
                .and_then(|bytes| bytes.checked_add(sidecars.end - sidecars.start))
                .ok_or_else(|| corrupt_path("layered cold clone", "read byte count overflowed"))
        })?;
    if max_input_bytes > 0 && read_bytes > max_input_bytes {
        return Err(ReadError::CapsuleReadLimit {
            resource: "cold clone pack and sidecar bytes",
            maximum: max_input_bytes,
        });
    }
    // Finish the borrowed iterator before I/O: retaining its nested closure
    // across suspension prevents server-spawned installers from being Send.
    let source_members = sources
        .iter()
        .flat_map(|source| source.members().iter().map(move |member| (source, member)))
        .collect::<Vec<_>>();
    let pack_dir = git_dir.join("objects").join("pack");
    tokio::fs::create_dir_all(&pack_dir).await?;
    // Cache pack clones require an owner-private unpublished destination.
    let mut staging = tempfile::Builder::new();
    staging.prefix(".crab-cold-pack-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        staging.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let temporary = staging.tempdir_in(&pack_dir)?;
    let mut staged = Vec::with_capacity(admitted.len());
    let mut object_ids = Vec::new();
    let mut verified_pack_bytes = 0_u64;
    for (ordinal, (admitted, (source, member))) in
        admitted.into_iter().zip(source_members).enumerate()
    {
        let sidecar_range = cold_clone_sidecar_range(member)?;
        let sidecar_start = sidecar_range.start;
        let source_path = admitted.source_path.clone();
        let pack_path = temporary.path().join(format!("{ordinal}.pack"));
        let index_path = temporary.path().join(format!("{ordinal}.idx"));
        let reverse_path = temporary.path().join(format!("{ordinal}.rev"));
        let pack_length = admitted
            .pack_range
            .end
            .checked_sub(admitted.pack_range.start)
            .ok_or_else(|| corrupt_path("layered cold clone", "pack range underflowed"))?;
        let pack_hash = blake3::Hash::from_hex(&admitted.content_hash)
            .map_err(|error| corrupt_path("layered cold clone", error.to_string()))?;
        let download = crab_cache_store::git_pack::GitPackSource {
            path: &source_path,
            size: source.object_size(),
            hash: source.object_hash(),
            pack: admitted.pack_range.clone(),
            sidecars: sidecar_range,
            pack_hash,
        };
        let sidecars = crab_cache_store::git_pack::read_pack_ranges(
            router.store(),
            cache,
            &download,
            &pack_path,
            cancel,
        )
        .await
        .map_err(|error| match error {
            crab_cache_store::CacheStoreError::Storage(crab_storage::StorageError::Cancelled) => {
                ReadError::Cancelled
            }
            crab_cache_store::CacheStoreError::Storage(
                crab_storage::StorageError::CorruptObject { path, reason },
            ) => ReadError::CorruptObject { path, reason },
            error => error.into(),
        })?;
        // The cache proves only pack bytes. Every read still authenticates the
        // selected sidecars and complete visible union before publishing files.
        let index = layered_range_bytes(&sidecars, sidecar_start, member.index())?;
        let reverse_index = layered_range_bytes(&sidecars, sidecar_start, member.reverse_index())?;
        let locator = layered_range_bytes(&sidecars, sidecar_start, member.locator())?;
        tracing::debug!(
            elapsed_ms = started.elapsed().as_millis() as u64,
            pack_bytes = pack_length,
            "layered cold clone pack ranges read"
        );
        tokio::fs::write(&index_path, &index).await?;
        tokio::fs::write(&reverse_path, &reverse_index).await?;
        let locations =
            crab_git::pack_locator::PackLocationIter::open(&index_path, &reverse_path, pack_length)
                .map_err(|error| corrupt_path("capsule Git locator", error.to_string()))?;
        if locations.object_count() != admitted.object_count
            || locations.pack_checksum().to_string() != admitted.git_checksum
        {
            return Err(corrupt_path(
                "capsule Git locator",
                "pack descriptor does not match its indexes",
            ));
        }
        for oid in locations.sorted_object_ids() {
            object_ids.push(<[u8; 20]>::try_from(oid.as_bytes()).map_err(|_| {
                corrupt_path("layered cold clone", "pack index object ID is not SHA-1")
            })?);
        }
        crab_git::pack_locator::validate_pack_kind_metadata(
            &locator,
            locations.pack_checksum(),
            locations.object_count(),
        )
        .map_err(|error| corrupt_path("capsule Git locator", error.to_string()))?;
        let verified_identity = crab_git::pack::VerifiedPackIdentity {
            git_sha1: locations
                .pack_checksum()
                .as_bytes()
                .try_into()
                .map_err(|_| corrupt_path("layered cold clone", "pack checksum is not SHA-1"))?,
            content_hash: *blake3::Hash::from_hex(&admitted.content_hash)
                .map_err(|error| corrupt_path("layered cold clone", error.to_string()))?
                .as_bytes(),
        };
        staged.push(StagedColdClonePack {
            pack_path,
            index_path,
            reverse_path,
            canonical_name: admitted.content_hash,
            object_count: admitted.object_count,
            identity: verified_identity,
        });
        verified_pack_bytes = verified_pack_bytes.saturating_add(pack_length);
    }
    // Validate the complete downloaded union before any pack becomes visible.
    // Repeated objects across stable layers are valid and counted only once.
    let verification_started = std::time::Instant::now();
    object_ids.sort_unstable();
    object_ids.dedup();
    let complete_visibility = view.verify_cold_clone_visibility(&object_ids)?;
    let visibility_verification_ms = verification_started.elapsed().as_millis() as u64;
    let installation_started = std::time::Instant::now();
    let mut paths = Vec::with_capacity(staged.len());
    let mut installed_hashes = BTreeSet::new();
    for pack in staged {
        if cancel.is_cancelled() {
            return Err(ReadError::Cancelled);
        }
        // Different immutable sources may carry the same pack. Verify all
        // source commitments above, but publish its canonical files only once.
        if !installed_hashes.insert(pack.canonical_name.clone()) {
            continue;
        }
        let pack_dir_for_install = pack_dir.clone();
        let installed = tokio::task::spawn_blocking(move || {
            crab_git::pack::install_pack_files_from_paths_with_verified_sidecars(
                &pack_dir_for_install,
                &pack.pack_path,
                &pack.index_path,
                &pack.reverse_path,
                &pack.canonical_name,
                max_input_bytes,
                pack.object_count,
                pack.identity,
            )
            .map(|installed| installed.pack_path)
            .map_err(|error| corrupt_path("layered cold clone", error.to_string()))
        })
        .await
        .map_err(|error| {
            ReadError::Internal(format!("cold pack install worker failed: {error}"))
        })??;
        paths.push(installed);
    }
    if cancel.is_cancelled() {
        return Err(ReadError::Cancelled);
    }
    // Direct installation produces no response pack. Report its actual verified
    // work so qualification cannot confuse omitted repacking with missing proof.
    tracing::info!(
        telemetry_event = "authenticated_pack_install",
        installed_packs = paths.len(),
        verified_pack_bytes,
        verified_objects = object_ids.len(),
        complete_visibility,
        visibility_verification_ms,
        installation_ms = installation_started.elapsed().as_millis() as u64,
        elapsed_ms = started.elapsed().as_millis() as u64,
        "authenticated Git pack installation completed"
    );
    Ok(Some(InstalledGitPacks {
        paths,
        complete_visibility,
    }))
}

/// Install an authenticated historical checkpoint into a native Git object database.
///
/// All source members are verified; thin members are repaired against their
/// authenticated dependencies before local publication. The caller must pin
/// the checkpoint and protect its sources from concurrent collection.
/// Dropping the future cancels staging; keep the runtime alive for owned workers
/// to drain before cleaning the destination.
pub async fn install_layered_checkpoint(
    checkpoint: &LayeredCheckpoint,
    router: &StoreLayout<Store>,
    git_dir: &Path,
    max_input_bytes: u64,
) -> Result<()> {
    // Recovery must prove the original bucket still has the checkpoint bytes.
    let origin = StoreLayout::with_global_prefix(
        router.store().clone().without_cdn_route(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    );
    install_layered_git_packs_from_store_selected_with_sources(
        checkpoint.sources(),
        &[],
        &[],
        &origin,
        git_dir,
        max_input_bytes,
        LayeredInstallSelection::Native,
        &CancellationToken::new(),
    )
    .await?
    .ok_or_else(|| ReadError::internal("native layered pack installation was not eligible"))?;
    Ok(())
}

/// Verify one complete immutable source against its checkpoint and optional retained run.
///
/// Strict integrity and recovery callers use full-body decoding, not the
/// selected-range proof used by ordinary fetch. The read is bounded by
/// `maximum_bytes`; a retained run also authenticates transactions and its base.
pub async fn verify_layered_source(
    router: &StoreLayout<Store>,
    source: &PackSourceDescriptor,
    retained_run: Option<&CapsulePointer>,
    maximum_bytes: u64,
) -> Result<()> {
    let path = match source.kind() {
        PackSourceKind::CapsuleRun => router.capsule_path(source.object_hash()),
        PackSourceKind::PackLayer => router.capsule_pack_layer_path(source.object_hash()),
    };
    if source.object_size() > maximum_bytes {
        return Err(ReadError::CapsuleReadLimit {
            resource: "layered source body",
            maximum: maximum_bytes,
        });
    }
    if let Some(pointer) = retained_run {
        if source.kind() != PackSourceKind::CapsuleRun
            || pointer.hash() != source.object_hash()
            || pointer.size() != source.object_size()
        {
            return Err(corrupt_path(
                path.to_string(),
                "retained run conflicts with its source descriptor",
            ));
        }
        let run = crab_metadata::capsule_protocol::load_capsule_run(router, pointer).await?;
        if &PackSourceDescriptor::from_capsule_run(&run)? != source {
            return Err(corrupt_path(
                path.to_string(),
                "retained run does not match its source descriptor",
            ));
        }
        return Ok(());
    }
    let bytes = router
        .store()
        .get_immutable_bounded(&path, source.object_size())
        .await?;
    if bytes.len() as u64 != source.object_size() {
        return Err(corrupt_path(
            path.to_string(),
            "layered source size does not match its descriptor",
        ));
    }
    let actual = match source.kind() {
        PackSourceKind::CapsuleRun => {
            PackSourceDescriptor::from_capsule_run(&CapsuleRun::decode(bytes.clone())?)?
        }
        PackSourceKind::PackLayer => {
            let layer = crab_metadata::capsule_protocol::PackLayer::decode(bytes.clone())?;
            for member in source.members() {
                for range in [
                    member.pack(),
                    member.index(),
                    member.reverse_index(),
                    member.locator(),
                ] {
                    layered_range_bytes(&bytes, 0, range)?;
                }
            }
            layer.source_descriptor()?
        }
    };
    if &actual != source {
        return Err(corrupt_path(
            path.to_string(),
            "layered source does not match its checkpoint descriptor",
        ));
    }
    Ok(())
}

/// Install only the authenticated layered pack members named by `selected`.
///
/// This is the maintenance primitive for geometric suffix roll-ups. A `None`
/// selection installs every member, while a set selection skips stable packs
/// without reading their bodies or sidecars.
pub async fn install_layered_git_packs_from_store_selected(
    checkpoint: &LayeredCheckpoint,
    capsules: &[Capsule],
    router: &StoreLayout<Store>,
    git_dir: &Path,
    max_input_bytes: u64,
    selected: Option<&BTreeSet<String>>,
    cancel: &CancellationToken,
) -> Result<Vec<PathBuf>> {
    install_layered_git_packs_from_store_sources_selected(
        checkpoint.sources(),
        &[],
        capsules,
        router,
        git_dir,
        max_input_bytes,
        selected,
        cancel,
    )
    .await
}

/// Install selected layered members from the supplied authenticated sources.
///
/// The source descriptors are already authenticated by the repository view;
/// callers use this form when a control-only view deliberately omits capsule
/// bodies but still needs to materialize a bounded consolidation suffix. Sources
/// outside these slices are never searched for duplicate pack bodies. Packs that
/// are already in memory arrive joined into one, unless deltas in them build on each
/// other. Each installed pack includes its authenticated kind sidecar at `.kinds`.
pub async fn install_layered_git_packs_from_store_sources_selected(
    sources: &[PackSourceDescriptor],
    additional_sources: &[PackSourceDescriptor],
    capsules: &[Capsule],
    router: &StoreLayout<Store>,
    git_dir: &Path,
    max_input_bytes: u64,
    selected: Option<&BTreeSet<String>>,
    cancel: &CancellationToken,
) -> Result<Vec<PathBuf>> {
    let selection = LayeredInstallSelection::Maintenance(selected);
    // Consolidation accepts only the selected bucket. Direct readers can
    // reuse whole runs verified there during this capture. Routed readers
    // must discard the edge and its retention before opening any window.
    let origin = router.store().cdn_binding().is_some().then(|| {
        StoreLayout::with_global_prefix(
            router.store().clone().without_cdn_route(),
            router.repo_prefix().to_owned(),
            router.global_prefix().to_owned(),
        )
    });
    install_layered_git_packs_from_store_selected_with_sources(
        sources,
        additional_sources,
        capsules,
        origin.as_ref().unwrap_or(router),
        git_dir,
        max_input_bytes,
        selection,
        cancel,
    )
    .await?
    .ok_or_else(|| ReadError::internal("layered pack installation was not eligible"))
}

/// Install the exact self-contained layered members for one incremental fetch.
///
/// This is an optimization only. The authenticated member index must prove
/// that every installed object belongs to the requested delta or to a local
/// have, and the member must not carry an external delta base. Any selection
/// ambiguity returns `Ok(None)` so the caller can use the canonical generated
/// response-pack path without weakening authorization.
pub async fn install_layered_git_packs_for_fetch(
    view: &CapsuleRepositoryView,
    router: &StoreLayout<Store>,
    git_dir: &Path,
    max_input_bytes: u64,
    object_ids: &[ObjectId],
    common_haves: &[ObjectId],
    cancel: &CancellationToken,
) -> Result<Option<Vec<PathBuf>>> {
    if view.layered_checkpoint().is_none() {
        return Ok(None);
    }
    if object_ids.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let Some(selected) = layered_fetch_pack_selection(view, object_ids)? else {
        return Ok(None);
    };
    install_layered_git_packs_for_fetch_selected(
        view,
        router,
        git_dir,
        max_input_bytes,
        object_ids,
        common_haves,
        &selected,
        cancel,
    )
    .await
}

fn capsule_run_member_oids_by_pack(
    view: &CapsuleRepositoryView,
) -> Result<BTreeMap<String, Vec<[u8; 20]>>> {
    let mut object_ids_by_pack = BTreeMap::new();
    for (source_hash, members) in view.capsule_run_member_oids() {
        let Some(source) = view
            .capsule_run_sources()
            .iter()
            .find(|source| source.object_hash() == source_hash)
        else {
            return Err(corrupt_path(
                "layered visibility",
                "capsule-run member admission source is missing",
            ));
        };
        if members.len() != source.members().len() {
            return Err(corrupt_path(
                "layered visibility",
                "capsule-run member admission count is invalid",
            ));
        }
        for (member, object_ids) in source.members().iter().zip(members) {
            let mut object_ids = object_ids.clone();
            object_ids.sort_unstable();
            object_ids.dedup();
            if object_ids.len() as u64 != member.object_count() {
                return Err(corrupt_path(
                    "capsule run admission",
                    "member object count does not match its authenticated descriptor",
                ));
            }
            match object_ids_by_pack.entry(member.pack().blake3().to_owned()) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(object_ids);
                }
                std::collections::btree_map::Entry::Occupied(entry)
                    if entry.get() != &object_ids =>
                {
                    return Err(corrupt_path(
                        "capsule run admission",
                        "duplicate pack identities have conflicting object sets",
                    ));
                }
                std::collections::btree_map::Entry::Occupied(_) => {}
            }
        }
    }
    Ok(object_ids_by_pack)
}

/// Install an authenticated selected member set for one incremental fetch.
///
/// The selected IDs may come from the compact frontier admission or from a
/// batched locator join for objects reused from an older stable source. The
/// sidecar admission below remains authoritative and returns `None` when the
/// selected members cannot prove an exact, self-contained response. A
/// successful `Some` result is also a connectivity proof: all planned object
/// IDs are covered, every selected member is self-contained, and no member
/// contains an object outside the authenticated delta/common-have set.
pub async fn install_layered_git_packs_for_fetch_selected(
    view: &CapsuleRepositoryView,
    router: &StoreLayout<Store>,
    git_dir: &Path,
    max_input_bytes: u64,
    object_ids: &[ObjectId],
    common_haves: &[ObjectId],
    selected: &BTreeSet<String>,
    cancel: &CancellationToken,
) -> Result<Option<Vec<PathBuf>>> {
    let Some(checkpoint) = view.layered_checkpoint() else {
        return Ok(None);
    };
    let mut allowed = BTreeSet::new();
    allowed.extend(object_ids.iter().copied());
    allowed.extend(common_haves.iter().copied());
    let required = object_ids.iter().copied().collect::<BTreeSet<_>>();
    let member_oids_by_pack = capsule_run_member_oids_by_pack(view)?;
    let selection = LayeredInstallSelection::Fetch {
        packs: selected,
        member_oids: &member_oids_by_pack,
        allowed: &allowed,
        required: &required,
    };
    install_layered_git_packs_from_store_selected_with_sources(
        checkpoint.sources(),
        view.capsule_run_sources(),
        &[],
        router,
        git_dir,
        max_input_bytes,
        selection,
        cancel,
    )
    .await
}

/// Return the authenticated layered members that may cover an incremental
/// object delta without materializing a response pack.
pub fn layered_fetch_pack_selection(
    view: &CapsuleRepositoryView,
    object_ids: &[ObjectId],
) -> Result<Option<BTreeSet<String>>> {
    let mut candidates = BTreeMap::<[u8; 20], BTreeSet<String>>::new();
    for (oid, pack_ids) in view.frontier_object_admission() {
        candidates
            .entry(*oid)
            .or_default()
            .extend(pack_ids.iter().cloned());
    }

    let Some(checkpoint) = view.layered_checkpoint() else {
        return Ok(None);
    };
    if !checkpoint.is_control_only()
        && let Some(snapshot) = checkpoint.visibility_ordinal_snapshot()?
        && let Some(admission) = snapshot.member_admission()
    {
        if admission.len() != snapshot.objects().len() {
            return Err(corrupt_path(
                "layered visibility",
                "member admission count does not match the object dictionary",
            ));
        }
        for (oid, member) in snapshot.objects().iter().zip(admission) {
            let Some(source) = checkpoint.sources().get(usize::from(member.source_index())) else {
                return Err(corrupt_path(
                    "layered visibility",
                    "member admission source is out of bounds",
                ));
            };
            let Some(pack) = source.members().get(usize::from(member.member_index())) else {
                return Err(corrupt_path(
                    "layered visibility",
                    "member admission member is out of bounds",
                ));
            };
            candidates
                .entry(*oid)
                .or_default()
                .insert(pack.pack().blake3().to_owned());
        }
    }

    for (source_hash, members) in view.capsule_run_member_oids() {
        let Some(source) = view
            .capsule_run_sources()
            .iter()
            .find(|source| source.object_hash() == source_hash)
        else {
            return Err(corrupt_path(
                "layered visibility",
                "capsule-run member admission source is missing",
            ));
        };
        if members.len() != source.members().len() {
            return Err(corrupt_path(
                "layered visibility",
                "capsule-run member admission count is invalid",
            ));
        }
        for (member_index, object_ids) in members.iter().enumerate() {
            let Some(pack) = source.members().get(member_index) else {
                return Err(corrupt_path(
                    "layered visibility",
                    "capsule-run member admission member is missing",
                ));
            };
            let pack_id = pack.pack().blake3().to_owned();
            for oid in object_ids {
                candidates.entry(*oid).or_default().insert(pack_id.clone());
            }
        }
    }

    let mut selected = BTreeSet::new();
    for oid in object_ids {
        let raw: [u8; 20] = match oid.as_bytes().try_into() {
            Ok(raw) => raw,
            Err(_) => return Ok(None),
        };
        // A visibility key with no placement cannot prove a complete member
        // selection. Let the caller resolve it through authenticated locators.
        let Some(pack_ids) = candidates.get(&raw).filter(|pack_ids| !pack_ids.is_empty()) else {
            return Ok(None);
        };
        selected.extend(pack_ids.iter().cloned());
    }
    if selected.is_empty() {
        Ok(None)
    } else {
        Ok(Some(selected))
    }
}

#[derive(Clone, Copy)]
enum LayeredInstallSelection<'a> {
    Native,
    Maintenance(Option<&'a BTreeSet<String>>),
    Fetch {
        packs: &'a BTreeSet<String>,
        member_oids: &'a BTreeMap<String, Vec<[u8; 20]>>,
        allowed: &'a BTreeSet<ObjectId>,
        required: &'a BTreeSet<ObjectId>,
    },
}

async fn install_layered_git_packs_from_store_selected_with_sources(
    source_descriptors: &[PackSourceDescriptor],
    additional_sources: &[PackSourceDescriptor],
    capsules: &[Capsule],
    router: &StoreLayout<Store>,
    git_dir: &Path,
    max_input_bytes: u64,
    selection: LayeredInstallSelection<'_>,
    cancel: &CancellationToken,
) -> Result<Option<Vec<PathBuf>>> {
    if cancel.is_cancelled() {
        return Err(ReadError::Cancelled);
    }
    let (selected, authenticated_member_oids, admission) = match selection {
        LayeredInstallSelection::Native => (None, None, None),
        LayeredInstallSelection::Maintenance(packs) => (packs, None, None),
        LayeredInstallSelection::Fetch {
            packs,
            member_oids,
            allowed,
            required,
        } => (Some(packs), Some(member_oids), Some((allowed, required))),
    };
    let mut cached_payloads = BTreeMap::new();
    if matches!(selection, LayeredInstallSelection::Maintenance(_)) {
        for capsule in capsules.iter().cloned() {
            for payload in payloads_from_capsule(capsule)? {
                if selected.is_some_and(|selected| !selected.contains(&payload.content_hash)) {
                    continue;
                }
                match cached_payloads.entry(payload.content_hash.clone()) {
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        entry.insert(payload);
                    }
                    std::collections::btree_map::Entry::Occupied(entry)
                        if !same_git_pack_payload(entry.get(), &payload) =>
                    {
                        return Err(corrupt_path(
                            "capsule Git pack",
                            "capsule payloads disagree about one pack identity",
                        ));
                    }
                    std::collections::btree_map::Entry::Occupied(_) => {}
                }
            }
        }
    }
    let pack_dir = git_dir.join("objects").join("pack");
    tokio::fs::create_dir_all(&pack_dir).await?;
    let mut seen_packs = BTreeMap::new();
    let mut members = Vec::new();
    let mut sources = source_descriptors.to_vec();
    let mut source_hashes = sources
        .iter()
        .map(|source| source.object_hash().to_owned())
        .collect::<BTreeSet<_>>();
    for source in additional_sources {
        if source_hashes.insert(source.object_hash().to_owned()) {
            sources.push(source.clone());
        }
    }
    for source in &sources {
        let path = match source.kind() {
            PackSourceKind::CapsuleRun => router.capsule_path(source.object_hash()),
            PackSourceKind::PackLayer => router.capsule_pack_layer_path(source.object_hash()),
        };
        for member in source.members() {
            let content_hash = member.pack().blake3().to_owned();
            if selected.is_some_and(|selected| !selected.contains(&content_hash)) {
                continue;
            }
            if let Some(previous) = seen_packs.insert(content_hash.clone(), member.clone()) {
                if !previous.has_same_content(member) {
                    return Err(corrupt_path(
                        "capsule Git pack",
                        "layered sources disagree about one pack identity",
                    ));
                }
                continue;
            }
            let final_pack = pack_dir.join(format!("pack-{content_hash}.pack"));
            let final_index = pack_dir.join(format!("pack-{content_hash}.idx"));
            let final_reverse = pack_dir.join(format!("pack-{content_hash}.rev"));
            let complete_local =
                final_pack.exists() && final_index.exists() && final_reverse.exists();
            if (final_pack.exists() || final_index.exists() || final_reverse.exists())
                && !complete_local
            {
                return Err(corrupt_path(
                    "capsule Git pack",
                    "local layered pack installation is incomplete",
                ));
            }
            members.push(LayeredPayloadMemberRead {
                member: LayeredMemberRead {
                    source_path: path.clone(),
                    source_size: source.object_size(),
                    pack_id: crab_xet::hash::MerkleHash::from_hex(&content_hash)
                        .map_err(|error| corrupt_path("capsule Git pack", error.to_string()))?,
                    member: member.clone(),
                },
                complete_local,
            });
        }
    }
    let sidecar_members = members
        .iter()
        .enumerate()
        .filter_map(|(index, member)| {
            let cached = !member.complete_local
                && cached_payloads.contains_key(member.member.member.pack().blake3());
            let local_fetch = admission.is_some() && member.complete_local;
            (!cached && !local_fetch).then_some(index)
        })
        .collect::<BTreeSet<_>>();
    let payload_plan = if admission.is_some() {
        let pre_admitted_members = match pre_admit_layered_members(
            &members,
            &pack_dir,
            authenticated_member_oids,
            admission,
        )? {
            LayeredMemberPreAdmission::Proven => sidecar_members.clone(),
            LayeredMemberPreAdmission::NeedsSidecars => BTreeSet::new(),
            LayeredMemberPreAdmission::Rejected => return Ok(None),
        };
        plan_layered_admission_payload_windows(
            &members,
            &sidecar_members,
            &pre_admitted_members,
            max_input_bytes,
        )?
    } else {
        LayeredPayloadWindowPlan::Combined(plan_layered_payload_windows_for_members(
            &members,
            &sidecar_members,
            LayeredPayloadWindowMode::Full,
        )?)
    };
    let sidecar_windows = match &payload_plan {
        LayeredPayloadWindowPlan::Combined(windows) => windows,
        LayeredPayloadWindowPlan::Separate { sidecars, .. } => sidecars,
    };
    let planned_sidecar_bytes = layered_payload_window_bytes(sidecar_windows)?;
    let cached_payload_bytes = members.iter().try_fold(0_u64, |total, member| {
        if member.complete_local {
            return Ok(total);
        }
        let Some(payload) = cached_payloads.get(member.member.member.pack().blake3()) else {
            return Ok(total);
        };
        total
            .checked_add(git_pack_payload_bytes(payload)?)
            .ok_or_else(|| ReadError::internal("layered payload byte count overflowed"))
    })?;
    let planned_input_bytes = planned_sidecar_bytes
        .checked_add(cached_payload_bytes)
        .ok_or_else(|| ReadError::internal("layered payload byte count overflowed"))?;
    if max_input_bytes > 0 && planned_input_bytes > max_input_bytes {
        return Err(ReadError::CapsuleReadLimit {
            resource: "layered Git payload ranges",
            maximum: max_input_bytes,
        });
    }
    let mut staging = tempfile::Builder::new();
    staging.prefix(".crab-layered-payload-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        staging.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let directory = Arc::new(staging.tempdir_in(&pack_dir)?);
    let mode = match &payload_plan {
        LayeredPayloadWindowPlan::Combined(_) => LayeredPayloadWindowMode::Full,
        LayeredPayloadWindowPlan::Separate { .. } => LayeredPayloadWindowMode::Sidecars,
    };
    let sidecar_read = fetch_layered_payload_windows(
        router.store(),
        &members,
        sidecar_windows,
        mode,
        &directory,
        cancel,
    )
    .await?;
    let mut fetched_bytes = sidecar_read.bytes;
    let fetched_input_bytes = fetched_bytes
        .checked_add(cached_payload_bytes)
        .ok_or_else(|| ReadError::internal("layered payload byte count overflowed"))?;
    if max_input_bytes > 0 && fetched_input_bytes > max_input_bytes {
        return Err(ReadError::CapsuleReadLimit {
            resource: "layered Git payload ranges",
            maximum: max_input_bytes,
        });
    }

    if let Some((allowed, required)) = admission {
        let mut covered = BTreeSet::new();
        for (member_index, member_read) in members.iter().enumerate() {
            let member = &member_read.member.member;
            let (object_ids, pack_checksum) = if member_read.complete_local {
                // An ordinary unfiltered fetch only needs the authenticated
                // object set and Git index identity. Kind metadata is needed
                // for remote object reconstruction, not for an already
                // installed self-contained pack.
                local_layered_member_admission(&pack_dir, member_read)?
            } else {
                let index = sidecar_read.sidecar(member_index, SectionKind::Index)?;
                let object_ids = crab_git::pack_locator::sorted_object_ids_from_index_bytes(&index)
                    .map_err(|error| corrupt_path("capsule Git locator", error.to_string()))?;
                (object_ids.0, object_ids.1.to_string())
            };
            if object_ids.len() as u64 != member.object_count()
                || pack_checksum != member.git_checksum()
                || !member.external_delta_bases().is_empty()
            {
                return Ok(None);
            }
            if let Some(expected) = authenticated_member_oids
                .and_then(|object_ids| object_ids.get(member.pack().blake3()))
            {
                let Some(actual) = object_ids_as_sha1(&object_ids.iter().copied().collect()) else {
                    return Err(corrupt_path(
                        "capsule run admission",
                        "member index contains a non-SHA-1 object ID",
                    ));
                };
                if actual != expected.iter().copied().collect() {
                    return Err(corrupt_path(
                        "capsule run admission",
                        "member index does not match its authenticated OID set",
                    ));
                }
            }
            if object_ids.iter().any(|oid| !allowed.contains(oid)) {
                return Ok(None);
            }
            covered.extend(object_ids);
        }
        if !required.iter().all(|oid| covered.contains(oid)) {
            return Ok(None);
        }

        // Local members already passed content and admission checks above.
        // Even an all-local retry must skip their absent download windows.
        return match &payload_plan {
            LayeredPayloadWindowPlan::Combined(_) => build_layered_payload_install(
                &members,
                &sidecar_read,
                None,
                capsules,
                &cached_payloads,
                git_dir,
                max_input_bytes,
                selection,
            )
            .await
            .map(Some),
            LayeredPayloadWindowPlan::Separate { packs, .. } => {
                let planned_pack_bytes = layered_payload_window_bytes(packs)?;
                let planned_total_bytes = fetched_bytes
                    .checked_add(planned_pack_bytes)
                    .and_then(|bytes| bytes.checked_add(cached_payload_bytes))
                    .ok_or_else(|| ReadError::internal("layered payload byte count overflowed"))?;
                if max_input_bytes > 0 && planned_total_bytes > max_input_bytes {
                    return Err(ReadError::CapsuleReadLimit {
                        resource: "layered Git payload ranges",
                        maximum: max_input_bytes,
                    });
                }
                let pack_read = fetch_layered_payload_windows(
                    router.store(),
                    &members,
                    packs,
                    LayeredPayloadWindowMode::Packs,
                    &directory,
                    cancel,
                )
                .await?;
                fetched_bytes = fetched_bytes
                    .checked_add(pack_read.bytes)
                    .ok_or_else(|| ReadError::internal("layered payload byte count overflowed"))?;
                let fetched_input_bytes = fetched_bytes
                    .checked_add(cached_payload_bytes)
                    .ok_or_else(|| ReadError::internal("layered payload byte count overflowed"))?;
                if max_input_bytes > 0 && fetched_input_bytes > max_input_bytes {
                    return Err(ReadError::CapsuleReadLimit {
                        resource: "layered Git payload ranges",
                        maximum: max_input_bytes,
                    });
                }
                build_layered_payload_install(
                    &members,
                    &sidecar_read,
                    Some(&pack_read),
                    capsules,
                    &cached_payloads,
                    git_dir,
                    max_input_bytes,
                    selection,
                )
                .await
                .map(Some)
            }
        };
    }

    build_layered_payload_install(
        &members,
        &sidecar_read,
        None,
        capsules,
        &cached_payloads,
        git_dir,
        max_input_bytes,
        selection,
    )
    .await
    .map(Some)
}

fn local_layered_member_admission(
    pack_dir: &Path,
    member_read: &LayeredPayloadMemberRead,
) -> Result<(Vec<gix_hash::ObjectId>, String)> {
    let descriptor = &member_read.member.member;
    let content_hash = descriptor.pack().blake3();
    let final_pack = pack_dir.join(format!("pack-{content_hash}.pack"));
    let final_index = pack_dir.join(format!("pack-{content_hash}.idx"));
    let final_reverse = pack_dir.join(format!("pack-{content_hash}.rev"));
    let pack_size = std::fs::metadata(&final_pack)?.len();
    if pack_size != descriptor.pack().length() {
        return Err(corrupt_path(
            "capsule Git pack",
            "local layered pack size does not match its authenticated descriptor",
        ));
    }
    let mut pack_file = std::fs::File::open(&final_pack)?;
    let mut pack_hasher = blake3::Hasher::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = std::io::Read::read(&mut pack_file, &mut buffer)?;
        if read == 0 {
            break;
        }
        pack_hasher.update(&buffer[..read]);
    }
    if pack_hasher.finalize().to_hex().as_str() != content_hash {
        return Err(corrupt_path(
            "capsule Git pack",
            "local layered pack content hash does not match its authenticated descriptor",
        ));
    }
    let index = std::fs::read(&final_index)?;
    if blake3::hash(&index).to_hex().as_str() != descriptor.index().blake3() {
        return Err(corrupt_path(
            "capsule Git locator",
            "local layered index hash does not match its authenticated descriptor",
        ));
    }
    let reverse_index = std::fs::read(&final_reverse)?;
    if blake3::hash(&reverse_index).to_hex().as_str() != descriptor.reverse_index().blake3() {
        return Err(corrupt_path(
            "capsule Git locator",
            "local layered reverse-index hash does not match its authenticated descriptor",
        ));
    }
    let locations =
        crab_git::pack_locator::PackLocationIter::open(&final_index, &final_reverse, pack_size)
            .map_err(|error| corrupt_path("capsule Git locator", error.to_string()))?;
    if locations.object_count() != descriptor.object_count()
        || locations.pack_checksum().to_string() != descriptor.git_checksum()
    {
        return Err(corrupt_path(
            "capsule Git locator",
            "local layered pack descriptor does not match its indexes",
        ));
    }
    let object_ids = locations
        .map(|location| {
            location
                .map(|location| location.oid)
                .map_err(|error| corrupt_path("capsule Git locator", error.to_string()))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok((object_ids, descriptor.git_checksum().to_owned()))
}

async fn build_layered_payload_install(
    members: &[LayeredPayloadMemberRead],
    sidecars: &LayeredPayloadRead,
    packs: Option<&LayeredPayloadRead>,
    capsules: &[Capsule],
    cached_payloads: &BTreeMap<String, GitPackPayload>,
    git_dir: &Path,
    max_input_bytes: u64,
    selection: LayeredInstallSelection<'_>,
) -> Result<Vec<PathBuf>> {
    let selected = match selection {
        LayeredInstallSelection::Native => None,
        LayeredInstallSelection::Maintenance(packs) => packs,
        LayeredInstallSelection::Fetch { packs, .. } => Some(packs),
    };
    let mut payloads = Vec::with_capacity(members.len());
    for (member_index, member_read) in members.iter().enumerate() {
        if matches!(selection, LayeredInstallSelection::Fetch { .. }) && member_read.complete_local
        {
            continue;
        }
        let member = &member_read.member.member;
        if !member_read.complete_local
            && let Some(payload) = cached_payloads.get(member.pack().blake3())
        {
            if !capsule_payload_matches_member(payload, member) {
                return Err(corrupt_path(
                    "capsule Git pack",
                    "in-memory capsule payload differs from its authenticated source",
                ));
            }
            payloads.push(payload.clone());
            continue;
        }
        let index = sidecars.sidecar(member_index, SectionKind::Index)?;
        let reverse_index = sidecars.sidecar(member_index, SectionKind::ReverseIndex)?;
        let locator = sidecars.sidecar(member_index, SectionKind::Locator)?;
        let pack = if member_read.complete_local {
            None
        } else {
            Some(packs.unwrap_or(sidecars).pack(member_index)?)
        };
        let verified_identity = pack
            .as_ref()
            .map(|_| verified_layered_pack_identity(member))
            .transpose()?;
        payloads.push(GitPackPayload {
            pack,
            index,
            reverse_index,
            locator,
            verified_identity,
            content_hash: member_read.member.pack_id.to_string(),
            git_checksum: member.git_checksum().to_owned(),
            object_count: member.object_count(),
            external_delta_bases: member.external_delta_bases().to_vec(),
        });
    }
    for capsule in capsules.iter().cloned() {
        for payload in payloads_from_capsule(capsule)? {
            if selected.is_some_and(|selected| !selected.contains(&payload.content_hash)) {
                continue;
            }
            add_git_pack_payload(&mut payloads, payload)?;
        }
    }
    let native_repository = !matches!(selection, LayeredInstallSelection::Maintenance(_));
    install_git_pack_payloads(git_dir, payloads, max_input_bytes, native_repository).await
}

fn verified_layered_pack_identity(
    member: &PackMemberDescriptor,
) -> Result<crab_git::pack::VerifiedPackIdentity> {
    let git_sha1 = gix_hash::ObjectId::from_hex(member.git_checksum().as_bytes())
        .map_err(|error| corrupt_path("capsule Git pack", error.to_string()))?
        .as_bytes()
        .try_into()
        .map_err(|_| corrupt_path("capsule Git pack", "Git pack checksum is not SHA-1"))?;
    let content_hash = *blake3::Hash::from_hex(member.pack().blake3())
        .map_err(|error| corrupt_path("capsule Git pack", error.to_string()))?
        .as_bytes();
    Ok(crab_git::pack::VerifiedPackIdentity {
        git_sha1,
        content_hash,
    })
}

fn capsule_payload_matches_member(payload: &GitPackPayload, member: &PackMemberDescriptor) -> bool {
    let Some(GitPackBody::Resident(pack)) = payload.pack.as_ref() else {
        return false;
    };
    let matches_range = |bytes: &Bytes, range: &PackRange| {
        bytes.len() as u64 == range.length()
            && blake3::hash(bytes).to_hex().as_str() == range.blake3()
    };
    payload.content_hash == member.pack().blake3()
        && matches_range(pack, member.pack())
        && matches_range(&payload.index, member.index())
        && matches_range(&payload.reverse_index, member.reverse_index())
        && matches_range(&payload.locator, member.locator())
        && payload.git_checksum == member.git_checksum()
        && payload.object_count == member.object_count()
        && payload.external_delta_bases == member.external_delta_bases()
}

/// Add a pack that is not among `payloads` yet.
fn add_git_pack_payload(payloads: &mut Vec<GitPackPayload>, payload: GitPackPayload) -> Result<()> {
    let existing = payloads
        .iter()
        .find(|existing| existing.content_hash == payload.content_hash);
    let Some(existing) = existing else {
        payloads.push(payload);
        return Ok(());
    };
    if !same_git_pack_payload(existing, &payload) {
        return Err(corrupt_path(
            "capsule Git pack",
            "layered sources disagree about one pack identity",
        ));
    }
    Ok(())
}

fn same_git_pack_payload(left: &GitPackPayload, right: &GitPackPayload) -> bool {
    left.content_hash == right.content_hash
        && left
            .pack
            .as_ref()
            .zip(right.pack.as_ref())
            .is_none_or(|(left, right)| match (left, right) {
                (GitPackBody::Resident(left), GitPackBody::Resident(right)) => left == right,
                // Staged bodies were hashed into private files. Their length and
                // authenticated content identity avoid another complete disk scan.
                _ => left.len() == right.len(),
            })
        && left.index == right.index
        && left.reverse_index == right.reverse_index
        && left.locator == right.locator
        && left.git_checksum == right.git_checksum
        && left.object_count == right.object_count
        && left.external_delta_bases == right.external_delta_bases
}

fn git_pack_payload_bytes(payload: &GitPackPayload) -> Result<u64> {
    [
        payload.index.len(),
        payload.reverse_index.len(),
        payload.locator.len(),
    ]
    .into_iter()
    .try_fold(
        payload.pack.as_ref().map_or(0, GitPackBody::len),
        |total, length| {
            let length = u64::try_from(length)
                .map_err(|_| ReadError::internal("layered payload length cannot be represented"))?;
            total
                .checked_add(length)
                .ok_or_else(|| ReadError::internal("layered payload byte count overflowed"))
        },
    )
}

#[derive(Clone)]
struct LayeredMemberRead {
    source_path: object_store::path::Path,
    source_size: u64,
    pack_id: crab_xet::hash::MerkleHash,
    member: PackMemberDescriptor,
}

struct LayeredPayloadMemberRead {
    member: LayeredMemberRead,
    complete_local: bool,
}

struct LayeredPayloadWindow {
    path: object_store::path::Path,
    range: std::ops::Range<u64>,
    member_indices: Vec<usize>,
    useful_bytes: u64,
}

enum LayeredPayloadWindowPlan {
    Combined(Vec<LayeredPayloadWindow>),
    Separate {
        sidecars: Vec<LayeredPayloadWindow>,
        packs: Vec<LayeredPayloadWindow>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LayeredMemberPreAdmission {
    Proven,
    NeedsSidecars,
    Rejected,
}

#[derive(Clone, Copy)]
enum LayeredPayloadWindowMode {
    Full,
    Sidecars,
    Packs,
}

#[cfg(all(test, feature = "hydration"))]
fn plan_layered_payload_windows(
    members: &[LayeredPayloadMemberRead],
    mode: LayeredPayloadWindowMode,
) -> Result<Vec<LayeredPayloadWindow>> {
    let selected = (0..members.len()).collect::<BTreeSet<_>>();
    plan_layered_payload_windows_for_members(members, &selected, mode)
}

fn plan_layered_payload_windows_for_members(
    members: &[LayeredPayloadMemberRead],
    selected_members: &BTreeSet<usize>,
    mode: LayeredPayloadWindowMode,
) -> Result<Vec<LayeredPayloadWindow>> {
    let (max_gap, max_extra, max_window) = match mode {
        LayeredPayloadWindowMode::Full => (u64::MAX, u64::MAX, LAYERED_FULL_MAX_WINDOW_BYTES),
        LayeredPayloadWindowMode::Sidecars => (
            LAYERED_SIDECAR_COALESCE_GAP_BYTES,
            LAYERED_SIDECAR_MAX_EXTRA_BYTES,
            LAYERED_SIDECAR_MAX_WINDOW_BYTES,
        ),
        LayeredPayloadWindowMode::Packs => (
            LAYERED_SIDECAR_COALESCE_GAP_BYTES,
            LAYERED_SIDECAR_MAX_EXTRA_BYTES,
            LAYERED_PACK_MAX_WINDOW_BYTES,
        ),
    };
    let mut ordered = members
        .iter()
        .enumerate()
        .filter(|(index, _)| selected_members.contains(index))
        .filter(|(_, member)| {
            !matches!(mode, LayeredPayloadWindowMode::Packs) || !member.complete_local
        })
        .map(|(index, member)| {
            let descriptor = &member.member.member;
            let sidecar_start = descriptor
                .index()
                .offset()
                .min(descriptor.reverse_index().offset())
                .min(descriptor.locator().offset());
            let sidecar_end = descriptor
                .index()
                .offset()
                .checked_add(descriptor.index().length())
                .and_then(|end| {
                    descriptor
                        .reverse_index()
                        .offset()
                        .checked_add(descriptor.reverse_index().length())
                        .map(|reverse_end| end.max(reverse_end))
                })
                .and_then(|end| {
                    descriptor
                        .locator()
                        .offset()
                        .checked_add(descriptor.locator().length())
                        .map(|locator_end| end.max(locator_end))
                })
                .ok_or_else(|| {
                    corrupt_path("capsule Git pack", "layered payload range overflowed")
                })?;
            let (start, end) = match mode {
                LayeredPayloadWindowMode::Sidecars => (sidecar_start, sidecar_end),
                LayeredPayloadWindowMode::Packs => {
                    let end = descriptor
                        .pack()
                        .offset()
                        .checked_add(descriptor.pack().length())
                        .ok_or_else(|| {
                            corrupt_path("capsule Git pack", "layered pack range overflowed")
                        })?;
                    (descriptor.pack().offset(), end)
                }
                LayeredPayloadWindowMode::Full => {
                    let (start, end) = if member.complete_local {
                        (sidecar_start, sidecar_end)
                    } else {
                        let pack_end = descriptor
                            .pack()
                            .offset()
                            .checked_add(descriptor.pack().length())
                            .ok_or_else(|| {
                                corrupt_path("capsule Git pack", "layered pack range overflowed")
                            })?;
                        (
                            descriptor.pack().offset().min(sidecar_start),
                            pack_end.max(sidecar_end),
                        )
                    };
                    (start, end)
                }
            };
            if end <= start || end > member.member.source_size {
                return Err(corrupt_path(
                    "capsule Git pack",
                    "layered payload range is empty or outside its source",
                ));
            }
            Ok((index, start, end))
        })
        .collect::<Result<Vec<_>>>()?;
    ordered.sort_by(|left, right| {
        members[left.0]
            .member
            .source_path
            .cmp(&members[right.0].member.source_path)
            .then_with(|| left.1.cmp(&right.1))
            .then_with(|| left.2.cmp(&right.2))
    });

    let mut windows = Vec::new();
    for (member_index, start, end) in ordered {
        let useful_bytes = end.saturating_sub(start);
        let can_extend = windows.last().is_some_and(|window: &LayeredPayloadWindow| {
            if window.path != members[member_index].member.source_path || start < window.range.start
            {
                return false;
            }
            let gap = start.saturating_sub(window.range.end);
            let candidate_end = window.range.end.max(end);
            let candidate_size = candidate_end.saturating_sub(window.range.start);
            let candidate_useful = window.useful_bytes.saturating_add(useful_bytes);
            let extra = candidate_size.saturating_sub(candidate_useful);
            gap <= max_gap && extra <= max_extra && candidate_size <= max_window
        });
        if can_extend {
            let window = windows
                .last_mut()
                .ok_or_else(|| ReadError::internal("layered payload window disappeared"))?;
            window.range.end = window.range.end.max(end);
            window.member_indices.push(member_index);
            window.useful_bytes = window.useful_bytes.saturating_add(useful_bytes);
        } else {
            windows.push(LayeredPayloadWindow {
                path: members[member_index].member.source_path.clone(),
                range: start..end,
                member_indices: vec![member_index],
                useful_bytes,
            });
        }
    }
    Ok(windows)
}

fn plan_layered_admission_payload_windows(
    members: &[LayeredPayloadMemberRead],
    selected_members: &BTreeSet<usize>,
    pre_admitted_members: &BTreeSet<usize>,
    max_input_bytes: u64,
) -> Result<LayeredPayloadWindowPlan> {
    let sidecars = plan_layered_payload_windows_for_members(
        members,
        selected_members,
        LayeredPayloadWindowMode::Sidecars,
    )?;
    let packs = plan_layered_payload_windows_for_members(
        members,
        selected_members,
        LayeredPayloadWindowMode::Packs,
    )?;
    let combined = plan_layered_payload_windows_for_members(
        members,
        selected_members,
        LayeredPayloadWindowMode::Full,
    )?;
    let split_window_count = sidecars
        .len()
        .checked_add(packs.len())
        .ok_or_else(|| ReadError::internal("layered payload window count overflowed"))?;
    let split_bytes = layered_payload_window_bytes(&sidecars)?
        .checked_add(layered_payload_window_bytes(&packs)?)
        .ok_or_else(|| ReadError::internal("layered payload byte count overflowed"))?;
    let combined_bytes = layered_payload_window_bytes(&combined)?;
    let self_contained = selected_members.iter().all(|index| {
        members
            .get(*index)
            .is_some_and(|member| member.member.member.external_delta_bases().is_empty())
    });
    // Admission can reject after checking indexes; do not overfetch beyond the
    // split successful path or the caller's read budget before that decision.
    let every_member_admitted = selected_members
        .iter()
        .all(|index| pre_admitted_members.contains(index));
    if self_contained
        && every_member_admitted
        && combined.len() < split_window_count
        && combined_bytes <= split_bytes
        && (max_input_bytes == 0 || combined_bytes <= max_input_bytes)
    {
        Ok(LayeredPayloadWindowPlan::Combined(combined))
    } else {
        Ok(LayeredPayloadWindowPlan::Separate { sidecars, packs })
    }
}

fn pre_admit_layered_members(
    members: &[LayeredPayloadMemberRead],
    pack_dir: &Path,
    authenticated_member_oids: Option<&BTreeMap<String, Vec<[u8; 20]>>>,
    admission: Option<(&BTreeSet<ObjectId>, &BTreeSet<ObjectId>)>,
) -> Result<LayeredMemberPreAdmission> {
    let Some((allowed, required)) = admission else {
        return Ok(LayeredMemberPreAdmission::NeedsSidecars);
    };
    let Some(allowed) = object_ids_as_sha1(allowed) else {
        return Ok(LayeredMemberPreAdmission::NeedsSidecars);
    };
    let Some(required) = object_ids_as_sha1(required) else {
        return Ok(LayeredMemberPreAdmission::NeedsSidecars);
    };
    let mut all_members_admitted = true;
    let mut covered = BTreeSet::new();
    for member in members {
        if !member.member.member.external_delta_bases().is_empty() {
            return Ok(LayeredMemberPreAdmission::Rejected);
        }
        let object_ids = if member.complete_local {
            let (object_ids, checksum) = local_layered_member_admission(pack_dir, member)?;
            if object_ids.len() as u64 != member.member.member.object_count()
                || checksum != member.member.member.git_checksum()
            {
                return Ok(LayeredMemberPreAdmission::Rejected);
            }
            let Some(object_ids) = object_ids_as_sha1(&object_ids.into_iter().collect()) else {
                return Ok(LayeredMemberPreAdmission::NeedsSidecars);
            };
            object_ids
        } else {
            let Some(object_ids) = authenticated_member_oids
                .and_then(|object_ids| object_ids.get(member.member.member.pack().blake3()))
            else {
                all_members_admitted = false;
                continue;
            };
            if object_ids.len() as u64 != member.member.member.object_count() {
                return Ok(LayeredMemberPreAdmission::NeedsSidecars);
            }
            object_ids.iter().copied().collect::<BTreeSet<_>>()
        };
        if object_ids.iter().any(|oid| !allowed.contains(oid)) {
            return Ok(LayeredMemberPreAdmission::Rejected);
        }
        covered.extend(object_ids);
    }
    if !all_members_admitted {
        return Ok(LayeredMemberPreAdmission::NeedsSidecars);
    }
    if required.is_subset(&covered) {
        Ok(LayeredMemberPreAdmission::Proven)
    } else {
        Ok(LayeredMemberPreAdmission::Rejected)
    }
}

fn object_ids_as_sha1(object_ids: &BTreeSet<ObjectId>) -> Option<BTreeSet<[u8; 20]>> {
    object_ids
        .iter()
        .map(|object_id| object_id.as_bytes().try_into().ok())
        .collect()
}

fn layered_payload_window_bytes(windows: &[LayeredPayloadWindow]) -> Result<u64> {
    windows.iter().try_fold(0_u64, |total, window| {
        let window_bytes = window
            .range
            .end
            .checked_sub(window.range.start)
            .ok_or_else(|| ReadError::internal("layered payload window underflowed"))?;
        total
            .checked_add(window_bytes)
            .ok_or_else(|| ReadError::internal("layered payload byte count overflowed"))
    })
}

fn layered_range_bytes(
    body: &Bytes,
    body_offset: u64,
    range: &crab_metadata::capsule_protocol::PackRange,
) -> Result<Bytes> {
    let relative = range
        .offset()
        .checked_sub(body_offset)
        .ok_or_else(|| corrupt_path("capsule Git pack", "layered source range is before window"))?;
    let end = relative
        .checked_add(range.length())
        .ok_or_else(|| corrupt_path("capsule Git pack", "layered source range overflowed"))?;
    let start_usize = usize::try_from(relative)
        .map_err(|_| corrupt_path("capsule Git pack", "layered source range offset overflowed"))?;
    let end_usize = usize::try_from(end)
        .map_err(|_| corrupt_path("capsule Git pack", "layered source range end overflowed"))?;
    let bytes = body
        .get(start_usize..end_usize)
        .ok_or_else(|| corrupt_path("capsule Git pack", "layered source range is out of bounds"))?;
    if blake3::hash(bytes).to_hex().as_str() != range.blake3() {
        return Err(corrupt_path(
            "capsule Git pack",
            "layered source range hash does not match its descriptor",
        ));
    }
    // Keep the authenticated window alive through installation instead of
    // copying every pack and sidecar range into a second allocation. The
    // installer still writes immutable files and validates every sidecar.
    Ok(body.slice(start_usize..end_usize))
}

async fn physical_locators_for_members(
    members: &[LayeredMemberRead],
    layout: &StoreLayout<Store>,
    max_bytes: u64,
    cancel: &CancellationToken,
) -> Result<Vec<([u8; 20], GitObjectLocator)>> {
    let payload_members = members
        .iter()
        .cloned()
        .map(|member| LayeredPayloadMemberRead {
            member,
            complete_local: false,
        })
        .collect::<Vec<_>>();
    let selected = (0..members.len()).collect::<BTreeSet<_>>();
    let windows = plan_layered_payload_windows_for_members(
        &payload_members,
        &selected,
        LayeredPayloadWindowMode::Sidecars,
    )?;
    let bytes = windows.iter().try_fold(0_u64, |total, window| {
        total
            .checked_add(window.range.end - window.range.start)
            .ok_or_else(|| corrupt_path("capsule Git locator", "sidecar bytes overflowed"))
    })?;
    if max_bytes > 0 && bytes > max_bytes {
        return Err(ReadError::CapsuleReadLimit {
            resource: "layered Git locator sidecars",
            maximum: max_bytes,
        });
    }
    let workspace = Arc::new(tempfile::tempdir()?);
    let fetched = fetch_layered_payload_windows(
        layout.store(),
        &payload_members,
        &windows,
        LayeredPayloadWindowMode::Sidecars,
        &workspace,
        cancel,
    )
    .await?;
    let members = members.to_vec();
    let cancel = cancel.clone();
    // The worker owns its fetched bytes and scratch files through parsing.
    // Cancellation cannot release caller scratch paths while gix still maps them.
    tokio::task::spawn_blocking(move || {
        let mut entries = Vec::new();
        for (position, member) in members.iter().enumerate() {
            if cancel.is_cancelled() {
                return Err(ReadError::Cancelled);
            }
            let index = fetched.sidecar(position, SectionKind::Index)?;
            let reverse = fetched.sidecar(position, SectionKind::ReverseIndex)?;
            let locator = fetched.sidecar(position, SectionKind::Locator)?;
            let index_path = workspace
                .path()
                .join(format!("{}-layered.idx", member.pack_id));
            let reverse_path = workspace
                .path()
                .join(format!("{}-layered.rev", member.pack_id));
            std::fs::write(&index_path, &index)?;
            std::fs::write(&reverse_path, &reverse)?;
            entries.extend(inline_locators_for_pack(
                member.member.object_count(),
                member.member.git_checksum(),
                member.pack_id,
                &index_path,
                &reverse_path,
                &locator,
                member.member.pack().length(),
            )?);
        }
        Ok(entries)
    })
    .await
    .map_err(|error| ReadError::Io(std::io::Error::other(error)))?
}

/// Add where further packs hold their objects. Later copies replace earlier ones.
///
/// A copy that needs another pack to decode replaces no copy that needs none.
fn add_locators(
    locators: &mut HashMap<[u8; 20], GitObjectLocator>,
    found: impl IntoIterator<Item = ([u8; 20], GitObjectLocator)>,
) {
    let is_thin = |locator: &GitObjectLocator| locator.metadata.delta_base_oid.is_some();
    for (oid, locator) in found {
        match locators.entry(oid) {
            hash_map::Entry::Occupied(kept) if is_thin(&locator) && !is_thin(kept.get()) => {}
            entry => _ = entry.insert_entry(locator),
        }
    }
}

fn inline_locators_for_pack(
    object_count: u64,
    git_checksum: &str,
    pack_id: crab_xet::hash::MerkleHash,
    index_path: &Path,
    reverse_path: &Path,
    locator_bytes: &Bytes,
    pack_size: u64,
) -> Result<HashMap<[u8; 20], GitObjectLocator>> {
    let locations =
        crab_git::pack_locator::PackLocationIter::open(index_path, reverse_path, pack_size)
            .map_err(|error| corrupt_path("capsule Git locator", error.to_string()))?;
    if locations.pack_checksum().to_string() != git_checksum {
        return Err(corrupt_path(
            "capsule Git locator",
            "pack index checksum does not match its descriptor",
        ));
    }
    let locator_entries = crab_git::pack_locator::decode_pack_kind_metadata_with_external_deltas(
        locator_bytes,
        locations,
    )
    .map_err(|error| corrupt_path("capsule Git locator", error.to_string()))?;
    let locator_locations =
        crab_git::pack_locator::PackLocationIter::open(index_path, reverse_path, pack_size)
            .map_err(|error| corrupt_path("capsule Git locator", error.to_string()))?;
    let mut inline = std::collections::HashMap::new();
    for (ordinal, ((oid, kind, delta_base_oid), location)) in locator_entries
        .into_iter()
        .zip(locator_locations)
        .enumerate()
    {
        let location =
            location.map_err(|error| corrupt_path("capsule Git locator", error.to_string()))?;
        let oid_bytes = oid
            .as_bytes()
            .try_into()
            .map_err(|_| ReadError::internal("capsule Git locator is not SHA-1"))?;
        let ordinal = u32::try_from(ordinal)
            .map_err(|_| ReadError::internal("capsule Git locator ordinal overflowed"))?;
        let kind = match kind {
            gix_object::Kind::Commit => crab_metadata::git_object_locator::GitObjectKind::Commit,
            gix_object::Kind::Tree => crab_metadata::git_object_locator::GitObjectKind::Tree,
            gix_object::Kind::Blob => crab_metadata::git_object_locator::GitObjectKind::Blob,
            gix_object::Kind::Tag => crab_metadata::git_object_locator::GitObjectKind::Tag,
        };
        inline.insert(
            oid_bytes,
            crab_metadata::git_object_locator::GitObjectLocator {
                ordinal,
                pack_id,
                location: crab_metadata::git_object_locator::GitObjectLocation {
                    pack_offset: location.pack_offset,
                    entry_len: location.entry_len,
                    crc32: location.crc32,
                },
                metadata: crab_metadata::git_object_locator::GitObjectMetadata {
                    kind: Some(kind),
                    logical_size: None,
                    delta_base_oid: delta_base_oid
                        .map(|oid| oid.as_bytes().try_into())
                        .transpose()
                        .map_err(|_| ReadError::internal("capsule Git delta base is not SHA-1"))?,
                },
            },
        );
    }
    if inline.len() as u64 != object_count {
        return Err(corrupt_path(
            "capsule Git locator",
            "locator metadata count does not match its pack descriptor",
        ));
    }
    Ok(inline)
}

/// Load a root and its bounded capsule frontier with one request per object.
///
/// Capsule bodies are fetched concurrently, then checked against the exact
/// size, content identity, transaction, and base-root bindings in the root.
pub async fn open_view(
    router: &StoreLayout<Store>,
    limits: CapsuleReadLimits,
) -> Result<CapsuleRepositoryView> {
    let snapshot = load_root(router).await?;
    open_view_from_root(router, snapshot, limits).await
}

/// Read the complete transaction-consistent ref map without fetching capsule payloads.
///
/// Ref-head bodies and any transaction records that make prepared multi-ref updates
/// visible are still verified. Callers that consume Git objects must open a full view
/// before trusting the immutable payloads named by those refs.
pub async fn read_visible_refs(router: &StoreLayout<Store>) -> Result<BTreeMap<String, String>> {
    let snapshot = load_root(router).await?;
    read_visible_refs_from_root(router, &snapshot).await
}

/// Read current refs from an already verified root without fetching capsule payloads.
pub async fn read_visible_refs_from_root(
    router: &StoreLayout<Store>,
    snapshot: &crab_metadata::capsule_protocol::RootSnapshot,
) -> Result<BTreeMap<String, String>> {
    Ok(open_ref_view_from_root(router, snapshot.clone())
        .await?
        .refs)
}

/// Capture every current ref without fetching checkpoint or capsule payloads.
pub async fn open_ref_view_from_root(
    router: &StoreLayout<Store>,
    snapshot: crab_metadata::capsule_protocol::RootSnapshot,
) -> Result<CapsuleRefView> {
    let visible = capture_ref_tips(router, snapshot.record().root())
        .await
        .map_err(metadata_control_error)?;
    Ok(CapsuleRefView::from_tips(snapshot, visible))
}

/// Inspect one root and every visible per-ref position without loading payloads.
///
/// Maintenance polling uses this to detect quiescence without repeatedly
/// downloading stable capsule or checkpoint bodies.
pub async fn read_activity_from_root(
    router: &StoreLayout<Store>,
    snapshot: &crab_metadata::capsule_protocol::RootSnapshot,
) -> Result<CapsuleRepositoryActivity> {
    let heads = capture_ref_head_snapshot(router, snapshot.record().root()).await?;
    captured_activity(snapshot, &heads)
}

fn captured_activity(
    snapshot: &crab_metadata::capsule_protocol::RootSnapshot,
    heads: &RefHeadSnapshot,
) -> Result<CapsuleRepositoryActivity> {
    let visible =
        materialize_visible_ref_heads(snapshot.record().root(), heads.heads(), heads.active())
            .map_err(metadata_control_error)?;
    Ok(CapsuleRepositoryActivity {
        state_digest: state_digest(snapshot.record(), &visible.transactions),
        capsule_count: visible.capsule_count,
        // No reader admits a sum that overflows, so an inexact one is enough.
        frontier_bytes: visible
            .pointers
            .iter()
            .fold(0, |total, pointer| total.saturating_add(pointer.size())),
        ref_count: u64::try_from(visible.refs.len())
            .map_err(|_| ReadError::internal("capsule ref count overflowed"))?,
    })
}

/// Read only requested current refs from an already verified root.
///
/// Missing and deleted refs are omitted. The result is authoritative only for
/// `ref_names` and never includes compacted values for unchecked sibling refs.
pub async fn read_visible_refs_from_root_for_refs(
    router: &StoreLayout<Store>,
    snapshot: &crab_metadata::capsule_protocol::RootSnapshot,
    ref_names: &BTreeSet<String>,
) -> Result<BTreeMap<String, String>> {
    Ok(
        open_ref_view_from_root_for_refs(router, snapshot.clone(), ref_names)
            .await?
            .refs,
    )
}

/// Capture only requested current refs without fetching immutable payloads.
///
/// The result is authoritative only for `ref_names`; absent entries represent
/// missing or deleted selected refs rather than knowledge of sibling refs.
pub async fn open_ref_view_from_root_for_refs(
    router: &StoreLayout<Store>,
    snapshot: crab_metadata::capsule_protocol::RootSnapshot,
    ref_names: &BTreeSet<String>,
) -> Result<CapsuleRefView> {
    let (heads, active) =
        capture_selected_ref_heads(router, snapshot.record().root(), ref_names).await?;
    let visible = crab_metadata::capsule_protocol::materialize_ref_tips(
        snapshot.record().root(),
        &heads,
        &active,
    )
    .map_err(metadata_control_error)?;
    Ok(CapsuleRefView {
        root: snapshot,
        refs: visible
            .refs
            .into_iter()
            .filter(|(ref_name, _)| ref_names.contains(ref_name))
            .collect(),
        peeled_refs: visible
            .peeled_refs
            .into_iter()
            .filter(|(ref_name, _)| ref_names.contains(ref_name))
            .collect(),
        visible_ref_transactions: visible
            .transactions
            .into_iter()
            .filter(|(ref_name, _)| ref_names.contains(ref_name))
            .collect(),
        push_ref_head_bases: BTreeMap::new(),
    })
}

/// Capture selected refs once for a push admission snapshot.
///
/// The writer immediately rechecks each selected head's ETag and expected old
/// value before publishing, so this avoids a redundant reader-side stability
/// probe without weakening the publication CAS or conflict checks.
pub async fn open_ref_view_from_root_for_push(
    router: &StoreLayout<Store>,
    snapshot: crab_metadata::capsule_protocol::RootSnapshot,
    ref_names: &BTreeSet<String>,
) -> Result<CapsuleRefView> {
    let loaded = load_selected_ref_heads(router, ref_names).await?;
    push_ref_view(router, snapshot, ref_names, loaded).await
}

/// Selected heads captured independently of the root under writer admission.
pub struct PushHeads {
    names: BTreeSet<String>,
    heads: Vec<Option<SelectedHead>>,
}

impl PushHeads {
    /// Read the target in parallel with the pinned root without interpreting it yet.
    pub async fn capture(router: &StoreLayout<Store>, name: &str) -> Result<Self> {
        let names = BTreeSet::from([name.to_owned()]);
        let heads = load_selected_ref_heads(router, &names).await?;
        Ok(Self { names, heads })
    }

    /// Reconcile checkpoint and transaction state against the same pinned origin.
    pub async fn into_view(
        self,
        router: &StoreLayout<Store>,
        root: crab_metadata::capsule_protocol::RootSnapshot,
    ) -> Result<CapsuleRefView> {
        push_ref_view(router, root, &self.names, self.heads).await
    }
}

/// Use a confirmed single-ref CAS receipt as the base for the next CAS under
/// the same live pin. This view cannot prove an up-to-date read or no-op.
pub async fn push_view_from_receipt(
    router: &StoreLayout<Store>,
    snapshot: crab_metadata::capsule_protocol::RootSnapshot,
    head: crab_metadata::capsule_protocol::CapsuleRefHead,
    etag: crab_storage::ETag,
) -> Result<CapsuleRefView> {
    let names = BTreeSet::from([head.ref_name().to_owned()]);
    let body = head.encode()?;
    push_ref_view(router, snapshot, &names, vec![Some((head, etag, body))]).await
}

async fn push_ref_view(
    router: &StoreLayout<Store>,
    snapshot: crab_metadata::capsule_protocol::RootSnapshot,
    ref_names: &BTreeSet<String>,
    loaded: Vec<Option<SelectedHead>>,
) -> Result<CapsuleRefView> {
    let heads = loaded
        .iter()
        .filter_map(|entry| entry.as_ref().map(|(head, _, _)| head.clone()))
        .collect();
    let visible = materialize_push_ref_heads(router, snapshot.record().root(), heads).await?;
    let push_ref_head_bases = ref_names
        .iter()
        .cloned()
        .zip(loaded.iter().map(|entry| {
            entry
                .as_ref()
                .map(|(_, etag, body)| (body.clone(), etag.clone()))
        }))
        .collect();
    Ok(CapsuleRefView {
        root: snapshot,
        refs: visible
            .refs
            .into_iter()
            .filter(|(ref_name, _)| ref_names.contains(ref_name))
            .collect(),
        peeled_refs: visible
            .peeled_refs
            .into_iter()
            .filter(|(ref_name, _)| ref_names.contains(ref_name))
            .collect(),
        visible_ref_transactions: visible
            .transactions
            .into_iter()
            .filter(|(ref_name, _)| ref_names.contains(ref_name))
            .collect(),
        push_ref_head_bases,
    })
}

/// Discover individually observed refs for push negotiation.
///
/// Publication must freshly validate selected refs and their expected old values.
/// Read-only ref discovery uses [`open_ref_view_from_root`] instead.
pub async fn open_ref_view_from_root_for_push_discovery(
    router: &StoreLayout<Store>,
    snapshot: crab_metadata::capsule_protocol::RootSnapshot,
) -> Result<CapsuleRefView> {
    let heads =
        crab_metadata::capsule_protocol::load_ref_heads_for_push(router, snapshot.record().root())
            .await?;
    let visible = materialize_push_ref_heads(router, snapshot.record().root(), heads).await?;
    Ok(CapsuleRefView {
        root: snapshot,
        refs: visible.refs,
        peeled_refs: visible.peeled_refs,
        visible_ref_transactions: visible.transactions,
        push_ref_head_bases: BTreeMap::new(),
    })
}

async fn materialize_push_ref_heads(
    router: &StoreLayout<Store>,
    root: &crab_metadata::capsule_protocol::RepositoryRoot,
    heads: Vec<crab_metadata::capsule_protocol::CapsuleRefHead>,
) -> Result<crab_metadata::capsule_protocol::RefTips> {
    let heads = heads
        .into_iter()
        .filter(|head| head.ref_epoch() == root.ref_epoch())
        .collect::<Vec<_>>();
    let active = resolve_referenced_activations(router, &heads).await?;
    for head in &heads {
        let visible = head.visible(&active);
        let base_oid = root.refs().get(head.ref_name()).map(String::as_str);
        if visible.transaction_id().is_none() && visible.oid() != base_oid {
            return Err(corrupt_path(
                "capsule-protocol ref heads",
                "capsule ref head without a transaction differs from the compacted root",
            ));
        }
    }
    crab_metadata::capsule_protocol::materialize_ref_tips(root, &heads, &active)
        .map_err(metadata_control_error)
}

/// Load the immutable objects named by one already authenticated root.
///
/// Remote-helper sessions use this entry point to bind advertisement and
/// transfer to one root while avoiding a redundant mutable-root request.
pub async fn open_view_from_root(
    router: &StoreLayout<Store>,
    snapshot: crab_metadata::capsule_protocol::RootSnapshot,
    limits: CapsuleReadLimits,
) -> Result<CapsuleRepositoryView> {
    CapsuleRepositoryCapture::from_root(router.clone(), snapshot)
        .await?
        .full_view(limits, CheckpointLoad::Complete)
        .await
}

/// Verify immutable sources for an already authenticated committed ref frontier.
///
/// The caller authenticates the root and proves the ordered ref transitions.
/// This reader resolves the captured sources without consulting mutable heads.
pub async fn open_view_from_committed_frontier(
    router: &StoreLayout<Store>,
    snapshot: crab_metadata::capsule_protocol::RootSnapshot,
    heads: &[crab_metadata::capsule_protocol::CapsuleRefHead],
    limits: CapsuleReadLimits,
) -> Result<CapsuleRepositoryView> {
    committed_frontier_view(router, snapshot, heads, limits, ControlRead::Complete).await
}

/// Open Git controls from an authenticated, retained root and its committed heads.
/// The caller must hold the retention pin through all reads, including linked history.
pub async fn open_git_view_from_committed_frontier(
    router: &StoreLayout<Store>,
    snapshot: RootSnapshot,
    heads: &[crab_metadata::capsule_protocol::CapsuleRefHead],
    limits: CapsuleReadLimits,
) -> Result<CapsuleRepositoryView> {
    committed_frontier_view(router, snapshot, heads, limits, ControlRead::Git).await
}

async fn committed_frontier_view(
    router: &StoreLayout<Store>,
    snapshot: RootSnapshot,
    heads: &[crab_metadata::capsule_protocol::CapsuleRefHead],
    limits: CapsuleReadLimits,
    read: ControlRead,
) -> Result<CapsuleRepositoryView> {
    if heads.len() > crab_metadata::capsule_protocol::MAX_CAPSULE_REF_HEADS
        || heads
            .windows(2)
            .any(|pair| pair[0].ref_name() >= pair[1].ref_name())
        || heads.iter().any(|head| {
            head.ref_epoch() != snapshot.record().root().ref_epoch()
                || head.prepared_activation_id().is_some()
        })
    {
        return Err(ReadError::internal("invalid committed ref frontier"));
    }
    // Persisted receipts contain only inline pointers. Follow their exact
    // pages without rediscovering mutable heads at a later generation.
    let mut heads = heads.to_vec();
    let active = BTreeSet::new();
    for head in &mut heads {
        head.resolve_history(router, snapshot.record().root(), &active)
            .await?;
    }
    let visible = materialize_visible_ref_heads(snapshot.record().root(), &heads, &active)
        .map_err(metadata_control_error)?;
    assemble_layered_control_view(router, snapshot, limits, visible, read, None).await
}

/// Open pinned repack controls without fetch-transition copies.
///
/// Retain at most 64 KiB of complete frontier runs for maintenance payload reuse;
/// larger frontiers keep their pack bodies cold.
pub async fn open_view_from_root_for_repack(
    router: &StoreLayout<Store>,
    snapshot: crab_metadata::capsule_protocol::RootSnapshot,
    limits: CapsuleReadLimits,
) -> Result<CapsuleRepositoryView> {
    CapsuleRepositoryCapture::from_root(router.clone(), snapshot)
        .await?
        .control_view(limits, ControlRead::Repack, None)
        .await
}

/// Load complete checkpoint visibility, catalog commitments and frontier controls.
///
/// Pack bodies remain in their immutable sources. Before the first checkpoint,
/// this view retains complete capsules for callers using the inline Git reader.
/// Ordinary advertised-ref fetches use the footer-only entry point instead.
pub async fn open_view_from_root_with_control(
    router: &StoreLayout<Store>,
    snapshot: crab_metadata::capsule_protocol::RootSnapshot,
    limits: CapsuleReadLimits,
) -> Result<CapsuleRepositoryView> {
    CapsuleRepositoryCapture::from_root(router.clone(), snapshot)
        .await?
        .full_view(limits, CheckpointLoad::Control)
        .await
}

/// Load only the root-owned layered checkpoint, excluding newer per-ref heads.
///
/// Physical maintenance uses this view to preserve the checkpoint's transaction
/// positions while concurrent pushes remain in their independent ref heads.
/// The root must name a layered checkpoint with no root-owned capsule frontier;
/// this is not a current-ref advertisement or ordinary repository read.
pub async fn open_compacted_view_from_root(
    router: &StoreLayout<Store>,
    snapshot: crab_metadata::capsule_protocol::RootSnapshot,
    limits: CapsuleReadLimits,
) -> Result<CapsuleRepositoryView> {
    let root = snapshot.record().root();
    if root.checkpoint().is_none() || !root.capsule_frontier().is_empty() {
        return Err(ReadError::internal(
            "compacted view requires a layered checkpoint without a root frontier",
        ));
    }
    let pointer = root
        .checkpoint()
        .ok_or_else(|| ReadError::internal("compacted view requires a layered checkpoint"))?;
    let checkpoint = load_layered_checkpoint(router, pointer, limits).await?;
    compacted_view_from_checkpoint(router, snapshot, checkpoint, limits)
}

/// Bind an already loaded complete checkpoint to its exact committed root.
///
/// This performs the same pointer and visibility validation as a stored read,
/// without I/O. It excludes newer ref heads and rejects footer-only metadata;
/// catalog bodies remain lazy and bound to the supplied origin.
pub fn compacted_view_from_checkpoint(
    router: &StoreLayout<Store>,
    snapshot: crab_metadata::capsule_protocol::RootSnapshot,
    checkpoint: LayeredCheckpoint,
    limits: CapsuleReadLimits,
) -> Result<CapsuleRepositoryView> {
    let root = snapshot.record().root();
    let pointer = root
        .checkpoint()
        .ok_or_else(|| ReadError::internal("compacted view requires a layered checkpoint"))?;
    if !root.capsule_frontier().is_empty()
        || checkpoint.is_control_only()
        || !checkpoint.matches_pointer(pointer)?
    {
        return Err(corrupt_path(
            "capsule-protocol layered checkpoint",
            "compacted view requires the complete checkpoint authenticated by its root",
        ));
    }
    if checkpoint.encoded_metadata_bytes()? > limits.max_capsule_bytes {
        return Err(ReadError::CapsuleReadLimit {
            resource: "layered checkpoint bytes",
            maximum: limits.max_capsule_bytes,
        });
    }
    let visibility = visibility_index_for_checkpoint(Some(&checkpoint))?;
    // Physical maintenance must not recapture mutable refs. Retain the old
    // authenticated receipts; later discovery still lists and validates them.
    let ref_head_cache = checkpoint.ref_head_cache()?;
    let mut tip_bound_transitions = BTreeMap::new();
    append_checkpoint_tip_bound_transitions(
        &mut tip_bound_transitions,
        checkpoint.visibility_transitions(),
    )?;
    Ok(CapsuleRepositoryView {
        refs: root.refs().clone(),
        peeled_refs: root.peeled_refs().clone(),
        ref_head_cache,
        root: snapshot,
        browse_indexes: None,
        checkpoint: Some(Arc::new(checkpoint)),
        checkpoint_visibility: None,
        reconciled_visibility: Some(Arc::new(visibility)),
        paged_visibility: None,
        capsules: Vec::new(),
        capsule_controls: SharedList::default(),
        tip_bound_transitions: Arc::new(tip_bound_transitions),
        metadata_layout: Some(router.clone()),
        pending: router.store().pending_objects().cloned(),
        git_heads: None,
        git_packs: OnceLock::new(),
        capsule_runs: SharedList::default(),
        visible_ref_transactions: BTreeMap::new(),
        ref_capsule_counts: BTreeMap::new(),
        ref_frontier_bytes: BTreeMap::new(),
        pending_capsule_count: 0,
        frontier_bytes: 0,
        capsule_run_pointers: SharedList::default(),
        capsule_run_hashes: SharedMap::default(),
        capsule_run_sources: SharedList::default(),
        catalog_sources: Some(SharedList::default()),
        capsule_run_bytes: BTreeMap::new(),
        capsule_run_indexes: SharedList::default(),
        capsule_run_member_oids: Arc::default(),
        frontier_object_admission: Arc::default(),
    })
}

/// Load a layered repository view using only its authenticated checkpoint
/// footer and run controls.
///
/// This path is for ordinary advertised-ref fetches. It deliberately leaves
/// the large visibility body cold; callers that need tags, filters, shallow
/// history, maintenance, or strict fsck must use the complete view path.
pub async fn open_view_from_root_with_layered_control(
    router: &StoreLayout<Store>,
    snapshot: crab_metadata::capsule_protocol::RootSnapshot,
    limits: CapsuleReadLimits,
) -> Result<CapsuleRepositoryView> {
    CapsuleRepositoryCapture::from_root(router.clone(), snapshot)
        .await?
        .layered_control_view(limits)
        .await
}

/// Capture complete visibility and catalog metadata without loading Git pack bodies.
///
/// This orders every visible transaction and verifies its metadata, including
/// before the first checkpoint. Git reads and installation require the origin
/// layout; callers needing embedded pack bytes use the complete view instead.
pub async fn open_view_from_root_with_metadata(
    router: &StoreLayout<Store>,
    snapshot: crab_metadata::capsule_protocol::RootSnapshot,
    limits: CapsuleReadLimits,
) -> Result<CapsuleRepositoryView> {
    CapsuleRepositoryCapture::from_root(router.clone(), snapshot)
        .await?
        .metadata_view(limits)
        .await
}

/// Capture complete reference/visibility metadata while keeping run OID admission cold.
///
/// Paged member counts validate pack coverage. Placement reads use the captured origin;
/// callers requiring exact admission sets use the complete metadata entry point.
pub async fn open_git_view_from_root(
    router: &StoreLayout<Store>,
    snapshot: crab_metadata::capsule_protocol::RootSnapshot,
    limits: CapsuleReadLimits,
) -> Result<CapsuleRepositoryView> {
    CapsuleRepositoryCapture::from_root(router.clone(), snapshot)
        .await?
        .git_view(limits)
        .await
}

#[derive(Clone, Copy)]
enum ControlRead {
    Complete,
    CompleteForGit,
    Repack,
    Git,
    Fetch,
    TipBoundFetch,
}

// Only maintenance retains complete run bodies. Fetches admit Git payloads
// when streamed or installed; cold installation still loads member metadata.
fn inline_control_runs(
    read: ControlRead,
    runs: impl IntoIterator<Item = (u64, usize)>,
) -> Vec<bool> {
    let runs = runs.into_iter().collect::<Vec<_>>();
    let retain = matches!(read, ControlRead::Repack)
        && runs
            .iter()
            .try_fold(0_u64, |total, (size, _)| total.checked_add(*size))
            .is_some_and(|total| total <= REPACK_INLINE_FRONTIER_MAX_BYTES);
    vec![retain; runs.len()]
}

#[cfg(test)]
mod inline_control_tests {
    use super::*;

    #[test]
    fn only_maintenance_retains_complete_frontier_bodies() {
        let budget = REPACK_INLINE_FRONTIER_MAX_BYTES;
        assert_eq!(
            inline_control_runs(ControlRead::Repack, [(budget / 2, 1), (budget / 2, 500)]),
            [true, true],
        );
        for runs in [
            vec![(budget, 1), (1, 500)],
            vec![(u64::MAX, 1), (u64::MAX, 1)],
        ] {
            assert_eq!(
                inline_control_runs(ControlRead::Repack, runs),
                [false, false]
            );
        }
        for read in [
            ControlRead::Complete,
            ControlRead::CompleteForGit,
            ControlRead::Git,
            ControlRead::Fetch,
            ControlRead::TipBoundFetch,
        ] {
            assert_eq!(
                inline_control_runs(read, [(0, 1), (1, 500)]),
                [false, false]
            );
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum CheckpointLoad {
    Complete,
    Control,
}

async fn assemble_view(
    router: &StoreLayout<Store>,
    snapshot: RootSnapshot,
    limits: CapsuleReadLimits,
    visible: VisibleRefHeads,
    checkpoint_load: CheckpointLoad,
) -> Result<CapsuleRepositoryView> {
    if matches!(checkpoint_load, CheckpointLoad::Control)
        && snapshot.record().root().checkpoint().is_some()
    {
        return assemble_layered_control_view(
            router,
            snapshot,
            limits,
            visible,
            ControlRead::Complete,
            None,
        )
        .await;
    }
    let mut refs = snapshot.record().root().refs().clone();
    let mut peeled_refs = snapshot.record().root().peeled_refs().clone();
    let pending_capsule_count = visible.capsule_count;
    let expected_refs = visible.refs;
    let expected_peeled = visible.peeled_refs;
    let visible_ref_transactions = visible.transactions;
    let ref_frontiers = visible.frontiers;
    let pointers = visible.pointers;
    let frontier_bytes = admit_frontier(0, &pointers, limits)?;
    // Each validated ref contains a unique subset of the admitted global
    // frontier, so its sum cannot overflow the already checked byte total.
    let ref_frontier_bytes = ref_frontiers
        .iter()
        .map(|(name, (_, frontier))| {
            (
                name.clone(),
                frontier.iter().map(CapsulePointer::size).sum(),
            )
        })
        .collect();
    let checkpoint = async {
        match snapshot.record().root().checkpoint() {
            Some(pointer) => load_layered_checkpoint(router, pointer, limits)
                .await
                .map(Some),
            None => Ok(None),
        }
    };
    let runs = futures_util::stream::iter(
        pointers
            .iter()
            .cloned()
            .map(|pointer| async move { load_run(router, &pointer).await }),
    )
    .buffered(CAPSULE_FRONTIER_READ_CONCURRENCY)
    .try_collect::<Vec<_>>();
    let (checkpoint, runs) = tokio::try_join!(checkpoint, runs)?;
    let root_transactions = snapshot
        .record()
        .root()
        .capsule_frontier()
        .iter()
        .flat_map(|pointer| pointer.transaction_ids().iter().cloned())
        .collect::<BTreeSet<_>>();
    let runs = runs
        .into_iter()
        .map(|run| (run.hash().to_owned(), run))
        .collect::<BTreeMap<_, _>>();
    let catalog_sources = Some(
        runs.values()
            .map(|run| run.catalog_source(router))
            .collect::<std::result::Result<Vec<_>, _>>()?
            .into_iter()
            .flatten()
            .collect(),
    );
    let mut capsule_run_sources = Vec::new();
    let mut capsule_run_indexes = Vec::new();
    let mut capsule_run_member_oids = BTreeMap::new();
    let mut frontier_object_admission = BTreeMap::new();
    let mut source_hashes = BTreeSet::new();
    for pointer in &pointers {
        if !source_hashes.insert(pointer.hash().to_owned()) {
            continue;
        }
        let run = runs
            .get(pointer.hash())
            .ok_or_else(|| ReadError::internal("loaded capsule run disappeared"))?;
        if run
            .capsules()
            .iter()
            .any(|capsule| !capsule.git_packs().is_empty())
        {
            let source = PackSourceDescriptor::from_capsule_run(run)?;
            for capsule in run.capsules() {
                if let Some(visibility) = capsule.visibility_delta()? {
                    extend_frontier_object_admission(
                        &mut frontier_object_admission,
                        &visibility,
                        &source,
                        run.admission(),
                    )?;
                }
            }
            capsule_run_sources.push(source);
            capsule_run_indexes.push(run.git_index_ranges()?.into());
            if let Some(member_oids) = member_oids_for_capsule_run(run) {
                capsule_run_member_oids.insert(pointer.hash().to_owned(), member_oids);
            }
        }
    }
    let mut required_transactions = BTreeSet::new();
    let mut transaction_predecessors = BTreeMap::<String, BTreeSet<String>>::new();
    let mut ref_capsule_counts = BTreeMap::new();
    for (ref_name, (start, frontier)) in &ref_frontiers {
        let transaction_ids = frontier
            .iter()
            .map(|pointer| {
                runs.get(pointer.hash())
                    .ok_or_else(|| ReadError::internal("loaded capsule run disappeared"))
            })
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .flat_map(|run| run.capsules().iter().map(Capsule::transaction_id))
            .collect::<Vec<_>>();
        let required = transaction_ids.get(*start..).ok_or_else(|| {
            corrupt_path(
                "capsule-protocol ref heads",
                "captured frontier offset exceeds its validated transaction count",
            )
        })?;
        ref_capsule_counts.insert(
            ref_name.clone(),
            u32::try_from(required.len())
                .map_err(|_| ReadError::internal("ref capsule count overflowed"))?,
        );
        required_transactions.extend(
            required
                .iter()
                .map(|transaction_id| (*transaction_id).to_owned()),
        );
        // Expected-old OIDs cannot order A -> B -> A histories. Preserve the
        // authenticated per-ref frontier order so a later A successor waits.
        for pair in required.windows(2) {
            transaction_predecessors
                .entry(pair[1].to_owned())
                .or_default()
                .insert(pair[0].to_owned());
        }
    }
    let mut root_capsules = Vec::new();
    let mut root_capsule_identities = BTreeMap::new();
    for pointer in snapshot.record().root().capsule_frontier() {
        let run = runs
            .get(pointer.hash())
            .ok_or_else(|| ReadError::internal("loaded root capsule run disappeared"))?;
        for capsule in run.capsules() {
            match root_capsule_identities.get(capsule.transaction_id()) {
                Some(existing) if existing != capsule => {
                    return Err(corrupt_path(
                        "capsule-protocol root frontier",
                        "transaction identity names conflicting capsules",
                    ));
                }
                Some(_) => {}
                None => {
                    root_capsule_identities
                        .insert(capsule.transaction_id().to_owned(), capsule.clone());
                    root_capsules.push(capsule.clone());
                }
            }
        }
    }
    let mut journal_capsules = BTreeMap::new();
    for capsule in runs.values().flat_map(|run| run.capsules().iter().cloned()) {
        if root_transactions.contains(capsule.transaction_id()) {
            continue;
        }
        if !required_transactions.contains(capsule.transaction_id()) {
            continue;
        }
        match journal_capsules.get(capsule.transaction_id()) {
            Some(existing) if existing != &capsule => {
                return Err(corrupt_path(
                    "capsule-protocol ref heads",
                    "transaction identity names conflicting capsules",
                ));
            }
            Some(_) => {}
            None => {
                journal_capsules.insert(capsule.transaction_id().to_owned(), capsule);
            }
        }
    }
    let mut visibility_index = visibility_index_for_checkpoint(checkpoint.as_ref())?;
    for capsule in &root_capsules {
        reconcile_capsule_visibility(capsule, &mut visibility_index)?;
    }
    let ordered = order_ref_capsules(
        snapshot.record().root().refs(),
        snapshot.record().root().peeled_refs(),
        &mut visibility_index,
        &transaction_predecessors,
        journal_capsules,
    )?;
    for capsule in &ordered {
        apply_capsule_refs(capsule, &mut refs, &mut peeled_refs)?;
    }
    if refs != expected_refs || peeled_refs != expected_peeled {
        return Err(corrupt_path(
            "capsule-protocol ref heads",
            "materialized capsules do not match visible ref-head state",
        ));
    }
    root_capsules.extend(ordered);
    let tip_bound_transitions = build_tip_bound_transitions(&root_capsules, &[])?;
    Ok(CapsuleRepositoryView {
        ref_head_cache: None,
        root: snapshot,
        browse_indexes: None,
        checkpoint: checkpoint.map(Arc::new),
        checkpoint_visibility: None,
        reconciled_visibility: Some(Arc::new(visibility_index)),
        paged_visibility: None,
        capsules: root_capsules,
        capsule_controls: SharedList::default(),
        tip_bound_transitions: Arc::new(tip_bound_transitions),
        metadata_layout: Some(router.clone()),
        pending: router.store().pending_objects().cloned(),
        git_heads: None,
        git_packs: OnceLock::new(),
        capsule_runs: SharedList::default(),
        refs,
        peeled_refs,
        visible_ref_transactions,
        ref_capsule_counts,
        ref_frontier_bytes,
        pending_capsule_count,
        frontier_bytes,
        capsule_run_hashes: run_hashes(&pointers)?,
        capsule_run_pointers: pointers.into_iter().collect(),
        capsule_run_sources: capsule_run_sources.into_iter().collect(),
        catalog_sources,
        capsule_run_bytes: BTreeMap::new(),
        capsule_run_indexes: capsule_run_indexes.into_iter().collect(),
        capsule_run_member_oids: Arc::new(capsule_run_member_oids),
        frontier_object_admission: Arc::new(frontier_object_admission),
    })
}

async fn assemble_layered_control_view(
    router: &StoreLayout<Store>,
    snapshot: RootSnapshot,
    limits: CapsuleReadLimits,
    visible: VisibleRefHeads,
    read: ControlRead,
    previous: Option<&CapsuleRepositoryView>,
) -> Result<CapsuleRepositoryView> {
    let started = std::time::Instant::now();
    let footer_only = matches!(read, ControlRead::Fetch | ControlRead::TipBoundFetch);
    let pending_capsule_count = visible.capsule_count;
    let expected_refs = visible.refs;
    let expected_peeled = visible.peeled_refs;
    let visible_ref_transactions = visible.transactions;
    let ref_frontiers = visible.frontiers;
    let pointers = visible.pointers;
    let frontier_bytes = admit_frontier(0, &pointers, limits)?;
    // Each validated ref contains a unique subset of the admitted global
    // frontier, so its sum cannot overflow the already checked byte total.
    let ref_frontier_bytes = ref_frontiers
        .iter()
        .map(|(name, (_, frontier))| {
            (
                name.clone(),
                frontier.iter().map(CapsulePointer::size).sum(),
            )
        })
        .collect();
    // Pointers authenticate what they name. Keep what an earlier Git view of
    // this repository already read and checked under an equal pointer.
    let checkpointed = previous.filter(|view| {
        view.root.record().root().checkpoint() == snapshot.record().root().checkpoint()
    });
    let mut checkpoint = match (snapshot.record().root().checkpoint(), checkpointed) {
        (Some(_), Some(view)) => view.checkpoint.clone(),
        (Some(pointer), None) => {
            let checkpoint = if !matches!(
                read,
                ControlRead::Complete | ControlRead::CompleteForGit | ControlRead::Repack
            ) {
                load_layered_checkpoint_control(router, pointer, limits).await?
            } else {
                load_layered_checkpoint(router, pointer, limits).await?
            };
            Some(Arc::new(checkpoint))
        }
        (None, _) => None,
    };
    tracing::debug!(
        footer_only,
        frontier_runs = pointers.len(),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "layered control checkpoint opened"
    );
    let inline = inline_control_runs(
        read,
        pointers
            .iter()
            .map(|pointer| (pointer.size(), pointer.transaction_ids().len())),
    );
    // Reuse small leaf suffixes already read for counts. Bound decoded
    // placement independently so it cannot displace visibility read-ahead.
    let headroom = limits.max_frontier_bytes - frontier_bytes;
    let mut remaining = headroom.min(8 << 20);
    let mut placement_bytes = (headroom - remaining).min(4 << 20);
    let known = previous
        .iter()
        .flat_map(|view| view.capsule_runs.iter())
        .map(|run| (run.pointer.hash(), run))
        .collect::<HashMap<_, _>>();
    let mut runs = pointers
        .iter()
        .filter_map(|pointer| known.get(pointer.hash()).zip(Some(pointer)))
        .filter(|(run, pointer)| run.pointer == **pointer)
        .map(|(run, pointer)| (pointer.hash().to_owned(), Arc::clone(run)))
        .collect::<BTreeMap<_, _>>();
    let kept_runs = runs.len();
    let missing = pointers
        .iter()
        .cloned()
        .zip(inline)
        .filter(|(pointer, _)| !runs.contains_key(pointer.hash()))
        .collect::<Vec<_>>();
    let loaded = futures_util::stream::iter(missing.into_iter().map(|(pointer, inline)| {
        let placement = matches!(read, ControlRead::TipBoundFetch)
            && expected_refs.len() == 1
            && pointer.level() == 0
            && pointer.control_size() <= placement_bytes.min(16 << 10);
        if placement {
            placement_bytes -= pointer.control_size();
        }
        async move {
            if matches!(read, ControlRead::Git) {
                Ok::<_, ReadError>((OpenedRun::load_for_git(router, pointer).await?, None))
            } else if inline {
                let run = load_run(router, &pointer).await?;
                let (control, capsules) = run.verified_controls()?;
                let bytes = run.bytes().clone();
                Ok((OpenedRun::new(pointer, control, capsules)?, Some(bytes)))
            } else {
                let (control, capsules) = if placement {
                    crab_metadata::capsule_protocol::load_capsule_run_fetch_control(
                        router, &pointer,
                    )
                    .await
                    .map_err(metadata_control_error)?
                } else if matches!(read, ControlRead::TipBoundFetch) {
                    crab_metadata::capsule_protocol::load_capsule_run_git_control(router, &pointer)
                        .await
                        .map_err(metadata_control_error)?
                } else {
                    load_run_control(router, &pointer).await?
                };
                Ok((OpenedRun::new(pointer, control, capsules)?, None))
            }
        }
    }))
    .buffered(CAPSULE_FRONTIER_READ_CONCURRENCY)
    .try_collect::<Vec<_>>()
    .await?;
    let mut capsule_run_bytes = BTreeMap::new();
    // A single advertised branch selects its own transitions. Multiple refs
    // keep exact reads so a fetch never preloads other branches' object sets.
    for (mut run, bytes) in loaded {
        if matches!(read, ControlRead::TipBoundFetch)
            && expected_refs.len() == 1
            && let [capsule] = run.capsules.as_mut_slice()
            && let [edit] = capsule.transaction().edits()
            && expected_refs.contains_key(edit.ref_name())
        {
            capsule.coalesce_transition(&mut remaining);
        }
        let hash = run.control.hash().to_owned();
        if let Some(bytes) = bytes {
            capsule_run_bytes.insert(hash.clone(), bytes);
        }
        runs.insert(hash, Arc::new(run));
    }
    tracing::debug!(
        footer_only,
        frontier_runs = runs.len(),
        kept_runs,
        elapsed_ms = started.elapsed().as_millis() as u64,
        "layered control frontier opened"
    );
    let catalog_sources = if footer_only {
        None
    } else {
        Some(
            runs.values()
                .map(|run| run.control.catalog_source(router))
                .collect::<std::result::Result<Vec<_>, _>>()?
                .into_iter()
                .flatten()
                .collect(),
        )
    };
    let all_capsule_controls = runs
        .values()
        .flat_map(|run| run.capsules.iter().cloned())
        .collect::<Vec<_>>();
    let mut tip_bound_transitions =
        checkpointed.map_or_else(Arc::default, |view| Arc::clone(&view.tip_bound_transitions));
    if checkpointed.is_none()
        && let Some(checkpoint) = checkpoint.as_ref()
    {
        append_checkpoint_tip_bound_transitions(
            Arc::make_mut(&mut tip_bound_transitions),
            checkpoint.visibility_transitions(),
        )?;
    }
    if footer_only {
        // Reuse canonical scalar binding checks without expanding object sets.
        // Each future owns its control to preserve Send for spawned consumers.
        if matches!(read, ControlRead::TipBoundFetch) {
            futures_util::stream::iter(all_capsule_controls.into_iter().map(
                |control| async move {
                    control
                        .paged_visibility_headers(router.store())
                        .await
                        .map(|_| ())
                        .map_err(metadata_control_error)
                },
            ))
            .buffered(CAPSULE_FRONTIER_READ_CONCURRENCY)
            .try_collect::<Vec<_>>()
            .await?;
        } else {
            for control in &all_capsule_controls {
                if let Some(delta) = control.visibility_delta()? {
                    for (name, edit) in delta.edits() {
                        tip_bound_transition_endpoints(control.transaction(), name, edit)?;
                    }
                }
            }
        }
    } else if matches!(read, ControlRead::Complete | ControlRead::CompleteForGit) {
        for (ref_name, transitions) in build_tip_bound_transitions(&[], &all_capsule_controls)? {
            Arc::make_mut(&mut tip_bound_transitions)
                .entry(ref_name)
                .or_default()
                .extend(transitions);
        }
    }
    let mut capsule_run_sources = Vec::new();
    let mut capsule_run_indexes = Vec::new();
    let mut capsule_run_member_oids = BTreeMap::new();
    let mut frontier_object_admission = BTreeMap::new();
    let mut opened = Vec::with_capacity(runs.len());
    let mut opened_hashes = HashSet::with_capacity(runs.len());
    for pointer in &pointers {
        if opened_hashes.insert(pointer.hash()) {
            let run = runs
                .get(pointer.hash())
                .ok_or_else(|| ReadError::internal("loaded capsule run control disappeared"))?;
            opened.push(Arc::clone(run));
        }
    }
    for opened in &opened {
        let run = &opened.control;
        if let Some((source, indexes)) = &opened.source {
            capsule_run_indexes.push(Arc::clone(indexes));
            if let Some(admission) = run.admission() {
                let member_oids = objects_by_member(admission, run.git_packs().len())?;
                capsule_run_member_oids.insert(opened.pointer.hash().to_owned(), member_oids);
            }
            for capsule in &opened.capsules {
                if !matches!(read, ControlRead::Git | ControlRead::TipBoundFetch)
                    && let Some(visibility) = capsule.visibility_delta()?
                {
                    extend_frontier_object_admission(
                        &mut frontier_object_admission,
                        visibility,
                        source,
                        run.admission(),
                    )?;
                }
            }
            capsule_run_sources.push(source.clone());
        }
    }
    tracing::debug!(
        footer_only,
        frontier_objects = frontier_object_admission.len(),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "layered control object admission assembled"
    );
    let run_controls = runs
        .iter()
        .map(|(hash, run)| (hash.as_str(), run.capsules.as_slice()))
        .collect();
    let selected =
        select_ref_control_frontiers(snapshot.record().root(), &ref_frontiers, &run_controls)
            .map_err(metadata_control_error)?;
    let ref_capsule_counts = selected.counts;
    if footer_only {
        return Ok(CapsuleRepositoryView {
            ref_head_cache: None,
            root: snapshot,
            browse_indexes: None,
            checkpoint,
            checkpoint_visibility: None,
            reconciled_visibility: None,
            paged_visibility: None,
            capsules: Vec::new(),
            capsule_controls: SharedList::default(),
            tip_bound_transitions,
            metadata_layout: matches!(read, ControlRead::TipBoundFetch).then(|| router.clone()),
            pending: router.store().pending_objects().cloned(),
            git_heads: None,
            git_packs: OnceLock::new(),
            capsule_runs: opened.into_iter().collect(),
            refs: expected_refs,
            peeled_refs: expected_peeled,
            visible_ref_transactions,
            ref_capsule_counts,
            ref_frontier_bytes,
            pending_capsule_count,
            frontier_bytes,
            capsule_run_hashes: run_hashes(&pointers)?,
            capsule_run_pointers: pointers.into_iter().collect(),
            capsule_run_sources: capsule_run_sources.into_iter().collect(),
            catalog_sources,
            capsule_run_bytes,
            capsule_run_indexes: capsule_run_indexes.into_iter().collect(),
            capsule_run_member_oids: Arc::new(capsule_run_member_oids),
            frontier_object_admission: Arc::new(frontier_object_admission),
        });
    }
    let mut journal =
        select_ref_journal_controls(snapshot.record().root(), &selected.required, &run_controls)
            .map_err(metadata_control_error)?;
    let checkpoint_visibility = match checkpointed {
        Some(view) => view.checkpoint_visibility.clone(),
        None if matches!(read, ControlRead::Git) => checkpoint
            .as_ref()
            .map(|checkpoint| checkpoint.visibility_reader(router, limits.max_capsule_bytes))
            .transpose()?
            .flatten()
            .map(Arc::new),
        None => None,
    };
    let continued = previous.and_then(|view| {
        // Every kept transaction must still come from the run that supplied its
        // evidence, so a view that lost one starts again from the root.
        let same = view.root.record().digest() == snapshot.record().digest()
            && kept_runs == view.capsule_runs.len();
        let applied = view
            .capsule_controls()
            .get(selected.root_controls.len()..)?;
        let closures = view.paged_visibility.as_ref()?;
        (same && continues_journal(applied, &journal, &selected.predecessors))
            .then_some((view, closures))
    });
    let (mut refs, mut peeled_refs, mut visibility, mut controls) = if let Some((view, closures)) =
        continued
    {
        for control in view.capsule_controls.iter() {
            journal.remove(control.transaction_id());
        }
        let closures = closures.for_store(router.store().clone());
        (
            view.refs.clone(),
            view.peeled_refs.clone(),
            VisibilityReconciliation::Paged(Arc::new(closures)),
            view.capsule_controls.clone(),
        )
    } else {
        let mut visibility = if matches!(read, ControlRead::Git) {
            // The checkpoint's closures precede the root's own controls.
            let tips = refs_before(
                snapshot.record().root().refs(),
                selected
                    .root_controls
                    .iter()
                    .map(CapsuleControl::transaction),
            );
            let store = router.store().clone();
            let initial = match &checkpoint_visibility {
                Some(reader) => {
                    let captured =
                        CapturedVisibility::from_checkpoint(store, reader.clone(), &tips).await;
                    if snapshot.record().root().linked_refs() {
                        captured
                    } else {
                        captured.map(CapturedVisibility::without_history)
                    }
                }
                None => {
                    CapturedVisibility::new(store, visibility_index_for_checkpoint(None)?, &tips)
                }
            };
            VisibilityReconciliation::Paged(Arc::new(initial.map_err(metadata_control_error)?))
        } else {
            let index = if matches!(read, ControlRead::CompleteForGit) {
                match checkpoint.as_mut() {
                    Some(checkpoint) => Arc::make_mut(checkpoint)
                        .take_visibility_index(0, &"0".repeat(64), &"0".repeat(64))?
                        .unwrap_or(visibility_index_for_checkpoint(None)?),
                    None => visibility_index_for_checkpoint(None)?,
                }
            } else {
                // Maintenance readers reuse the complete ordinal admission proof later.
                visibility_index_for_checkpoint(checkpoint.as_deref())?
            };
            VisibilityReconciliation::Complete(index)
        };
        tracing::debug!(
            elapsed_ms = started.elapsed().as_millis() as u64,
            "layered control base visibility opened"
        );
        for control in &selected.root_controls {
            visibility
                .apply(control)
                .await
                .map_err(metadata_control_error)?;
        }
        let root = snapshot.record().root();
        (
            root.refs().clone(),
            root.peeled_refs().clone(),
            visibility,
            selected.root_controls.into_iter().collect(),
        )
    };
    controls.extend(
        order_ref_controls(
            &mut refs,
            &mut peeled_refs,
            &mut visibility,
            &selected.predecessors,
            journal,
        )
        .await
        .map_err(metadata_control_error)?,
    );
    tracing::debug!(
        elapsed_ms = started.elapsed().as_millis() as u64,
        "layered control ref visibility reconciled"
    );
    if refs != expected_refs || peeled_refs != expected_peeled {
        return Err(corrupt_path(
            "capsule-protocol ref heads",
            "materialized capsules do not match visible ref-head state",
        ));
    }
    let (reconciled_visibility, paged_visibility) = match visibility {
        VisibilityReconciliation::Complete(index) => (Some(Arc::new(index)), None),
        VisibilityReconciliation::Paged(closures) => (None, Some(closures)),
    };
    Ok(CapsuleRepositoryView {
        ref_head_cache: None,
        root: snapshot,
        browse_indexes: None,
        checkpoint,
        checkpoint_visibility,
        reconciled_visibility,
        paged_visibility,
        capsules: Vec::new(),
        capsule_controls: controls,
        tip_bound_transitions,
        metadata_layout: Some(router.clone()),
        pending: router.store().pending_objects().cloned(),
        git_heads: None,
        git_packs: OnceLock::new(),
        // A view with every transition must not supply them a second time.
        capsule_runs: if matches!(read, ControlRead::Git) {
            opened.into_iter().collect()
        } else {
            SharedList::default()
        },
        refs,
        peeled_refs,
        visible_ref_transactions,
        ref_capsule_counts,
        ref_frontier_bytes,
        pending_capsule_count,
        frontier_bytes,
        capsule_run_hashes: run_hashes(&pointers)?,
        capsule_run_pointers: pointers.into_iter().collect(),
        capsule_run_sources: capsule_run_sources.into_iter().collect(),
        catalog_sources,
        capsule_run_bytes,
        capsule_run_indexes: capsule_run_indexes.into_iter().collect(),
        capsule_run_member_oids: Arc::new(capsule_run_member_oids),
        frontier_object_admission: Arc::new(frontier_object_admission),
    })
}

/// Whether the journal order of an earlier view starts a valid order of `journal`.
fn continues_journal(
    applied: &[CapsuleControl],
    journal: &BTreeMap<String, CapsuleControl>,
    predecessors: &BTreeMap<String, BTreeSet<String>>,
) -> bool {
    let applied = applied
        .iter()
        .map(CapsuleControl::transaction_id)
        .collect::<BTreeSet<_>>();
    applied.iter().all(|id| {
        journal.contains_key(*id)
            && predecessors
                .get(*id)
                .into_iter()
                .flatten()
                .all(|before| applied.contains(before.as_str()) || !journal.contains_key(before))
    })
}

fn member_oids_for_capsule_run(run: &CapsuleRun) -> Option<Vec<Vec<[u8; 20]>>> {
    let mut members = Vec::new();
    for capsule in run.capsules() {
        for descriptor in capsule.git_packs() {
            let index = capsule.section_bytes(descriptor.index_section()).ok()?;
            let (object_ids, pack_checksum) =
                crab_git::pack_locator::sorted_object_ids_from_index_bytes(&index).ok()?;
            if object_ids.len() as u64 != descriptor.object_count()
                || pack_checksum.to_string() != descriptor.git_checksum()
            {
                return None;
            }
            members.push(
                object_ids
                    .into_iter()
                    .map(|object_id| object_id.as_bytes().try_into().ok())
                    .collect::<Option<Vec<_>>>()?,
            );
        }
    }
    Some(members)
}

fn extend_frontier_object_admission(
    admission: &mut BTreeMap<[u8; 20], BTreeSet<String>>,
    visibility: &crab_metadata::capsule_protocol::CapsuleVisibilityDelta,
    source: &PackSourceDescriptor,
    run_admission: Option<&crab_metadata::capsule_protocol::CapsuleRunAdmission>,
) -> Result<()> {
    let all_pack_ids = source
        .members()
        .iter()
        .map(|member| member.pack().blake3().to_owned())
        .collect::<Vec<_>>();
    let mut all_pack_ids = all_pack_ids;
    all_pack_ids.sort_unstable();
    all_pack_ids.dedup();
    if all_pack_ids.is_empty() {
        return Ok(());
    }
    let Some(first) = visibility.edits().values().next() else {
        return Ok(());
    };
    // Repeated histories share exact membership chunks. Join those bits once
    // before resolving source/member bindings, instead of redoing each OID for
    // every ref. Dictionary retention by itself never grants membership.
    let union;
    let added = if visibility.edits().len() == 1 {
        &first.added
    } else {
        union = crab_metadata::git_visibility::GitVisibilityObjects::union(
            visibility.edits().values().map(|edit| &edit.added),
        )?;
        &union
    };
    for oid in added {
        let Ok(oid) = gix_hash::ObjectId::from_hex(oid.as_bytes()) else {
            continue;
        };
        let Ok(oid) = oid.as_bytes().try_into() else {
            continue;
        };
        let entry = admission.entry(oid).or_default();
        // Replacement closures include inherited objects outside this run.
        // Preserve their visibility keys, but an exact admission miss must
        // not multiply unrelated physical candidates across every ref.
        if let Some(run_admission) = run_admission {
            entry.extend(
                run_admission
                    .object_members(&oid)
                    .into_iter()
                    .flatten()
                    .filter_map(|member| source.members().get(*member as usize))
                    .map(|member| member.pack().blake3().to_owned()),
            );
        } else {
            entry.extend(all_pack_ids.iter().cloned());
        }
    }
    Ok(())
}

fn state_digest(root: &RootRecord, transactions: &BTreeMap<String, String>) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"crab capsule repository view v2\0");
    hasher.update(root.digest().as_bytes());
    for (ref_name, transaction_id) in transactions {
        hasher.update(ref_name.as_bytes());
        hasher.update(&[0]);
        hasher.update(transaction_id.as_bytes());
    }
    hasher.finalize().to_hex().to_string()
}

async fn capture_selected_ref_heads(
    router: &StoreLayout<Store>,
    root: &crab_metadata::capsule_protocol::RepositoryRoot,
    ref_names: &BTreeSet<String>,
) -> Result<(
    Vec<crab_metadata::capsule_protocol::CapsuleRefHead>,
    BTreeSet<String>,
)> {
    for _ in 0..8 {
        let before = load_selected_ref_heads(router, ref_names).await?;
        let heads = before
            .iter()
            .filter_map(|entry| entry.as_ref().map(|(head, _, _)| head.clone()))
            .filter(|head| head.ref_epoch() == root.ref_epoch())
            .collect::<Vec<_>>();
        let active = resolve_referenced_activations(router, &heads).await?;
        let after = load_selected_ref_heads(router, ref_names).await?;
        if before != after {
            continue;
        }
        for head in &heads {
            let visible = head.visible(&active);
            let base_oid = root.refs().get(head.ref_name()).map(String::as_str);
            if visible.transaction_id().is_none() && visible.oid() != base_oid {
                return Err(corrupt_path(
                    "capsule-protocol ref heads",
                    "capsule ref head without a transaction differs from the compacted root",
                ));
            }
        }
        return Ok((heads, active));
    }
    Err(ReadError::internal(
        "selected capsule ref heads changed during every bounded capture attempt",
    ))
}

type SelectedHead = (
    crab_metadata::capsule_protocol::CapsuleRefHead,
    crab_storage::ETag,
    Bytes,
);

async fn load_selected_ref_heads(
    router: &StoreLayout<Store>,
    ref_names: &BTreeSet<String>,
) -> Result<Vec<Option<SelectedHead>>> {
    // Each I/O future owns its name so selected-ref reads remain Send when
    // composed into multithreaded callers; buffering still bounds retained names.
    futures_util::stream::iter(ref_names.iter().cloned().map(|ref_name| async move {
        let path = router.capsule_ref_head_path(
            &crab_metadata::capsule_protocol::capsule_ref_name_key(&ref_name),
        );
        let (body, etag) = match router.store().get_with_etag(&path).await {
            Ok(value) => value,
            Err(crab_storage::StorageError::NotFound { .. }) => return Ok(None),
            Err(error) => return Err(ReadError::from(error)),
        };
        let head = crab_metadata::capsule_protocol::CapsuleRefHead::decode(&body)?;
        if head.ref_name() != ref_name {
            return Err(corrupt(
                &path,
                "capsule ref-head key does not match its ref name",
            ));
        }
        Ok(Some((head, etag, body)))
    }))
    .buffered(32)
    .try_collect()
    .await
}

fn order_ref_capsules(
    base_refs: &BTreeMap<String, String>,
    base_peeled: &BTreeMap<String, String>,
    visibility: &mut crab_metadata::git_visibility::GitVisibilityIndex,
    predecessors: &BTreeMap<String, BTreeSet<String>>,
    mut pending: BTreeMap<String, Capsule>,
) -> Result<Vec<Capsule>> {
    let mut refs = base_refs.clone();
    let mut peeled = base_peeled.clone();
    let mut borrowed = BTreeSet::new();
    for capsule in pending.values() {
        let delta = capsule.visibility_delta()?;
        borrowed.extend(borrowed_tips(delta.as_ref())?);
    }
    visibility.keep_bases(borrowed, &refs)?;
    let tracked = pending
        .values()
        .map(|capsule| capsule.transaction_id().to_owned())
        .collect::<BTreeSet<_>>();
    let mut applied = BTreeSet::new();
    let mut ordered = Vec::with_capacity(pending.len());
    while !pending.is_empty() {
        let ready = pending
            .iter()
            .find_map(|(id, capsule)| {
                if predecessors
                    .get(capsule.transaction_id())
                    .is_some_and(|required| {
                        required.iter().any(|transaction_id| {
                            tracked.contains(transaction_id) && !applied.contains(transaction_id)
                        })
                    })
                {
                    return None;
                }
                match capsule_is_ready(capsule, &refs, visibility) {
                    Ok(true) => Some(Ok(id.clone())),
                    Ok(false) => None,
                    Err(error) => Some(Err(error)),
                }
            })
            .transpose()?;
        let Some(ready) = ready else {
            return Err(corrupt_path(
                "capsule-protocol ref heads",
                "capsule ref history is cyclic or does not extend the compacted root",
            ));
        };
        let capsule = pending
            .remove(&ready)
            .ok_or_else(|| ReadError::internal("ready capsule disappeared"))?;
        apply_capsule_refs(&capsule, &mut refs, &mut peeled)?;
        reconcile_capsule_visibility(&capsule, visibility)?;
        applied.insert(capsule.transaction_id().to_owned());
        ordered.push(capsule);
    }
    visibility.drop_bases();
    Ok(ordered)
}

fn capsule_is_ready(
    capsule: &Capsule,
    refs: &BTreeMap<String, String>,
    visibility_index: &crab_metadata::git_visibility::GitVisibilityIndex,
) -> Result<bool> {
    let transaction = capsule.transaction()?;
    let delta = capsule.visibility_delta()?;
    visibility_is_ready(&transaction, delta.as_ref(), refs, visibility_index)
        .map_err(metadata_control_error)
}

fn apply_capsule_control_visibility_index(
    capsule: &CapsuleControl,
    index: &mut crab_metadata::git_visibility::GitVisibilityIndex,
) -> Result<()> {
    apply_transaction_visibility_index(capsule.transaction(), capsule.visibility_delta()?, index)
        .map_err(metadata_control_error)
}

fn apply_capsule_visibility_index(
    capsule: &Capsule,
    index: &mut crab_metadata::git_visibility::GitVisibilityIndex,
) -> Result<()> {
    let transaction = capsule.transaction()?;
    let delta = capsule.visibility_delta()?;
    apply_transaction_visibility_index(&transaction, delta.as_ref(), index)
        .map_err(metadata_control_error)
}

fn reconcile_capsule_visibility(
    capsule: &Capsule,
    index: &mut crab_metadata::git_visibility::GitVisibilityIndex,
) -> Result<()> {
    let transaction = capsule.transaction()?;
    let delta = capsule.visibility_delta()?;
    if delta.is_some() {
        return apply_transaction_visibility_index(&transaction, delta.as_ref(), index)
            .map_err(metadata_control_error);
    }
    // Reconciliation permits metadata-only live edits; deep inspection still
    // requires their evidence. Deletions revoke closures without an OID payload,
    // or a later borrower could inherit a deleted ref.
    for edit in transaction.edits() {
        if edit.new_oid().is_none() {
            index.remove_ref(edit.ref_name());
        }
    }
    Ok(())
}

fn apply_capsule_refs(
    capsule: &Capsule,
    refs: &mut BTreeMap<String, String>,
    peeled_refs: &mut BTreeMap<String, String>,
) -> Result<()> {
    for edit in capsule.transaction()?.edits() {
        if refs.get(edit.ref_name()).map(String::as_str) != edit.expected_old() {
            return Err(corrupt_path(
                "capsule-protocol ref heads",
                "capsule expected-old ref does not match its parent state",
            ));
        }
        match edit.new_oid() {
            Some(oid) => {
                refs.insert(edit.ref_name().to_owned(), oid.to_owned());
                match edit.peeled_oid() {
                    Some(peeled) => {
                        peeled_refs.insert(edit.ref_name().to_owned(), peeled.to_owned());
                    }
                    None => {
                        peeled_refs.remove(edit.ref_name());
                    }
                }
            }
            None => {
                refs.remove(edit.ref_name());
                peeled_refs.remove(edit.ref_name());
            }
        }
    }
    Ok(())
}

async fn load_layered_checkpoint(
    router: &StoreLayout<Store>,
    pointer: &CheckpointPointer,
    limits: CapsuleReadLimits,
) -> Result<LayeredCheckpoint> {
    if pointer.size() > limits.max_capsule_bytes {
        return Err(ReadError::CapsuleReadLimit {
            resource: "layered checkpoint bytes",
            maximum: limits.max_capsule_bytes,
        });
    }
    crab_metadata::capsule_protocol::load_layered_checkpoint(
        router,
        pointer,
        limits.max_capsule_bytes,
    )
    .await
    .map_err(|error| match error {
        crab_metadata::error::MetadataError::CheckpointSize { maximum, .. } => {
            ReadError::CapsuleReadLimit {
                resource: "layered checkpoint bytes",
                maximum,
            }
        }
        error => error.into(),
    })
}

async fn load_layered_checkpoint_control(
    router: &StoreLayout<Store>,
    pointer: &CheckpointPointer,
    limits: CapsuleReadLimits,
) -> Result<LayeredCheckpoint> {
    if pointer.control_size() > limits.max_capsule_bytes {
        return Err(ReadError::CapsuleReadLimit {
            resource: "layered checkpoint control bytes",
            maximum: limits.max_capsule_bytes,
        });
    }
    crab_metadata::capsule_protocol::load_layered_checkpoint_control(router, pointer)
        .await
        .map_err(|error| {
            corrupt_path(
                "capsule-protocol layered checkpoint control",
                error.to_string(),
            )
        })
}

/// Add the size of these runs to that of the runs admitted before them.
fn admit_frontier(
    mut total: u64,
    pointers: &[CapsulePointer],
    limits: CapsuleReadLimits,
) -> Result<u64> {
    for pointer in pointers {
        if pointer.size() > limits.max_capsule_bytes {
            return Err(ReadError::CapsuleReadLimit {
                resource: "individual capsule bytes",
                maximum: limits.max_capsule_bytes,
            });
        }
        total = total
            .checked_add(pointer.size())
            .ok_or(ReadError::CapsuleReadLimit {
                resource: "frontier bytes",
                maximum: limits.max_frontier_bytes,
            })?;
        if total > limits.max_frontier_bytes {
            return Err(ReadError::CapsuleReadLimit {
                resource: "frontier bytes",
                maximum: limits.max_frontier_bytes,
            });
        }
    }
    Ok(total)
}

// Read consumers classify corrupt captured state separately from metadata I/O.
// Keep that boundary when shared metadata code detects the same invalid control.
fn metadata_control_error(error: crab_metadata::error::MetadataError) -> ReadError {
    match error {
        crab_metadata::error::MetadataError::CorruptObject { path, reason } => {
            ReadError::CorruptObject { path, reason }
        }
        crab_metadata::error::MetadataError::Internal(reason) => ReadError::internal(reason),
        error => error.into(),
    }
}

async fn load_run(router: &StoreLayout<Store>, pointer: &CapsulePointer) -> Result<CapsuleRun> {
    crab_metadata::capsule_protocol::load_capsule_run(router, pointer)
        .await
        .map_err(metadata_control_error)
}

async fn load_run_control(
    router: &StoreLayout<Store>,
    pointer: &CapsulePointer,
) -> Result<(CapsuleRunControl, Vec<CapsuleControl>)> {
    crab_metadata::capsule_protocol::load_capsule_run_control(router, pointer)
        .await
        .map_err(metadata_control_error)
}

fn corrupt(path: &object_store::path::Path, reason: impl Into<String>) -> ReadError {
    ReadError::CorruptObject {
        path: path.to_string(),
        reason: reason.into(),
    }
}

fn corrupt_path(path: impl Into<String>, reason: impl Into<String>) -> ReadError {
    ReadError::CorruptObject {
        path: path.into(),
        reason: reason.into(),
    }
}

#[cfg(all(test, feature = "hydration"))]
#[expect(clippy::unwrap_used, reason = "test assertions")]
mod tests;
