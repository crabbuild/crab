//! Repository-local v2 reachability and physical reclamation.

use std::{
    collections::{BTreeMap, HashSet},
    time::{Duration, SystemTime},
};

use crab_coordination::{
    CoordinationError, GcFenceLease,
    read_retention::{RetainedReadRoot, load_read_retention_root, retained_read_root},
};
use crab_metadata::{
    capsule_protocol::{CapsulePointer, RepositoryRoot},
    error::MetadataError,
    manifests::Manifest,
};
use crab_storage::{StorageError, Store, StoreLayout};
use object_store::{ObjectMeta, path::Path};
use tokio_util::sync::CancellationToken;

type Result<T> = std::result::Result<T, Error>;

/// Minimum age for collecting repository-local immutable objects.
pub const MINIMUM_GRACE: Duration = Duration::from_secs(3600);

/// Failure to authenticate or reclaim repository-local objects.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("repository garbage collection cancelled")]
    Cancelled,
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error(transparent)]
    Metadata(#[from] MetadataError),
    #[error(transparent)]
    Coordination(#[from] CoordinationError),
    #[error("invalid repository GC metadata at {path}: {reason}")]
    Corrupt { path: String, reason: String },
    #[error("provider returned no stable ETag or version for {path}")]
    MissingIdentity { path: String },
}

fn check_cancelled(cancel: &CancellationToken) -> Result<()> {
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    Ok(())
}

/// The native view and caller-owned protections used by one repository GC scan.
pub struct Snapshot<'a> {
    pub root: &'a RepositoryRoot,
    pub capsule_runs: &'a [CapsulePointer],
    pub manifest: &'a Manifest,
    pub protected_keys: &'a HashSet<String>,
    pub snapshot_at: SystemTime,
    pub grace_period: Duration,
    pub reader_retirement_time: Option<i64>,
    /// Objects proposed by a caller with an independent reachability source.
    /// Any live reader claim protects all of these objects.
    pub additional_objects: Vec<ObjectMeta>,
}

/// Unique physical Git source bytes classified at the captured snapshot.
#[derive(Clone, Copy, Debug, Default)]
pub struct SourceBytes {
    pub active: u64,
    pub retained_history: u64,
    pub grace_period: u64,
    pub collectible: u64,
}

/// Object and byte counts for a proposed or executed sweep.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub repository_objects: u64,
    pub derived_objects: u64,
    pub additional_objects: u64,
    pub bytes: u64,
}

#[derive(Clone, Copy)]
enum Kind {
    Repository,
    Derived,
    Additional,
}

impl Counts {
    fn record(&mut self, object: &ObjectMeta, kind: Kind) {
        let count = match kind {
            Kind::Repository => &mut self.repository_objects,
            Kind::Derived => &mut self.derived_objects,
            Kind::Additional => &mut self.additional_objects,
        };
        *count = count.saturating_add(1);
        self.bytes = self.bytes.saturating_add(object.size);
    }
}

/// Reachability result tied to the origin and cutoff used to enumerate it.
pub struct Plan {
    store: Store,
    cutoff: SystemTime,
    candidates: Vec<(ObjectMeta, Kind)>,
    live_readers: bool,
    pub source_bytes: SourceBytes,
    pub list_requests: u64,
}

impl Plan {
    /// Whether a reader can still pin objects outside the current view.
    pub fn has_live_readers(&self) -> bool {
        self.live_readers
    }

    /// Bytes from caller-supplied objects still eligible after reader, root
    /// and grace checks. Delete-time revalidation can reduce this estimate.
    pub fn additional_bytes(&self) -> u64 {
        self.candidates
            .iter()
            .filter_map(|(object, kind)| matches!(kind, Kind::Additional).then_some(object.size))
            .fold(0, u64::saturating_add)
    }

    /// Enumerate candidate paths before reclamation consumes the plan.
    ///
    /// Only a successful reclaim matching the entire preview confirms removal.
    pub fn candidate_paths(&self) -> impl Iterator<Item = &Path> {
        self.candidates.iter().map(|(object, _)| &object.location)
    }

    /// Counts candidates eligible at enumeration, before provider revalidation.
    pub fn preview(&self) -> Counts {
        let mut counts = Counts::default();
        for (object, kind) in &self.candidates {
            counts.record(object, *kind);
        }
        counts
    }

