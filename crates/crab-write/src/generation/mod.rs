//! Fenced ownership and captured Git mechanics for native browse-index publication.
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Arc,
    time::Duration,
};

use crab_coordination::{
    CoordinationError, GIT_GENERATION_OWNER_RESOURCE, GcFenceHeartbeat, GcFenceLease,
    PushLockAcquireContext,
};
use crab_metadata::{
    error::MetadataError,
    manifest_store,
    manifests::Manifest,
    path_state::{
        PathStateBuild, PathStateIndex, PathStateInput, PathStateMutation, append_path_state,
        load_path_state_checkpoint_record, open_path_state, open_path_state_checkpoint,
        publish_path_state_checkpoint, upload_path_state, verify_path_state,
    },
    split_commit_graph::{
        CommitGraphInput, CommitGraphRecord, SplitCommitGraph, load_split_commit_graph,
        open_split_commit_graph, upload_split_commit_graph,
    },
};
use crab_remote_git::{
    ChangeKind, EntryKind, GitPath, OperationContext, OperationKind, RemoteGitObject,
    RemoteGitRepository, RemoteGitSnapshot, RepositoryOptions, Revision, TreeChange,
};
use crab_storage::{StorageError, Store, StoreLayout};
use futures_util::{FutureExt, StreamExt, stream};
use tokio_util::sync::CancellationToken;

use crate::{Result, WriteError};

pub mod browse;

const COMMIT_GRAPH_BATCH_SIZE: usize = 512;
const PATH_STATE_FIRST_CHECKPOINT_COMMITS: u32 = 32;
const PATH_STATE_CHECKPOINT_COMMITS: u32 = 1024;
const PATH_STATE_READ_BATCH_COMMITS: u32 = 256;
const PATH_STATE_CHECKPOINT_INPUT_BYTES: usize = 32 * 1024 * 1024;

struct WriterFence {
    lease: GcFenceLease,
    heartbeat: GcFenceHeartbeat,
}

impl WriterFence {
    async fn acquire(
        store: &Store,
        domain: &str,
        ttl: Duration,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        check_cancelled(cancel)?;
        let lease = GcFenceLease::acquire_writer(store.inner(), domain, ttl).await?;
        let heartbeat = GcFenceHeartbeat::spawn(&lease, cancel.clone(), ttl / 3);
        Ok(Self { lease, heartbeat })
    }

    async fn release(self) -> Result<()> {
        self.heartbeat.stop().await;
        self.lease.release().await.map_err(Into::into)
    }
}

