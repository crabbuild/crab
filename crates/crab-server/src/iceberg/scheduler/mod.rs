//! The Repository Cell authorizes each private task, its optional file
//! assignment and its completion. A peer never trusts paths from the RPC.
mod placement;

use super::{
    Catalog, CatalogError, Failure,
    dependencies::scan::{Metrics, Page},
    query::{self, Logical, Prepared, Worker, busy},
    scan_plan::{BUCKET_BYTES, EXCHANGE_SLOTS, Operation, SCALAR_SLOTS},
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
const PAGE_BYTES: usize = 1 << 20;
const REMOTE_TIME: Duration = Duration::from_secs(10);

fn remote_time(page: Option<&Page>) -> Duration {
    if page.is_some_and(Page::large) {
        Duration::from_secs(35)
    } else {
        REMOTE_TIME
    }
}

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
            limit: Some(32),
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
        page.items.truncate(SCALAR_SLOTS - 1);
        page.items
    }
}

#[derive(Serialize, Deserialize, Clone, Copy)]
struct Task {
    repo: Uuid,
    lease: Attempt,
    slot: usize,
}

pub(super) fn has_capacity(server: &Server) -> bool {
    // Foreground coordinators can use an existing Cell client without
    // hosting new Cells. Peer and recovery admission also require a live host.
    !server.cancellation.is_cancelled() && server.iceberg_task_bytes() >= MAX_PART * 4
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
    mut metrics: Vec<Metrics>,
) -> Result<(), CatalogError> {
    let mut buckets = Vec::new();
    if job.exchange.is_some() && task.slot < job.partitions {
        let mut raw = 0;
        for _ in 0..job.partitions {
            let length = u32::from_le_bytes(*bytes.first_chunk().ok_or_else(busy)?) as usize;
            bytes = &bytes[4..];
            if length > MAX_PART {
                return Err(CatalogError::BadRequest(
                    "Shuffle exceeds the checkpoint budget".into(),
                ));
            }
            let block = bytes.get(..length).ok_or_else(busy)?;
            let size = u32::from_le_bytes(*block.first_chunk().ok_or_else(busy)?) as usize;
            if size == 0 || size > BUCKET_BYTES || length <= 4 || length - 4 > size {
                return Err(busy());
            }
            raw += size;
            buckets.push(STANDARD.encode(block));
            bytes = &bytes[length..];
        }
        if !bytes.is_empty() {
            return Err(busy());
        }
        for metric in &mut metrics {
            metric.exchange_bytes = raw;
        }
    } else {
        if bytes.len() > job.part_limit() {
            return Err(CatalogError::BadRequest(
                "Query exceeds the distributed partition budget".into(),
            ));
        }
        buckets.push(STANDARD.encode(bytes));
    }
    let metrics = serde_json::to_string(&metrics).map_err(|_| busy())?;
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
    placement::Workload::new(&prepared).assign(&mut prepared, task.slot, job.partitions);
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
    checkpoint(catalog, task, job, &bytes, metrics).await
}