    /// Delete candidates that still match their enumerated identities.
    ///
    /// Caller must hold the same exclusive repository admission and native
    /// root fence from the scan through completion, including on cancellation.
    /// Scoped hint pages also require exclusive admission to their global domain.
    pub async fn reclaim(self, concurrency: usize, cancel: &CancellationToken) -> Result<Counts> {
        self.reclaim_batches(concurrency, cancel, None).await
    }

    /// Delete revalidated candidates while proving that a restartable sweep
    /// still owns admission before it dispatches each batch.
    pub async fn reclaim_under(
        self,
        concurrency: usize,
        cancel: &CancellationToken,
        admission: &GcFenceLease,
    ) -> Result<Counts> {
        self.reclaim_batches(concurrency, cancel, Some(admission))
            .await
    }

    async fn reclaim_batches(
        self,
        concurrency: usize,
        cancel: &CancellationToken,
        admission: Option<&GcFenceLease>,
    ) -> Result<Counts> {
        let mut counts = Counts::default();
        let mut first_error = None;
        for chunk in self.candidates.chunks(concurrency.max(1)) {
            if let Some(admission) = admission {
                admission.read_retention_time().await?;
            }
            if cancel.is_cancelled() {
                break;
            }
            let results = futures_util::future::join_all(chunk.iter().map(|(object, _)| {
                revalidate_and_delete(
                    &self.store,
                    &object.location,
                    object.size,
                    object.e_tag.as_deref(),
                    object.version.as_deref(),
                    Some(self.cutoff),
                )
            }))
            .await;
            // Keep admission until every dispatched provider request drains.
            for ((object, kind), result) in chunk.iter().zip(results) {
                match result {
                    Ok(true) | Err(Error::Storage(StorageError::NotFound { .. })) => {
                        counts.record(object, *kind);
                        tracing::debug!(key = %object.location, "deleted");
                    }
                    Ok(false) => {
                        tracing::debug!(key = %object.location, "retained after delete-time revalidation");
                    }
                    Err(error) => {
                        tracing::warn!(key = %object.location, %error, "delete failed, skipping");
                        first_error.get_or_insert(error);
                    }
                }
            }
        }
        check_cancelled(cancel)?;
        if let Some(error) = first_error {
            return Err(error);
        }
        Ok(counts)
    }
}

/// Revalidate provider identity, size, and age immediately before deleting a candidate.
///
/// Caller supplies exclusive write admission. A missing object is already
/// deleted. A missing cutoff is reserved for callers with an explicit force policy.
pub async fn revalidate_and_delete(
    store: &Store,
    path: &Path,
    size: u64,
    etag: Option<&str>,
    version: Option<&str>,
    cutoff: Option<SystemTime>,
) -> Result<bool> {
    let current = match store.head(path).await {
        Ok(current) => current,
        Err(StorageError::NotFound { .. }) => return Ok(true),
        Err(error) => return Err(error.into()),
    };
    if etag.is_none() && version.is_none() {
        return Err(Error::MissingIdentity {
            path: path.to_string(),
        });
    }
    let matches = etag.is_none_or(|etag| current.e_tag.as_deref() == Some(etag))
        && version.is_none_or(|version| current.version.as_deref() == Some(version));
    if !matches
        || current.size != size
        || cutoff.is_some_and(|cutoff| SystemTime::from(current.last_modified) >= cutoff)
    {
        return Ok(false);
    }
    store.delete(path).await?;
    Ok(true)
}

