//! Background publication of derived indexes, separate from per-ref authority.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use crab_metadata::capsule_protocol::{
    self as protocol, BrowseIndexes, MAX_BROWSE_INDEXES_BYTES, load_first_page, load_root,
    retain_browse_indexes, store_first_page,
};
use crab_read::capsule_protocol::{
    CapsuleReadLimits, open_view_from_root_with_metadata, read_activity_from_root,
};
use crab_remote_git::{
    CommitSummary, EntryMode, GitPath, OperationKind, OperationLimits, PageRequest,
    RemoteGitRepository, RemoteGitRuntime, RepositoryIdentity, RepositoryOptions, Revision,
    TreeEntry,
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

/// Exact attribution of the default branch's first root page at one commit.
///
/// Attribution depends only on the commit and each row's path, so a reader
/// serves it only when its own listing of that commit has exactly these rows.
#[derive(Debug)]
pub struct RootPage {
    /// Default-branch commit whose root was listed.
    pub commit: ObjectId,
    /// Listed root entries in canonical Git order.
    pub entries: Vec<TreeEntry>,
    /// Last first-parent change for each entry, in entry order.
    pub commits: Vec<CommitSummary>,
}

impl RootPage {
    /// Whether this page attributes exactly the `listed` rows of `commit`.
    #[must_use]
    pub fn answers(&self, commit: ObjectId, listed: &[TreeEntry]) -> bool {
        self.commit == commit
            && self.entries.len() == listed.len()
            && self.entries.iter().zip(listed).all(|(row, entry)| {
                row.path == entry.path && row.oid == entry.oid && row.mode == entry.mode
            })
    }

    fn record(&self) -> Result<protocol::FirstPage, Error> {
        if self.entries.len() != self.commits.len() {
            return Err(corrupt("first page rows and last changes differ in count"));
        }
        let mut commits = Vec::new();
        let mut positions = std::collections::HashMap::new();
        let mut entries = Vec::with_capacity(self.entries.len());
        for (entry, commit) in self.entries.iter().zip(&self.commits) {
            let position = *positions.entry(commit.oid).or_insert_with(|| {
                commits.push(protocol::FirstPageCommit {
                    oid: commit.oid.to_string(),
                    author: commit.author.to_vec(),
                    author_seconds: commit.author_seconds,
                    message: commit.message.to_vec(),
                });
                commits.len() - 1
            });
            entries.push(protocol::FirstPageEntry {
                path: entry.path.as_bytes().to_vec(),
                oid: entry.oid.to_string(),
                mode: entry.mode.raw(),
                commit: position,
            });
        }
        Ok(protocol::FirstPage::new(
            self.commit.to_string(),
            entries,
            commits,
        )?)
    }

    fn from_record(record: &protocol::FirstPage) -> Result<Self, Error> {
        let oid = |hex: &str| {
            ObjectId::from_hex(hex.as_bytes()).map_err(|_| corrupt("invalid object ID"))
        };
        let mut entries = Vec::with_capacity(record.entries().len());
        let mut commits = Vec::with_capacity(record.entries().len());
        for row in record.entries() {
            let mode = EntryMode::try_from(row.mode).map_err(|_| corrupt("unsupported mode"))?;
            entries.push(TreeEntry {
                path: GitPath::new(row.path.clone()).map_err(|_| corrupt("invalid path"))?,
                oid: oid(&row.oid)?,
                mode,
                kind: mode.kind(),
                size: None,
            });
            let commit = record
                .commits()
                .get(row.commit)
                .ok_or_else(|| corrupt("row names a missing commit"))?;
            commits.push(CommitSummary {
                oid: oid(&commit.oid)?,
                author: commit.author.clone().into(),
                author_seconds: commit.author_seconds,
                message: commit.message.clone().into(),
            });
        }
        Ok(Self {
            commit: oid(record.commit())?,
            entries,
            commits,
        })
    }
}

/// Load the verified first root page a browse-index record names.
pub async fn load_root_page(layout: &StoreLayout<Store>, hash: &str) -> Result<RootPage, Error> {
    RootPage::from_record(&load_first_page(layout, hash).await?)
}

fn corrupt(reason: &str) -> Error {
    crab_metadata::error::MetadataError::CorruptObject {
        path: "browse first page".to_owned(),
        reason: reason.to_owned(),
    }
    .into()
}

/// First-page attribution requested from a pass that builds path state from scratch.
pub struct FirstPage<'a> {
    /// Root entries per page, as the browser's first directory request lists them.
    pub limit: usize,
    /// Runs once the record naming the page is current, so readers in this
    /// process stop reusing a probe that predates it.
    pub published: &'a (dyn Fn() + Send + Sync),
}

