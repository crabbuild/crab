//! Build immutable browse indexes from a caller-pinned Git snapshot.

use crab_metadata::capsule_protocol::BrowseIndexes;
use crab_metadata::split_commit_graph::append_paged_commit_graph;
use std::time::Instant;

use super::*;

/// A graph verified under one owner's browse-index publication pass.
pub struct BuiltBrowseGraph {
    indexes: BrowseIndexes,
    graph: SplitCommitGraph,
    /// Path state to continue, if this pass has opened any.
    ///
    /// The graph can hold commits that no ref reaches any more. This covers them,
    /// so the build must not start over from an earlier commit.
    progress: Option<PathStateProgress>,
}

impl BuiltBrowseGraph {
    /// Bind physical readiness verified by the same publication owner.
    pub fn with_object_index(mut self, hash: String) -> Result<Self> {
        self.indexes = self.indexes.with_object_index(hash)?;
        Ok(self)
    }

    /// Return the current record for conditional publication.
    #[must_use]
    pub fn indexes(&self) -> &BrowseIndexes {
        &self.indexes
    }

    /// Whether stored path state lacks only a few commits of this graph.
    ///
    /// The complete record then follows at once, so readers need none without
    /// path state before it.
    #[must_use]
    pub fn completes_soon(&self) -> bool {
        let stored = self
            .progress
            .as_ref()
            .and_then(|(stored, _)| stored.as_ref());
        stored.is_some_and(|stored| {
            let attributed = stored.descriptor().commit_count;
            let missing = self
                .graph
                .descriptor
                .commit_count
                .saturating_sub(attributed);
            missing <= PATH_STATE_CHECKPOINT_COMMITS
        })
    }

    /// Finish path attribution without reloading the just-verified graph.
    pub async fn build_path_state(
        &self,
        layout: &StoreLayout<Store>,
        repository: &RemoteGitRepository,
        snapshot: &manifest_store::RepositorySnapshot,
        options: RepositoryOptions,
        cancel: &CancellationToken,
    ) -> Result<BrowseIndexes> {
        validate_path_state_capture(layout, repository, snapshot, &self.indexes)?;
        build_verified_path_state(
            layout,
            repository,
            snapshot,
            &self.indexes,
            &self.graph,
            self.progress.clone(),
            options,
            cancel,
        )
        .await
    }
}

/// Build a durable graph without waiting for complete path attribution.
///
/// The caller holds generation ownership and GC fences, supplies an origin-backed
/// reader for `snapshot`, and rechecks capsule freshness before publishing the
/// result. A reusable path prefix is checkpointed before replacing the old record
/// so restart and GC retain it while the new graph is available to readers.
pub async fn build_graph(
    layout: &StoreLayout<Store>,
    repository: &RemoteGitRepository,
    snapshot: &manifest_store::RepositorySnapshot,
    previous: Option<&BrowseIndexes>,
    options: RepositoryOptions,
    cancel: &CancellationToken,
) -> Result<BrowseIndexes> {
    build_graph_with_candidates(layout, repository, snapshot, previous, &[], options, cancel)
        .await
        .map(|built| built.indexes)
}

