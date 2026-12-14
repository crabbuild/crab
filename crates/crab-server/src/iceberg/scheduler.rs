//! Private placement RPCs carry only a repository, lease and ordinal. The
//! Repository Cell is the authority for both the task and its completion.
use super::{
    Catalog, CatalogError, Failure,
    dependencies::scan::Metrics,
    query::{self, Logical, Prepared, Worker, busy},
    scan_plan::{BUCKET_BYTES, Operation},
    snapshot::Pinned,
};
use crate::{
    api::read_admission,
    app,
    cells::{
        application::OwnerNode,
        repository::iceberg_query::{Action, Attempt, Inspect, Job, MAX_PART, Part, Select, Stage},
    },
    peer::tls::PeerTlsIdentity,
    repository::Repository,
    server::Server,
};
use axum::{
    Router,
    body::to_bytes,
    extract::{ConnectInfo, Request, State},
    http::StatusCode,
    routing::post,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use cellar::fleet::management::{FleetClient, NodeView, PageRequest};
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use std::{
    sync::{Arc, Weak},
    time::Duration,
};
use tokio::{
    sync::{Mutex, OnceCell},
    time::timeout,
};
use uuid::Uuid;

const ROUTE: &str = "/internal/iceberg/task";
const TARGET: &str = "x-crab-worker-generation";
const REMOTE_TIME: Duration = Duration::from_secs(10);

pub(crate) struct Fleet {
    client: reqwest::Client,
    inventory: Arc<dyn Inventory>,
    node: OwnerNode,
    discovery: Mutex<Weak<OnceCell<Vec<NodeView>>>>,
}

impl Fleet {
    pub(crate) fn new(
        inventory: Arc<dyn Inventory>,
        node: OwnerNode,
        client: reqwest::Client,
    ) -> Self {
        Self {
            inventory,
            node,
            client,
            discovery: Mutex::default(),
        }
    }

    async fn peers(&self) -> Vec<NodeView> {
        // Share only overlapping observations. After the last waiter leaves,
        // a new wave must see current leases, generations and load.
        let wave = {
            let mut pending = self.discovery.lock().await;
            pending.upgrade().unwrap_or_else(|| {
                let wave = Arc::new(OnceCell::new());
                *pending = Arc::downgrade(&wave);
                wave
            })
        };
        wave.get_or_init(|| self.inventory.peers(&self.node.name))
            .await
            .clone()
    }
}

// Keep Cellar's recursive management types out of Server and every HTTP
// future. Scheduling only needs one read-only placement observation.
#[async_trait::async_trait]
pub(crate) trait Inventory: Send + Sync {
    async fn peers(&self, owner: &str) -> Vec<NodeView>;
}

#[async_trait::async_trait]
impl Inventory for FleetClient {
    async fn peers(&self, owner: &str) -> Vec<NodeView> {
        // FleetClient reads the domain clock to judge lease expiry. Public
        // HTTP handlers run outside the node domain, including on retries.
        let domain = cellar::sdk::ExecutionDomain::new(tokio::runtime::Handle::current());
        let listing = self.nodes(PageRequest {
            limit: Some(8),
            ..Default::default()
        });
        let observed = timeout(Duration::from_secs(1), domain.run(listing)).await;
        domain.shutdown().await;
        let Ok(Ok(Ok(mut page))) = observed else {
            return Vec::new();
        };
        page.items.retain(|peer| {
            peer.id != owner
                && peer.lease_current
                && peer.protocol == cellar::peer_auth::PROTOCOL_VERSION
                && peer.load["pressured"] == false
                && peer.load["draining"] != true
                && peer.load["memory_headroom"] != false
        });
        page.items.sort_by_key(|p| {
            p.load["in_use_bytes"]
                .as_u64()
                .or_else(|| p.load["rss_bytes"].as_u64())
                .unwrap_or(u64::MAX)
        });
        page.items.truncate(3);
        page.items
    }
}

#[derive(Serialize, Deserialize, Clone, Copy)]
struct Task {
    repo: Uuid,
    lease: Attempt,
    slot: usize,
}

async fn inspect(
    server: &Server,
    repo: &Repository,
    lease: Attempt,
    select: Select,
) -> Result<Stage, CatalogError> {
    let cell = app::repository_cell(server, repo).map_err(super::app_failure)?;
    app::query_output(
        cell.client
            .query::<Inspect>(&cell.target, None, (lease, select))
            .await,
    )
    .map_err(super::app_failure)?
    .ok_or_else(busy)
}

fn complete(parts: Vec<Option<Part>>) -> Result<Vec<Part>, CatalogError> {
    parts.into_iter().collect::<Option<_>>().ok_or_else(busy)
}

async fn checkpoint(
    catalog: &Catalog,
    task: Task,
    job: &Job,
    mut bytes: &[u8],
    metrics: &[Metrics],
) -> Result<(), CatalogError> {
    let mut buckets = Vec::new();
    if job.exchange.is_some() && task.slot < job.partitions {
        for _ in 0..job.partitions {
            let length = u32::from_le_bytes(*bytes.first_chunk().ok_or_else(busy)?) as usize;
            bytes = &bytes[4..];
            if length > MAX_PART || length > bytes.len() {
                return Err(busy());
            }
            buckets.push(STANDARD.encode(&bytes[..length]));
            bytes = &bytes[length..];
        }
        if !bytes.is_empty() {
            return Err(busy());
        }
    } else {
        if bytes.len() > MAX_PART {
            return Err(CatalogError::BadRequest(
                "Query exceeds the distributed partition budget".into(),
            ));
        }
        buckets.push(STANDARD.encode(bytes));
    }
    let metrics = serde_json::to_string(metrics).map_err(|_| busy())?;
    query::authorize(catalog).await?;
    query::change(
        &catalog.server,
        &catalog.repository,
        task.lease,
        Action::Complete {
            slot: task.slot,
            buckets,
            metrics,
        },
    )
    .await?;
    Ok(())
}

async fn scan(
    catalog: &Catalog,
    mut prepared: Prepared,
    job: &Job,
    task: Task,
) -> Result<Output, CatalogError> {
    if prepared.fingerprint()? != job.fingerprint || task.slot >= job.partitions {
        return Err(busy());
    }
    for input in &mut prepared.inputs {
        input.scan.partition(task.slot, job.partitions);
    }
    // Hold the reservation through worker exit. Only the server chooses
    // the scratch root, and the worker opens anonymous files beneath it.
    let scratch;
    let operation = if job.exchange.is_some() {
        scratch = catalog
            .server
            .local_staging
            .create(
                (BUCKET_BYTES * job.partitions) as u64,
                &catalog.server.cancellation,
            )
            .await
            .map_err(|_| busy())?;
        Operation::Map {
            directory: scratch.path().to_owned(),
            partitions: job.partitions,
        }
    } else {
        Operation::Execute
    };
    let bytes = prepared
        .plan
        .worker
        .execute(catalog, &mut prepared.inputs, operation)
        .await?;
    let metrics = prepared
        .inputs
        .into_iter()
        .map(|i| i.scan.metrics())
        .collect::<Vec<_>>();
    Ok((metrics, bytes))
}

async fn run_scan(
    catalog: &Catalog,
    prepared: Prepared,
    job: &Job,
    task: Task,
) -> Result<(), CatalogError> {
    let (metrics, bytes) = scan(catalog, prepared, job, task).await?;
    checkpoint(catalog, task, job, &bytes, &metrics).await
}

async fn run_remote(server: Arc<Server>, task: Task) -> Result<(), CatalogError> {
    let _bulk = read_admission::acquire_bulk(&server).map_err(|_| busy())?;
    let repo = server.repositories.by_id(task.repo).ok_or_else(busy)?;
    let Stage { job, parts } = inspect(&server, &repo, task.lease, Select::Task(task.slot)).await?;
    let (catalog, request) = query::persisted(&server, &repo, &job).await?;
    let reader = Pinned::open(&catalog).await?;
    let execute = async {
        if reader.commit() != job.commit {
            return Err(Failure::Catalog(busy()));
        }
        if task.slot < job.partitions {
            let prepared = Prepared::open(&catalog, &reader, &request).await?;
            return Ok(scan(&catalog, prepared, &job, task).await?);
        }
        // Only mappers read files. Reducers rebind the pinned schemas and
        // optimized plan against the same commit, then consume committed IPC.
        let maps = complete(parts)?;
        let (mut plan, _) = Logical::bind(&catalog, &reader, &request).await?;
        if job.exchange.as_ref() != Some(&plan.fingerprint()?) {
            return Err(busy().into());
        }
        let op = Operation::Reduce {
            partitions: job.partitions,
            bucket: task.slot - job.partitions,
        };
        let bytes = plan.worker.combine(op, &maps).await?;
        Ok::<_, Failure>((Vec::new(), bytes))
    };
    let result = tokio::select! {
        error=reader.expired()=>Err(error.into()),
        result=execute=>result,
    };
    // The coordinator may consume an unacknowledged slot. Finish the
    // peer's retained read and check its pin before making the slot visible.
    let (metrics, bytes) = reader.finish(result).await?;
    checkpoint(&catalog, task, &job, &bytes, &metrics).await
}

async fn dispatch(fleet: &Fleet, peer: &NodeView, task: Task) -> bool {
    let Ok(authority) = peer.address.parse::<axum::http::uri::Authority>() else {
        return false;
    };
    let request = fleet
        .client
        .post(format!("http://{authority}{ROUTE}"))
        .header(TARGET, &peer.generation)
        .json(&task)
        .send();
    matches!(timeout(REMOTE_TIME,request).await,Ok(Ok(response)) if response.status()==StatusCode::NO_CONTENT)
}

pub(crate) fn router(server: Arc<Server>) -> Router {
    Router::new().route(ROUTE, post(receive)).with_state(server)
}

async fn receive(
    State(server): State<Arc<Server>>,
    ConnectInfo(_peer): ConnectInfo<PeerTlsIdentity>,
    request: Request,
) -> StatusCode {
    let refused = StatusCode::SERVICE_UNAVAILABLE;
    let Some(fleet) = &server.iceberg.fleet else {
        return refused;
    };
    if server.billing.is_some()
        || !server.accepts_new_cells()
        || server.iceberg_task_bytes() < MAX_PART * 4
        || request.headers().get(TARGET).and_then(|v| v.to_str().ok())
            != Some(&fleet.node.generation)
    {
        return refused;
    }
    let Ok(_permit) = server.iceberg.queries.clone().try_acquire_owned() else {
        return refused;
    };
    let work = async {
        let bytes = to_bytes(request.into_body(), 1024)
            .await
            .map_err(|_| busy())?;
        let task = serde_json::from_slice(&bytes).map_err(|_| busy())?;
        run_remote(server.clone(), task).await
    };
    tokio::select! {
        _=server.cancellation.cancelled()=>refused,
        result=timeout(REMOTE_TIME,work)=>if matches!(result,Ok(Ok(()))){StatusCode::NO_CONTENT}else{refused}
    }
}

type Output = (Vec<Metrics>, Vec<u8>);

async fn local(catalog: &Catalog, mut prepared: Prepared) -> Result<Output, Failure> {
    let bytes = prepared
        .plan
        .worker
        .execute(catalog, &mut prepared.inputs, Operation::Execute)
        .await?;
    Ok((
        prepared
            .inputs
            .into_iter()
            .map(|i| i.scan.metrics())
            .collect(),
        bytes,
    ))
}

pub(super) async fn execute(
    catalog: &Catalog,
    reader: &Pinned<'_>,
    request: &query::Request,
    lease: Attempt,
    resume: Option<Job>,
    prepared: Prepared,
) -> Result<Output, Failure> {
    let server = &catalog.server;
    let Some(fleet) = &server.iceberg.fleet else {
        return local(catalog, prepared).await;
    };
    let exchange = prepared.plan.plans.iter().all(|p| p.exchange.is_some());
    let files = prepared
        .inputs
        .iter()
        .map(|i| i.scan.files())
        .max()
        .unwrap_or(0);
    if resume.is_none()
        && (files < 2
            || server.iceberg_task_bytes() < MAX_PART * 4
            || !(exchange || matches!(prepared.plan.plans.as_slice(),[p] if p.additive)))
    {
        return local(catalog, prepared).await;
    }
    let recovering = resume.is_some();
    if recovering && server.iceberg_task_bytes() < MAX_PART * 4 {
        return Err(busy().into());
    }
    let peers = fleet.peers().await;
    let job = if let Some(job) = resume {
        if reader.commit() != job.commit || prepared.fingerprint()? != job.fingerprint {
            return Err(busy().into());
        }
        job
    } else {
        let json = serde_json::to_string(request).map_err(|_| busy())?;
        if peers.is_empty() || json.len() > 24 * 1024 {
            return local(catalog, prepared).await;
        }
        let job = Job {
            request: json,
            actor: app::actor(&catalog.principal).map_err(super::app_failure)?,
            commit: reader.commit(),
            ownership: catalog.repository.ownership_epoch,
            placement: catalog.repository.identity.placement_generation(),
            fingerprint: prepared.fingerprint()?,
            partitions: files.min(peers.len() + 1),
            exchange: exchange.then(|| prepared.plan.fingerprint()).transpose()?,
        };
        query::change(
            server,
            &catalog.repository,
            lease,
            Action::Start(job.clone()),
        )
        .await?;
        job
    };
    let assignment = Assignment {
        catalog,
        reader,
        request,
        lease,
        job: &job,
        peers: &peers,
        fleet,
    };
    match assignment.run(prepared, recovering).await {
        // Distributed partitions have smaller budgets than the single worker.
        // A skewed split must not make a valid local query impossible.
        Err(Failure::Catalog(CatalogError::BadRequest(_))) if !recovering => {
            local(catalog, Prepared::open(catalog, reader, request).await?).await
        }
        result => result,
    }
}

struct Assignment<'a, 'pin> {
    catalog: &'a Catalog,
    reader: &'a Pinned<'pin>,
    request: &'a query::Request,
    lease: Attempt,
    job: &'a Job,
    peers: &'a [NodeView],
    fleet: &'a Fleet,
}

impl Assignment<'_, '_> {
    async fn parts(&self, select: Select) -> Result<Vec<Option<Part>>, CatalogError> {
        Ok(inspect(
            &self.catalog.server,
            &self.catalog.repository,
            self.lease,
            select,
        )
        .await?
        .parts)
    }

    async fn run(&self, prepared: Prepared, recovering: bool) -> Result<Output, Failure> {
        let partitions = self.job.partitions;
        let mut metrics: Vec<_> = prepared.inputs.iter().map(|_| Metrics::default()).collect();
        let statement = prepared.plan.statement.clone();
        let schemas = prepared.plan.schemas.clone();
        let mut initial = Some(prepared);
        let mut results = Vec::new();
        for stage in 0..=usize::from(self.job.exchange.is_some()) {
            let prior = if recovering {
                self.parts(Select::Stage(stage)).await?
            } else {
                Vec::new()
            };
            let reused: Vec<_> = (0..partitions)
                .map(|i| prior.get(i).is_some_and(Option::is_some))
                .collect();
            let task = |i| Task {
                repo: self.catalog.repository.id,
                lease: self.lease,
                slot: stage * partitions + i,
            };
            let peers = join_all(self.peers.iter().take(partitions - 1).enumerate().map(
                |(i, p)| {
                    let skip = reused[i + 1];
                    async move { !skip && dispatch(self.fleet, p, task(i + 1)).await }
                },
            ));
            let owner = async {
                if !reused[0] {
                    if let Some(plan) = initial.take() {
                        run_scan(self.catalog, plan, self.job, task(0)).await?;
                    } else {
                        self.reduce(task(0), &statement, &schemas, &results).await?;
                    }
                } else {
                    drop(initial.take());
                }
                Ok::<_, CatalogError>(())
            };
            let (owner, replies) = tokio::join!(owner, peers);
            owner?;
            // An RPC acknowledgement is only a hint. Always use the committed
            // slot, including when a worker vanished just after committing it.
            let mut slots = if reused.iter().all(|done| *done) {
                prior
            } else {
                self.parts(Select::Stage(stage)).await?
            };
            let mut missed = false;
            for (i, slot) in slots.iter().enumerate() {
                if slot.is_none() {
                    missed = true;
                    if stage == 0 {
                        let plan = Prepared::open(self.catalog, self.reader, self.request).await?;
                        run_scan(self.catalog, plan, self.job, task(i)).await?;
                    } else {
                        let retry = task(i);
                        let maps = complete(self.parts(Select::Task(retry.slot)).await?)?;
                        self.reduce(retry, &statement, &schemas, &maps).await?;
                    }
                }
            }
            if missed {
                slots = self.parts(Select::Stage(stage)).await?;
            }
            results = complete(slots)?;
            if stage == 1 {
                for total in &mut metrics {
                    total.remote_reducers = replies.iter().filter(|reply| **reply).count();
                }
            } else {
                for (i, part) in results.iter().enumerate() {
                    let values: Vec<Metrics> =
                        serde_json::from_str(&part.metrics).map_err(|_| busy())?;
                    if values.len() != metrics.len() {
                        return Err(busy().into());
                    }
                    let remote = i > 0 && replies.get(i - 1) == Some(&true);
                    for (total, value) in metrics.iter_mut().zip(values) {
                        total.include(
                            value,
                            remote,
                            i > 0 && !remote && !reused[i],
                            reused[i],
                            part.bytes,
                            self.job.exchange.is_some(),
                        );
                    }
                }
            }
        }
        let mut worker = Worker::spawn(None)?;
        worker.prepare(&statement, &schemas).await?;
        Ok((
            metrics,
            worker
                .combine(Operation::Merge { partitions }, &results)
                .await?,
        ))
    }

    async fn reduce(
        &self,
        task: Task,
        statement: &[u8],
        schemas: &[Vec<u8>],
        maps: &[Part],
    ) -> Result<(), CatalogError> {
        let bucket = task.slot - self.job.partitions;
        let mut worker = Worker::spawn(None)?;
        worker.prepare(statement, schemas).await?;
        let partitions = self.job.partitions;
        let bytes = worker
            .combine(Operation::Reduce { partitions, bucket }, maps)
            .await?;
        checkpoint(self.catalog, task, self.job, &bytes, &[]).await
    }
}

#[cfg(all(test, unix))]
pub(super) async fn interrupt_after_one_partition(
    server: &Arc<Server>,
    repo: Uuid,
    request: serde_json::Value,
) {
    let repo = server.repositories.by_id(repo).unwrap();
    let actor = crate::auth::Identity {
        issuer: server.auth.as_ref().unwrap().issuer().to_owned(),
        subject: "alice-id".into(),
        name: "Alice".into(),
    };
    let lease = Attempt {
        request: serde_json::from_value(request["request_id"].clone()).unwrap(),
        lease: Uuid::now_v7(),
    };
    let request: query::Request = serde_json::from_value(request).unwrap();
    let digest = blake3::hash(
        &super::tree::canonical(&(
            repo.ownership_epoch,
            repo.identity.placement_generation(),
            &actor.issuer,
            &actor.subject,
            &request,
        ))
        .unwrap(),
    )
    .to_hex()
    .to_string();
    let catalog = Catalog {
        server: server.clone(),
        repository: repo.clone(),
        principal: crate::auth::Principal::table_maintenance(repo.id, actor.clone()),
        reference: "refs/heads/dev".into(),
    };
    let reader = Pinned::open(&catalog).await.unwrap();
    let commit = reader.commit();
    query::change(
        server,
        &repo,
        lease,
        Action::Claim {
            digest,
            commit: Some(commit.clone()),
        },
    )
    .await
    .unwrap();
    let prepared = Prepared::open(&catalog, &reader, &request)
        .await
        .ok()
        .unwrap();
    let job = Job {
        actor,
        request: serde_json::to_string(&request).unwrap(),
        commit,
        ownership: repo.ownership_epoch,
        placement: repo.identity.placement_generation(),
        fingerprint: prepared.fingerprint().unwrap(),
        partitions: 3,
        exchange: None,
    };
    query::change(server, &repo, lease, Action::Start(job.clone()))
        .await
        .unwrap();
    run_scan(
        &catalog,
        prepared,
        &job,
        Task {
            repo: repo.id,
            lease,
            slot: 0,
        },
    )
    .await
    .unwrap();
    reader.finish(Ok(())).await.unwrap();
    // No release. The next host must take over using the Cell's clock.
}

#[cfg(test)]
#[tokio::test]
async fn overlapping_schedulers_share_only_the_current_observation() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    #[derive(Default)]
    struct Counter(AtomicUsize);
    #[async_trait::async_trait]
    impl Inventory for Counter {
        async fn peers(&self, _: &str) -> Vec<NodeView> {
            self.0.fetch_add(1, Ordering::Relaxed);
            tokio::task::yield_now().await;
            Vec::new()
        }
    }
    let counter = Arc::new(Counter::default());
    let fleet = Fleet::new(
        counter.clone(),
        OwnerNode {
            name: "owner".into(),
            advertise: String::new(),
            generation: "one".into(),
        },
        reqwest::Client::new(),
    );
    tokio::join!(fleet.peers(), fleet.peers(), fleet.peers());
    assert_eq!(counter.0.load(Ordering::Relaxed), 1);
    fleet.peers().await;
    assert_eq!(counter.0.load(Ordering::Relaxed), 2);
}