fn page_digest(
    logical: &str,
    table: Uuid,
    schema: i32,
    snapshot: Option<i64>,
    page: &Page,
) -> Result<String, CatalogError> {
    let bytes =
        serde_json::to_vec(&(logical, table, schema, snapshot, page)).map_err(|_| busy())?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

async fn run_remote(
    server: Arc<Server>,
    task: Task,
    page: Option<Page>,
) -> Result<(), CatalogError> {
    let _bulk = read_admission::acquire_bulk(&server).map_err(|_| busy())?;
    let repo = server.repositories.by_id(task.repo).ok_or_else(busy)?;
    let Stage { job, parts } = inspect(&server, &repo, task.lease, Select::Task(task.slot)).await?;
    if task.slot.is_multiple_of(job.partitions) {
        return Err(busy());
    }
    let (catalog, request) = query::persisted(&server, &repo, &job).await?;
    let reader = Pinned::open(&catalog).await?;
    let execute = async {
        if reader.commit() != job.commit {
            return Err(Failure::Catalog(busy()));
        }
        if let Some(page) = page {
            let (mut plan, mut bindings) = Logical::bind(&catalog, &reader, &request).await?;
            let [hint] = plan.plans.as_slice() else {
                return Err(busy().into());
            };
            if !hint.additive || hint.exchange.is_some() || job.exchange.is_some() {
                return Err(busy().into());
            }
            let bound = bindings.pop().ok_or_else(busy)?;
            // Verify the entire assignment against durable authority before
            // constructing a data source or reading even one file footer.
            let (table, schema, snapshot) = bound.identity()?;
            let digest = page_digest(&plan.fingerprint()?, table, schema, snapshot, &page)?;
            if job.pages.get(task.slot) != Some(&digest) {
                return Err(busy().into());
            }
            let mut inputs = [reader
                .scan(bound, hint, Some((page, job.partitions)))
                .await?];
            let bytes = plan
                .worker
                .execute(&catalog, &mut inputs, Operation::Execute)
                .await?;
            let [input] = inputs;
            return Ok((vec![input.scan.metrics()], bytes));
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
        let bytes = plan.worker.combine(op, None, &maps).await?;
        Ok::<_, Failure>((Vec::new(), bytes))
    };
    let result = tokio::select! {
        error=reader.expired()=>Err(error.into()),
        result=execute=>result,
    };
    // The coordinator may consume an unacknowledged slot. Finish the
    // peer's retained read and check its pin before making the slot visible.
    let (metrics, bytes) = reader.finish(result).await?;
    checkpoint(&catalog, task, &job, &bytes, metrics).await
}

async fn dispatch(fleet: &Fleet, peer: &NodeView, task: Task, page: Option<&Page>) -> bool {
    let Ok(authority) = peer.address.parse::<axum::http::uri::Authority>() else {
        return false;
    };
    let request = fleet
        .client
        .post(format!("http://{authority}{ROUTE}"))
        .header(TARGET, &peer.generation)
        .json(&(task, page))
        .send();
    matches!(timeout(remote_time(page),request).await,Ok(Ok(response)) if response.status()==StatusCode::NO_CONTENT)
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
        || server.iceberg.pressure.stalled()
        || !server.accepts_new_cells()
        || !has_capacity(&server)
        || request.headers().get(TARGET).and_then(|v| v.to_str().ok())
            != Some(&fleet.node.generation)
    {
        return refused;
    }
    let Ok(_permit) = server.iceberg.queries.clone().try_acquire_owned() else {
        return refused;
    };
    let work = async {
        let start = tokio::time::Instant::now();
        let bytes = timeout(
            REMOTE_TIME,
            to_bytes(request.into_body(), PAGE_BYTES + 1024),
        )
        .await
        .map_err(|_| busy())?
        .map_err(|_| busy())?;
        let (task, page): (Task, Option<Page>) =
            serde_json::from_slice(&bytes).map_err(|_| busy())?;
        let deadline = start + remote_time(page.as_ref());
        tokio::time::timeout_at(deadline, run_remote(server.clone(), task, page))
            .await
            .map_err(|_| busy())?
    };
    tokio::select! {
        _=server.cancellation.cancelled()=>refused,
        result=work=>if result.is_ok(){StatusCode::NO_CONTENT}else{refused}
    }
}

type Output = (Vec<Metrics>, Vec<u8>);

async fn local(
    catalog: &Catalog,
    reader: &Pinned<'_>,
    mut prepared: Prepared,
) -> Result<Output, Failure> {
    let bytes = prepared
        .plan
        .worker
        .execute(catalog, &mut prepared.inputs, Operation::Execute)
        .await?;
    // Keep short gaps cheap for local scans. Distributed
    // work must drain the coordinator and peer claims together at completion.
    reader.keep_warm();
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
    let recovering = resume.is_some();
    let Some(fleet) = &server.iceberg.fleet else {
        if recovering {
            return Err(busy().into());
        }
        return local(catalog, reader, prepared).await;
    };
    if !server.accepts_query_work() || server.cancellation.is_cancelled() {
        return Err(busy().into());
    }
    let exchange = prepared.plan.plans.iter().all(|p| p.exchange.is_some());
    let work = placement::Workload::new(&prepared);
    if !recovering
        && (server.iceberg.pressure.local_only()
            || work.files() < 2
            || (exchange && work.prefer_local_join())
            || !has_capacity(server)
            || !(exchange || matches!(prepared.plan.plans.as_slice(),[p] if p.additive)))
    {
        return local(catalog, reader, prepared).await;
    }
    if !has_capacity(server) {
        return Err(busy().into());
    }
    let peers = fleet.peers().await;
    let pages;
    let job = if let Some(job) = resume {
        if reader.commit() != job.commit || prepared.fingerprint()? != job.fingerprint {
            return Err(busy().into());
        }
        pages = if job.pages.is_empty() {
            Vec::new()
        } else {
            work.pages(&prepared, job.partitions)
        };
        job
    } else {
        let limit = if exchange {
            EXCHANGE_SLOTS
        } else {
            SCALAR_SLOTS
        };
        let Some(partitions) = work.width((peers.len() + 1).min(limit)) else {
            return local(catalog, reader, prepared).await;
        };
        let json = serde_json::to_string(request).map_err(|_| busy())?;
        if json.len() > 24 * 1024 {
            return local(catalog, reader, prepared).await;
        }
        let mut digests = Vec::new();
        if !exchange && let [input] = prepared.inputs.as_slice() {
            let mut assigned = work.pages(&prepared, partitions);
            let logical = prepared.plan.fingerprint()?;
            for page in &assigned {
                if serde_json::to_vec(page).map_err(|_| busy())?.len() > PAGE_BYTES {
                    digests.clear();
                    break;
                }
                digests.push(page_digest(
                    &logical,
                    input.table,
                    input.schema,
                    input.snapshot,
                    page,
                )?);
            }
            if digests.is_empty() {
                assigned.clear();
            }
            pages = assigned;
        } else {
            pages = Vec::new();
        }
        let job = Job {
            pages: digests,
            request: json,
            actor: app::actor(&catalog.principal).map_err(super::app_failure)?,
            commit: reader.commit(),
            ownership: catalog.repository.ownership_epoch,
            placement: catalog.repository.identity.placement_generation(),
            fingerprint: prepared.fingerprint()?,
            partitions,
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
        pages: &pages,
        fleet,
    };
    match assignment.run(prepared, recovering).await {
        // Distributed partitions share the row and checkpoint budgets.
        // A skewed split must not make a valid local query impossible.
        Err(Failure::Catalog(CatalogError::BadRequest(_))) if !recovering => {
            local(
                catalog,
                reader,
                Prepared::open(catalog, reader, request).await?,
            )
            .await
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
    pages: &'a [Page],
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
        let mut terminal = None;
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
            if !has_capacity(&self.catalog.server) {
                return Err(busy().into());
            }
            // Compact the pending list before assigning peers. A recovered slot
            // must not strand a healthy peer while another slot is outstanding.
            let pending: Vec<_> = (1..partitions).filter(|&i| !reused[i]).collect();
            let peers = join_all(
                pending
                    .iter()
                    .zip(self.peers)
                    .map(|(&i, peer)| dispatch(self.fleet, peer, task(i), self.pages.get(i))),
            );
            let owner = async {
                if reused[0] {
                    drop(initial.take());
                    return Ok(None);
                }
                let (values, bytes) = if let Some(plan) = initial.take() {
                    scan(self.catalog, plan, self.job, task(0)).await?
                } else {
                    let bytes = self.reduce(task(0), &statement, &schemas, &results).await?;
                    (Vec::new(), bytes)
                };
                // Only the coordinator runs slot zero. Its terminal output has
                // no downstream reader except its own merge. If it dies before
                // release, recovery recomputes that slot and seals all outputs.
                if !recovering && (stage == 1 || self.job.exchange.is_none()) {
                    if bytes.len() > self.job.part_limit() {
                        return Err(CatalogError::BadRequest(
                            "Query exceeds the distributed partition budget".into(),
                        ));
                    }
                    query::authorize(self.catalog).await?;
                    return Ok(Some((values, bytes)));
                }
                checkpoint(self.catalog, task(0), self.job, &bytes, values).await?;
                Ok::<_, CatalogError>(None)
            };
            let (owner, replies) = tokio::join!(owner, peers);
            let local = owner?;
            let mut remote = vec![false; partitions];
            for (slot, ack) in pending.into_iter().zip(replies) {
                remote[slot] = ack;
            }
            // An RPC acknowledgement is only a hint. Always use the committed
            // peer slot, including when a worker vanished after committing it.
            let mut slots = if reused.iter().all(|done| *done) {
                prior
            } else {
                self.parts(Select::Stage(stage)).await?
            };
            let mut missed = false;
            for (i, slot) in slots.iter().enumerate().skip(usize::from(local.is_some())) {
                if slot.is_none() {
                    if !has_capacity(&self.catalog.server) {
                        return Err(busy().into());
                    }
                    missed = true;
                    if stage == 0 {
                        let plan = Prepared::open(self.catalog, self.reader, self.request).await?;
                        run_scan(self.catalog, plan, self.job, task(i)).await?;
                    } else {
                        let retry = task(i);
                        let maps = complete(self.parts(Select::Task(retry.slot)).await?)?;
                        let bytes = self.reduce(retry, &statement, &schemas, &maps).await?;
                        checkpoint(self.catalog, retry, self.job, &bytes, Vec::new()).await?;
                    }
                }
            }
            if missed {
                slots = self.parts(Select::Stage(stage)).await?;
            }
            if let Some((values, bytes)) = local {
                if slots.remove(0).is_some() {
                    return Err(busy().into());
                }
                for (total, value) in metrics.iter_mut().zip(values) {
                    total.include(value, false, false, false, 0);
                }
                terminal = Some(bytes);
            }
            results = complete(slots)?;
            if stage == 1 {
                for total in &mut metrics {
                    total.remote_reducers = remote.iter().filter(|reply| **reply).count();
                }
            } else {
                for (index, part) in results.iter().enumerate() {
                    let i = index + usize::from(terminal.is_some());
                    let values: Vec<Metrics> =
                        serde_json::from_str(&part.metrics).map_err(|_| busy())?;
                    if values.len() != metrics.len() {
                        return Err(busy().into());
                    }
                    for (total, value) in metrics.iter_mut().zip(values) {
                        total.include(
                            value,
                            remote[i],
                            i > 0 && !remote[i] && !reused[i],
                            reused[i],
                            part.bytes,
                        );
                    }
                }
            }
        }
        if !has_capacity(&self.catalog.server) {
            return Err(busy().into());
        }
        let mut worker = Worker::iceberg(&self.catalog.server).await?;
        worker.prepare(&statement, &schemas).await?;
        Ok((
            metrics,
            worker
                .combine(
                    Operation::Merge { partitions },
                    terminal.as_deref(),
                    &results,
                )
                .await?,
        ))
    }

    async fn reduce(
        &self,
        task: Task,
        statement: &[u8],
        schemas: &[Vec<u8>],
        maps: &[Part],
    ) -> Result<Vec<u8>, CatalogError> {
        let bucket = task.slot - self.job.partitions;
        let mut worker = Worker::iceberg(&self.catalog.server).await?;
        worker.prepare(statement, schemas).await?;
        let partitions = self.job.partitions;
        worker
            .combine(Operation::Reduce { partitions, bucket }, None, maps)
            .await
    }
}

#[cfg(test)]
mod tests;
#[cfg(all(test, unix))]
pub(super) use tests::interrupt_after_one_partition;
