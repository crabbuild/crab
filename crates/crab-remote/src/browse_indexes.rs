//! Background publication of derived indexes, separate from per-ref authority.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use crab_metadata::{
    capsule_protocol::{
        self as protocol, BrowseIndexes, MAX_BROWSE_INDEXES_BYTES, load_first_page, load_root,
        retain_browse_indexes, store_first_page,
    },
    manifest_store::RepositorySnapshot,
};
use crab_read::capsule_protocol::{
    CapsuleReadLimits, CapsuleRepositoryView, open_git_view_from_root,
    open_view_from_root_with_metadata, read_activity_from_root,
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
            // Only a first build looks up most objects of the repository. Later
            // ones look up what a push changed, and pages answer that without
            // the visibility of the whole repository.
            let view = if previous.is_some() {
                open_git_view_from_root(layout, root, limits).await?
            } else {
                open_view_from_root_with_metadata(layout, root, limits).await?
            };
            let snapshot = view.git_snapshot()?;
            if snapshot.manifest.refs.is_empty() {
                return Ok(());
            }
            tracing::debug!(target: "crab_remote::index_build", phase = "capture", elapsed_us = captures_started.elapsed().as_micros() as u64);
            let physical_started = Instant::now();
            let unchanged = previous
                .as_ref()
                .filter(|previous| previous.state_digest() == snapshot.manifest_etag);
            let (object_index, commits) =
                object_index(layout, &view, &snapshot, unchanged, options, max_bytes, cancel)
                    .await?;
            tracing::debug!(target: "crab_remote::index_build", phase = "physical", elapsed_us = physical_started.elapsed().as_micros() as u64);
            let repository = view
                .git_repository_from_store(
                    layout.clone(), identity.clone(), runtime, options, max_bytes, cancel, None,
                )
                .await?;
            let pass = Pass {
                layout,
                view,
                snapshot,
                repository,
                object_index,
                commits,
                options,
                cancel,
            };
            let mut published = Published {
                record: previous.clone(),
                etag,
            };
            let first_page = first_page.as_ref();
            ready = match pass.build(previous.as_ref(), first_page, &mut published).await {
                // An append met damage in what it continued. Nothing that an
                // earlier pass left is trusted now without a complete check.
                Err(Error::Write(crab_write::WriteError::StoredIndex(error)))
                    if previous.is_some() =>
                {
                    tracing::warn!(error = %error, "stored browse indexes are rebuilt");
                    pass.build(None, first_page, &mut published).await?
                }
                built => built?,
            };
            Ok(())
        },
    )
    .await?;
    Ok(ready)
}

/// The record that readers find, as far as this pass has seen or written it.
struct Published {
    record: Option<BrowseIndexes>,
    etag: Option<ETag>,
}

/// One captured repository state and what each build over it shares.
struct Pass<'a> {
    layout: &'a StoreLayout<Store>,
    view: CapsuleRepositoryView,
    snapshot: RepositorySnapshot,
    repository: RemoteGitRepository,
    object_index: String,
    /// Commits of all packs in physical order, if this pass has listed them.
    commits: Vec<[u8; 20]>,
    options: RepositoryOptions,
    cancel: &'a CancellationToken,
}

