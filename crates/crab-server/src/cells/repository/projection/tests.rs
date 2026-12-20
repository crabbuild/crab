use super::mutation::COLLECTION_BATCH;
use super::*;
use crate::cells::repository::collaboration::lifecycle::{
    LifecycleStatus, PrepareLifecycleInput, PrepareLifecycleOutcome,
};
use crate::cells::repository::{RepositoryAuthor, projects, result_u64_from_row};
use crate::cells::{MutationIdentity, RepositoryCell, Result};
use cellar::sdk::{NodeOutcome, ShutdownMode};
use uuid::Uuid;

fn identity() -> MutationIdentity {
    crate::app::mutation_identity().unwrap()
}

fn source(n: u64) -> SourceIdentity {
    SourceIdentity {
        source_token: format!("source-{n}"),
        manifest_generation: n,
        manifest_etag: format!("etag-{n}"),
        journal_state_digest: format!("state-{n}"),
        pack_index_hash: "pack".into(),
        git_validation_digest: "validation".into(),
        commit_graph_hash: Some("graph".into()),
        path_state_hash: Some("paths".into()),
        head_ref: b"refs/heads/main".to_vec(),
    }
}

async fn submit(
    cell: &RepositoryCell,
    source: &SourceIdentity,
    operation: u8,
    epoch: u64,
    payload: Vec<u8>,
) -> Result<ProjectionAck> {
    cell.client
        .command::<ApplyProjectionBatch>(
            &cell.target,
            identity(),
            ProjectionBatch {
                operation,
                epoch_id: epoch,
                source: serde_json::to_vec(source).unwrap(),
                payload,
            },
        )
        .await
        .map(|committed| committed.output)
}

async fn apply(
    cell: &RepositoryCell,
    source: &SourceIdentity,
    operation: u8,
    epoch: u64,
    payload: Vec<u8>,
) -> ProjectionAck {
    submit(cell, source, operation, epoch, payload)
        .await
        .unwrap()
}

/// Every test layer holds `NODES` nodes and one commit at its position. A
/// layer outlasts one collection step, so collection is observable mid-layer.
const NODES: u32 = COLLECTION_BATCH as u32 + 1;

fn keys(hashes: &[u8]) -> Vec<u8> {
    let keys = hashes
        .iter()
        .enumerate()
        .map(|(position, hash)| LayerKey {
            hash: format!("{hash:02x}").repeat(32),
            base_ordinal: position as u32,
            commit_count: 1,
            node_count: NODES,
        })
        .collect::<Vec<_>>();
    serde_json::to_vec(&keys).unwrap()
}

async fn begin(cell: &RepositoryCell, n: u64, hashes: &[u8]) -> (u64, Vec<LayerSlot>) {
    let ProjectionAck::Building { epoch_id, layers } =
        apply(cell, &source(n), OP_BEGIN, 0, keys(hashes)).await
    else {
        panic!("projection source {n} is already ready")
    };
    (epoch_id, layers)
}

/// Rows of the layer at `position`: files `file-N` under the last node, which
/// also links `parent` to the previous layer's root.
fn rows(layers: &[LayerSlot], position: usize, hash: u8) -> LayerBatch {
    let layer_id = layers[position].layer_id;
    let root = NODES - 1;
    let mut edges = (0..root)
        .map(|node| EdgeRow {
            node: root,
            component: format!("file-{node}").into_bytes(),
            child_layer: layer_id,
            child_node: node,
        })
        .collect::<Vec<_>>();
    if let Some(parent) = position.checked_sub(1) {
        edges.push(EdgeRow {
            node: root,
            component: b"parent".to_vec(),
            child_layer: layers[parent].layer_id,
            child_node: root,
        });
    }
    LayerBatch {
        layer_id,
        nodes: (0..NODES)
            .map(|node| NodeRow {
                node,
                last_change_ordinal: Some(position as u32),
            })
            .collect(),
        seal: Some(LayerSeal {
            commits: 1,
            nodes: NODES,
            edges: edges.len() as u64,
        }),
        edges,
        commits: vec![CommitRow {
            ordinal: position as u32,
            oid: vec![hash; 20],
            author_name: format!("Layer {hash}").into_bytes(),
            author_time: 0,
            message_preview: vec![],
            root_layer: layer_id,
            root_node: root,
        }],
    }
}

