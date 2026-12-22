//! Rebuilds the repository Cell's Git browse projection from object storage.

use std::sync::Arc;
use std::time::Instant;

use crate::cells::MutationIdentity;
use crate::cells::{CellClient, Committed};
use crab_metadata::manifest_store::RepositorySnapshot;
use crab_metadata::path_state::{
    PathStateItem, PathStateNodeRef, PathStateReader, PathStateRecord,
};
use crab_metadata::split_commit_graph::{SplitCommitGraph, load_split_commit_graph};
use crab_remote_git::{RemoteGitRepository, RepositoryOptions};
use crab_storage::{Store, StoreLayout};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::cells::repository::projection;

pub(crate) use projection::AttributionItem;

const MAX_BATCH_PAYLOAD_BYTES: usize = 640 * 1024;
const MAX_MESSAGE_PREVIEW_BYTES: usize = 8 * 1024;
const MAX_ATTRIBUTION_QUERY_BYTES: usize = 48 * 1024;
const REF_BATCH: usize = 128;

/// Project the current source as the ready epoch after Git generation
/// maintenance, importing only the path-state layers the Cell lacks.
pub(crate) async fn reconcile(
    layout: &StoreLayout<Store>,
    context: crate::repository::maintenance::ProjectionContext,
    cancellation: &CancellationToken,
) -> crate::Result<Option<projection::SourceIdentity>> {
    let Some(client) = context.client else {
        return Ok(None);
    };
    let store = layout.store();
    let options = context.options;
    if cancellation.is_cancelled() {
        return Err(crab_remote_git::Error::Cancelled.into());
    }
    let build_started = Instant::now();
    context
        .metrics
        .record_projection_origin_read(crate::metrics::ProjectionOriginReadKind::Snapshot);
    let view = open_view(layout).await?;
    let snapshot = view.git_snapshot()?;
    let source = source_identity(&snapshot)?;
    let repository = view
        .git_repository_from_store(
            layout.clone(),
            context.identity.clone(),
            Arc::clone(&context.runtime),
            options,
            2 * 1024 * 1024 * 1024,
            cancellation,
            None,
        )
        .await?;
    let cell = client.repository(context.repository_id)?;
    let target = cell.target;
    let client = cell.client.clone();
    let current = state(&client, target).await?;
    // The verified source is immutable. Reusing it is read-only; collection
    // still resumes from retired epoch rows after a process interruption.
    let result = if current.source_token.as_deref() == Some(source.source_token.as_str()) {
        Ok(Some(current.collection_pending))
    } else {
        build_epoch(
            store,
            layout,
            options,
            &repository,
            &client,
            &target,
            &source,
            &snapshot,
            &context.metrics,
            cancellation,
        )
        .await
    };
    let result = match result {
        Ok(Some(pending)) => collect(&client, &target, &source, pending, cancellation)
            .await
            .map(|()| Some(source)),
        Ok(None) => Ok(None),
        Err(error) => Err(error),
    };
    let build_result = match &result {
        Ok(Some(_)) => crate::metrics::ProjectionBuildResult::Ok,
        Ok(None) => crate::metrics::ProjectionBuildResult::Superseded,
        Err(crate::Error::Remote(crab_remote_git::Error::SnapshotUnavailable)) => {
            crate::metrics::ProjectionBuildResult::Superseded
        }
        Err(_) => crate::metrics::ProjectionBuildResult::Error,
    };
    context.metrics.record_projection_build(
        crate::metrics::ProjectionPhase::Reconcile,
        build_result,
        build_started.elapsed(),
    );
    result
}