impl Pass<'_> {
    /// Build and publish the indexes, continuing those of `reuse`.
    ///
    /// Nothing is returned if the refs moved on meanwhile.
    async fn build(
        &self,
        reuse: Option<&BrowseIndexes>,
        first_page: Option<&FirstPage<'_>>,
        published: &mut Published,
    ) -> Result<Option<BrowseIndexes>, Error> {
        let started = Instant::now();
        let built = crab_write::generation::browse::build_graph_with_candidates(
            self.layout,
            &self.repository,
            &self.snapshot,
            reuse,
            &self.commits,
            self.options,
            self.cancel,
        )
        .await?
        .with_object_index(self.object_index.clone())?;
        tracing::debug!(target: "crab_remote::index_build", phase = "graph", elapsed_us = started.elapsed().as_micros() as u64);
        let indexes = built.indexes();
        if indexes.path_state_hash().is_some() {
            let is_current = self.publish(indexes, published).await?;
            return Ok(is_current.then(|| indexes.clone()));
        }
        // Attribution consumes the same capture, graph and verified Git reader.
        let complete = built.build_path_state(
            self.layout,
            &self.repository,
            &self.snapshot,
            self.options,
            self.cancel,
        );
        let complete = if built.completes_soon() {
            let complete = complete.await;
            if complete.is_err() && !self.cancel.is_cancelled() {
                // Readers of these refs at least get their graph and object index.
                self.publish(indexes, published).await?;
            }
            complete?
        } else {
            // Physical readiness serves foreground readers independently.
            if !self.publish(indexes, published).await? {
                return Ok(None);
            }
            // Replaying every commit can take minutes after an import. A bounded
            // walk answers the default root meanwhile, beside path state rather
            // than ahead of it, so complete readiness does not wait for the walk.
            // Reused path state finishes an incremental pass sooner than the walk,
            // and a resumed pass keeps the page its capture already published.
            let first_page = first_page.filter(|_| {
                indexes.first_page_hash().is_none()
                    && reuse.and_then(BrowseIndexes::path_state_hash).is_none()
            });
            let walk = self.cancel.child_token();
            let early = async {
                if let Some(first_page) = first_page {
                    self.publish_first_page(first_page, indexes, &walk, published)
                        .await;
                }
            };
            let complete = async {
                let complete = complete.await;
                // Complete path state answers every page, so an unfinished walk
                // is moot. After a failure the walk still serves its page.
                if complete.is_ok() {
                    walk.cancel();
                }
                complete
            };
            tokio::join!(early, complete).1?
        };
        let is_current = self.publish(&complete, published).await?;
        Ok(is_current.then_some(complete))
    }

    /// Publish the default branch's first root page if a bounded walk proves it.
    async fn publish_first_page(
        &self,
        first_page: &FirstPage<'_>,
        indexes: &BrowseIndexes,
        walk: &CancellationToken,
        published: &mut Published,
    ) {
        let started = Instant::now();
        let page = root_page(
            &self.repository,
            indexes,
            first_page.limit,
            self.options,
            walk,
        );
        let page = match page.await {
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
        let Some(page) = page.filter(|_| !walk.is_cancelled()) else {
            return;
        };
        let stored = async {
            let hash = store_first_page(self.layout, &page.record()?).await?;
            let record = indexes.clone().with_first_page(hash)?;
            self.publish(&record, published).await
        };
        match stored.await {
            Ok(true) => (first_page.published)(),
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(
                    target: "crab_remote::index_build",
                    error = %error,
                    "first-page publication failed; complete path state still publishes"
                );
            }
        }
    }

    /// Make a record current and retain what it names, unless the refs moved on.
    async fn publish(
        &self,
        indexes: &BrowseIndexes,
        published: &mut Published,
    ) -> Result<bool, Error> {
        // Lifetime publication precedes query readiness. If the later CAS
        // loses, extra retained data is safe; the opposite order can strand readers.
        retain_browse_indexes(
            self.layout,
            indexes,
            self.snapshot.manifest.generation,
            self.view.layered_checkpoint(),
            self.view.capsule_run_pointers(),
        )
        .await?;
        if published.record.as_ref() == Some(indexes) {
            return Ok(true);
        }
        // A failed or uncertain publication keeps the old token, so the next CAS
        // fails closed rather than replace a record it has not seen.
        let etag = published.etag.clone();
        let Some(etag) = publish_current(self.layout, indexes, etag, self.cancel).await? else {
            return Ok(false);
        };
        *published = Published {
            record: Some(indexes.clone()),
            etag: Some(etag),
        };
        Ok(true)
    }
}

/// Find or build the lookup pages for every packed object of a capture.
///
/// `unchanged` is the record of this very capture. A rebuild also lists the
/// commits that the packs hold, in physical order.
async fn object_index(
    layout: &StoreLayout<Store>,
    view: &CapsuleRepositoryView,
    snapshot: &RepositorySnapshot,
    unchanged: Option<&BrowseIndexes>,
    options: RepositoryOptions,
    max_bytes: u64,
    cancel: &CancellationToken,
) -> Result<(String, Vec<[u8; 20]>), Error> {
    if let Some(hash) = unchanged.and_then(BrowseIndexes::object_index_hash)
        && verify_object_index(layout, snapshot, hash, max_bytes, options, cancel).await?
    {
        return Ok((hash.to_owned(), Vec::new()));
    }
    let (write, commits) = view
        .build_object_index_with_commits(layout, max_bytes, cancel)
        .await?;
    // The writer covers every verified pack entry, and the upload proves that
    // storage holds its bytes. So this pass does not read them back.
    let hash = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(crab_read::ReadError::Cancelled.into()),
        result = write.upload(layout.store(), layout) => result?,
    };
    Ok((hash, commits))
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
    snapshot: &RepositorySnapshot,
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
#[path = "browse_indexes_tests.rs"]
mod tests;