/// Build the graph with verified closure and candidate commits in physical read order.
///
/// If `previous` names this very snapshot, its stored graph and path state are
/// verified as a whole before the pass uses them. Otherwise an append verifies the
/// parts that it reads, and [`WriteError::StoredIndex`] asks for a pass without
/// `previous`. So a push costs what it changes, and a later pass over the same
/// refs still finds and repairs any other damage.
pub async fn build_graph_with_candidates(
    layout: &StoreLayout<Store>,
    repository: &RemoteGitRepository,
    snapshot: &manifest_store::RepositorySnapshot,
    previous: Option<&BrowseIndexes>,
    commit_candidates: &[[u8; 20]],
    options: RepositoryOptions,
    cancel: &CancellationToken,
) -> Result<BuiltBrowseGraph> {
    if !repository.matches_snapshot(snapshot) || !repository.matches_store_layout(layout) {
        return Err(WriteError::Internal(
            "browse-index reader does not match its captured origin and snapshot".to_owned(),
        ));
    }
    let store = layout.store();
    let manifest = &snapshot.manifest;
    let limits = options.object_limits();
    let max_path_bytes = limits.max_path_state_bytes;
    let unchanged = previous.filter(|previous| previous.state_digest() == snapshot.manifest_etag);
    let verify = unchanged.is_some();
    let is_current = |graph: &SplitCommitGraph| {
        graph.descriptor.generation == manifest.generation
            && graph.descriptor.pack_index_hash == manifest.pack_index_hash
            && graph.descriptor.git_validation_digest == manifest.git_validation_digest
            && graph.descriptor.commit_ordinal_digest.is_some()
    };
    let mut old_graph = None;
    let mut progress = (None, None);
    if let Some(previous) = previous {
        let (hash, max_bytes) = (previous.commit_graph_hash(), limits.max_commit_graph_bytes);
        let graph = if verify {
            load_split_commit_graph(store, layout, hash, max_bytes).await
        } else {
            open_split_commit_graph(store, layout, hash, max_bytes).await
        };
        match graph {
            Ok(graph) => {
                if let Some(hash) = previous.path_state_hash() {
                    progress.0 =
                        complete_path_state(store, layout, &graph, hash, max_path_bytes, verify)
                            .await?;
                }
                if progress.0.is_none() {
                    // This record's build did not end, or its result is damaged.
                    progress =
                        path_state_progress(store, layout, &graph, max_path_bytes, verify).await?;
                } else if let Some(previous) = unchanged
                    && is_current(&graph)
                {
                    return Ok(BuiltBrowseGraph {
                        indexes: previous.clone(),
                        graph,
                        progress: Some(progress),
                    });
                }
                old_graph = Some(graph);
            }
            Err(error) if immutable_metadata_unavailable(&error) => {}
            Err(error) => return Err(error.into()),
        }
    }
    check_cancelled(cancel)?;
    let roots = commit_roots(repository, manifest, cancel).await?;
    let mut inputs = collect_commit_graph_inputs(
        repository,
        old_graph.as_ref(),
        &roots,
        commit_candidates,
        cancel,
    )
    .await?;
    // An old graph may retain commits no longer reachable from these refs.
    // Unless their attribution can be reused, start from the current roots, so
    // path construction never authorizes a retained unreachable commit.
    let attributed = progress
        .0
        .as_ref()
        .map_or(0, |paths| paths.descriptor().commit_count);
    let parents = inputs.iter().flat_map(|input| &input.parents);
    let tips = roots.iter().chain(parents).copied();
    if old_graph
        .as_ref()
        .is_some_and(|graph| !reaches_all_from(graph, attributed, tips))
    {
        (old_graph, progress) = (None, (None, None));
        inputs = collect_commit_graph_inputs(repository, None, &roots, commit_candidates, cancel)
            .await?;
    }
    if let Some(previous) = unchanged
        && previous.path_state_hash().is_none()
        && let Some(graph) = old_graph.take_if(|graph| is_current(graph))
    {
        return Ok(BuiltBrowseGraph {
            indexes: previous.clone(),
            graph,
            progress: Some(progress),
        });
    }
    // Capsule browse has no released eager-graph contract. Its owner rebuilds
    // paged layers while the shipped manifest graph keeps its existing encoding.
    let write = append_paged_commit_graph(
        old_graph,
        manifest.generation,
        manifest.pack_index_hash.clone(),
        manifest.git_validation_digest.clone(),
        &roots,
        inputs,
    )
    .map_err(append_error)?
    .ok_or_else(|| {
        WriteError::Internal("remote commit graph traversal was incomplete".to_owned())
    })?;
    // A graph that readers would reject costs no upload, however often a pass
    // comes back to this repository.
    write.admit(limits.max_commit_graph_bytes)?;
    upload_split_commit_graph(store, layout, &write).await?;
    let graph_hash = write.descriptor_hash.clone();
    // Upload proved the stored objects equal this write, so reuse its validated
    // graph instead of downloading and decoding every layer again.
    let graph = write.into_graph()?;
    let progress = match progress.0 {
        Some(paths) => {
            let (stored, replace_checkpoint) =
                path_state_progress(store, layout, &graph, max_path_bytes, verify).await?;
            let attributed = paths.descriptor().commit_count;
            match stored.filter(|stored| stored.descriptor().commit_count >= attributed) {
                Some(stored) => Some((Some(stored), None)),
                None => {
                    // Checkpoint monotonicity applies to verified progress. Replace a
                    // corrupt observed descriptor before publishing the new graph, or
                    // restart loses the only reusable attribution for retained commits.
                    let write = append_path_state(Some(paths), &graph, Vec::new())?;
                    upload_path_state(store, layout, &write, max_path_bytes).await?;
                    publish_path_state_checkpoint(
                        store,
                        layout,
                        &graph,
                        &write.descriptor_hash,
                        write.commit_count(),
                        replace_checkpoint.as_deref(),
                    )
                    .await?;
                    Some((Some(write.into_index()), None))
                }
            }
        }
        None => None,
    };
    Ok(BuiltBrowseGraph {
        indexes: BrowseIndexes::new(snapshot.manifest_etag.clone(), graph_hash, None)?,
        graph,
        progress,
    })
}