/// Reclaim retired epochs and layers in bounded Cell transactions.
///
/// `pending` comes from the Cell's last acknowledgement or state read, so an
/// unchanged source with nothing to reclaim writes nothing.
async fn collect(
    client: &CellClient,
    target: &Uuid,
    source: &projection::SourceIdentity,
    mut pending: bool,
    cancellation: &CancellationToken,
) -> crate::Result<()> {
    let source = serde_json::to_vec(source)?;
    while pending {
        check_cancelled(cancellation)?;
        let projection::ProjectionAck::Collected { pending: remaining } = apply_batch(
            client,
            target,
            projection::OP_COLLECT,
            0,
            &source,
            Vec::new(),
        )
        .await?
        else {
            return Err(crate::Error::Config(
                "projection collection returned an invalid acknowledgement",
            ));
        };
        pending = remaining;
    }
    Ok(())
}

/// Derive the exact source identity used by Cell epoch promotion and reads.
pub(crate) fn source_identity(
    snapshot: &RepositorySnapshot,
) -> crate::Result<projection::SourceIdentity> {
    let manifest = &snapshot.manifest;
    let mut source = projection::SourceIdentity {
        source_token: String::new(),
        manifest_generation: manifest.generation,
        manifest_etag: snapshot.manifest_etag.clone(),
        journal_state_digest: snapshot.journal.state_digest.clone(),
        pack_index_hash: manifest.pack_index_hash.clone(),
        git_validation_digest: manifest.git_validation_digest.clone(),
        commit_graph_hash: manifest.commit_graph_hash.clone(),
        path_state_hash: manifest.path_state_hash.clone(),
        head_ref: manifest.head.as_bytes().to_vec(),
    };
    let canonical = serde_json::to_vec(&source)?;
    source.source_token = blake3::hash(&canonical).to_hex().to_string();
    Ok(source)
}

pub(crate) struct CachedSource {
    verified: Instant,
    source_token: String,
}

pub(crate) async fn current_source(
    repository: &crate::repository::Repository,
    server: &crate::server::Server,
    cancellation: &CancellationToken,
) -> crate::Result<projection::SourceIdentity> {
    current_source_within(
        repository,
        server,
        crate::repository::BROWSE_PROBE_INTERVAL,
        cancellation,
    )
    .await
}

/// Validate the source of a snapshot verified within `window`, probing when it is older.
pub(crate) async fn current_source_within(
    repository: &crate::repository::Repository,
    server: &crate::server::Server,
    window: std::time::Duration,
    cancellation: &CancellationToken,
) -> crate::Result<projection::SourceIdentity> {
    let opened = repository.open_within(server, window, cancellation).await?;
    validate_source(repository, &opened.source, cancellation).await?;
    Ok(opened.source)
}

pub(crate) async fn validate_source(
    repository: &crate::repository::Repository,
    source: &projection::SourceIdentity,
    cancellation: &CancellationToken,
) -> crate::Result<()> {
    let mut cached = tokio::select! {
        biased;
        () = cancellation.cancelled() => return Err(crab_remote_git::Error::Cancelled.into()),
        cached = repository.projection_source.lock() => cached,
    };
    // Foreground attribution and background probes share proof for the captured
    // source; a second open could validate a newer snapshot than the reader.
    if cached.as_ref().is_some_and(|previous| {
        previous.source_token == source.source_token
            && previous.verified.elapsed() < crate::integrity::SCRUB_INTERVAL
    }) {
        return Ok(());
    }
    tokio::select! {
        biased;
        () = cancellation.cancelled() => return Err(crab_remote_git::Error::Cancelled.into()),
        result = async {
            if let Some(hash) = source.path_state_hash.as_deref() {
                crab_metadata::path_state::load_path_state_descriptor(
                    &repository.store,
                    &repository.layout,
                    hash,
                    crab_metadata::path_state::DEFAULT_MAX_PATH_STATE_BYTES,
                )
                .await
                .map_err(path_state_error)?;
            }
            Ok::<_, crate::Error>(())
        } => result?,
    }
    *cached = Some(CachedSource {
        verified: Instant::now(),
        source_token: source.source_token.clone(),
    });
    Ok(())
}