/// Split a layer into import batches; the last carries its commit and seal.
fn split(layer: &LayerBatch) -> Vec<LayerBatch> {
    let mut nodes = layer.nodes.chunks(MAX_BATCH_ROWS);
    let mut edges = layer.edges.chunks(MAX_BATCH_EDGES);
    let parts = nodes.len().max(edges.len());
    (1..=parts)
        .map(|part| {
            let last = part == parts;
            LayerBatch {
                layer_id: layer.layer_id,
                nodes: nodes.next().unwrap_or_default().to_vec(),
                edges: edges.next().unwrap_or_default().to_vec(),
                commits: if last { layer.commits.clone() } else { vec![] },
                seal: layer.seal.filter(|_| last),
            }
        })
        .collect()
}

async fn import(
    cell: &RepositoryCell,
    n: u64,
    epoch: u64,
    layers: &[LayerSlot],
    position: usize,
    hash: u8,
) {
    for batch in split(&rows(layers, position, hash)) {
        apply(
            cell,
            &source(n),
            OP_LAYER,
            epoch,
            serde_json::to_vec(&batch).unwrap(),
        )
        .await;
    }
}

/// Build and promote source `n` over the layer chain `hashes`.
async fn build(cell: &RepositoryCell, n: u64, hashes: &[u8]) -> (u64, Vec<LayerSlot>) {
    let (epoch, layers) = begin(cell, n, hashes).await;
    for (position, slot) in layers.iter().enumerate() {
        if !slot.ready {
            import(cell, n, epoch, &layers, position, hashes[position]).await;
        }
    }
    apply(cell, &source(n), OP_PROMOTE, epoch, vec![]).await;
    (epoch, layers)
}

async fn attribute(cell: &RepositoryCell, n: u64, hash: u8, paths: &[&str]) -> Vec<Vec<u8>> {
    let query = AttributionQuery {
        source_token: source(n).source_token,
        commit_oid: vec![hash; 20],
        paths: paths.iter().map(|path| path.as_bytes().to_vec()).collect(),
    };
    let reply = cell
        .client
        .query::<GetProjectionAttribution>(&cell.target, None, serde_json::to_vec(&query).unwrap())
        .await
        .unwrap()
        .output;
    let reply: AttributionResponse = serde_json::from_slice(&reply).unwrap();
    assert_eq!(reply.state, "ready");
    reply.items.into_iter().map(|item| item.author).collect()
}

type Epochs = Vec<(u64, String, Vec<u64>)>;
type Layers = Vec<(u64, String, [u64; 3])>;

pub(crate) struct Inspect;

impl Read for Inspect {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 65_501;
    type Input = ();
    type Output = (Epochs, Layers);

    fn execute(context: &mut Transaction<'_>, (): ()) -> Result<Self::Output> {
        let id = |row: &[SqlValue]| optional_u64(row, 0).map(Option::unwrap);
        let mut epochs = vec![];
        for row in context
            .query(
                "SELECT epoch_id,state FROM git_projection_epochs ORDER BY epoch_id",
                &[],
            )?
            .rows
        {
            let epoch = id(&row)?;
            let members = context
                .query(
                    "SELECT layer_id FROM git_projection_epoch_layers WHERE epoch_id=? ORDER BY position",
                    &[integer(epoch)?],
                )?
                .rows
                .iter()
                .map(|row| id(row))
                .collect::<Result<_>>()?;
            epochs.push((epoch, result_text(&row, 1)?, members));
        }
        let mut layers = vec![];
        for row in context
            .query(
                "SELECT layer_id,state FROM git_projection_layers ORDER BY layer_id",
                &[],
            )?
            .rows
        {
            let layer = id(&row)?;
            let mut counts = [0; 3];
            for (count, table) in counts.iter_mut().zip([
                "git_projection_commits",
                "git_projection_nodes",
                "git_projection_edges",
            ]) {
                *count = result_u64(
                    &[context.query(
                        &format!("SELECT COUNT(*) FROM {table} WHERE layer_id=?"),
                        &[integer(layer)?],
                    )?],
                    0,
                    0,
                )?;
            }
            layers.push((layer, result_text(&row, 1)?, counts));
        }
        Ok((epochs, layers))
    }
}