/// Finish path attribution from the graph's durable construction checkpoint.
///
/// The caller retains generation ownership and GC fences through publication;
/// the supplied graph record and reader must bind the exact captured snapshot.
pub async fn build_path_state(
    layout: &StoreLayout<Store>,
    repository: &RemoteGitRepository,
    snapshot: &manifest_store::RepositorySnapshot,
    indexes: &BrowseIndexes,
    options: RepositoryOptions,
    cancel: &CancellationToken,
) -> Result<BrowseIndexes> {
    validate_path_state_capture(layout, repository, snapshot, indexes)?;
    let graph = load_split_commit_graph(
        layout.store(),
        layout,
        indexes.commit_graph_hash(),
        options.object_limits().max_commit_graph_bytes,
    )
    .await?;
    build_verified_path_state(
        layout, repository, snapshot, indexes, &graph, None, options, cancel,
    )
    .await
}

fn validate_path_state_capture(
    layout: &StoreLayout<Store>,
    repository: &RemoteGitRepository,
    snapshot: &manifest_store::RepositorySnapshot,
    indexes: &BrowseIndexes,
) -> Result<()> {
    if repository.matches_snapshot(snapshot)
        && repository.matches_store_layout(layout)
        && indexes.state_digest() == snapshot.manifest_etag
    {
        return Ok(());
    }
    Err(WriteError::Internal(
        "path-state reader and graph do not match their captured origin and snapshot".to_owned(),
    ))
}

async fn build_verified_path_state(
    layout: &StoreLayout<Store>,
    repository: &RemoteGitRepository,
    snapshot: &manifest_store::RepositorySnapshot,
    indexes: &BrowseIndexes,
    graph: &SplitCommitGraph,
    progress: Option<PathStateProgress>,
    options: RepositoryOptions,
    cancel: &CancellationToken,
) -> Result<BrowseIndexes> {
    if graph.descriptor.generation != snapshot.manifest.generation
        || graph.descriptor.pack_index_hash != snapshot.manifest.pack_index_hash
        || graph.descriptor.git_validation_digest != snapshot.manifest.git_validation_digest
    {
        return Err(WriteError::Internal(
            "path-state graph does not match the captured snapshot".to_owned(),
        ));
    }
    let store = layout.store();
    let max_path_bytes = options.object_limits().max_path_state_bytes;
    let graph_hash = indexes.commit_graph_hash();
    let mut build = PathStateBuild::new(graph);
    let (mut base, mut replace_checkpoint) = match progress {
        Some(progress) => progress,
        None => path_state_progress(store, layout, graph, max_path_bytes, true).await?,
    };
    let first = base
        .as_ref()
        .map_or(0, |index| index.descriptor().commit_count);
    let mut inputs = checkpoint_inputs(repository, graph, first, cancel).await?;
    loop {
        check_cancelled(cancel)?;
        if let Some(base) = &mut base {
            build
                .read_stored(store, layout, base, &inputs, max_path_bytes)
                .await
                .map_err(append_error)?;
        }
        let encoding_started = Instant::now();
        let write = build.append(base, inputs)?;
        tracing::debug!(target: "crab_remote::index_build", phase = "path_encoding", elapsed_us = encoding_started.elapsed().as_micros() as u64);
        let storage_started = Instant::now();
        if write.commit_count() == graph.descriptor.commit_count {
            upload_path_state(store, layout, &write, max_path_bytes).await?;
            tracing::debug!(target: "crab_remote::index_build", phase = "path_storage", elapsed_us = storage_started.elapsed().as_micros() as u64);
            let complete = BrowseIndexes::new(
                snapshot.manifest_etag.clone(),
                graph_hash.to_owned(),
                Some(write.descriptor_hash),
            )?;
            // Path completion must retain already verified physical readiness;
            // replacing the record would otherwise send reads back to whole indexes.
            return match indexes.object_index_hash() {
                Some(hash) => complete
                    .with_object_index(hash.to_owned())
                    .map_err(Into::into),
                None => Ok(complete),
            };
        }
        // Inputs come from immutable packs, so the next checkpoint's reads
        // overlap this checkpoint's object-store round trips. Publication still
        // follows its upload, the next append follows publication, and both
        // sides drain before an error returns.
        let storage = async {
            upload_path_state(store, layout, &write, max_path_bytes).await?;
            build
                .publish_checkpoint(
                    store,
                    layout,
                    &write.descriptor_hash,
                    write.commit_count(),
                    replace_checkpoint.as_deref(),
                )
                .await?;
            tracing::debug!(target: "crab_remote::index_build", phase = "path_storage", elapsed_us = storage_started.elapsed().as_micros() as u64);
            Ok::<_, WriteError>(())
        };
        let next = checkpoint_inputs(repository, graph, write.commit_count(), cancel);
        let (stored, next) = futures_util::future::join(storage, next).await;
        stored?;
        inputs = next?;
        replace_checkpoint = None;
        base = Some(write.into_index());
    }
}