fn path_state_error(error: crab_metadata::error::MetadataError) -> crate::Error {
    use crab_metadata::error::MetadataError;
    match error {
        MetadataError::CorruptObject { .. }
        | MetadataError::Storage {
            source:
                crab_storage::StorageError::CorruptObject { .. }
                | crab_storage::StorageError::NotFound { .. },
        } => crab_remote_git::Error::Corrupt {
            stage: crab_remote_git::CorruptionStage::PathState,
        }
        .into(),
        error => crab_remote_git::Error::Metadata(error).into(),
    }
}

pub(crate) async fn state(
    client: &CellClient,
    repository_id: Uuid,
) -> crate::Result<projection::ProjectionStateView> {
    let cell = client.repository(repository_id)?;
    cell.client
        .query::<projection::GetProjectionState>(&cell.target, None, projection::ProjectionState)
        .await
        .map(|observed| observed.output)
        .map_err(crate::Error::Cell)
}

pub(crate) async fn attribution(
    client: &CellClient,
    repository_id: Uuid,
    source_token: &str,
    commit_oid: &[u8],
    paths: Vec<Vec<u8>>,
) -> crate::Result<projection::AttributionResponse> {
    let batches = attribution_batches(source_token, commit_oid, paths)?;
    let cell = client.repository(repository_id)?;
    let target = cell.target;
    let mut items = Vec::new();
    for paths in batches {
        let input = serde_json::to_vec(&projection::AttributionQuery {
            source_token: source_token.to_owned(),
            commit_oid: commit_oid.to_vec(),
            paths,
        })?;
        let observed = cell
            .client
            .query::<projection::GetProjectionAttribution>(&target, None, input)
            .await
            .map_err(crate::Error::Cell)?;
        let response: projection::AttributionResponse =
            serde_json::from_slice(&observed.output).map_err(crate::Error::Json)?;
        if response.state != "ready" {
            return Ok(response);
        }
        items.extend(response.items);
    }
    Ok(projection::AttributionResponse {
        state: "ready".to_owned(),
        items,
    })
}

fn attribution_batches(
    source_token: &str,
    commit_oid: &[u8],
    paths: Vec<Vec<u8>>,
) -> crate::Result<Vec<Vec<Vec<u8>>>> {
    let mut batches = Vec::new();
    let mut current = Vec::new();
    for path in paths {
        let mut candidate = current.clone();
        candidate.push(path.clone());
        let encoded = serde_json::to_vec(&projection::AttributionQuery {
            source_token: source_token.to_owned(),
            commit_oid: commit_oid.to_vec(),
            paths: candidate.clone(),
        })?;
        if encoded.len() > MAX_ATTRIBUTION_QUERY_BYTES && !current.is_empty() {
            batches.push(current);
            current = vec![path];
            let single = serde_json::to_vec(&projection::AttributionQuery {
                source_token: source_token.to_owned(),
                commit_oid: commit_oid.to_vec(),
                paths: current.clone(),
            })?;
            if single.len() > MAX_ATTRIBUTION_QUERY_BYTES {
                return Err(crate::Error::Config(
                    "one path exceeds the projection query limit",
                ));
            }
        } else if encoded.len() > MAX_ATTRIBUTION_QUERY_BYTES {
            return Err(crate::Error::Config(
                "one path exceeds the projection query limit",
            ));
        } else {
            current = candidate;
        }
    }
    if current.is_empty() && batches.is_empty() {
        batches.push(Vec::new());
    } else if !current.is_empty() {
        batches.push(current);
    }
    Ok(batches)
}

/// The building Cell epoch every batch of one projection build is bound to.
struct Epoch<'a> {
    client: &'a CellClient,
    target: &'a Uuid,
    source: &'a [u8],
    id: u64,
    metrics: &'a crate::metrics::Metrics,
}

