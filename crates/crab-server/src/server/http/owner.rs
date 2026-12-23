use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
    time::{Duration, Instant},
};
use tokio::sync::OnceCell;

use axum::{
    Json, Router,
    body::Body,
    extract::{ConnectInfo, Path, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::{any, get, post},
};
use serde::{Deserialize, Serialize};
use tower::ServiceExt;
use uuid::Uuid;

use crate::{
    cells::{
        CellClient,
        application::{OwnerNode, OwnerProof},
    },
    peer::tls::PeerTlsIdentity,
    repository::Repository,
    server::Server,
};

const PATH: &str = "/internal/repository-owner";
const ROUTE: &str = "x-crab-peer-repository";
const TARGET: &str = "x-crab-peer-target";
/// How long a peer may take to confirm that it still owns a repository.
const ASK_BUDGET: Duration = Duration::from_secs(1);
/// How long a peer may take to install the pushes that it accepted.
const FLUSH_BUDGET: Duration = Duration::from_secs(30);
/// Owners to remember before starting over.
const KNOWN_PEERS: usize = 16 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    repository: Uuid,
    proof: OwnerProof,
    surface: Surface,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) enum Surface {
    Public,
    S3,
    HuggingFace,
}

#[derive(Clone)]
struct Forwarded(Arc<Binding>);

pub(crate) fn is_forwarded(request: &Request) -> bool {
    request.extensions().get::<Forwarded>().is_some()
}

pub(crate) struct Admission {
    repository: Uuid,
    proof: OwnerProof,
}

impl Admission {
    pub(crate) fn new(repository: Uuid, proof: OwnerProof) -> Self {
        Self { repository, proof }
    }

    pub(crate) fn epoch_for(&self, repository: Uuid) -> Option<u64> {
        (self.repository == repository).then_some(self.proof.epoch)
    }

    pub(crate) async fn verify(&self, server: &Server) -> crate::cells::Result<()> {
        let client = server.cells().ok_or(crate::cells::Error::Unavailable)?;
        if client.repository_owner(self.repository).await? != self.proof {
            return Err(crate::cells::Error::Unavailable);
        }
        Ok(())
    }
}

type Confirmation = Result<OwnerProof, Arc<crate::cells::Error>>;

#[derive(Default)]
struct QueryOwners(Mutex<HashMap<Uuid, Weak<OnceCell<Confirmation>>>>);

impl QueryOwners {
    async fn confirm(
        &self,
        repo: Uuid,
        lookup: impl Future<Output = crate::cells::Result<OwnerProof>>,
    ) -> Confirmation {
        let group = {
            let mut pending = self
                .0
                .lock()
                .map_err(|_| crate::cells::Error::Unavailable)?;
            pending.retain(|_, group| group.strong_count() != 0);
            let entry = pending.entry(repo).or_default();
            entry.upgrade().unwrap_or_else(|| {
                let group = Arc::new(OnceCell::new());
                *entry = Arc::downgrade(&group);
                group
            })
        };
        group
            .get_or_init(|| async {
                // Close membership *before* asking Cellar. Even a request arriving
                // during the lookup needs its own proof. Cancellation can elect a
                // new initializer, which must leave any newer group alone.
                tokio::time::sleep(Duration::from_millis(1)).await;
                {
                    let mut pending = self
                        .0
                        .lock()
                        .map_err(|_| crate::cells::Error::Unavailable)?;
                    if pending
                        .get(&repo)
                        .is_some_and(|slot| slot.ptr_eq(&Arc::downgrade(&group)))
                    {
                        pending.remove(&repo);
                    }
                }
                lookup.await.map_err(Arc::new)
            })
            .await
            .clone()
    }
}

pub(crate) struct Routing {
    queries: QueryOwners,
    node: OwnerNode,
    client: reqwest::Client,
    /// Peers that owned a repository when it was last requested here.
    peers: Mutex<HashMap<Uuid, OwnerNode>>,
}

impl Routing {
    pub(crate) fn new(node: OwnerNode, client: reqwest::Client) -> Self {
        Self {
            node,
            client,
            queries: QueryOwners::default(),
            peers: Mutex::default(),
        }
    }

    pub(crate) fn is_local(&self, proof: &OwnerProof) -> bool {
        proof.node == self.node
    }

