//! The query owner retains storage authority. A peer gets only a bounded,
//! self-contained file partition and runs the same isolated DataFusion child.
use std::{sync::Arc, time::Duration};

use axum::{
    Router,
    body::{Bytes, to_bytes},
    extract::{ConnectInfo, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use bytes::Buf;
use cellar::fleet::management::{FleetClient, NodeView, PageRequest};
use crab_storage::Store;
use tokio::time::timeout;

use super::{
    Catalog, CatalogError,
    dependencies::scan::Scan,
    query::{Worker, busy},
    scan_plan::{DONE, PARTIAL},
    snapshot::InputScan,
};
use crate::{
    cells::{application::OwnerNode, repository::iceberg_query::Attempt},
    peer::tls::PeerTlsIdentity,
    server::Server,
};

const ROUTE: &str = "/internal/iceberg/aggregate";
const TARGET: &str = "x-crab-worker-generation";
const TASK: &str = "x-crab-query-task";
const MAX_PARTIAL: usize = 512 << 10;
const REMOTE_TIME: Duration = Duration::from_secs(8);

pub(crate) struct Fleet {
    client: reqwest::Client,
    inventory: Arc<dyn Inventory>,
    node: OwnerNode,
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
        }
    }
}

// Keep Cellar's recursive management types out of Server and every HTTP
// future. Scheduling only needs one read-only placement observation.
#[async_trait::async_trait]
pub(crate) trait Inventory: Send + Sync {
    async fn peer(&self, owner: &str) -> Option<NodeView>;
}

#[async_trait::async_trait]
impl Inventory for FleetClient {
    async fn peer(&self, owner: &str) -> Option<NodeView> {
        // FleetClient reads the domain clock to judge lease expiry. Public
        // HTTP handlers run outside the node domain, including on retries.
        let domain = cellar::sdk::ExecutionDomain::new(tokio::runtime::Handle::current());
        let listing = self.nodes(PageRequest {
            limit: Some(8),
            ..Default::default()
        });
        let observed = timeout(Duration::from_secs(1), domain.run(listing)).await;
        domain.shutdown().await;
        let page = observed.ok()?.ok()?.ok()?;
        page.items
            .into_iter()
            .filter(|peer| {
                peer.id != owner
                    && peer.lease_current
                    && peer.protocol == cellar::peer_auth::PROTOCOL_VERSION
                    && peer.load["pressured"] == false
                    && peer.load["draining"] != true
                    && peer.load["memory_headroom"] != false
            })
            .min_by_key(|p| {
                p.load["in_use_bytes"]
                    .as_u64()
                    .or_else(|| p.load["rss_bytes"].as_u64())
                    .unwrap_or(u64::MAX)
            })
    }
}

pub(super) struct Assignment {
    end: usize,
    target: NodeView,
    client: reqwest::Client,
    limit: usize,
    body: Vec<u8>,
}

fn push(body: &mut Vec<u8>, frame: &[u8]) {
    body.extend_from_slice(&(frame.len() as u32).to_le_bytes());
    body.extend_from_slice(frame);
}

fn frame(body: &mut Bytes) -> Result<Bytes, CatalogError> {
    let len = body.try_get_u32_le().map_err(|_| busy())? as usize;
    if len == 0 || len > body.len() {
        return Err(busy());
    }
    Ok(body.split_to(len))
}

impl Assignment {
    pub(super) async fn plan(
        catalog: &Catalog,
        input: &InputScan,
        lease: Attempt,
        commit: &str,
        statement: &[u8],
        schema: &[u8],
    ) -> Option<Self> {
        let end = input.scan.split()?;
        let server = &catalog.server;
        let limit = server.iceberg_task_bytes();
        if limit < statement.len() + schema.len() + 40 {
            return None;
        }
        let fleet = server.iceberg.fleet.as_ref()?;
        let target = fleet.inventory.peer(&fleet.node.name).await?;
        // The binding plus the exact ordered frames (including masks) name
        // this split. A response from a displaced attempt cannot match it.
        let binding = super::tree::canonical(&(
            lease,
            catalog.repository.id,
            commit,
            input.table,
            input.snapshot,
            input.schema,
            end,
        ))
        .ok()?;
        let mut body = blake3::hash(&binding).as_bytes().to_vec();
        push(&mut body, statement);
        push(&mut body, schema);
        Some(Self {
            end,
            target,
            client: fleet.client.clone(),
            limit,
            body,
        })
    }