pub(crate) async fn inspect(cell: &RepositoryCell) -> (Epochs, Layers) {
    cell.client
        .query::<Inspect>(&cell.target, None, ())
        .await
        .unwrap()
        .output
}

fn rows_held(state: &(Epochs, Layers)) -> u64 {
    state.1.iter().flat_map(|layer| layer.2).sum()
}

async fn project(cell: &RepositoryCell) -> Uuid {
    let project = Uuid::now_v7();
    cell.client
        .command::<projects::Change>(
            &cell.target,
            identity(),
            projects::Request {
                request_id: Uuid::now_v7(),
                actor: RepositoryAuthor {
                    issuer: "https://identity.test".into(),
                    subject: "alice".into(),
                    name: "Alice".into(),
                },
                can_write: true,
                can_triage: false,
                issue_type: None,
                command: projects::Command::Create {
                    id: project,
                    name: "Canonical planning".into(),
                    template: "kanban".into(),
                },
                cancel: false,
            },
        )
        .await
        .unwrap();
    project
}

async fn planning(cell: &RepositoryCell, id: Uuid) -> projects::Project {
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        cell.client
            .query::<projects::GetProject>(&cell.target, None, id),
    )
    .await
    .unwrap()
    .unwrap()
    .output
    .unwrap()
}

/// Start a node holding one initialized repository Cell.
async fn start(
    directory: &std::path::Path,
    address: std::net::SocketAddr,
    repository: Uuid,
) -> (crate::cells::runtime::RunningCells, RepositoryCell) {
    let started = crate::cells::runtime::test_node(directory, address).await;
    started.client.initialize(repository).await.unwrap();
    let cell = started.client.repository(repository).unwrap();
    (started, cell)
}

