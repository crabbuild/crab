use super::mutation::COLLECTION_BATCH;
use super::*;
use crate::cells::repository::collaboration::lifecycle::{
    LifecycleStatus, PrepareLifecycleInput, PrepareLifecycleOutcome,
};
use crate::cells::repository::{RepositoryAuthor, projects, result_u64_from_row};
use crate::cells::{MutationIdentity, RepositoryCell, Result};
use cellule::sdk::{NodeOutcome, ShutdownMode};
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

fn refs(count: usize) -> Vec<RefRow> {
    (0..count)
        .map(|n| RefRow {
            name: format!("refs/heads/branch-{n:05}").into_bytes(),
            target_oid: vec![7; 20],
            peeled_oid: None,
        })
        .collect()
}

async fn begin(cell: &RepositoryCell, n: u64) -> u64 {
    let ProjectionAck::Building { epoch_id } = apply(cell, &source(n), OP_BEGIN, 0, vec![]).await
    else {
        panic!("projection source {n} is already ready")
    };
    epoch_id
}

/// Build and promote source `n` with some branches. Returns its epoch.
async fn build(cell: &RepositoryCell, n: u64, branches: usize) -> u64 {
    let epoch = begin(cell, n).await;
    for rows in refs(branches).chunks(MAX_BATCH_ROWS) {
        let rows = serde_json::to_vec(rows).unwrap();
        apply(cell, &source(n), OP_REFS, epoch, rows).await;
    }
    apply(cell, &source(n), OP_PROMOTE, epoch, vec![]).await;
    epoch
}

/// Run one collection step and return whether retired rows remain.
async fn collect_once(cell: &RepositoryCell, n: u64) -> bool {
    let ProjectionAck::Collected { pending } = apply(cell, &source(n), OP_COLLECT, 0, vec![]).await
    else {
        panic!("collection returned another acknowledgement")
    };
    pending
}

/// Id, state and number of refs of each epoch.
type Epochs = Vec<(u64, String, u64)>;
type Tables = Vec<String>;

pub(crate) struct Inspect;

impl Read for Inspect {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 65_501;
    type Input = ();
    type Output = (Epochs, Tables);

    fn execute(context: &mut Transaction<'_>, (): ()) -> Result<Self::Output> {
        let epochs = context.query(
            "SELECT epoch_id,state,(SELECT COUNT(*) FROM git_projection_refs r WHERE r.epoch_id=e.epoch_id) FROM git_projection_epochs e ORDER BY epoch_id",
            &[],
        )?;
        let number = |row: &[SqlValue], column| optional_u64(row, column).map(Option::unwrap);
        let epochs = epochs
            .rows
            .iter()
            .map(|row| Ok((number(row, 0)?, result_text(row, 1)?, number(row, 2)?)))
            .collect::<Result<_>>()?;
        let tables = context.query(
            "SELECT name FROM sqlite_master WHERE type='table' AND name GLOB 'git_*' ORDER BY name",
            &[],
        )?;
        let tables = tables
            .rows
            .iter()
            .map(|row| result_text(row, 0))
            .collect::<Result<_>>()?;
        Ok((epochs, tables))
    }
}

async fn inspect(cell: &RepositoryCell) -> (Epochs, Tables) {
    cell.client
        .query::<Inspect>(&cell.target, None, ())
        .await
        .unwrap()
        .output
}

fn refs_held(epochs: &Epochs) -> u64 {
    epochs.iter().map(|epoch| epoch.2).sum()
}

/// Tables of the current layout.
const CURRENT: [&str; 3] = [
    "git_projection_epochs",
    "git_projection_refs",
    "git_projection_state",
];

/// Add what released versions copied into the first epoch of a Cell.
pub(crate) struct Released;

impl Mutation for Released {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 65_507;
    type Input = ();
    type Output = ();