impl Epoch<'_> {
    async fn apply(&self, operation: u8) -> crate::Result<projection::ProjectionAck> {
        apply_batch(
            self.client,
            self.target,
            operation,
            self.id,
            self.source,
            Vec::new(),
        )
        .await
    }

    async fn send<T: serde::Serialize>(
        &self,
        operation: u8,
        rows: usize,
        value: &T,
    ) -> crate::Result<projection::ProjectionAck> {
        let kind = match operation {
            projection::OP_REFS | projection::OP_PROMOTE_WITH_REFS => {
                crate::metrics::ProjectionBatchKind::Refs
            }
            projection::OP_LAYER => crate::metrics::ProjectionBatchKind::Layers,
            _ => return Err(crate::Error::Config("invalid projection batch operation")),
        };
        let payload = serde_json::to_vec(value)?;
        self.metrics
            .record_projection_batch(kind, rows as u64, payload.len() as u64);
        apply_batch(
            self.client,
            self.target,
            operation,
            self.id,
            self.source,
            payload,
        )
        .await
    }
}

/// Make `source` the ready epoch; `None` means the origin moved during the
/// import, otherwise whether retired rows remain to collect.
#[expect(
    clippy::too_many_arguments,
    reason = "the builder keeps origin, Cell, source, metrics, and cancellation boundaries explicit"
)]
async fn build_epoch(
    store: &Store,
    layout: &StoreLayout<Store>,
    options: RepositoryOptions,
    repository: &RemoteGitRepository,
    client: &CellClient,
    target: &Uuid,
    source: &projection::SourceIdentity,
    snapshot: &RepositorySnapshot,
    metrics: &crate::metrics::Metrics,
    cancellation: &CancellationToken,
) -> crate::Result<Option<bool>> {
    let source_bytes = serde_json::to_vec(source)?;
    let index = load_index(store, layout, options, repository, source, metrics).await?;
    let keys = index.as_ref().map_or_else(Vec::new, |(_, reader)| {
        reader
            .descriptor()
            .layers
            .iter()
            .map(|layer| projection::LayerKey {
                hash: layer.hash.clone(),
                base_ordinal: layer.base_ordinal,
                commit_count: layer.commit_count,
                node_count: layer.node_count,
            })
            .collect()
    });
    let (id, layers) = match apply_batch(
        client,
        target,
        projection::OP_BEGIN,
        0,
        &source_bytes,
        serde_json::to_vec(&keys)?,
    )
    .await?
    {
        projection::ProjectionAck::Ready { pending } => return Ok(Some(pending)),
        projection::ProjectionAck::Building { epoch_id, layers } if layers.len() == keys.len() => {
            (epoch_id, layers)
        }
        _ => {
            return Err(crate::Error::Config(
                "projection begin returned an invalid acknowledgement",
            ));
        }
    };
    let epoch = Epoch {
        client,
        target,
        source: &source_bytes,
        id,
        metrics,
    };
    let result = build_epoch_contents(
        store,
        &epoch,
        snapshot,
        &layers,
        index.as_ref(),
        cancellation,
    )
    .await;
    let last_refs = match result {
        Ok(rows) => rows,
        Err(error) => {
            let _ = epoch.apply(projection::OP_SUPERSEDE).await;
            return Err(error);
        }
    };

    let latest = read_snapshot(store, layout).await?;
    let unchanged = latest.journal.transactions.is_empty()
        && source_identity(&latest)?.source_token == source.source_token;
    if !unchanged {
        // The staged epoch is never made visible when direct Git publication
        // advanced the object-store identity during the import.
        metrics.record_projection_superseded();
        epoch.apply(projection::OP_SUPERSEDE).await?;
        return Ok(None);
    }
    let ack = if last_refs.is_empty() {
        epoch.apply(projection::OP_PROMOTE).await?
    } else {
        epoch
            .send(
                projection::OP_PROMOTE_WITH_REFS,
                last_refs.len(),
                &last_refs,
            )
            .await?
    };
    match ack {
        projection::ProjectionAck::Ready { pending } => Ok(Some(pending)),
        _ => Err(crate::Error::Config(
            "projection promotion returned an invalid acknowledgement",
        )),
    }
}

