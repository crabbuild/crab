//! Build immutable browse indexes from a caller-pinned Git snapshot.

use crab_metadata::capsule_protocol::BrowseIndexes;
use crab_metadata::split_commit_graph::append_paged_commit_graph;
use std::time::Instant;

use super::*;

/// A graph verified under one owner's browse-index publication pass.
pub struct BuiltBrowseGraph {
    indexes: BrowseIndexes,
    graph: SplitCommitGraph,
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
    let mut old_graph = None;
    let mut old_paths = None;
    if let Some(previous) = previous {
        match load_split_commit_graph(
            store,
            layout,
            previous.commit_graph_hash(),
            limits.max_commit_graph_bytes,
        )
        .await
        {
            Ok(graph) => {
                if let Some(path_hash) = previous.path_state_hash() {
                    match load_path_state(
                        store,
                        layout,
                        path_hash,
                        &graph,
                        limits.max_path_state_bytes,
                    )
                    .await
                    {
                        Ok(paths) => old_paths = Some(paths),
                        Err(error) if immutable_metadata_unavailable(&error) => {}
                        Err(error) => return Err(error.into()),
                    }
                }
                old_graph = Some(graph);
            }
            Err(error) if immutable_metadata_unavailable(&error) => {}
            Err(error) => return Err(error.into()),
        }
    }
    check_cancelled(cancel)?;
    // A superseded partial graph may retain commits no longer reachable from
    // these refs. Without complete attribution to reuse, start from current
    // roots so path construction never authorizes a retained unreachable commit.
    if previous.is_some_and(|previous| previous.state_digest() != snapshot.manifest_etag)
        && old_paths.is_none()
    {
        old_graph = None;
    }
    if let Some(previous) = previous
        && previous.state_digest() == snapshot.manifest_etag
        && old_graph.as_ref().is_some_and(|graph| {
            graph.descriptor.generation == manifest.generation
                && graph.descriptor.pack_index_hash == manifest.pack_index_hash
                && graph.descriptor.git_validation_digest == manifest.git_validation_digest
                && graph.descriptor.commit_ordinal_digest.is_some()
        })
        && (previous.path_state_hash().is_none() || old_paths.is_some())
        && let Some(graph) = old_graph.take()
    {
        return Ok(BuiltBrowseGraph {
            indexes: previous.clone(),
            graph,
        });
    }
    let roots = commit_roots(repository, manifest, cancel).await?;
    let inputs = collect_commit_graph_inputs(
        repository,
        old_graph.as_ref(),
        &roots,
        commit_candidates,
        cancel,
    )
    .await?;
    // Capsule browse has no released eager-graph contract. Its owner rebuilds
    // paged layers while the shipped manifest graph keeps its existing encoding.
    let write = append_paged_commit_graph(
        old_graph,
        manifest.generation,
        manifest.pack_index_hash.clone(),
        manifest.git_validation_digest.clone(),
        &roots,
        inputs,
    )?
    .ok_or_else(|| {
        WriteError::Internal("remote commit graph traversal was incomplete".to_owned())
    })?;
    upload_split_commit_graph(store, layout, &write).await?;
    let graph_hash = write.descriptor_hash;
    let graph =
        load_split_commit_graph(store, layout, &graph_hash, limits.max_commit_graph_bytes).await?;
    if let Some(paths) = old_paths.filter(|paths| path_state_is_prefix(paths, &graph)) {
        let (progress, replace_checkpoint) =
            path_state_progress(store, layout, &graph, limits.max_path_state_bytes).await?;
        if progress.as_ref().is_none_or(|progress| {
            progress.descriptor().commit_count < paths.descriptor().commit_count
        }) {
            // Checkpoint monotonicity applies to verified progress. Replace a
            // corrupt observed descriptor before publishing the new graph, or
            // restart loses the only reusable attribution for retained commits.
            let write = append_path_state(Some(paths), &graph, Vec::new())?;
            upload_path_state(store, layout, &write, limits.max_path_state_bytes).await?;
            publish_path_state_checkpoint(
                store,
                layout,
                &graph,
                &write.descriptor_hash,
                write.commit_count(),
                replace_checkpoint.as_deref(),
            )
            .await?;
        }
    }
    Ok(BuiltBrowseGraph {
        indexes: BrowseIndexes::new(snapshot.manifest_etag.clone(), graph_hash, None)?,
        graph,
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
        layout, repository, snapshot, indexes, &graph, options, cancel,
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
    let limits = options.object_limits();
    let graph_hash = indexes.commit_graph_hash();
    let mut build = PathStateBuild::new(graph);
    let (mut base, mut replace_checkpoint) =
        path_state_progress(store, layout, graph, limits.max_path_state_bytes).await?;
    loop {
        check_cancelled(cancel)?;
        let first = base
            .as_ref()
            .map_or(0, |index| index.descriptor().commit_count);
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
        let inputs_started = Instant::now();
        while end < limit && input_bytes < PATH_STATE_CHECKPOINT_INPUT_BYTES {
            let next = end.saturating_add(PATH_STATE_READ_BATCH_COMMITS).min(limit);
            let batch = collect_path_state_inputs(repository, graph, end, next, cancel).await?;
            for input in &batch {
                input_bytes = input_bytes.saturating_add(path_state_input_bytes(input));
            }
            inputs.extend(batch);
            end = next;
        }
        tracing::debug!(target: "crab_remote::index_build", phase = "path_inputs", elapsed_us = inputs_started.elapsed().as_micros() as u64);
        let encoding_started = Instant::now();
        let write = build.append(base, inputs)?;
        tracing::debug!(target: "crab_remote::index_build", phase = "path_encoding", elapsed_us = encoding_started.elapsed().as_micros() as u64);
        let storage_started = Instant::now();
        upload_path_state(store, layout, &write, limits.max_path_state_bytes).await?;
        if write.commit_count() == graph.descriptor.commit_count {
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
        replace_checkpoint = None;
        base = Some(write.into_index());
    }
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