/// Collect one checkpoint's inputs from commit ordinal `first`.
///
/// A checkpoint ends at its commit bound or once its inputs reach the byte
/// bound, so peak memory stays bounded whatever the commits change.
async fn checkpoint_inputs(
    repository: &RemoteGitRepository,
    graph: &SplitCommitGraph,
    first: u32,
    cancel: &CancellationToken,
) -> Result<Vec<PathStateInput>> {
    let started = Instant::now();
    let checkpoint_commits = if first == 0 {
        PATH_STATE_FIRST_CHECKPOINT_COMMITS
    } else {
        PATH_STATE_CHECKPOINT_COMMITS
    };
    let limit = first
        .saturating_add(checkpoint_commits)
        .min(graph.descriptor.commit_count);
    let mut inputs = Vec::new();
    let mut input_bytes = 0_usize;
    let mut end = first;
    while end < limit && input_bytes < PATH_STATE_CHECKPOINT_INPUT_BYTES {
        let next = end.saturating_add(PATH_STATE_READ_BATCH_COMMITS).min(limit);
        let batch = collect_path_state_inputs(repository, graph, end, next, cancel).await?;
        for input in &batch {
            input_bytes = input_bytes.saturating_add(path_state_input_bytes(input));
        }
        inputs.extend(batch);
        end = next;
    }
    tracing::debug!(target: "crab_remote::index_build", phase = "path_inputs", elapsed_us = started.elapsed().as_micros() as u64);
    Ok(inputs)
}

async fn commit_roots(
    repository: &RemoteGitRepository,
    manifest: &Manifest,
    cancel: &CancellationToken,
) -> Result<Vec<[u8; 20]>> {
    let mut roots = Vec::new();
    for batch in commit_graph_roots(manifest)?.chunks(COMMIT_GRAPH_BATCH_SIZE) {
        let operation = repository.operation(OperationKind::History, cancel).await?;
        let result = async {
            for oid in batch {
                let id = gix_hash::ObjectId::from(*oid);
                match operation.read_object_metadata(id).await?.kind {
                    gix_object::Kind::Commit => roots.push(*oid),
                    gix_object::Kind::Tag => {
                        match repository.snapshot(&Revision::Commit(id), &operation).await {
                            Ok(snapshot) => roots.push(oid_bytes(snapshot.commit_oid())?),
                            Err(crab_remote_git::Error::Revision {
                                reason: crab_remote_git::RevisionError::NotCommit,
                            }) => {}
                            Err(error) => return Err(error),
                        }
                    }
                    // Git permits tags to trees/blobs. They remain readable,
                    // but contribute no commit or first-parent attribution.
                    gix_object::Kind::Tree | gix_object::Kind::Blob => {}
                }
            }
            Ok(())
        }
        .await;
        operation.finish(result).await?;
    }
    roots.sort_unstable();
    roots.dedup();
    Ok(roots)
}