/// Load the commit graph and path-state reader of a non-empty repository.
async fn load_index(
    store: &Store,
    layout: &StoreLayout<Store>,
    options: RepositoryOptions,
    repository: &RemoteGitRepository,
    source: &projection::SourceIdentity,
    metrics: &crate::metrics::Metrics,
) -> crate::Result<Option<(SplitCommitGraph, PathStateReader)>> {
    if repository.refs().is_empty() {
        return Ok(None);
    }
    let graph_hash = source
        .commit_graph_hash
        .as_deref()
        .ok_or(crate::Error::Config(
            "non-empty repository has no commit graph descriptor",
        ))?;
    let path_hash = source
        .path_state_hash
        .as_deref()
        .ok_or(crate::Error::Config(
            "non-empty repository has no path-state descriptor",
        ))?;
    metrics.record_projection_origin_read(crate::metrics::ProjectionOriginReadKind::Graph);
    let graph = load_split_commit_graph(
        store,
        layout,
        graph_hash,
        options.object_limits().max_commit_graph_bytes,
    )
    .await
    .map_err(metadata_error)?;
    let reader = PathStateReader::load(
        store,
        layout,
        path_hash,
        crab_metadata::split_commit_graph::CommitGraphView::Materialized(&graph),
        options.object_limits().max_path_state_bytes,
    )
    .await
    .map_err(metadata_error)?;
    Ok(Some((graph, reader)))
}

async fn build_epoch_contents(
    store: &Store,
    epoch: &Epoch<'_>,
    snapshot: &RepositorySnapshot,
    layers: &[projection::LayerSlot],
    index: Option<&(SplitCommitGraph, PathStateReader)>,
    cancellation: &CancellationToken,
) -> crate::Result<Vec<projection::RefRow>> {
    // Hold one bounded batch for the promotion after the origin recheck.
    // Larger snapshots still stream the earlier batches at the same limit.
    let mut refs = reference_rows(snapshot)?;
    let split = refs.len().saturating_sub(1) / REF_BATCH * REF_BATCH;
    let last_refs = refs.split_off(split);
    for batch in refs.chunks(REF_BATCH) {
        epoch.send(projection::OP_REFS, batch.len(), &batch).await?;
    }
    if let Some((graph, reader)) = index {
        // Ready layers are shared with earlier epochs.
        for position in (0..layers.len()).filter(|position| !layers[*position].ready) {
            import_layer(store, graph, reader, epoch, layers, position, cancellation).await?;
        }
    }
    Ok(last_refs)
}

/// One projected row, sized before it joins a batch.
enum Row {
    Node(projection::NodeRow),
    Edge(projection::EdgeRow),
    Commit(projection::CommitRow),
}