/// Authenticate all native retention roots and enumerate aged, unreachable objects.
///
/// A preview leaves reader claims untouched. To reclaim the resulting plan,
/// capture the view and scan while holding the exclusive fences.
pub async fn plan(
    layout: &StoreLayout<Store>,
    snapshot: Snapshot<'_>,
    cancel: &CancellationToken,
) -> Result<Plan> {
    let Snapshot {
        root,
        capsule_runs,
        manifest,
        protected_keys,
        snapshot_at,
        grace_period,
        reader_retirement_time,
        mut additional_objects,
    } = snapshot;
    let store = layout.store();
    check_cancelled(cancel)?;
    let mut reachable = HashSet::new();
    let mut verified_catalogs = HashSet::new();
    if let Some(checkpoint) = root.checkpoint() {
        reachable.insert(
            layout
                .capsule_checkpoint_path(checkpoint.hash())
                .to_string(),
        );
        mark_layered_checkpoint_sources(layout, checkpoint, &mut reachable, &mut verified_catalogs)
            .await?;
    }
    reachable.extend(
        capsule_runs
            .iter()
            .map(|run| layout.capsule_path(run.hash()).to_string()),
    );
    let active_keys = reachable.clone();
    if let Some(history) = root.history() {
        let segments = crab_metadata::capsule_protocol::load_history_chain(
            layout,
            history,
            crab_metadata::capsule_protocol::MAX_HISTORY_CHAIN_SEGMENTS,
            crab_metadata::capsule_protocol::MAX_HISTORY_CHAIN_BYTES,
        )
        .await?;
        for segment in segments {
            reachable.insert(
                layout
                    .capsule_history_segment_path(segment.hash())
                    .to_string(),
            );
            reachable.insert(
                layout
                    .capsule_checkpoint_path(segment.checkpoint().hash())
                    .to_string(),
            );
            mark_layered_checkpoint_sources(
                layout,
                segment.checkpoint(),
                &mut reachable,
                &mut verified_catalogs,
            )
            .await?;
            reachable.extend(
                segment
                    .capsule_runs()
                    .iter()
                    .map(|run| layout.capsule_path(run.hash()).to_string()),
            );
        }
    }
    reachable.extend(protected_keys.iter().cloned());
    mark_derived_index_objects(
        store,
        layout,
        manifest,
        &mut reachable,
        &mut verified_catalogs,
    )
    .await?;

    let readers = store.list_prefix(&layout.read_retention_prefix()).await?;
    let claims = reader_claims(layout, &readers, reader_retirement_time).await?;
    let live_readers = !claims.is_empty();
    // A reader may have captured a dropped ref before this root was fenced.
    // Until those captures retire, keep their table files even if no live ref names them.
    if live_readers {
        additional_objects.clear();
    }
    let reader_owners = claims.keys().cloned().collect::<HashSet<_>>();
    let reader_prefix = format!("{}/", layout.read_retention_prefix());
    for (owner, claim) in claims {
        let mut capture = crab_metadata::capsule_protocol::RetainedReadCapture::open(
            layout.clone(),
            &owner,
            root.repository_id(),
            claim.hash(),
            claim.size(),
        )
        .await?;
        if let Some(checkpoint) = capture.checkpoint() {
            reachable.insert(
                layout
                    .capsule_checkpoint_path(checkpoint.hash())
                    .to_string(),
            );
            mark_layered_checkpoint_sources(
                layout,
                checkpoint,
                &mut reachable,
                &mut verified_catalogs,
            )
            .await?;
        }
        while let Some(runs) = capture.next_runs().await? {
            reachable.extend(
                runs.iter()
                    .map(|run| layout.capsule_path(run.hash()).to_string()),
            );
        }
    }
    // A live claim protects its complete private descriptor chain. Unclaimed
    // uploads and terminal claims remain subject to the immutable-object grace.
    reachable.extend(
        readers
            .iter()
            .filter(|object| {
                object
                    .location
                    .as_ref()
                    .strip_prefix(&reader_prefix)
                    .and_then(|path| path.split_once('/'))
                    .is_some_and(|(owner, _)| reader_owners.contains(owner))
            })
            .map(|object| object.location.to_string()),
    );

    let scoped_hints = owns_scoped_hint_pages(store, layout);
    let hint_pages = if scoped_hints {
        // Authenticate the entire current page closure before selecting garbage.
        // Destructive sweeps hold global admission against hint-root publication.
        let (_, live) = crab_metadata::capsule_protocol::CapsuleChunkIndex::new(layout)
            .objects(layout.store(), u64::MAX)
            .await?;
        reachable.extend(live.into_iter().map(|(path, _)| path.to_string()));
        store
            .list_prefix(&layout.capsule_chunk_pages_prefix())
            .await?
    } else {
        Vec::new()
    };
    check_cancelled(cancel)?;

    let capsule_prefix = layout.repo_path("v2/capsules/");
    let checkpoint_prefix = layout.repo_path("v2/checkpoints/");
    let catalog_prefix = layout.capsule_catalog_prefix();
    let pack_layer_prefix = layout.repo_path("v2/pack-layers/");
    let history_prefix = layout.repo_path("v2/history/");
    let metadata_prefix = layout.repo_path("metadata/");
    let index_prefixes = ["path-state", "commit-graph", "git-object-index"]
        .map(|kind| format!("{metadata_prefix}/{kind}/"));
    let browse_root_prefix = layout.repo_path("v2/browse-roots/");
    let manifests_prefix = layout.repo_path("manifests/");
    let path_state_descriptor_prefix = layout.repo_path("manifests/path-state-");
    let commit_graph_descriptor_prefix = layout.repo_path("manifests/commit-graph-");
    let object_index_descriptor_prefix = layout.repo_path("manifests/git-object-index-");
    let first_page_prefix = layout.repo_path("manifests/first-page-");
    let (
        capsules,
        checkpoints,
        catalogs,
        pack_layers,
        history,
        metadata_objects,
        browse_root_objects,
        manifests,
    ) = tokio::try_join!(
        store.list_prefix(&capsule_prefix),
        store.list_prefix(&checkpoint_prefix),
        store.list_prefix(&catalog_prefix),
        store.list_prefix(&pack_layer_prefix),
        store.list_prefix(&history_prefix),
        store.list_prefix(&metadata_prefix),
        store.list_prefix(&browse_root_prefix),
        store.list_prefix(&manifests_prefix),
    )?;
    let source_head_prefix = format!("{}/", layout.capsule_source_heads_prefix());
    let source_heads = history
        .iter()
        .filter(|object| object.location.as_ref().starts_with(&source_head_prefix))
        .map(|object| object.location.clone())
        .collect::<Vec<_>>();
    // Source lifetime is established by publishers, independent of optional
    // browse readiness. Reuse the history enumeration rather than add another LIST.
    let retained =
        crab_metadata::capsule_protocol::load_retained_capsule_sources(layout, &source_heads)
            .await?;
    reachable.extend(retained.paths().iter().map(ToString::to_string));
    // One metadata scan covers derived index bodies. Lifetime roots belong to
    // protocol control; unrelated metadata never becomes a deletion candidate.
    let derived_index_objects = metadata_objects
        .into_iter()
        .filter(|object| {
            index_prefixes
                .iter()
                .any(|prefix| object.location.as_ref().starts_with(prefix))
        })
        .chain(browse_root_objects)
        .chain(hint_pages)
        .chain(manifests.into_iter().filter(|object| {
            let key = object.location.as_ref();
            key.starts_with(path_state_descriptor_prefix.as_ref())
                || key.starts_with(commit_graph_descriptor_prefix.as_ref())
                || key.starts_with(object_index_descriptor_prefix.as_ref())
                || key.starts_with(first_page_prefix.as_ref())
        }))
        .collect::<Vec<_>>();
    let cutoff = snapshot_at - grace_period.max(MINIMUM_GRACE);
    // Classify the same unique source objects used by the sweep, not members
    // repeated across checkpoints. Provider sizes avoid extra payload reads.
    let mut source_bytes = SourceBytes::default();
    for object in capsules.iter().chain(&pack_layers) {
        let bytes = if active_keys.contains(object.location.as_ref()) {
            &mut source_bytes.active
        } else if reachable.contains(object.location.as_ref()) {
            &mut source_bytes.retained_history
        } else if SystemTime::from(object.last_modified) >= cutoff {
            &mut source_bytes.grace_period
        } else {
            &mut source_bytes.collectible
        };
        *bytes = bytes.saturating_add(object.size);
    }
    let candidates = capsules
        .into_iter()
        .chain(checkpoints)
        .chain(catalogs)
        .chain(pack_layers)
        .chain(history)
        .map(|object| (object, Kind::Repository))
        .chain(
            derived_index_objects
                .into_iter()
                .map(|object| (object, Kind::Derived)),
        )
        .chain(readers.into_iter().map(|object| (object, Kind::Repository)))
        .chain(
            additional_objects
                .into_iter()
                .map(|object| (object, Kind::Additional)),
        )
        .filter(|(object, _)| !reachable.contains(object.location.as_ref()))
        // The age check also protects readers between reading the current
        // root and publishing their durable capture.
        .filter(|(object, _)| SystemTime::from(object.last_modified) < cutoff)
        .collect();
    Ok(Plan {
        store: store.clone(),
        cutoff,
        candidates,
        live_readers,
        source_bytes,
        list_requests: 9 + u64::from(scoped_hints),
    })
}

