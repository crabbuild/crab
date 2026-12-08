//! Background publication of derived indexes, separate from per-ref authority.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use crab_metadata::capsule_protocol::{
    BrowseIndexes, MAX_BROWSE_INDEXES_BYTES, load_root, retain_browse_indexes,
};
use crab_read::capsule_protocol::{
    CapsuleReadLimits, open_view_from_root_with_metadata, read_activity_from_root,
};
use crab_remote_git::{
    CommitSummary, GitPath, OperationKind, OperationLimits, PageRequest, RemoteGitRepository,
    RemoteGitRuntime, RepositoryIdentity, RepositoryOptions, Revision, TreeEntry,
};
use crab_storage::{ETag, StorageError, Store, StoreLayout};
use gix_hash::ObjectId;
use tokio_util::sync::CancellationToken;

/// Failure while building or publishing derived browse indexes.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("browse-index read failed")]
    Read(#[from] crab_read::ReadError),
    #[error("browse-index metadata failed")]
    Metadata(#[from] crab_metadata::error::MetadataError),
    #[error("browse-index storage failed")]
    Storage(#[from] StorageError),
    #[error("browse-index construction failed")]
    Write(#[from] crab_write::WriteError),
    #[error("browse-index coordination failed")]
    Coordination(#[from] crab_coordination::CoordinationError),
}

/// Exact attribution of the first root page at the captured default branch.
///
/// The page binds one capture and commit. A reader must still match its own
/// listing row by row before serving these commits.
#[derive(Debug)]
pub struct RootPage {
    /// Captured state the page was computed from.
    pub state_digest: String,
    /// Default-branch commit at that capture.
    pub commit: ObjectId,
    /// Listed root entries in canonical Git order.
    pub entries: Vec<TreeEntry>,
    /// Last first-parent change for each entry, in entry order.
    pub commits: Vec<CommitSummary>,
}

/// First-page attribution requested from a pass that builds path state from scratch.
pub struct FirstPage<'a> {
    /// Root entries per page, as the browser's first directory request lists them.
    pub limit: usize,
    /// Receives the page once every row is proven, before complete attribution.
    pub publish: &'a (dyn Fn(RootPage) + Send + Sync),
}

/// Publish graph and physical readiness, then complete attribution, for one captured state.
///
/// This is opt-in background work, never a prerequisite for ref publication. A
/// superseded snapshot is not published; readers independently reject stale records.
/// With `first_page`, a pass without reusable path state also publishes an exact
/// first root page if its bounded walk succeeds before path state completes.
/// Returns the verified complete record only after owning and completing the pass.
pub async fn ensure(
    layout: &StoreLayout<Store>,
    identity: &RepositoryIdentity,
    runtime: Arc<RemoteGitRuntime>,
    options: RepositoryOptions,
    max_bytes: u64,
    first_page: Option<FirstPage<'_>>,
    cancel: &CancellationToken,
) -> Result<Option<BrowseIndexes>, Error> {
    let mut ready = None;
    crab_write::generation::with_generation_owner::<_, Error>(
        layout.store(),
        layout,
        Duration::from_secs(60),
        cancel,
        async {
            let captures_started = Instant::now();
            let (previous, etag) = previous_record(layout).await?;
            let root = load_root(layout).await?;
            let limits = CapsuleReadLimits {
                max_capsule_bytes: max_bytes,
                max_frontier_bytes: max_bytes,
            };
            let view = open_view_from_root_with_metadata(layout, root, limits).await?;
            let snapshot = view.git_snapshot()?;
            if snapshot.manifest.refs.is_empty() {
                return Ok(());
            }
            tracing::debug!(target: "crab_remote::index_build", phase = "capture", elapsed_us = captures_started.elapsed().as_micros() as u64);
            let physical_started = Instant::now();
            let previous_physical = previous.as_ref()
                .filter(|previous| previous.state_digest() == snapshot.manifest_etag)
                .and_then(BrowseIndexes::object_index_hash);
            let (physical_hash, commits) = if let Some(hash) = previous_physical
                && verify_object_index(layout, &snapshot, hash, max_bytes, options, cancel).await?
            {
                (hash.to_owned(), Default::default())
            } else {
                let (write, commits) = view.build_object_index_with_commits(layout, max_bytes, cancel).await?;
                let hash = tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Err(crab_read::ReadError::Cancelled.into()),
                    result = write.upload(layout.store(), layout) => result?,
                };
                let reader = crab_metadata::git_object_locator::PagedGitObjectIndex::load(
                    layout.store(), layout, &hash, &snapshot.manifest_etag, &snapshot.manifest,
                    options.object_limits().max_pack_index_bytes,
                ).await?;
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Err(crab_read::ReadError::Cancelled.into()),
                    result = reader.verify_complete(layout.store(), &snapshot.manifest, max_bytes) => result?,
                }
                (hash, commits)
            };
            tracing::debug!(target: "crab_remote::index_build", phase = "physical", elapsed_us = physical_started.elapsed().as_micros() as u64);
            let graph_started = Instant::now();
            let repository = view
                .git_repository_from_store(
                    layout.clone(), identity.clone(), runtime, options, max_bytes, cancel, None,
                )
                .await?;
            let built = crab_write::generation::browse::build_graph_with_candidates(
                layout,
                &repository,
                &snapshot,
                previous.as_ref(),
                &commits,
                options,
                cancel,
            )
            .await?
            .with_object_index(physical_hash)?;
            tracing::debug!(target: "crab_remote::index_build", phase = "graph", elapsed_us = graph_started.elapsed().as_micros() as u64);
            let indexes = built.indexes();
            // Lifetime publication precedes query readiness. If the later CAS
            // loses, extra retained data is safe; the opposite order can strand readers.
            retain_browse_indexes(
                layout, indexes, snapshot.manifest.generation, view.layered_checkpoint(),
                view.capsule_run_pointers(),
            ).await?;
            if previous.as_ref() == Some(indexes) && indexes.path_state_hash().is_some() {
                ready = Some(indexes.clone());
                return Ok(());
            }
            let etag = if previous.as_ref() == Some(indexes) {
                etag
            } else {
                match publish_current(layout, indexes, etag, cancel).await? {
                    Some(etag) => Some(etag),
                    None => return Ok(()),
                }
            };
            // Replaying every commit can take minutes after an import. A bounded
            // walk answers the default root meanwhile, beside path state rather
            // than ahead of it, so complete readiness does not wait for the walk.
            // Reused path state finishes an incremental pass sooner than the walk.
            let walk = cancel.child_token();
            let early = async {
                let Some(first_page) = first_page.as_ref().filter(|_| {
                    previous.as_ref().and_then(BrowseIndexes::path_state_hash).is_none()
                }) else {
                    return;
                };
                let started = Instant::now();
                match root_page(&repository, indexes, first_page.limit, options, &walk).await {
                    Ok(Some(page)) => (first_page.publish)(page),
                    // Cancelled means path state finished first, or shutdown,
                    // which path state reports.
                    Ok(None) | Err(crab_remote_git::Error::Cancelled) => {}
                    Err(error) => tracing::debug!(
                        target: "crab_remote::index_build",
                        error = %error,
                        "first-page attribution waits for complete path state"
                    ),
                }
                tracing::debug!(target: "crab_remote::index_build", phase = "first_page", elapsed_us = started.elapsed().as_micros() as u64);
            };
            // Attribution consumes the same capture, graph and verified Git
            // reader. Physical readiness serves foreground readers independently.
            let complete = async {
                let complete = built
                    .build_path_state(layout, &repository, &snapshot, options, cancel)
                    .await;
                // Complete path state answers every page, so an unfinished walk
                // is moot. After a failure the walk still serves its page.
                if complete.is_ok() {
                    walk.cancel();
                }
                complete
            };
            let ((), complete) = tokio::join!(early, complete);
            let complete = complete?;
            retain_browse_indexes(
                layout, &complete, snapshot.manifest.generation, view.layered_checkpoint(),
                view.capsule_run_pointers(),
            ).await?;
            if publish_current(layout, &complete, etag, cancel)
                .await?
                .is_some()
            {
                ready = Some(complete);
            }
            Ok(())
        },
    )
    .await?;
    Ok(ready)
}

/// Attribute the default branch's first root page from the just-published graph.
async fn root_page(
    repository: &RemoteGitRepository,
    indexes: &BrowseIndexes,
    limit: usize,
    options: RepositoryOptions,
    cancel: &CancellationToken,
) -> Result<Option<RootPage>, crab_remote_git::Error> {
    let Some(head) = &repository.refs().head else {
        return Ok(None);
    };
    let repository = repository
        .with_commit_graph(indexes.commit_graph_hash(), cancel)
        .await?;
    // Unchanged ancient rows can walk a whole first-parent history. Past this
    // budget the row waits for complete path state instead of delaying it.
    let limits = OperationLimits {
        max_duration: Duration::from_secs(60),
        max_history_commits: 50_000,
        max_logical_objects: 150_000,
        max_entries: 20_000_000,
        ..options.operation_limits()
    };
    let operation = repository
        .operation_with_limits(OperationKind::DirectoryAttribution, cancel, limits)
        .await?;
    let result = async {
        let snapshot = repository
            .snapshot(&Revision::Reference(head.name.clone()), &operation)
            .await?;
        let page = snapshot
            .list_directory(
                &GitPath::root(),
                &PageRequest::new(limit, None)?,
                &operation,
            )
            .await?;
        let Some(commits) = snapshot
            .walk_root_entry_commits(&page.items, &operation)
            .await?
        else {
            return Ok(None);
        };
        Ok(Some(RootPage {
            state_digest: indexes.state_digest().to_owned(),
            commit: snapshot.commit_oid(),
            entries: page.items,
            commits,
        }))
    }
    .await;
    operation.finish(result).await
}

async fn publish_current(
    layout: &StoreLayout<Store>,
    indexes: &BrowseIndexes,
    etag: Option<ETag>,
    cancel: &CancellationToken,
) -> Result<Option<ETag>, Error> {
    let current = load_root(layout).await?;
    let activity = read_activity_from_root(layout, &current).await?;
    if activity.state_digest() != indexes.state_digest() || cancel.is_cancelled() {
        return Ok(None);
    }
    let path = layout.capsule_browse_indexes_path();
    let bytes = indexes.encode()?;
    // Both phases carry the observed CAS token. An expired builder cannot
    // replace a successor; readers also reject records for superseded refs.
    match etag {
        Some(etag) => layout.store().update(&path, bytes, etag).await.map(Some),
        None => layout
            .store()
            .create_strict_with_etag(&path, bytes)
            .await
            .map(Some),
    }
    .map_err(Into::into)
}

async fn verify_object_index(
    layout: &StoreLayout<Store>,
    snapshot: &crab_metadata::manifest_store::RepositorySnapshot,
    hash: &str,
    max_bytes: u64,
    options: RepositoryOptions,
    cancel: &CancellationToken,
) -> Result<bool, Error> {
    let result = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(crab_read::ReadError::Cancelled.into()),
        result = async {
            let index = crab_metadata::git_object_locator::PagedGitObjectIndex::load(
                layout.store(), layout, hash, &snapshot.manifest_etag, &snapshot.manifest,
                options.object_limits().max_pack_index_bytes,
            ).await?;
            index.verify_complete(layout.store(), &snapshot.manifest, max_bytes).await
        } => result,
    };
    // Only the elected maintenance owner repairs derived corruption. Foreground
    // lookup propagates these errors; provider/auth failures never trigger rebuilds.
    match result {
        Ok(()) => Ok(true),
        Err(
            crab_metadata::error::MetadataError::CorruptObject { .. }
            | crab_metadata::error::MetadataError::GitObjectIndexRecord { .. }
            | crab_metadata::error::MetadataError::Storage {
                source: StorageError::NotFound { .. } | StorageError::CorruptObject { .. },
            },
        ) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

async fn previous_record(
    layout: &StoreLayout<Store>,
) -> Result<(Option<BrowseIndexes>, Option<ETag>), Error> {
    let path = layout.capsule_browse_indexes_path();
    match layout
        .store()
        .get_with_etag_bounded(&path, MAX_BROWSE_INDEXES_BYTES)
        .await
    {
        // A malformed derived record is rebuildable; its CAS token still prevents
        // a repair pass from overwriting a concurrently published replacement.
        Ok((bytes, etag)) => Ok((BrowseIndexes::decode(&bytes).ok(), Some(etag))),
        Err(StorageError::NotFound { .. }) => Ok((None, None)),
        Err(StorageError::CorruptObject { .. }) => {
            let meta = layout.store().head(&path).await?;
            Ok((
                None,
                Some(ETag {
                    e_tag: meta.e_tag,
                    version: meta.version,
                }),
            ))
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crab_metadata::capsule_protocol::{
        Capsule, CapsuleRefEdit, CapsuleTransaction, load_browse_indexes,
    };

    async fn fixture() -> StoreLayout<Store> {
        let layout = StoreLayout::new(
            Store::new(Arc::new(object_store::memory::InMemory::new())),
            "browse-publication".to_owned(),
        );
        crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        layout
    }

    #[tokio::test]
    async fn expired_builder_cannot_replace_same_state_complete_publication() {
        let layout = fixture().await;
        let root = load_root(&layout).await.unwrap();
        let activity = read_activity_from_root(&layout, &root).await.unwrap();
        let partial =
            BrowseIndexes::new(activity.state_digest().to_owned(), "2".repeat(64), None).unwrap();
        let cancel = CancellationToken::new();
        let first = publish_current(&layout, &partial, None, &cancel)
            .await
            .unwrap()
            .unwrap();
        let complete = BrowseIndexes::new(
            partial.state_digest().to_owned(),
            "2".repeat(64),
            Some("3".repeat(64)),
        )
        .unwrap();
        publish_current(&layout, &complete, Some(first.clone()), &cancel)
            .await
            .unwrap();
        let stale = publish_current(&layout, &partial, Some(first), &cancel).await;
        assert!(matches!(
            stale,
            Err(Error::Storage(StorageError::StateConflict { .. }))
        ));
        assert_eq!(load_browse_indexes(&layout).await.unwrap(), Some(complete));
    }

    #[tokio::test]
    async fn ref_only_publication_fences_a_captured_graph_and_cancelled_builder() {
        let layout = fixture().await;
        let root = load_root(&layout).await.unwrap();
        let activity = read_activity_from_root(&layout, &root).await.unwrap();
        let partial =
            BrowseIndexes::new(activity.state_digest().to_owned(), "2".repeat(64), None).unwrap();
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        assert!(
            publish_current(&layout, &partial, None, &cancelled)
                .await
                .unwrap()
                .is_none()
        );
        // This exercises control publication, independently of the producer's
        // Git dependency proof. No derived record can confer ref authority.
        let transaction = CapsuleTransaction::new(
            root.record().digest(),
            vec![CapsuleRefEdit::new(
                "refs/tags/tip",
                None,
                Some("4".repeat(40)),
                None,
            )],
        )
        .unwrap();
        let capsule = Capsule::build(&transaction, Vec::new(), Vec::new()).unwrap();
        crab_write::capsule_protocol::publish(&layout, root, &transaction, capsule)
            .await
            .unwrap();
        assert!(
            publish_current(&layout, &partial, None, &CancellationToken::new())
                .await
                .unwrap()
                .is_none()
        );
        assert!(load_browse_indexes(&layout).await.unwrap().is_none());
    }
}