/// Stream one verified path-state layer into its Cell layer, then seal it.
async fn import_layer(
    store: &Store,
    graph: &SplitCommitGraph,
    reader: &PathStateReader,
    epoch: &Epoch<'_>,
    layers: &[projection::LayerSlot],
    position: usize,
    cancellation: &CancellationToken,
) -> crate::Result<()> {
    // Path-state references name descriptor positions at or below this layer;
    // the Cell keys them by the layer projected at that position.
    let chain = &layers[..=position];
    let resolve = |reference: PathStateNodeRef| {
        chain
            .get(reference.layer as usize)
            .map(|slot| (slot.layer_id, reference.index))
            .ok_or(crate::Error::Config(
                "path-state reference leaves its layer chain",
            ))
    };
    let mut batch = projection::LayerBatch {
        layer_id: chain[position].layer_id,
        nodes: Vec::new(),
        edges: Vec::new(),
        commits: Vec::new(),
        seal: None,
    };
    let mut seal = projection::LayerSeal {
        commits: 0,
        nodes: 0,
        edges: 0,
    };
    let empty = serde_json::to_vec(&projection::LayerBatch {
        seal: Some(seal),
        ..batch.clone()
    })?
    .len();
    let mut bytes = empty;
    let mut scan = reader
        .scan(store, graph, position..position + 1)
        .map_err(metadata_error)?;
    loop {
        let item = tokio::select! {
            biased;
            () = cancellation.cancelled() => return Err(crab_remote_git::Error::Cancelled.into()),
            item = scan.next() => item.map_err(metadata_error)?,
        };
        let Some(item) = item else {
            break;
        };
        // Projection attributes visible entries. Retained deletion history
        // (reset values) stays with canonical history reads.
        let row = match item {
            PathStateItem::Node {
                reference, value, ..
            } => {
                seal.nodes += 1;
                Row::Node(projection::NodeRow {
                    node: reference.index,
                    last_change_ordinal: value,
                })
            }
            PathStateItem::Edge {
                parent,
                name,
                child,
            } => {
                seal.edges += 1;
                let (child_layer, child_node) = resolve(child)?;
                Row::Edge(projection::EdgeRow {
                    node: parent.index,
                    component: name.to_vec(),
                    child_layer,
                    child_node,
                })
            }
            PathStateItem::Record { ordinal, record } => {
                seal.commits += 1;
                let (root_layer, root_node) = resolve(record.root)?;
                Row::Commit(commit_row(ordinal, &record, root_layer, root_node))
            }
        };
        let (size, full) = match &row {
            Row::Node(row) => (
                serde_json::to_vec(row)?.len(),
                batch.nodes.len() == projection::MAX_BATCH_ROWS,
            ),
            Row::Edge(row) => (
                serde_json::to_vec(row)?.len(),
                batch.edges.len() == projection::MAX_BATCH_EDGES,
            ),
            Row::Commit(row) => (
                serde_json::to_vec(row)?.len(),
                batch.commits.len() == projection::MAX_BATCH_ROWS,
            ),
        };
        if empty + size + 1 > MAX_BATCH_PAYLOAD_BYTES {
            return Err(crate::Error::Config(
                "one projection row exceeds the projection wire limit",
            ));
        }
        if full || bytes + size + 1 > MAX_BATCH_PAYLOAD_BYTES {
            epoch
                .send(projection::OP_LAYER, layer_rows(&batch), &batch)
                .await?;
            batch.nodes.clear();
            batch.edges.clear();
            batch.commits.clear();
            bytes = empty;
        }
        bytes += size + 1;
        match row {
            Row::Node(row) => batch.nodes.push(row),
            Row::Edge(row) => batch.edges.push(row),
            Row::Commit(row) => batch.commits.push(row),
        }
    }
    batch.seal = Some(seal);
    epoch
        .send(projection::OP_LAYER, layer_rows(&batch), &batch)
        .await
        .map(drop)
}

fn layer_rows(batch: &projection::LayerBatch) -> usize {
    batch.nodes.len() + batch.edges.len() + batch.commits.len()
}

fn check_cancelled(cancellation: &CancellationToken) -> crate::Result<()> {
    if cancellation.is_cancelled() {
        return Err(crate::Error::Remote(crab_remote_git::Error::Cancelled));
    }
    Ok(())
}

fn reference_rows(snapshot: &RepositorySnapshot) -> crate::Result<Vec<projection::RefRow>> {
    snapshot
        .manifest
        .refs
        .iter()
        .filter(|(name, _)| !crate::git::actions_event_ref(name))
        .map(|(name, oid)| {
            Ok(projection::RefRow {
                name: name.as_bytes().to_vec(),
                target_oid: decode_sha1(oid)?,
                peeled_oid: snapshot
                    .manifest
                    .peeled_refs
                    .get(name)
                    .map(|oid| decode_sha1(oid))
                    .transpose()?,
            })
        })
        .collect()
}

fn commit_row(
    ordinal: u32,
    record: &PathStateRecord,
    root_layer: u64,
    root_node: u32,
) -> projection::CommitRow {
    let message = &record.message;
    projection::CommitRow {
        ordinal,
        oid: record.oid.to_vec(),
        author_name: record.author.clone(),
        author_time: record.author_seconds,
        message_preview: message[..message.len().min(MAX_MESSAGE_PREVIEW_BYTES)].to_vec(),
        root_layer,
        root_node,
    }
}