/// Publish graph and physical readiness, then complete attribution, for one captured state.
///
/// This is opt-in background work, never a prerequisite for ref publication. A
/// superseded snapshot is not published; readers independently reject stale records.
/// With `first_page`, a pass without reusable path state also publishes the
/// default branch's first root page, named by the record, if its bounded walk
/// proves every row before path state completes.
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
            // Reused path state finishes an incremental pass sooner than the walk,
            // and a resumed pass keeps the page its capture already published.
            let walk = cancel.child_token();
            let early = async {
                let first_page = first_page.as_ref().filter(|_| {
                    indexes.first_page_hash().is_none()
                        && previous.as_ref().and_then(BrowseIndexes::path_state_hash).is_none()
                })?;
                let started = Instant::now();
                let page = match root_page(&repository, indexes, first_page.limit, options, &walk).await {
                    Ok(page) => page,
                    // Cancelled means path state finished first, or shutdown,
                    // which path state reports.
                    Err(crab_remote_git::Error::Cancelled) => None,
                    Err(error) => {
                        tracing::debug!(
                            target: "crab_remote::index_build",
                            error = %error,
                            "first-page attribution waits for complete path state"
                        );
                        None
                    }
                };
                tracing::debug!(target: "crab_remote::index_build", phase = "first_page", elapsed_us = started.elapsed().as_micros() as u64);
                // Complete path state answers every page, so a page proven after
                // it would only add a record that no reader needs.
                let page = page.filter(|_| !walk.is_cancelled())?;
                let published = async {
                    let hash = store_first_page(layout, &page.record()?).await?;
                    let record = indexes.clone().with_first_page(hash)?;
                    retain_browse_indexes(
                        layout, &record, snapshot.manifest.generation, view.layered_checkpoint(),
                        view.capsule_run_pointers(),
                    ).await?;
                    publish_current(layout, &record, etag.clone(), cancel).await
                }
                .await;
                match published {
                    Ok(Some(etag)) => {
                        (first_page.published)();
                        Some(etag)
                    }
                    Ok(None) => None,
                    Err(error) => {
                        tracing::warn!(
                            target: "crab_remote::index_build",
                            error = %error,
                            "first-page publication failed; complete path state still publishes"
                        );
                        None
                    }
                }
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
            let (early, complete) = tokio::join!(early, complete);
            let complete = complete?;
            retain_browse_indexes(
                layout, &complete, snapshot.manifest.generation, view.layered_checkpoint(),
                view.capsule_run_pointers(),
            ).await?;
            // A published page advanced the record's CAS token. A failed or
            // uncertain page publication keeps the old token, so this CAS
            // fails closed rather than replace a record it has not seen.
            if publish_current(layout, &complete, early.or(etag), cancel)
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

    #[test]
    fn stored_first_page_restores_exact_rows_and_shared_commits() {
        let oid = |byte: u8| ObjectId::from_bytes_or_panic(&[byte; 20]);
        let entry = |name: &'static [u8], byte, mode: EntryMode| TreeEntry {
            path: GitPath::new(name).unwrap(),
            oid: oid(byte),
            mode,
            kind: mode.kind(),
            size: None,
        };
        let commit = |byte, message: &'static [u8]| CommitSummary {
            oid: oid(byte),
            author: bytes::Bytes::from_static(b"\xffauthor"),
            author_seconds: 7,
            message: bytes::Bytes::from_static(message),
        };
        let page = RootPage {
            commit: oid(1),
            entries: vec![
                entry(b"a", 2, EntryMode::Regular),
                entry(b"b\xff", 3, EntryMode::Tree),
                entry(b"c", 4, EntryMode::Symlink),
            ],
            commits: vec![commit(1, b"head"), commit(5, b"older"), commit(1, b"head")],
        };
        let record = page.record().unwrap();
        let restored =
            RootPage::from_record(&protocol::FirstPage::decode(&record.encode().unwrap()).unwrap())
                .unwrap();
        let mut moved = page.entries.clone();
        moved[1].oid = oid(9);
        assert_eq!(
            (
                record.commits().len(),
                restored.entries == page.entries && restored.commits == page.commits,
                restored.answers(oid(1), &page.entries),
                restored.answers(oid(1), &moved),
                restored.answers(oid(1), &page.entries[..2]),
                restored.answers(oid(5), &page.entries),
            ),
            (2, true, true, false, false, false)
        );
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
