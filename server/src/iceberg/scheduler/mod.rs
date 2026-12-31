//! The Repository Cell authorizes each private task, its optional file
//! assignment and its completion. A peer never trusts paths from the RPC.
pub(super) mod shuffle;

use super::{
    Catalog, CatalogError, Failure,
    dependencies::scan::{Metrics, PAGE_BYTES, Page},
    query::{self, Logical, Prepared, Worker, busy, streaming::Partition},
    snapshot::Pinned,
};
use crate::{
    api::read_admission,
    app,
    cells::{
        application::OwnerNode,
        repository::iceberg_query::{
            Action, Attempt, Inspect, Job, MAX_PART, Part, Select, Spill, Stage,
        },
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
use cellule::fleet::management::{FleetClient, NodeView, PageRequest};
use crab_server_query_placement::{Input, Workload, split_joins};
use crab_server_sql_protocol::{
    JoinSplit, MAP_BYTES, MAX_SLOTS, Operation, ScanPlan, WorkerFailure,
};
use futures_util::{StreamExt, stream::FuturesUnordered};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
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

fn remote_time(page: Option<&Page>, background: bool) -> Duration {
    if background {
        return Duration::from_secs(crab_server_sql_protocol::BACKGROUND_SECONDS - 60);
    }
    if page.is_some_and(Page::exceeds_read_window) {
        Duration::from_secs(35)
    } else {
        REMOTE_TIME
    }
}

pub(crate) struct Fleet {
    pub(crate) client: reqwest::Client,
    inventory: Arc<dyn Inventory>,
    pub(crate) node: OwnerNode,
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

    pub(crate) async fn peers(&self) -> Vec<NodeView> {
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
        let domain = cellule::sdk::ExecutionDomain::new(tokio::runtime::Handle::current());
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
                && peer.protocol == cellule::peer_auth::PROTOCOL_VERSION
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
        page.items.truncate(MAX_SLOTS - 1);
        page.items
    }
}

#[derive(Serialize, Deserialize, Clone, Copy)]
struct Task {
    background: bool,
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
    query::read::<Inspect>(server, repo, (lease, select))
        .await?
        .ok_or_else(busy)
}

fn complete(parts: Vec<Option<Part>>) -> Result<Vec<Part>, CatalogError> {
    parts.into_iter().collect::<Option<_>>().ok_or_else(busy)
}

// Derive the split from sealed maps on every host, including on replay.
// Only the helper needs one additional bucket read. No new durable stage.
fn join_splits(job: &Job, maps: &[Part]) -> Result<Vec<(JoinSplit, usize)>, CatalogError> {
    let mut rows = vec![[0u64; 2]; job.partitions];
    let mut bytes = 0;
    for part in maps {
        let metrics: Vec<Metrics> = serde_json::from_str(&part.metrics).map_err(|_| busy())?;
        if metrics.len() != 2 || metrics[0].bucket_rows.is_empty() {
            return Ok(Vec::new());
        }
        bytes += metrics[0].exchange_bytes;
        for (side, metric) in metrics.into_iter().enumerate() {
            if metric.bucket_rows.len() != rows.len() {
                return Err(busy());
            }
            for (total, n) in rows.iter_mut().zip(metric.bucket_rows) {
                total[side] += u64::from(n);
            }
        }
    }
    Ok(split_joins(&rows, bytes))
}

pub(super) async fn join_split(
    catalog: &Catalog,
    attempt: Attempt,
    job: &Job,
    bucket: usize,
    maps: &[Part],
) -> Result<(Option<JoinSplit>, Vec<Part>), CatalogError> {
    let Some((split, _)) = join_splits(job, maps)?
        .into_iter()
        .find(|(split, helper)| bucket == split.hot || bucket == *helper)
    else {
        return Ok((None, Vec::new()));
    };
    if bucket == split.hot {
        return Ok((Some(split), Vec::new()));
    }
    let select = Select::Task(job.partitions + split.hot);
    let stage = inspect(&catalog.server, &catalog.repository, attempt, select).await?;
    if stage.job != *job {
        return Err(busy());
    }
    let extra = complete(stage.parts)?;
    tracing::debug!(
        bucket,
        hot = split.hot,
        side = split.side,
        "sharing skewed join bucket"
    );
    Ok((Some(split), extra))
}

async fn checkpoint(
    catalog: &Catalog,
    task: Task,
    job: &Job,
    output: Partition,
    mut metrics: Vec<Metrics>,
) -> Result<(), CatalogError> {
    let mut buckets = Vec::new();
    let mut spill = None;
    match output {
        Partition::Reduced(chunks) => spill = Some(Spill::Reduced(chunks)),
        Partition::Inline(bytes) if job.exchange.is_some() && task.slot < job.partitions => {
            let mut bytes = bytes.as_slice();
            let mut raw = 0;
            let mut blocks = Vec::new();
            for _ in 0..job.partitions {
                let length = u32::from_le_bytes(*bytes.first_chunk().ok_or_else(busy)?) as usize;
                bytes = &bytes[4..];
                let block = bytes.get(..length).ok_or_else(busy)?;
                let size = u32::from_le_bytes(*block.first_chunk().ok_or_else(busy)?) as usize;
                if size == 0 || size > MAP_BYTES - raw || length <= 4 || length - 4 > size {
                    return Err(busy());
                }
                raw += size;
                blocks.push(block);
                bytes = &bytes[length..];
            }
            // Only splittable joins append the side counts. Bind them to the
            // same first-writer-wins receipt as the actual shuffle blocks.
            if metrics.len() == 2 && bytes.len() == job.partitions * 8 {
                for metric in &mut metrics {
                    for _ in 0..job.partitions {
                        metric.bucket_rows.push(bytes::Buf::get_u32_le(&mut bytes));
                    }
                }
            }
            if !bytes.is_empty() {
                return Err(busy());
            }
            if blocks.iter().any(|b| b.len() > job.part_limit()) {
                query::authorize(catalog).await?;
                spill =
                    Some(shuffle::store(&catalog.repository, task.lease.request, &blocks).await?);
            } else {
                buckets.extend(blocks.into_iter().map(|b| STANDARD.encode(b)));
            }
            for metric in &mut metrics {
                metric.exchange_bytes = raw;
            }
        }
        Partition::Inline(bytes) => {
            if bytes.len() > job.part_limit() {
                return Err(CatalogError::BadRequest(
                    "Query exceeds the distributed partition budget".into(),
                ));
            }
            buckets.push(STANDARD.encode(bytes));
        }
    }
    let metrics = serde_json::to_string(&metrics).map_err(|_| busy())?;
    query::authorize(catalog).await?;
    query::change(
        &catalog.server,
        &catalog.repository,
        task.lease,
        Action::Complete {
            spill,
            slot: task.slot,
            buckets,
            metrics,
        },
    )
    .await?;
    Ok(())
}

fn workload(prepared: &Prepared) -> Workload {
    Workload {
        inputs: prepared
            .inputs
            .iter()
            .map(|input| Input {
                files: input.scan.workload(),
                row_limit: input.scan.row_limit(),
            })
            .collect(),
    }
}

fn scan_pages(
    work: &Workload,
    prepared: &Prepared,
    count: usize,
) -> Result<Vec<Page>, CatalogError> {
    let [input] = prepared.inputs.as_slice() else {
        return Ok(Vec::new());
    };
    let slots = work.slots(count).ok_or_else(busy)?;
    Ok(input.scan.pages(&slots[0], count))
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
    let slots = workload(&prepared).slots(job.partitions).ok_or_else(busy)?;
    let independent = matches!(prepared.plan.plans.as_slice(), [p] if p.independent());
    for (input, slots) in prepared.inputs.iter_mut().zip(slots) {
        input
            .scan
            .partition(task.slot, job.partitions, slots, independent);
    }
    execute_scan(catalog, prepared, job, task.lease.request).await
}

async fn execute_scan(
    catalog: &Catalog,
    mut prepared: Prepared,
    job: &Job,
    request: Uuid,
) -> Result<Output, CatalogError> {
    if job.background && job.exchange.is_none() {
        for input in &prepared.inputs {
            input.scan.background_limit(job.partitions);
        }
    }
    // Hold the reservation through worker exit. Only the server chooses
    // the scratch root, and the worker opens anonymous files beneath it.
    let scratch;
    let worker = &mut prepared.plan.worker;
    let bytes = if job.ordered() {
        if !matches!(prepared.plan.plans.as_slice(), [p] if p.ordered) {
            return Err(busy());
        }
        worker
            .send(&super::tree::canonical(&Operation::Stream)?)
            .await?;
        worker
            .checkpoint_pages(catalog, request, job, &mut prepared.inputs)
            .await?
    } else {
        let operation = if job.exchange.is_some() {
            scratch = catalog
                .server
                .local_staging
                .create(MAP_BYTES as u64, &catalog.server.cancellation)
                .await
                .map_err(|_| busy())?;
            Operation::Map {
                directory: scratch.path().to_owned(),
                partitions: job.partitions,
            }
        } else if matches!(prepared.plan.plans.as_slice(), [scan] if !scan.averages.is_empty()) {
            Operation::Partial
        } else {
            Operation::Execute
        };
        Partition::Inline(
            worker
                .execute(catalog, &mut prepared.inputs, operation)
                .await?,
        )
    };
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
    checkpoint(catalog, task, job, bytes, metrics).await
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

// Only the coordinator can extend the lease. Peers periodically check
// ownership so a takeover also stops in-flight reads on other hosts.
pub(super) async fn maintain(catalog: &Catalog, lease: Attempt, coordinator: bool) -> CatalogError {
    loop {
        tokio::time::sleep(Duration::from_secs(30)).await;
        let check = async {
            query::authorize(catalog).await?;
            if coordinator {
                query::retention::renew(catalog, lease).await?;
            } else {
                inspect(&catalog.server, &catalog.repository, lease, Select::Task(0)).await?;
            }
            Ok::<_, CatalogError>(())
        };
        match timeout(Duration::from_secs(20), check).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => return error,
            Err(_) => return busy(),
        }
    }
}

async fn run_remote(
    server: Arc<Server>,
    task: Task,
    page: Option<Page>,
) -> Result<(), CatalogError> {
    let repo = server.repositories.by_id(task.repo).ok_or_else(busy)?;
    let Stage { job, parts } = inspect(&server, &repo, task.lease, Select::Task(task.slot)).await?;
    if task.background != job.background
        || task.slot.is_multiple_of(job.partitions)
        || (job.exchange.is_some() && server.iceberg_task_bytes() < MAP_BYTES)
    {
        return Err(busy());
    }
    let (catalog, request) = query::persisted(&server, &repo, &job).await?;
    let reader = Pinned::at(&catalog, &catalog.reference, job.background).await?;
    let execute = async {
        if reader.commit() != job.commit {
            return Err(Failure::Catalog(busy()));
        }
        if let Some(page) = page {
            let (plan, mut bindings) = Logical::bind(&catalog, &reader, &request).await?;
            let [hint] = plan.plans.as_slice() else {
                return Err(busy().into());
            };
            if task.slot >= job.partitions
                || (hint.exchange.is_none() && !hint.independent())
                || hint.exchange.is_some() != job.exchange.is_some()
            {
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
            let inputs = vec![
                reader
                    .scan(bound, hint, Some((page, job.partitions)))
                    .await?,
            ];
            return Ok(execute_scan(
                &catalog,
                Prepared { plan, inputs },
                &job,
                task.lease.request,
            )
            .await?);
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
        let bucket = task.slot - job.partitions;
        let bytes = plan
            .worker
            .reduce(&catalog, task.lease, &job, bucket, &maps)
            .await?;
        Ok::<_, Failure>((Vec::new(), bytes))
    };
    let result = tokio::select! {
        error=maintain(&catalog, task.lease, false), if job.background => Err(error.into()),
        error=reader.expired()=>Err(error.into()),
        result=execute=>result,
    };
    // The coordinator may consume an unacknowledged slot. Finish the
    // peer's retained read and check its pin before making the slot visible.
    let (metrics, bytes) = reader.finish(result).await?;
    checkpoint(&catalog, task, &job, bytes, metrics).await
}

enum Dispatch {
    Accepted,
    Declined,
    Unknown,
}

// Only an explicit pre-execution refusal can move work immediately. A
// timeout or lost acknowledgement may hide a committed checkpoint. Inspect
// those slots at the stage barrier before considering any local replay.
async fn assign_pending<F: Future<Output = Dispatch>>(
    pending: &[usize],
    workers: usize,
    send: impl Fn(usize, usize) -> F,
) -> Vec<bool> {
    let mut available: VecDeque<_> = (0..workers).collect();
    let mut queue: VecDeque<_> = (0..pending.len()).map(|i| (i, false)).collect();
    let mut running = FuturesUnordered::new();
    let mut replies = Vec::with_capacity(pending.len());
    loop {
        while !queue.is_empty()
            && let Some(peer) = available.pop_front()
            && let Some((index, retried)) = queue.pop_front()
        {
            if !retried {
                replies.push(false);
            }
            let reply = send(pending[index], peer);
            running.push(async move { (index, peer, retried, reply.await) });
        }
        let Some((index, peer, retried, outcome)) = running.next().await else {
            return replies;
        };
        match outcome {
            Dispatch::Accepted => {
                replies[index] = true;
                available.push_back(peer);
            }
            Dispatch::Declined if !retried => queue.push_back((index, true)),
            Dispatch::Declined | Dispatch::Unknown => {}
        }
    }
}

async fn dispatch(fleet: &Fleet, peer: &NodeView, task: Task, page: Option<&Page>) -> Dispatch {
    let Ok(authority) = peer.address.parse::<axum::http::uri::Authority>() else {
        return Dispatch::Unknown;
    };
    let request = fleet
        .client
        .post(format!("http://{authority}{ROUTE}"))
        .header(TARGET, &peer.generation)
        .json(&(task, page))
        .send();
    match timeout(remote_time(page, task.background), request).await {
        Ok(Ok(response)) if response.status() == StatusCode::NO_CONTENT => Dispatch::Accepted,
        Ok(Ok(response)) if response.status() == StatusCode::TOO_MANY_REQUESTS => {
            tracing::debug!(repository=%task.repo, request=%task.lease.request, slot=task.slot,
                "Iceberg peer declined before execution");
            Dispatch::Declined
        }
        result => {
            let reason = match result {
                Err(_) => "deadline",
                Ok(Err(_)) => "transport",
                Ok(Ok(_)) => "peer",
            };
            tracing::warn!(repository=%task.repo, request=%task.lease.request, slot=task.slot,
                reason, "Iceberg peer did not acknowledge task");
            Dispatch::Unknown
        }
    }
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
        || request.headers().get(TARGET).and_then(|v| v.to_str().ok())
            != Some(&fleet.node.generation)
    {
        return refused;
    }
    // This private status promises that no worker started and no slot was
    // written. Once execution begins every failure is ambiguous to the owner.
    if server.iceberg.pressure.stalled() || !server.accepts_new_cells() || !has_capacity(&server) {
        return StatusCode::TOO_MANY_REQUESTS;
    }
    let Ok(_permit) = server.iceberg.queries.clone().try_acquire_owned() else {
        return StatusCode::TOO_MANY_REQUESTS;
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
        let Ok(_class) = task
            .background
            .then(|| server.iceberg.background.clone().try_acquire_owned())
            .transpose()
        else {
            return Ok(StatusCode::TOO_MANY_REQUESTS);
        };
        let Ok(_bulk) = read_admission::acquire_bulk(&server) else {
            return Ok(StatusCode::TOO_MANY_REQUESTS);
        };
        let deadline = start + remote_time(page.as_ref(), task.background);
        tokio::time::timeout_at(deadline, run_remote(server.clone(), task, page))
            .await
            .map_err(|_| busy())??;
        Ok::<_, CatalogError>(StatusCode::NO_CONTENT)
    };
    tokio::select! {
        _=server.cancellation.cancelled()=>refused,
        result=work=>result.unwrap_or(refused)
    }
}

type Output = (Vec<Metrics>, Partition);

async fn local(
    catalog: &Catalog,
    reader: &Pinned<'_>,
    mut prepared: Prepared,
    stream: Option<Attempt>,
) -> Result<(Vec<Metrics>, query::Payload), Failure> {
    let worker = &mut prepared.plan.worker;
    let bytes = if let Some(attempt) = stream {
        worker
            .stream(catalog, &mut prepared.inputs, attempt)
            .await?
    } else {
        query::Payload::Buffered(
            worker
                .execute(catalog, &mut prepared.inputs, Operation::Execute)
                .await?,
        )
    };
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
) -> Result<(Vec<Metrics>, query::Payload), Failure> {
    let stream = request.background.then_some(lease);
    let server = &catalog.server;
    let recovering = resume.is_some();
    let Some(fleet) = &server.iceberg.fleet else {
        if recovering {
            return Err(busy().into());
        }
        return local(catalog, reader, prepared, stream).await;
    };
    if !server.accepts_query_work() || server.cancellation.is_cancelled() {
        return Err(busy().into());
    }
    let exchange = prepared.plan.plans.iter().all(|p| p.exchange.is_some());
    let ordered = matches!(prepared.plan.plans.as_slice(), [p] if p.ordered);
    let work = workload(&prepared);
    let admitted = has_capacity(server) && (!exchange || server.iceberg_task_bytes() >= MAP_BYTES);
    if !recovering
        && (server.iceberg.pressure.local_only()
            || (ordered && !request.background)
            || work.files() < 2
            || (exchange && work.prefer_local_join())
            || !admitted
            || !(exchange || matches!(prepared.plan.plans.as_slice(),[p] if p.independent())))
    {
        return local(catalog, reader, prepared, stream).await;
    }
    if !admitted {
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
            scan_pages(&work, &prepared, job.partitions)?
        };
        job
    } else {
        let Some(partitions) = work.width(peers.len() + 1) else {
            return local(catalog, reader, prepared, stream).await;
        };
        let json = serde_json::to_string(request).map_err(|_| busy())?;
        if json.len() > 24 * 1024 {
            return local(catalog, reader, prepared, stream).await;
        }
        let mut digests = Vec::new();
        if let [input] = prepared.inputs.as_slice() {
            let mut assigned = scan_pages(&work, &prepared, partitions)?;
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
        let paged = request.background
            && (ordered || exchange && !prepared.plan.plans.iter().all(|p| p.scalar()));
        let job = Job {
            paged,
            background: request.background,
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
        // A paged merge may have already reserved private output chunks.
        // Retrying locally under the same lease would reuse those ordinals.
        Err(Failure::Catalog(error)) if !job.paged && retry_locally(&error, recovering) => {
            local(
                catalog,
                reader,
                Prepared::open(catalog, reader, request).await?,
                stream,
            )
            .await
        }
        result => result,
    }
}

// A recovered plan is bound to its existing checkpoints. Only a fresh
// attempt can discard distributed work and start a single local scan.
fn retry_locally(error: &CatalogError, recovering: bool) -> bool {
    !recovering
        && matches!(
            error,
            CatalogError::BadRequest(_)
                | CatalogError::Worker(
                    WorkerFailure::SpillLimit
                        | WorkerFailure::ResourceLimit
                        | WorkerFailure::ResultLimit
                )
        )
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

    async fn run(
        &self,
        prepared: Prepared,
        recovering: bool,
    ) -> Result<(Vec<Metrics>, query::Payload), Failure> {
        let partitions = self.job.partitions;
        let mut metrics: Vec<_> = prepared.inputs.iter().map(|_| Metrics::default()).collect();
        let statement = prepared.plan.statement.clone();
        let schemas = prepared.plan.schemas.clone();
        let grouped_join = ScanPlan::join_group(&prepared.plan.plans).is_some();
        let mut combine_groups = false;
        let mut initial = Some(prepared);
        let mut results = Vec::new();
        let mut terminal = None;
        for stage in 0..=usize::from(self.job.exchange.is_some()) {
            if stage == 1 && grouped_join {
                // Reproduce the reducer decision even if every reducer was
                // checkpointed before takeover. Split groups cannot concatenate.
                let splits = join_splits(self.job, &results)?;
                combine_groups = !splits.is_empty();
                tracing::debug!(buckets = splits.len(), "grouped join splits");
                #[cfg(test)]
                self.catalog
                    .server
                    .iceberg
                    .group_splits
                    .store(splits.len(), std::sync::atomic::Ordering::Relaxed);
            }
            let prior = if recovering {
                self.parts(Select::Stage(stage)).await?
            } else {
                Vec::new()
            };
            let reused: Vec<_> = (0..partitions)
                .map(|i| prior.get(i).is_some_and(Option::is_some))
                .collect();
            let task = |i| Task {
                background: self.job.background,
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
            let peers = assign_pending(&pending, self.peers.len(), |i, peer| async move {
                if !has_capacity(&self.catalog.server) {
                    return Dispatch::Unknown;
                }
                dispatch(
                    self.fleet,
                    &self.peers[peer],
                    task(i),
                    if stage == 0 { self.pages.get(i) } else { None },
                )
                .await
            });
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
                // A fresh buffered merge can consume slot zero directly.
                // Paged merges checkpoint it so a takeover can replay all
                // chunks in order without rescanning that partition.
                if !recovering && !self.job.paged && (stage == 1 || self.job.exchange.is_none()) {
                    let Partition::Inline(bytes) = bytes else {
                        return Err(busy());
                    };
                    if bytes.len() > self.job.part_limit() {
                        return Err(CatalogError::BadRequest(
                            "Query exceeds the distributed partition budget".into(),
                        ));
                    }
                    query::authorize(self.catalog).await?;
                    return Ok(Some((values, bytes)));
                }
                checkpoint(self.catalog, task(0), self.job, bytes, values).await?;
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
                        checkpoint(self.catalog, retry, self.job, bytes, Vec::new()).await?;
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
        if self.job.ordered() || (self.job.paged && combine_groups) {
            let output = query::streaming::merge_runs(
                self.catalog,
                self.lease,
                results,
                combine_groups,
                &statement,
                &schemas,
            )
            .await?;
            return Ok((metrics, output));
        }
        if self.job.paged {
            let output = query::streaming::merge(self.catalog, self.lease, results).await?;
            return Ok((metrics, output));
        }
        let mut worker = Worker::iceberg(&self.catalog.server).await?;
        worker.prepare(&statement, &schemas).await?;
        let operation = if combine_groups {
            Operation::MergeGroups {
                partitions,
                stream: false,
            }
        } else {
            Operation::Merge { partitions }
        };
        let bytes = worker
            .combine(operation, terminal.as_deref(), &results)
            .await?;
        Ok((metrics, query::Payload::Buffered(bytes)))
    }

    async fn reduce(
        &self,
        task: Task,
        statement: &[u8],
        schemas: &[Vec<u8>],
        maps: &[Part],
    ) -> Result<Partition, CatalogError> {
        let bucket = task.slot - self.job.partitions;
        let mut worker = Worker::iceberg(&self.catalog.server).await?;
        worker.prepare(statement, schemas).await?;
        worker
            .reduce(self.catalog, task.lease, self.job, bucket, maps)
            .await
    }
}

#[cfg(test)]
mod tests;
#[cfg(all(test, unix))]
pub(super) use tests::interrupt_after_one_partition;