/// Check whether the credential's repository scope owns the chunk-hint pages.
///
/// Callers hold global admission when reclaiming any planned hint page.
pub fn owns_scoped_hint_pages<S>(store: &Store, layout: &crab_storage::StoreLayout<S>) -> bool {
    store.storage_scope().is_some_and(|scope| {
        !scope.repo_prefix.is_empty()
            && scope.repo_prefix == layout.repo_prefix()
            && scope.global_prefix == layout.global_prefix()
            && scope.global_prefix == format!("{}/.crab", scope.repo_prefix)
    })
}

async fn mark_derived_index_objects(
    store: &crab_storage::Store,
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    manifest: &crab_metadata::manifests::Manifest,
    reachable: &mut HashSet<String>,
    verified_catalogs: &mut HashSet<String>,
) -> Result<()> {
    let current = crab_metadata::capsule_protocol::load_browse_indexes(layout).await?;
    let roots = crab_metadata::capsule_protocol::load_retained_browse_indexes(layout).await?;
    if current
        .as_ref()
        .is_some_and(|current| !roots.iter().any(|root| root.indexes() == current))
    {
        return Err(Error::Corrupt {
            path: layout.capsule_browse_indexes_path().to_string(),
            reason: "published browse indexes have no retained capture; rebuild browse indexes before GC".to_owned(),
        });
    }
    // Captured readers own original source ranges as well as cold index
    // pages. Repacking cannot substitute a new source behind those ranges.
    for root in roots {
        reachable.insert(layout.browse_retained_root_path(root.hash()).to_string());
        if let Some(pointer) = root.checkpoint() {
            mark_layered_checkpoint_sources(layout, pointer, reachable, verified_catalogs).await?;
        }
        reachable.extend(
            root.source_paths(layout)
                .into_iter()
                .map(|path| path.to_string()),
        );
        let indexes = root.indexes();
        let graph_hash = indexes.commit_graph_hash();
        let graph_path = layout.bulk_manifest_path("commit-graph", graph_hash);
        let graph = crab_metadata::split_commit_graph::load_split_commit_graph_descriptor(
            store,
            layout,
            graph_hash,
            crab_metadata::split_commit_graph::DEFAULT_MAX_SPLIT_COMMIT_GRAPH_BYTES,
        )
        .await?;
        reachable.insert(graph_path.to_string());
        reachable.extend(
            graph
                .layers
                .iter()
                .map(|layer| layout.repo_path(&layer.path).to_string()),
        );

        if let Some(hash) = indexes.object_index_hash() {
            let paths = crab_metadata::git_object_locator::PagedGitObjectIndex::retained_paths(
                store,
                layout,
                hash,
                indexes.state_digest(),
                crab_metadata::split_commit_graph::DEFAULT_MAX_SPLIT_COMMIT_GRAPH_BYTES,
            )
            .await?;
            reachable.extend(paths.into_iter().map(|path| path.to_string()));
        }

        if let Some(hash) = indexes.first_page_hash() {
            reachable.insert(layout.bulk_manifest_path("first-page", hash).to_string());
        }

        if let Some(path_state_hash) = indexes.path_state_hash() {
            let path_state_path = layout.bulk_manifest_path("path-state", path_state_hash);
            let path_state = crab_metadata::path_state::load_path_state_descriptor(
                store,
                layout,
                path_state_hash,
                crab_metadata::path_state::DEFAULT_MAX_PATH_STATE_BYTES,
            )
            .await?;
            reachable.insert(path_state_path.to_string());
            reachable.extend(
                path_state
                    .layers
                    .iter()
                    .map(|layer| layout.repo_path(&layer.path).to_string()),
            );
        }
    }

    if let Some(checkpoint) = crab_metadata::path_state::load_path_state_checkpoint_record(
        store,
        layout,
        &manifest.git_validation_digest,
    )
    .await?
        && checkpoint.generation == manifest.generation
        && checkpoint.pack_index_hash == manifest.pack_index_hash
        && checkpoint.git_validation_digest == manifest.git_validation_digest
    {
        let descriptor_path = layout.bulk_manifest_path("path-state", &checkpoint.descriptor_hash);
        let descriptor = crab_metadata::path_state::load_path_state_descriptor(
            store,
            layout,
            &checkpoint.descriptor_hash,
            crab_metadata::path_state::DEFAULT_MAX_PATH_STATE_BYTES,
        )
        .await?;
        if descriptor.generation == manifest.generation
            && descriptor.pack_index_hash == manifest.pack_index_hash
            && descriptor.git_validation_digest == manifest.git_validation_digest
            && descriptor.commit_count == checkpoint.commit_count
        {
            reachable.insert(
                layout
                    .repo_path(&crab_metadata::path_state::path_state_checkpoint_path(
                        &manifest.git_validation_digest,
                    ))
                    .to_string(),
            );
            reachable.insert(descriptor_path.to_string());
            reachable.extend(
                descriptor
                    .layers
                    .iter()
                    .map(|layer| layout.repo_path(&layer.path).to_string()),
            );
        }
    }
    Ok(())
}