/// Run derived-index maintenance under one renewed owner and both GC writer fences.
///
/// Losing owner election is benign. The operation must observe `cancel`; all
/// acquired leases are released before returning, including after cancellation.
pub async fn with_generation_owner<F, E>(
    store: &Store,
    layout: &StoreLayout<Store>,
    ttl: Duration,
    cancel: &CancellationToken,
    operation: F,
) -> std::result::Result<(), E>
where
    F: std::future::Future<Output = std::result::Result<(), E>>,
    E: From<WriteError> + From<CoordinationError>,
{
    let mut context = PushLockAcquireContext::new(Arc::clone(store.inner()));
    let mut owner = match context
        .try_acquire_internal(layout.repo_prefix(), GIT_GENERATION_OWNER_RESOURCE, ttl)
        .await
    {
        Ok(owner) => owner,
        Err(CoordinationError::PushLockHeld { .. }) => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    // Keep the full catalog and graph operation behind one heap indirection.
    // Large committed bursts otherwise exhaust a default Tokio worker stack.
    let maintenance = Box::pin(async {
        let global = WriterFence::acquire(store, layout.global_prefix(), ttl, cancel).await?;
        let repo = match WriterFence::acquire(store, layout.repo_prefix(), ttl, cancel).await {
            Ok(repo) => repo,
            Err(error) => {
                let _ = global.release().await;
                return Err(E::from(error));
            }
        };
        let mut result = operation.await;
        for fence in [repo, global] {
            result = result.and(fence.release().await.map_err(E::from));
        }
        result
    });
    let result = crab_coordination::while_renewing(&mut owner, Some(cancel), maintenance).await;
    result.and(owner.release().await.map_err(Into::into))
}

/// Stored path state to continue, or the unreadable checkpoint that the next one replaces.
type PathStateProgress = (Option<PathStateIndex>, Option<String>);

/// Open the checkpoint of a graph.
///
/// `verify` reads all of its layers. Without that, damage only shows once an
/// append reads the damaged page.
async fn path_state_progress(
    store: &Store,
    layout: &StoreLayout<Store>,
    graph: &SplitCommitGraph,
    max_bytes: u64,
    verify: bool,
) -> Result<PathStateProgress> {
    let opened = async {
        let progress = open_path_state_checkpoint(store, layout, graph, max_bytes).await?;
        if verify && let Some(index) = &progress {
            verify_path_state(store, layout, index, graph, max_bytes).await?;
        }
        Ok(progress)
    };
    match opened.await {
        Ok(progress) => Ok((progress, None)),
        Err(error) if immutable_metadata_unavailable(&error) => {
            let record = match load_path_state_checkpoint_record(
                store,
                layout,
                &graph.descriptor.git_validation_digest,
            )
            .await
            {
                Ok(record) => record,
                Err(error) if immutable_metadata_unavailable(&error) => None,
                Err(error) => return Err(error.into()),
            };
            Ok((None, record.map(|record| record.descriptor_hash)))
        }
        Err(error) => Err(error.into()),
    }
}

/// Open the complete path state that a record names, unless it cannot be read.
async fn complete_path_state(
    store: &Store,
    layout: &StoreLayout<Store>,
    graph: &SplitCommitGraph,
    descriptor_hash: &str,
    max_bytes: u64,
    verify: bool,
) -> Result<Option<PathStateIndex>> {
    let opened = async {
        let index = open_path_state(store, layout, descriptor_hash, graph, max_bytes).await?;
        if verify {
            verify_path_state(store, layout, &index, graph, max_bytes).await?;
        }
        Ok(index)
    };
    match opened.await {
        Ok(index) => Ok(Some(index)),
        Err(error) if immutable_metadata_unavailable(&error) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Whether `tips` reach every commit of a graph from ordinal `first` on.
fn reaches_all_from(
    graph: &SplitCommitGraph,
    first: u32,
    tips: impl Iterator<Item = [u8; 20]>,
) -> bool {
    let mut unseen = graph.descriptor.commit_count.saturating_sub(first) as usize;
    let mut seen = vec![false; unseen];
    let mut pending = tips
        .filter_map(|tip| graph.ordinal(&tip))
        .collect::<Vec<_>>();
    // Parents have lower ordinals, so a path to these commits stays among them.
    while let Some(ordinal) = pending.pop() {
        let Some(seen) = ordinal
            .checked_sub(first)
            .and_then(|index| seen.get_mut(index as usize))
        else {
            continue;
        };
        if !std::mem::replace(seen, true) {
            unseen -= 1;
            let record = graph.record(ordinal).into_iter();
            pending.extend(record.flat_map(|record| &record.parents));
        }
    }
    unseen == 0
}

/// Tell an append that cannot continue a stored index from other failures.
fn append_error(error: MetadataError) -> WriteError {
    if immutable_metadata_unavailable(&error) {
        WriteError::StoredIndex(error)
    } else {
        error.into()
    }
}

fn immutable_metadata_unavailable(error: &MetadataError) -> bool {
    matches!(
        error,
        MetadataError::CorruptObject { .. }
            | MetadataError::Storage {
                source: StorageError::CorruptObject { .. } | StorageError::NotFound { .. },
            }
    )
}

async fn collect_path_state_inputs(
    repository: &RemoteGitRepository,
    graph: &SplitCommitGraph,
    first: u32,
    end: u32,
    cancel: &CancellationToken,
) -> Result<Vec<PathStateInput>> {
    let records = (first..end)
        .map(|ordinal| {
            graph
                .record(ordinal)
                .ok_or(crab_remote_git::Error::Corrupt {
                    stage: crab_remote_git::CorruptionStage::CommitGraph,
                })
        })
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let commits = records
        .iter()
        .map(|record| record.oid.into())
        .collect::<Vec<_>>();
    let trees = records
        .iter()
        .filter_map(|record| {
            let parent = graph.record(*record.parents.first()?)?;
            (record.tree_oid != parent.tree_oid)
                .then(|| [parent.tree_oid.into(), record.tree_oid.into()])
        })
        .collect::<Vec<_>>();
    let prefetch = repository.operation(OperationKind::Compare, cancel).await?;
    let prefetched = async {
        prefetch.read_commits(&commits).await?;
        prefetch.prefetch_comparison_trees(&trees).await
    }
    .await;
    match prefetch.finish(prefetched).await {
        Ok(()) | Err(crab_remote_git::Error::LimitExceeded { .. }) => {}
        Err(error) => return Err(error.into()),
    }

    // Keep write order and drain admitted groups before returning any error.
    let groups = records
        .chunks(16)
        .map(|group| compare_path_state_group(repository, graph, group, cancel).boxed())
        .collect::<Vec<_>>();
    let mut inputs = Vec::with_capacity(records.len());
    for group in stream::iter(groups).buffered(8).collect::<Vec<_>>().await {
        inputs.extend(group?);
    }
    Ok(inputs)
}

fn path_state_input_bytes(input: &PathStateInput) -> usize {
    input.mutations.iter().fold(
        std::mem::size_of::<PathStateInput>() + input.author.len() + input.message.len(),
        |bytes, mutation| {
            bytes.saturating_add(std::mem::size_of::<PathStateMutation>() + mutation.path.len())
        },
    )
}

async fn compare_path_state_group(
    repository: &RemoteGitRepository,
    graph: &SplitCommitGraph,
    records: &[&CommitGraphRecord],
    cancel: &CancellationToken,
) -> Result<Vec<PathStateInput>> {
    let mut groups = vec![records];
    let mut inputs = Vec::with_capacity(records.len());
    while let Some(group) = groups.pop() {
        check_cancelled(cancel)?;
        let operation = repository.operation(OperationKind::Compare, cancel).await?;
        let result = async {
            let mut batch = Vec::with_capacity(group.len());
            for record in group {
                batch.push(path_state_input(repository, graph, record, &operation).await?);
            }
            Ok(batch)
        }
        .await;
        match operation.finish(result).await {
            Ok(batch) => inputs.extend(batch),
            Err(crab_remote_git::Error::LimitExceeded { .. }) if group.len() > 1 => {
                // Preserve the per-commit limits for exceptionally wide trees.
                let (left, right) = group.split_at(group.len() / 2);
                groups.extend([right, left]);
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(inputs)
}

async fn path_state_input(
    repository: &RemoteGitRepository,
    graph: &SplitCommitGraph,
    record: &CommitGraphRecord,
    operation: &OperationContext,
) -> crab_remote_git::Result<PathStateInput> {
    let oid = gix_hash::ObjectId::Sha1(record.oid);
    let (snapshot, commit) = repository.snapshot_for_index(oid, operation).await?;
    let first_parent = commit.parents.first().copied();
    let indexed_parent = record
        .parents
        .first()
        .and_then(|ordinal| graph.record(*ordinal));
    if commit.tree.as_slice() != record.tree_oid
        || first_parent.map(oid_bytes).transpose()? != indexed_parent.map(|parent| parent.oid)
    {
        return Err(crab_remote_git::Error::Corrupt {
            stage: crab_remote_git::CorruptionStage::CommitGraph,
        });
    }
    let mutations = if let Some(parent) = first_parent {
        let (parent, parent_commit) = repository.snapshot_for_index(parent, operation).await?;
        if indexed_parent.is_none_or(|record| parent_commit.tree.as_slice() != record.tree_oid) {
            return Err(crab_remote_git::Error::Corrupt {
                stage: crab_remote_git::CorruptionStage::CommitGraph,
            });
        }
        let comparison = snapshot.compare(&parent, operation).await?;
        path_state_mutations(&snapshot, comparison.changes, operation).await?
    } else {
        root_path_state_mutations(&snapshot, operation).await?
    };
    let message = commit
        .message
        .split(|byte| *byte == b'\n')
        .next()
        .unwrap_or_default()
        .to_vec();
    Ok(PathStateInput {
        oid: record.oid,
        first_parent: first_parent.map(oid_bytes).transpose()?,
        author: commit.author.name.to_vec(),
        author_seconds: commit.author.seconds,
        message,
        mutations,
    })
}

async fn root_path_state_mutations(
    snapshot: &RemoteGitSnapshot,
    operation: &OperationContext,
) -> crab_remote_git::Result<Vec<PathStateMutation>> {
    let mut mutations = vec![PathStateMutation {
        path: Vec::new(),
        present: false,
        reset: true,
    }];
    mutations.extend(
        snapshot
            .list_tree_recursive(&GitPath::root(), operation)
            .await?
            .into_iter()
            .map(|entry| PathStateMutation {
                path: entry.path.as_bytes().to_vec(),
                present: true,
                reset: false,
            }),
    );
    Ok(mutations)
}

async fn path_state_mutations(
    snapshot: &RemoteGitSnapshot,
    changes: Vec<TreeChange>,
    operation: &OperationContext,
) -> crab_remote_git::Result<Vec<PathStateMutation>> {
    let mut mutations = Vec::new();
    for change in changes {
        let path = change.path.as_bytes();
        let reset = change.kind == ChangeKind::TypeChanged;
        mutations.push(PathStateMutation {
            path: path.to_vec(),
            present: change.new.is_some(),
            reset,
        });
        for (index, byte) in path.iter().enumerate() {
            if *byte == b'/' {
                mutations.push(PathStateMutation {
                    path: path[..index].to_vec(),
                    present: true,
                    reset: false,
                });
            }
        }
        // Comparison reports a type change without descending into the new
        // tree, and the reset hides older descendants. Every new descendant
        // is therefore present; read only that subtree, not the snapshot.
        if reset
            && change
                .new
                .as_ref()
                .is_some_and(|entry| entry.kind == EntryKind::Tree)
        {
            mutations.extend(
                snapshot
                    .list_tree_recursive(&change.path, operation)
                    .await?
                    .into_iter()
                    .map(|entry| PathStateMutation {
                        path: entry.path.as_bytes().to_vec(),
                        present: true,
                        reset: false,
                    }),
            );
        }
    }
    Ok(mutations)
}

fn oid_bytes(oid: gix_hash::ObjectId) -> std::result::Result<[u8; 20], crab_remote_git::Error> {
    oid.as_bytes()
        .try_into()
        .map_err(|_| crab_remote_git::Error::UnsupportedObjectFormat)
}

fn commit_graph_roots(manifest: &Manifest) -> Result<Vec<[u8; 20]>> {
    manifest
        .refs
        .iter()
        .map(|(name, oid)| manifest.peeled_refs.get(name).unwrap_or(oid))
        .map(|value| {
            let oid = gix_hash::ObjectId::from_hex(value.as_bytes()).map_err(|source| {
                WriteError::CorruptObject {
                    path: "manifest".to_owned(),
                    reason: format!("invalid commit graph root {value}: {source}"),
                }
            })?;
            oid.as_bytes()
                .try_into()
                .map_err(|_| WriteError::CorruptObject {
                    path: "manifest".to_owned(),
                    reason: format!("commit graph root is not SHA-1: {value}"),
                })
        })
        .collect()
}

async fn collect_commit_graph_inputs(
    repository: &RemoteGitRepository,
    base: Option<&SplitCommitGraph>,
    roots: &[[u8; 20]],
    candidates: &[[u8; 20]],
    cancel: &CancellationToken,
) -> std::result::Result<Vec<CommitGraphInput>, crab_remote_git::Error> {
    // Pack sidecars identify candidates only. The captured roots and verified
    // commit parents still select the exact graph, excluding unreachable objects.
    let mut prefetched = HashMap::new();
    let candidates = candidates
        .iter()
        .filter(|oid| base.is_none_or(|graph| !graph.contains(oid)))
        .map(|oid| gix_hash::ObjectId::from(*oid))
        .collect::<Vec<_>>();
    for batch in candidates.chunks(COMMIT_GRAPH_BATCH_SIZE) {
        for input in read_graph_inputs(repository, batch, cancel).await? {
            prefetched.insert(input.oid, input);
        }
    }
    let mut pending = VecDeque::new();
    let mut queued = HashSet::new();
    for root in roots {
        if base.is_none_or(|graph| !graph.contains(root)) && queued.insert(*root) {
            pending.push_back(*root);
        }
    }
    let mut additions = Vec::new();
    while !pending.is_empty() {
        let mut requested = Vec::with_capacity(COMMIT_GRAPH_BATCH_SIZE);
        let mut inputs = Vec::new();
        while requested.len() < COMMIT_GRAPH_BATCH_SIZE {
            let Some(oid) = pending.pop_front() else {
                break;
            };
            if let Some(input) = prefetched.remove(&oid) {
                inputs.push(input);
            } else {
                requested.push(gix_hash::ObjectId::from(oid));
            }
        }
        inputs.extend(read_graph_inputs(repository, &requested, cancel).await?);
        for input in inputs {
            for parent in &input.parents {
                if base.is_none_or(|graph| !graph.contains(parent)) && queued.insert(*parent) {
                    pending.push_back(*parent);
                }
            }
            additions.push(input);
        }
    }
    Ok(additions)
}

async fn read_graph_inputs(
    repository: &RemoteGitRepository,
    requested: &[gix_hash::ObjectId],
    cancel: &CancellationToken,
) -> std::result::Result<Vec<CommitGraphInput>, crab_remote_git::Error> {
    if requested.is_empty() {
        return Ok(Vec::new());
    }
    let operation = repository.operation(OperationKind::History, cancel).await?;
    let objects = operation.read_objects(requested).await;
    let objects = operation.finish(objects).await?;
    if objects.len() != requested.len()
        || objects
            .iter()
            .zip(requested)
            .any(|(object, oid)| object.oid != *oid)
    {
        return Err(crab_remote_git::Error::Corrupt {
            stage: crab_remote_git::CorruptionStage::Commit,
        });
    }
    objects.iter().map(commit_graph_input).collect()
}

fn commit_graph_input(
    object: &RemoteGitObject,
) -> std::result::Result<CommitGraphInput, crab_remote_git::Error> {
    if object.kind != gix_object::Kind::Commit {
        return Err(crab_remote_git::Error::ObjectKind {
            oid: object.oid,
            expected: gix_object::Kind::Commit,
            actual: object.kind,
        });
    }
    let parsed = gix_object::CommitRef::from_bytes(&object.data, gix_hash::Kind::Sha1)
        .map_err(|source| crab_remote_git::Error::CommitParse {
            oid: object.oid,
            source,
        })?
        .into_owned()
        .map_err(|source| crab_remote_git::Error::CommitParse {
            oid: object.oid,
            source,
        })?;
    let parents = parsed.parents.into_vec();
    Ok(CommitGraphInput {
        oid: object
            .oid
            .as_bytes()
            .try_into()
            .map_err(|_| crab_remote_git::Error::Corrupt {
                stage: crab_remote_git::CorruptionStage::Commit,
            })?,
        tree_oid: parsed.tree.as_bytes().try_into().map_err(|_| {
            crab_remote_git::Error::Corrupt {
                stage: crab_remote_git::CorruptionStage::Commit,
            }
        })?,
        commit_time: parsed.committer.time.seconds,
        parents: parents
            .iter()
            .map(|parent| {
                parent
                    .as_bytes()
                    .try_into()
                    .map_err(|_| crab_remote_git::Error::Corrupt {
                        stage: crab_remote_git::CorruptionStage::Commit,
                    })
            })
            .collect::<std::result::Result<Vec<_>, _>>()?,
    })
}

fn check_cancelled(cancel: &CancellationToken) -> Result<()> {
    if cancel.is_cancelled() {
        return Err(WriteError::Cancelled);
    }
    Ok(())
}