#[tokio::test(flavor = "multi_thread")]
async fn epochs_share_layers_and_import_only_new_ones() {
    let directory = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let repository = Uuid::now_v7();
    let (started, cell) = start(directory.path(), address, repository).await;
    let (_, first) = build(&cell, 1, &[0xa]).await;
    let (_, second) = begin(&cell, 2, &[0xa, 0xb]).await;
    assert_eq!(
        second[0],
        LayerSlot {
            ready: true,
            ..first[0]
        }
    );
    assert!(!second[1].ready);
    let (epoch, _) = build(&cell, 2, &[0xa, 0xb]).await;
    let (epochs, layers) = inspect(&cell).await;
    assert_eq!(
        epochs.last().unwrap().2,
        vec![first[0].layer_id, second[1].layer_id]
    );
    assert_eq!(
        layers,
        vec![
            (
                first[0].layer_id,
                "ready".into(),
                [1, NODES.into(), u64::from(NODES) - 1]
            ),
            (
                second[1].layer_id,
                "ready".into(),
                [1, NODES.into(), NODES.into()]
            ),
        ]
    );
    assert_eq!(epochs.last().unwrap().0, epoch);
    // A newer layer's root reaches unchanged files through the shared layer.
    assert_eq!(
        attribute(&cell, 2, 0xb, &["file-7", "parent/file-5"]).await,
        vec![b"Layer 11".to_vec(), b"Layer 10".to_vec()]
    );
    started.node.shutdown(ShutdownMode::Preserve).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn layer_imports_reject_foreign_references_and_incomplete_seals() {
    let directory = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let repository = Uuid::now_v7();
    let (started, cell) = start(directory.path(), address, repository).await;
    let (epoch, layers) = begin(&cell, 1, &[0xa, 0xb]).await;
    let send = |batch: LayerBatch| {
        let cell = &cell;
        async move {
            submit(
                cell,
                &source(1),
                OP_LAYER,
                epoch,
                serde_json::to_vec(&batch).unwrap(),
            )
            .await
        }
    };
    let mut first = rows(&layers, 0, 0xa);
    let later = LayerBatch {
        nodes: vec![],
        edges: vec![EdgeRow {
            child_layer: layers[1].layer_id,
            ..first.edges[0].clone()
        }],
        commits: vec![],
        seal: None,
        ..first.clone()
    };
    assert!(send(later).await.is_err(), "an edge reached a later layer");
    let missing = first.nodes.pop().unwrap();
    let mut parts = split(&first);
    let sealed = parts.pop().unwrap();
    for part in parts {
        send(part).await.unwrap();
    }
    assert!(send(sealed.clone()).await.is_err(), "a node was missing");
    let mut child = split(&rows(&layers, 1, 0xb));
    let child_sealed = child.pop().unwrap();
    for part in child {
        send(part).await.unwrap();
    }
    assert!(
        send(child_sealed.clone()).await.is_err(),
        "the parent was unsealed"
    );
    let refs = [RefRow {
        name: b"refs/heads/main".to_vec(),
        target_oid: vec![7; 20],
        peeled_oid: None,
    }];
    let source_identity = source(1);
    let promote = |rows| submit(&cell, &source_identity, OP_PROMOTE_WITH_REFS, epoch, rows);
    assert!(
        promote(serde_json::to_vec(&refs).unwrap()).await.is_err(),
        "layers were unsealed"
    );
    // A rejected seal rolls back its whole batch, so the retry resends it
    // after the missing node.
    send(LayerBatch {
        nodes: vec![missing],
        edges: vec![],
        commits: vec![],
        seal: None,
        ..sealed.clone()
    })
    .await
    .unwrap();
    send(sealed).await.unwrap();
    send(child_sealed).await.unwrap();
    assert!(
        promote(serde_json::to_vec(&vec![refs[0].clone(); MAX_BATCH_ROWS + 1]).unwrap())
            .await
            .is_err()
    );
    assert!(matches!(
        promote(serde_json::to_vec(&refs).unwrap()).await.unwrap(),
        ProjectionAck::Ready { .. }
    ));
    started.node.shutdown(ShutdownMode::Preserve).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn collection_is_bounded_resumable_and_never_revives_a_collecting_layer() {
    let directory = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let repository = Uuid::now_v7();
    let (started, cell) = start(directory.path(), address, repository).await;
    let project = project(&cell).await;
    let before = planning(&cell, project).await;
    let (_, retired) = build(&cell, 1, &[0xa]).await;
    let (_, extended) = build(&cell, 2, &[0xa, 0xb]).await;
    // A compacted chain replaces both layers; the two newest epochs stay.
    build(&cell, 3, &[0xc]).await;
    build(&cell, 4, &[0xc, 0xd]).await;
    let collecting = loop {
        let previous = inspect(&cell).await;
        let ProjectionAck::Collected { pending } =
            apply(&cell, &source(4), OP_COLLECT, 0, vec![]).await
        else {
            panic!("collection returned another acknowledgement")
        };
        assert!(pending);
        let now = inspect(&cell).await;
        assert!(rows_held(&previous) - rows_held(&now) <= COLLECTION_BATCH as u64);
        assert_eq!(planning(&cell, project).await, before);
        if let Some(layer) = now.1.iter().find(|layer| layer.1 == "collecting")
            && layer.0 == retired[0].layer_id
            && layer.2[2] < u64::from(NODES) - 1
        {
            // Children leave first: the extension is gone before its base starts.
            assert!(now.1.iter().all(|row| row.0 != extended[1].layer_id));
            break layer.0;
        }
    };
    // Returning to the retired chain imports a fresh layer instead of
    // reviving partially reclaimed rows.
    let (returned, layers) = begin(&cell, 1, &[0xa]).await;
    assert_ne!(layers[0].layer_id, collecting);
    assert!(!layers[0].ready);
    import(&cell, 1, returned, &layers, 0, 0xa).await;
    apply(&cell, &source(1), OP_PROMOTE, returned, vec![]).await;
    let checkpoint = inspect(&cell).await;
    let NodeOutcome::Stopped(report) = started.node.shutdown(ShutdownMode::Preserve).await.unwrap()
    else {
        panic!("node did not stop")
    };
    assert!(report.cells_drained && !report.drain_timed_out);
    let restored = crate::cells::runtime::test_node(directory.path(), address).await;
    let cell = restored.client.repository(repository).unwrap();
    assert_eq!(inspect(&cell).await, checkpoint);
    loop {
        let previous = inspect(&cell).await;
        let ProjectionAck::Collected { pending } =
            apply(&cell, &source(1), OP_COLLECT, 0, vec![]).await
        else {
            panic!("collection returned another acknowledgement")
        };
        assert!(rows_held(&previous) - rows_held(&inspect(&cell).await) <= COLLECTION_BATCH as u64);
        assert_eq!(planning(&cell, project).await, before);
        if !pending {
            break;
        }
    }
    let (epochs, layers) = inspect(&cell).await;
    assert_eq!(
        epochs
            .iter()
            .map(|epoch| epoch.1.as_str())
            .collect::<Vec<_>>(),
        ["ready", "ready"]
    );
    assert_eq!(layers.len(), 3);
    assert!(
        layers
            .iter()
            .all(|layer| layer.1 == "ready" && layer.0 != collecting)
    );
    assert!(
        !cell
            .client
            .query::<GetProjectionState>(&cell.target, None, ProjectionState)
            .await
            .unwrap()
            .output
            .collection_pending
    );
    assert_eq!(
        attribute(&cell, 1, 0xa, &["file-1"]).await,
        vec![b"Layer 10".to_vec()]
    );
    restored
        .node
        .shutdown(ShutdownMode::Preserve)
        .await
        .unwrap();
}

fn node_hash(n: u32) -> Vec<u8> {
    let mut hash = vec![0; 32];
    hash[..4].copy_from_slice(&n.to_be_bytes());
    hash
}

pub(crate) struct Historical;

impl Mutation for Historical {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 65_500;
    type Input = u32;
    type Output = ();

    fn execute(context: &mut Transaction<'_>, nodes: u32) -> Result<MutationResult<()>> {
        for table in [
            "git_projection_state",
            "git_projection_refs",
            "git_projection_epoch_layers",
            "git_projection_edges",
            "git_projection_nodes",
            "git_projection_commits",
            "git_projection_layers",
            "git_projection_epochs",
        ] {
            context.query(&format!("DROP TABLE {table}"), &[])?;
        }
        context.install_schema(include_str!("tests/previous.sql"))?;
        context.delete_document(preparation::KEY)?;
        for n in 0..nodes {
            context.query(
                "INSERT INTO git_attribution_nodes(node_hash,encoded_bytes) VALUES(?,0)",
                &[SqlValue::Blob(node_hash(n))],
            )?;
            if n > 0 {
                context.query("INSERT INTO git_attribution_edges(parent_hash,component,child_hash) VALUES(?,?,?)", &[SqlValue::Blob(node_hash(0)), SqlValue::Blob(n.to_be_bytes().to_vec()), SqlValue::Blob(node_hash(n))])?;
            }
        }
        Ok(MutationResult::Success(()))
    }
}

pub(crate) struct InspectHistorical;

impl Read for InspectHistorical {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 65_502;
    type Input = ();
    type Output = [u64; 2];

    fn execute(context: &mut Transaction<'_>, (): ()) -> Result<Self::Output> {
        let mut counts = [0; 2];
        for (i, table) in ["git_attribution_nodes", "git_attribution_edges"]
            .iter()
            .enumerate()
        {
            if context
                .query(
                    "SELECT name FROM sqlite_master WHERE type='table' AND name=?",
                    &[SqlValue::Text((*table).into())],
                )?
                .rows
                .is_empty()
            {
                continue;
            }
            counts[i] = result_u64_from_row(
                &context
                    .query(&format!("SELECT COUNT(*) FROM {table}"), &[])?
                    .rows[0],
                0,
            )?;
        }
        Ok(counts)
    }
}

async fn historical_counts(cell: &RepositoryCell) -> [u64; 2] {
    cell.client
        .query::<InspectHistorical>(&cell.target, None, ())
        .await
        .unwrap()
        .output
}

#[tokio::test(flavor = "multi_thread")]
async fn explicit_projection_rebuild_resumes_without_changing_project_data() {
    let directory = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let repository = Uuid::now_v7();
    let started = crate::cells::runtime::test_node(directory.path(), address).await;
    started.client.initialize(repository).await.unwrap();
    let cell = started.client.repository(repository).unwrap();
    let project = project(&cell).await;
    let before = planning(&cell, project).await;
    cell.client
        .command::<Historical>(&cell.target, identity(), 600)
        .await
        .unwrap();
    assert!(
        cell.client
            .query::<GetProjectionState>(&cell.target, None, ProjectionState)
            .await
            .is_err()
    );
    let first = cell
        .client
        .command::<preparation::Prepare>(
            &cell.target,
            identity(),
            PrepareLifecycleInput { version: 0 },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(
        first,
        PrepareLifecycleOutcome::Applied(LifecycleStatus::Migrating {
            version: 1,
            copied: 1
        })
    );
    // Stop with a populated old table halfway through its bounded clearing.
    for version in 1..=3 {
        cell.client
            .command::<preparation::Prepare>(
                &cell.target,
                identity(),
                PrepareLifecycleInput { version },
            )
            .await
            .unwrap();
    }
    assert_eq!(historical_counts(&cell).await, [600, 343]);
    started.node.shutdown(ShutdownMode::Preserve).await.unwrap();
    let restored = crate::cells::runtime::test_node(directory.path(), address).await;
    let cell = restored.client.repository(repository).unwrap();
    let mut state = cell
        .client
        .query::<preparation::GetState>(&cell.target, None, ())
        .await
        .unwrap()
        .output;
    assert_eq!(
        state,
        LifecycleStatus::Migrating {
            version: 4,
            copied: 3
        }
    );
    assert_eq!(historical_counts(&cell).await, [600, 343]);
    while let LifecycleStatus::Migrating { version, .. } = state {
        let previous: u64 = historical_counts(&cell).await.into_iter().sum();
        let outcome = cell
            .client
            .command::<preparation::Prepare>(
                &cell.target,
                identity(),
                PrepareLifecycleInput { version },
            )
            .await
            .unwrap()
            .output;
        let PrepareLifecycleOutcome::Applied(next) = outcome else {
            panic!("preparation conflicted")
        };
        state = next;
        let remaining: u64 = historical_counts(&cell).await.into_iter().sum();
        assert!(previous - remaining <= 256);
        assert_eq!(planning(&cell, project).await, before);
    }
    assert_eq!(planning(&cell, project).await, before);
    build(&cell, 1, &[0xa]).await;
    assert!(
        cell.client
            .query::<GetProjectionState>(&cell.target, None, ProjectionState)
            .await
            .unwrap()
            .output
            .ready_epoch
            .is_some()
    );
    restored
        .node
        .shutdown(ShutdownMode::Preserve)
        .await
        .unwrap();
}