async fn mark_layered_checkpoint_sources(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    pointer: &crab_metadata::capsule_protocol::CheckpointPointer,
    reachable: &mut HashSet<String>,
    verified_catalogs: &mut HashSet<String>,
) -> Result<()> {
    let checkpoint =
        crab_metadata::capsule_protocol::load_layered_checkpoint_control(layout, pointer).await?;
    if let Some(catalog) = checkpoint.catalog() {
        let path = layout.capsule_catalog_path(catalog.hash()).to_string();
        // Checkpoints and captured readers share immutable catalog subtrees.
        // Authenticate each root's complete closure before sweeping page objects.
        reachable.insert(path.clone());
        // Coordinator protection may have marked only the descriptor key.
        // Reachability alone does not prove its children were traversed.
        if verified_catalogs.insert(path) {
            reachable.extend(
                checkpoint
                    .catalog_objects(layout, u64::MAX)
                    .await?
                    .into_iter()
                    .map(|(path, _)| path.to_string()),
            );
        }
    }
    for source in checkpoint.sources() {
        let path = match source.kind() {
            crab_metadata::capsule_protocol::PackSourceKind::CapsuleRun => {
                layout.capsule_path(source.object_hash())
            }
            crab_metadata::capsule_protocol::PackSourceKind::PackLayer => {
                layout.capsule_pack_layer_path(source.object_hash())
            }
        };
        reachable.insert(path.to_string());
    }
    Ok(())
}