    /// Prove which node owns a repository now.
    ///
    /// Cellar holds a peer's answer until the newest commit of the repository's
    /// Cell is durable, so ask the last known owner directly. It proves its
    /// ownership again, and a wrong guess falls back to Cellar's own routing.
    async fn owner(
        &self,
        client: &CellClient,
        repository: Uuid,
    ) -> crate::cells::Result<OwnerProof> {
        let known = self.peers().get(&repository).cloned();
        let confirmed = match known {
            Some(peer) => self.ask(&peer, repository).await,
            None => None,
        };
        let proof = match confirmed {
            Some(proof) => proof,
            None => {
                self.peers().remove(&repository);
                client.repository_owner(repository).await?
            }
        };
        let mut peers = self.peers();
        if self.is_local(&proof) {
            peers.remove(&repository);
        } else {
            if peers.len() >= KNOWN_PEERS {
                peers.clear();
            }
            peers.insert(repository, proof.node.clone());
        }
        Ok(proof)
    }

    /// Prove which node owns a repository, and drop any outdated live view of it here.
    pub(crate) async fn locate(
        &self,
        server: &Server,
        repo: &Repository,
    ) -> crate::Result<OwnerProof> {
        let client = server.cells().ok_or(crate::cells::Error::Unavailable)?;
        let proof = self.owner(&client, repo.id).await.map_err(unreachable)?;
        let log = &repo.push_log;
        if self.is_local(&proof) {
            // A previous owner may have accepted pushes that the origin lacks.
            log.observe(server, repo, proof.epoch).await
        } else {
            log.leave(proof.epoch).await
        }
        .map_err(unreachable)?;
        Ok(proof)
    }

    /// Have a repository's owner install every push that it accepted before this call.
    pub(crate) async fn flush(&self, peer: &OwnerNode, repository: Uuid) -> crate::Result<()> {
        let url = format!("http://{}{PATH}/{repository}/flush", peer.advertise);
        let answer = self.client.post(url).timeout(FLUSH_BUDGET).send().await;
        answer
            .and_then(reqwest::Response::error_for_status)
            .map_err(|error| unreachable(error.without_url()))?;
        Ok(())
    }

    async fn ask(&self, peer: &OwnerNode, repository: Uuid) -> Option<OwnerProof> {
        let url = format!("http://{}{PATH}/{repository}", peer.advertise);
        let answer = async {
            let response = self.client.get(url).send().await?;
            response.error_for_status()?.bytes().await
        };
        let answer = tokio::time::timeout(ASK_BUDGET, answer).await.ok()?;
        serde_json::from_slice(&answer.ok()?).ok()
    }

    fn peers(&self) -> MutexGuard<'_, HashMap<Uuid, OwnerNode>> {
        self.peers.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn unreachable(source: impl std::error::Error + Send + Sync + 'static) -> crate::Error {
    crate::Error::RepositoryOwner(Box::new(source))
}

pub(crate) enum Dispatch {
    Local(Request),
    Response(Response),
}

pub(crate) async fn dispatch(
    server: &Server,
    mut request: Request,
    repository: Option<Uuid>,
    surface: Surface,
) -> Dispatch {
    let forwarded = request.extensions().get::<Forwarded>();
    let Some(repo) = repository else {
        return if forwarded.is_some() {
            Dispatch::Response(StatusCode::NOT_FOUND.into_response())
        } else {
            Dispatch::Local(request)
        };
    };
    let Some(routing) = &server.owner_routing else {
        return if forwarded.is_some() {
            Dispatch::Response(unavailable())
        } else {
            Dispatch::Local(request)
        };
    };
    if forwarded
        .is_some_and(|forwarded| forwarded.0.repository != repo || forwarded.0.surface != surface)
    {
        return Dispatch::Response(StatusCode::NOT_FOUND.into_response());
    }
    let Some(client) = server.cells() else {
        return Dispatch::Response(unavailable());
    };
    let started = Instant::now();
    let proof = if forwarded.is_some() {
        // Only this node's own Cell can prove that it is still the owner.
        client.repository_owner(repo).await.map_err(Arc::new)
    } else if surface == Surface::Public && crate::iceberg::browser::is_query(&request) {
        let lookup = routing.owner(&client, repo);
        routing.queries.confirm(repo, lookup).await
    } else {
        routing.owner(&client, repo).await.map_err(Arc::new)
    };
    let proof = match proof {
        Ok(proof) => proof,
        Err(error) => {
            tracing::warn!(repository = %repo, %error, "Repository owner could not be confirmed");
            return Dispatch::Response(unavailable());
        }
    };
    let local = routing.is_local(&proof);
    tracing::debug!(
        repository = %repo,
        local,
        elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
        "Repository owner confirmed"
    );
    if let Some(forwarded) = forwarded {
        // Every forwarded request re-enters the public boundary. Binding the
        // proof to this process and epoch prevents forwarding loops and stale
        // owners from starting a handler after a handoff.
        if !local || forwarded.0.proof != proof {
            return Dispatch::Response(unavailable());
        }
        tracing::debug!(
            event = "repository_owner_request",
            repository = %repo,
            owner = %proof.node.name,
            epoch = proof.epoch,
            "accepted forwarded repository request"
        );
    }
    if local {
        // A previous owner may have accepted pushes that the origin lacks. No
        // handler may read refs before they are installed.
        if let Some(entry) = server.repositories.by_id(repo)
            && let Err(error) = entry.push_log.observe(server, &entry, proof.epoch).await
        {
            tracing::warn!(repository = %repo, %error, "Accepted Git pushes are not installed yet");
            return Dispatch::Response(unavailable());
        }
        request
            .extensions_mut()
            .insert(Arc::new(Admission::new(repo, proof)));
        return Dispatch::Local(request);
    }
    let binding = Binding {
        repository: repo,
        proof,
        surface,
    };
    Dispatch::Response(
        forward(routing, binding, request)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(repository = %repo, %error, "Repository owner transport failed");
                unavailable()
            }),
    )
}

fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [(header::RETRY_AFTER, "1")],
    )
        .into_response()
}

async fn forward(routing: &Routing, binding: Binding, request: Request) -> crate::Result<Response> {
    let (mut parts, body) = request.into_parts();
    let target = parts
        .uri
        .path_and_query()
        .map_or("/", |value| value.as_str());
    let target = HeaderValue::from_str(target)
        .map_err(|_| crate::Error::Config("repository request target cannot be forwarded"))?;
    let token = serde_json::to_string(&binding)?;
    end_to_end(&mut parts.headers);
    let endpoint = format!("http://{}{PATH}", binding.proof.node.advertise);
    let mut request = routing
        .client
        .request(parts.method, endpoint)
        .headers(parts.headers)
        .header(ROUTE, token)
        .header(TARGET, target);
    if !http_body::Body::is_end_stream(&body) {
        request = request.body(reqwest::Body::wrap_stream(body.into_data_stream()));
    }
    // The body is streamed once. A transport error can occur after admission,
    // so retry belongs to the client and its operation-specific receipt.
    let response = request
        .send()
        .await
        .map_err(|source| crate::Error::PeerTls {
            context: "repository owner HTTP dispatch",
            source: Box::new(source.without_url()),
        })?;
    let mut headers = response.headers().clone();
    end_to_end(&mut headers);
    let status = response.status();
    let mut response = Response::new(Body::from_stream(response.bytes_stream()));
    *response.headers_mut() = headers;
    *response.status_mut() = status;
    Ok(response)
}

fn end_to_end(headers: &mut HeaderMap) {
    let nominated = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|name| HeaderName::from_bytes(name.trim().as_bytes()).ok())
        .collect::<Vec<_>>();
    for name in nominated {
        headers.remove(name);
    }
    for name in [
        "connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
        ROUTE,
        TARGET,
    ] {
        headers.remove(name);
    }
}

#[derive(Clone)]
struct Surfaces {
    server: Arc<Server>,
    public: Router,
    s3: Option<Router>,
    huggingface: Option<Router>,
}

pub(crate) fn router(
    server: Arc<Server>,
    public: Router,
    s3: Option<Router>,
    huggingface: Option<Router>,
) -> Router {
    Router::new()
        .route(PATH, any(receive))
        .route(&format!("{PATH}/{{id}}"), get(prove))
        .route(&format!("{PATH}/{{id}}/flush"), post(flush))
        .with_state(Surfaces {
            server,
            public,
            s3,
            huggingface,
        })
}