    fn execute(context: &mut Transaction<'_>, (): ()) -> Result<MutationResult<()>> {
        context.install_schema(include_str!("tests/released.sql"))?;
        Ok(MutationResult::Success(()))
    }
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
async fn a_refused_promotion_keeps_none_of_its_refs() {
    let directory = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let repository = Uuid::now_v7();
    let (started, cell) = start(directory.path(), address, repository).await;
    let epoch = begin(&cell, 1).await;
    let source = source(1);
    let promote = |branches| {
        let rows = serde_json::to_vec(&refs(branches)).unwrap();
        submit(&cell, &source, OP_PROMOTE_WITH_REFS, epoch, rows)
    };
    assert!(promote(MAX_BATCH_ROWS + 1).await.is_err());
    assert_eq!(inspect(&cell).await.0, [(epoch, "building".into(), 0)]);
    promote(MAX_BATCH_ROWS).await.unwrap();
    assert_eq!(
        inspect(&cell).await.0,
        [(epoch, "ready".into(), MAX_BATCH_ROWS as u64)]
    );
    started.node.shutdown(ShutdownMode::Preserve).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn collection_is_bounded_resumable_and_never_revives_a_collecting_epoch() {
    let directory = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let repository = Uuid::now_v7();
    let (started, cell) = start(directory.path(), address, repository).await;
    let project = project(&cell).await;
    let before = planning(&cell, project).await;
    let retired = build(&cell, 1, 2 * COLLECTION_BATCH).await;
    let kept = build(&cell, 2, 1).await;
    // This promotion takes the first step on the epoch that leaves the kept set.
    let newest = build(&cell, 3, 1).await;
    let held = (2 * COLLECTION_BATCH) as u64;
    assert_eq!(
        inspect(&cell).await.0,
        [
            (retired, "collecting".into(), held - COLLECTION_BATCH as u64),
            (kept, "ready".into(), 1),
            (newest, "ready".into(), 1),
        ]
    );
    // Returning to the retired source builds another epoch instead of reviving
    // the one that lacks some of its refs.
    let returned = build(&cell, 1, 3).await;
    assert_ne!(returned, retired);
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
        let previous = refs_held(&inspect(&cell).await.0);
        let pending = collect_once(&cell, 1).await;
        let now = refs_held(&inspect(&cell).await.0);
        assert!(previous - now <= COLLECTION_BATCH as u64);
        if !pending {
            break;
        }
    }
    assert_eq!(
        inspect(&cell).await.0,
        [(newest, "ready".into(), 1), (returned, "ready".into(), 3)]
    );
    assert_eq!(planning(&cell, project).await, before);
    restored
        .node
        .shutdown(ShutdownMode::Preserve)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn collection_drops_what_released_versions_copied_one_table_at_a_time() {
    let directory = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let repository = Uuid::now_v7();
    let (started, cell) = start(directory.path(), address, repository).await;
    let project = project(&cell).await;
    let before = planning(&cell, project).await;
    build(&cell, 1, 1).await;
    cell.client
        .command::<Released>(&cell.target, identity(), ())
        .await
        .unwrap();
    let released = inspect(&cell).await.1.len();
    assert_eq!(released, CURRENT.len() + 9);
    let kept = build(&cell, 2, 1).await;
    let newest = build(&cell, 3, 1).await;
    // Every promotion takes one step. Other nodes can go on from there.
    let checkpoint = inspect(&cell).await;
    assert_eq!(checkpoint.1.len(), released - 2);
    started.node.shutdown(ShutdownMode::Preserve).await.unwrap();
    let restored = crate::cells::runtime::test_node(directory.path(), address).await;
    let cell = restored.client.repository(repository).unwrap();
    assert_eq!(inspect(&cell).await, checkpoint);
    loop {
        let previous = inspect(&cell).await.1.len();
        let pending = collect_once(&cell, 3).await;
        assert!(previous - inspect(&cell).await.1.len() <= 1);
        if !pending {
            break;
        }
    }
    let (epochs, tables) = inspect(&cell).await;
    assert_eq!(tables, CURRENT);
    assert_eq!(
        epochs,
        [(kept, "ready".into(), 1), (newest, "ready".into(), 1)]
    );
    assert_eq!(planning(&cell, project).await, before);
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
    build(&cell, 1, 1).await;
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