    // Enter and leave with a pending fetch from the local worker, except
    // after the final empty frame or terminal partial.
    pub(super) async fn run(
        mut self,
        worker: &mut Worker,
        store: &Store,
        scan: &mut Scan,
    ) -> Result<(), CatalogError> {
        let start = self.body.len();
        let mut groups = 0;
        loop {
            let group = scan.next_until(store, 0, self.end).await?;
            if group.is_empty() {
                break;
            }
            if self.body.len() + 4 + group.len() > self.limit {
                // Still inside this file. Preserve the local decoder's footer
                // and resume ordinary demand reads without rereading storage.
                replay(worker, Bytes::from(self.body).slice(start..)).await?;
                worker.send(&group).await?;
                return Ok(());
            }
            push(&mut self.body, &group);
            groups += 1;
        }
        if groups == 0 {
            return worker.send(&scan.next(store, 0).await?).await;
        }
        let bytes = Bytes::from(self.body);
        let local = async {
            loop {
                let group = scan.next(store, 0).await?;
                if group.is_empty() {
                    return Ok::<(), CatalogError>(());
                }
                worker.send(&group).await?;
                worker.control(0).await?;
            }
        };
        let remote = async {
            Ok(timeout(
                REMOTE_TIME,
                dispatch(&self.client, &self.target, bytes.clone()),
            )
            .await
            .ok()
            .flatten())
        };
        let (_, result) = tokio::try_join!(local, remote)?;
        scan.completed(groups, bytes.len(), result.is_some());
        // This consuming assignment has exactly one completion slot. A timeout
        // drops the RPC before replay. No late callback can append another row.
        match result {
            Some(partial) => worker.send(&partial).await,
            None => {
                replay(worker, bytes.slice(start..)).await?;
                worker.send(&[]).await
            }
        }
    }
}

async fn replay(worker: &mut Worker, mut frames: Bytes) -> Result<(), CatalogError> {
    while !frames.is_empty() {
        worker.send(&frame(&mut frames)?).await?;
        worker.control(0).await?;
    }
    Ok(())
}

async fn dispatch(client: &reqwest::Client, target: &NodeView, body: Bytes) -> Option<Vec<u8>> {
    let id = blake3::hash(&body).to_hex();
    let authority = target.address.parse::<axum::http::uri::Authority>().ok()?;
    let mut response = client
        .post(format!("http://{authority}{ROUTE}"))
        .header(TARGET, &target.generation)
        .body(body)
        .send()
        .await
        .ok()?;
    if response.status() != StatusCode::OK || response.headers().get(TASK)? != id.as_str() {
        return None;
    }
    let mut result = PARTIAL.to_vec();
    while let Some(chunk) = response.chunk().await.ok()? {
        if result.len() + chunk.len() > MAX_PARTIAL {
            return None;
        }
        result.extend_from_slice(&chunk);
    }
    (result.len() > PARTIAL.len()).then_some(result)
}

pub(crate) fn router(server: Arc<Server>) -> Router {
    Router::new().route(ROUTE, post(receive)).with_state(server)
}

async fn receive(
    State(server): State<Arc<Server>>,
    ConnectInfo(_peer): ConnectInfo<PeerTlsIdentity>,
    request: Request,
) -> Response {
    let refused = || StatusCode::SERVICE_UNAVAILABLE.into_response();
    let Some(fleet) = &server.iceberg.fleet else {
        return refused();
    };
    let limit = server.iceberg_task_bytes();
    if !server.accepts_new_cells()
        || limit == 0
        || request.headers().get(TARGET).and_then(|v| v.to_str().ok())
            != Some(&fleet.node.generation)
    {
        return refused();
    }
    let Ok(permit) = server.iceberg.queries.clone().try_acquire_owned() else {
        return refused();
    };
    let work = async {
        let mut body = to_bytes(request.into_body(), limit)
            .await
            .map_err(|_| busy())?;
        let id = blake3::hash(&body).to_hex();
        if body.len() < 32 {
            return Err(busy());
        }
        body.advance(32);
        let statement = frame(&mut body)?;
        let schema = frame(&mut body)?;
        if body.is_empty() {
            return Err(busy());
        }
        let mut worker = Worker::spawn()?;
        worker.send(&statement).await?;
        worker.send(&schema).await?;
        if !matches!(worker.plans().await?.as_slice(),[plan] if plan.additive) {
            return Err(busy());
        }
        worker.control(0).await?;
        replay(&mut worker, body).await?;
        worker.send(&[]).await?;
        worker.control(DONE).await?;
        let output = worker.output().await?;
        if output.len() + PARTIAL.len() > MAX_PARTIAL {
            return Err(busy());
        }
        Ok((
            [(TASK, id.to_string())],
            super::snapshot::body(output, permit),
        )
            .into_response())
    };
    tokio::select! {
        _=server.cancellation.cancelled()=>refused(),
        result=timeout(REMOTE_TIME,work)=>result.ok().and_then(Result::ok).unwrap_or_else(refused),
    }
}