/// Load authenticated reader claims from a complete repository listing.
///
/// A provider-time sample allows exclusive sweep callers to retire expired claims.
pub async fn reader_claims(
    layout: &StoreLayout<Store>,
    objects: &[ObjectMeta],
    retirement_time: Option<i64>,
) -> Result<BTreeMap<String, RetainedReadRoot>> {
    let prefix = format!("{}/", layout.read_retention_prefix());
    let mut roots = BTreeMap::new();
    for object in objects {
        let Some(owner) = object
            .location
            .as_ref()
            .strip_prefix(&prefix)
            .and_then(|path| path.strip_suffix("/claim"))
        else {
            continue;
        };
        if !blake3::Hash::from_hex(owner).is_ok_and(|hash| hash.to_hex().as_str() == owner) {
            return Err(Error::Corrupt {
                path: object.location.to_string(),
                reason: "read claim owner is not canonical".to_owned(),
            });
        }
        let root = match retirement_time {
            Some(now) => retained_read_root(layout.store().inner(), &object.location, now).await,
            None => load_read_retention_root(layout.store().inner(), &object.location).await,
        }?;
        if let Some(root) = root
            && roots.insert(owner.to_owned(), root).is_some()
        {
            return Err(Error::Corrupt {
                path: object.location.to_string(),
                reason: "read claim was listed twice".to_owned(),
            });
        }
    }
    Ok(roots)
}

#[cfg(test)]
#[path = "repository_gc_tests.rs"]
mod tests;