/// Tell a peer which node owns a repository, without waiting for its commits.
async fn prove(
    State(surfaces): State<Surfaces>,
    ConnectInfo(_peer): ConnectInfo<PeerTlsIdentity>,
    Path(id): Path<Uuid>,
) -> Response {
    let Some(client) = surfaces.server.cells() else {
        return unavailable();
    };
    match client.repository_owner(id).await {
        Ok(proof) => Json(proof).into_response(),
        Err(error) => {
            tracing::debug!(repository = %id, %error, "Repository owner is unknown");
            unavailable()
        }
    }
}

/// Install every push accepted before this request, so that a peer can read it at the origin.
async fn flush(
    State(surfaces): State<Surfaces>,
    ConnectInfo(_peer): ConnectInfo<PeerTlsIdentity>,
    Path(id): Path<Uuid>,
) -> Response {
    let server = &surfaces.server;
    let Some(repo) = server.repositories.by_id(id) else {
        return unavailable();
    };
    let flushed = async {
        if !server.local_repository_owner(&repo).await? {
            return Ok(false);
        }
        repo.push_log.flushed().await;
        // A log can also close because its node lost the repository.
        server.local_repository_owner(&repo).await
    };
    match flushed.await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => unavailable(),
        Err(error) => {
            tracing::warn!(repository = %id, ?error, "Accepted Git pushes are not installed yet");
            unavailable()
        }
    }
}

async fn receive(
    State(surfaces): State<Surfaces>,
    ConnectInfo(_peer): ConnectInfo<PeerTlsIdentity>,
    mut request: Request,
) -> Response {
    let binding = request
        .headers_mut()
        .remove(ROUTE)
        .and_then(|header| serde_json::from_slice::<Binding>(header.as_bytes()).ok());
    let target = request
        .headers_mut()
        .remove(TARGET)
        .and_then(|header| Uri::try_from(header.as_bytes()).ok());
    let (Some(binding), Some(target)) = (binding, target) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if target.scheme().is_some() || target.authority().is_some() || !target.path().starts_with('/')
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let router = match binding.surface {
        Surface::Public => Some(surfaces.public),
        Surface::S3 => surfaces.s3,
        Surface::HuggingFace => surfaces.huggingface,
    };
    let Some(router) = router else {
        return StatusCode::NOT_FOUND.into_response();
    };
    *request.uri_mut() = target;
    request
        .extensions_mut()
        .insert(Forwarded(Arc::new(binding)));
    match router.oneshot(request).await {
        Ok(response) => response,
        Err(never) => match never {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test(start_paused = true)]
    async fn query_owners_close_the_group_before_the_cell_read() {
        let owners = QueryOwners::default();
        let repo = Uuid::now_v7();
        let probes = AtomicUsize::new(0);
        let probe = async |epoch| {
            probes.fetch_add(1, Ordering::Relaxed);
            Ok(OwnerProof {
                epoch,
                node: OwnerNode {
                    name: "owner".into(),
                    advertise: "localhost".into(),
                    generation: "one".into(),
                },
            })
        };
        let (started, wait) = tokio::sync::oneshot::channel();
        let (first, sibling, other, late) = tokio::join!(
            biased;
            owners.confirm(repo, async {
                started.send(()).unwrap();
                tokio::time::sleep(Duration::from_millis(10)).await;
                probe(1).await
            }),
            owners.confirm(repo, probe(1)),
            owners.confirm(Uuid::now_v7(), probe(2)),
            async {
                wait.await.unwrap();
                owners.confirm(repo, probe(3)).await
            },
        );
        assert_eq!(first.unwrap().epoch, 1);
        assert_eq!(sibling.unwrap().epoch, 1);
        assert_eq!(other.unwrap().epoch, 2);
        assert_eq!(late.unwrap().epoch, 3);
        assert_eq!(probes.load(Ordering::Relaxed), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn failed_owner_lookup_is_shared_only_with_waiting_siblings() {
        let owners = QueryOwners::default();
        let repo = Uuid::now_v7();
        let fail = || async { Err(crate::cells::Error::Unavailable) };
        let (first, sibling) =
            tokio::join!(owners.confirm(repo, fail()), owners.confirm(repo, fail()));
        let error = first.unwrap_err();
        assert!(Arc::ptr_eq(&error, &sibling.unwrap_err()));
        assert!(!Arc::ptr_eq(
            &error,
            &owners.confirm(repo, fail()).await.unwrap_err()
        ));
    }
}