async fn apply_batch(
    client: &CellClient,
    target: &Uuid,
    operation: u8,
    epoch: u64,
    source: &[u8],
    payload: Vec<u8>,
) -> crate::Result<projection::ProjectionAck> {
    let input = projection::ProjectionBatch {
        operation,
        epoch_id: epoch,
        source: source.to_vec(),
        payload,
    };
    let committed: Committed<projection::ProjectionAck> = client
        .command::<projection::ApplyProjectionBatch>(target, mutation_identity()?, input)
        .await
        .map_err(crate::Error::Cell)?;
    Ok(committed.output)
}

fn mutation_identity() -> crate::Result<MutationIdentity> {
    let now_ms = crate::cells::unix_now_ms()?;
    let expires_at_ms = now_ms
        .checked_add(60_000)
        .ok_or(crate::Error::Config("projection request expiry overflowed"))?;
    Ok(MutationIdentity {
        request_id: Uuid::now_v7(),
        issued_at_ms: now_ms,
        expires_at_ms,
    })
}

fn decode_sha1(value: &str) -> crate::Result<Vec<u8>> {
    if value.len() != 40 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(crate::Error::Config("manifest ref is not a SHA-1"));
    }
    (0..40)
        .step_by(2)
        .map(|index| {
            u8::from_str_radix(&value[index..index + 2], 16)
                .map_err(|_| crate::Error::Config("manifest ref is not a SHA-1"))
        })
        .collect()
}

async fn read_snapshot(
    _store: &Store,
    layout: &StoreLayout<Store>,
) -> crate::Result<RepositorySnapshot> {
    open_view(layout).await?.git_snapshot().map_err(Into::into)
}

pub(crate) async fn open_view(
    layout: &StoreLayout<Store>,
) -> crate::Result<crab_read::capsule_protocol::CapsuleRepositoryView> {
    let (capture, indexes) = capture(layout, None).await?;
    Ok(capture
        .git_view(super::GIT_VIEW_LIMITS)
        .await?
        .with_browse_indexes(indexes))
}

pub(super) async fn capture(
    layout: &StoreLayout<Store>,
    recent: Option<&crab_metadata::capsule_protocol::CommittedActivations>,
) -> crate::Result<(
    crab_read::capsule_protocol::CapsuleRepositoryCapture,
    Option<crab_metadata::capsule_protocol::BrowseIndexes>,
)> {
    let refs = async {
        let root = crab_metadata::capsule_protocol::load_root(layout)
            .await
            .map_err(metadata_error)?;
        crab_read::capsule_protocol::CapsuleRepositoryCapture::capture(layout.clone(), root, recent)
            .await
            .map_err(crate::Error::from)
    };
    // The index record names its own state digest, so its GET can overlap
    // ref capture. Both reader reuse and construction check that digest.
    tokio::try_join!(refs, load_browse_indexes(layout))
}

async fn load_browse_indexes(
    layout: &StoreLayout<Store>,
) -> crate::Result<Option<crab_metadata::capsule_protocol::BrowseIndexes>> {
    crab_metadata::capsule_protocol::load_browse_indexes(layout)
        .await
        .map_err(|error| match &error {
            crab_metadata::error::MetadataError::CorruptObject { .. }
            | crab_metadata::error::MetadataError::BrowseIndexRecord { .. }
            | crab_metadata::error::MetadataError::Storage {
                source: crab_storage::StorageError::CorruptObject { .. },
            } => crate::Error::BrowseIndexes(Box::new(error)),
            _ => metadata_error(error),
        })
}

fn metadata_error(error: crab_metadata::error::MetadataError) -> crate::Error {
    crate::Error::Settings {
        source: Box::new(error),
    }
}

#[cfg(test)]
#[path = "projection_tests.rs"]
mod tests;
