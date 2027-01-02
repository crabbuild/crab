use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant, SystemTime},
};
use tokio::sync::{OnceCell, Semaphore};

use axum::{
    Json, Router,
    body::Body,
    extract::{ConnectInfo, Path, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header},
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
        runtime::SERVING_LEASE,
    },
    git::replies::{self, Relay, Replies},
    peer::tls::PeerTlsIdentity,
    repository::Repository,
    server::Server,
};

const PATH: &str = "/internal/repository-owner";
const ROUTE: &str = "x-crab-peer-repository";
const TARGET: &str = "x-crab-peer-target";
/// Marks the reply of a peer that did not start the request, because it cannot prove
/// that it owns the repository.
const REFUSED: &str = "x-crab-peer-refused";
/// How long a peer may take to confirm that it still owns a repository.
const ASK_BUDGET: Duration = Duration::from_secs(1);
/// Lookups of one repository's owner that run at a time before requests share them.
const LOOKUPS: usize = 4;
/// How long a peer may take to install the pushes that it accepted.
const FLUSH_BUDGET: Duration = Duration::from_secs(30);
/// Owners to remember before starting over.
const KNOWN_OWNERS: usize = 16 * 1024;
/// How long an admission lets later requests of its client go to the owner first.
const ADMISSION: Duration = Duration::from_secs(10 * 60);
/// Admissions to remember before starting over.
const MAX_ADMISSIONS: usize = 16 * 1024;
/// Largest body to keep, so that another owner can get the whole request.
const MAX_KEPT_BODY: usize = 64 * 1024;
/// How long a client may take to send such a body.
const BODY_BUDGET: Duration = Duration::from_secs(60);
/// How long to wait for a reply before checking that its peer still runs.
const PATIENCE: Duration = Duration::from_secs(1);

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
    /// Whether the repository's Cell gave this proof after the request arrived.
    confirmed: bool,
}

impl Admission {
    pub(crate) fn new(repository: Uuid, proof: OwnerProof) -> Self {
        Self {
            repository,
            proof,
            confirmed: true,
        }
    }

    /// Check the proof unless it was made after the request arrived.
    pub(crate) async fn confirm(&self, server: &Server) -> crate::cells::Result<()> {
        if self.confirmed {
            return Ok(());
        }
        let owner = self.verify(server).await;
        if owner.is_err()
            && let Some(routing) = &server.owner_routing
        {
            routing.known().remove(&self.repository);
        }
        owner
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

/// Lookups of the owner that requests for the same repository share.
///
/// While [`LOOKUPS`] of them run, all requests that arrive share the next one. So each
/// request gets a proof from after its arrival. If a crowd of them looked for the owner
/// one by one, the repository's Cell would refuse most of them.
#[derive(Default)]
struct Lookups(Mutex<HashMap<Uuid, Arc<Turns>>>);

struct Turns {
    running: Semaphore,
    /// What the next lookup finds. Requests join it until it starts.
    next: Mutex<Arc<OnceCell<Confirmation>>>,
}

impl Default for Turns {
    fn default() -> Self {
        Self {
            running: Semaphore::new(LOOKUPS),
            next: Mutex::default(),
        }
    }
}

impl Lookups {
    async fn share(
        &self,
        repository: Uuid,
        lookup: impl Future<Output = crate::cells::Result<OwnerProof>>,
    ) -> Confirmation {
        let turns = {
            let mut turns = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            turns.retain(|_, turns| Arc::strong_count(turns) > 1);
            Arc::clone(turns.entry(repository).or_default())
        };
        let next = || turns.next.lock().unwrap_or_else(PoisonError::into_inner);
        let shared = Arc::clone(&next());
        let find = || async {
            // Lookups can wait long for a node that is gone. This one may find another
            // owner meanwhile, so it does not wait for their end.
            let _turn = tokio::time::timeout(ASK_BUDGET, turns.running.acquire()).await;
            // A request that arrives from here on needs a newer proof.
            *next() = Arc::default();
            lookup.await.map_err(Arc::new)
        };
        shared.get_or_init(find).await.clone()
    }
}

/// A moment on both clocks of this host. One of them can stand still while the host is
/// suspended.
#[derive(Clone, Copy)]
pub(crate) struct Moment {
    steady: Instant,
    wall: SystemTime,
}

impl Moment {
    pub(crate) fn now() -> Self {
        Self {
            steady: Instant::now(),
            wall: SystemTime::now(),
        }
    }

    fn is_within(self, time: Duration) -> bool {
        let wall = self.wall.elapsed();
        self.steady.elapsed() < time && wall.is_ok_and(|elapsed| elapsed < time)
    }
}

/// How long a proof of ownership counts, from the moment before it was asked for.
#[derive(Clone, Copy)]
pub(crate) struct Limits {
    /// Time in which a push goes to the last known owner without another lookup. Nothing
    /// rests on this alone: the owner checks each request on arrival, or each push when
    /// it commits. A read always goes there first, because it can run again elsewhere.
    pub(crate) recent: Duration,
    /// Time in which the owner itself lists and fetches refs without another proof.
    pub(crate) lease: Duration,
    /// Time in which a new owner shows no newer refs than the one before, because that
    /// one can still have a lease. Their clocks can run at slightly different rates.
    pub(crate) earlier_lease: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            recent: Duration::from_millis(250),
            lease: Duration::from_millis(100),
            earlier_lease: Duration::from_millis(110),
        }
    }
}

pub(crate) struct Routing {
    node: OwnerNode,
    client: reqwest::Client,
    /// Owners of the repositories that were last requested here.
    known: Mutex<HashMap<Uuid, Known>>,
    /// When this node last admitted a credential to a repository.
    admitted: Mutex<HashMap<blake3::Hash, Instant>>,
    /// Lookups of whichever node owns a repository.
    owners: Lookups,
    /// Lookups that only this node's own Cells may answer.
    own: Lookups,
    pub(crate) limits: Limits,
}

/// What an admission is remembered by.
fn admission(repository: Uuid, headers: &HeaderMap) -> Option<blake3::Hash> {
    let credential = headers.get(header::AUTHORIZATION)?;
    let mut hasher = blake3::Hasher::new();
    hasher
        .update(repository.as_bytes())
        .update(credential.as_bytes());
    Some(hasher.finalize())
}

struct Known {
    proof: OwnerProof,
    /// A moment before the owner gave the proof.
    asked: Moment,
}

impl Routing {
    pub(crate) fn new(node: OwnerNode, client: reqwest::Client) -> Self {
        Self {
            node,
            client,
            known: Mutex::default(),
            admitted: Mutex::default(),
            owners: Lookups::default(),
            own: Lookups::default(),
            limits: Limits::default(),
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
    async fn owner(&self, client: &CellClient, repository: Uuid) -> Confirmation {
        let lookup = async {
            let known = self
                .known()
                .get(&repository)
                .map(|known| known.proof.node.clone());
            let asked = Moment::now();
            let confirmed = match known.filter(|node| *node != self.node) {
                Some(peer) => self.ask(&peer, repository).await,
                None => None,
            };
            let proof = match confirmed {
                Some(proof) => proof,
                None => {
                    self.known().remove(&repository);
                    client.repository_owner(repository).await?
                }
            };
            self.remember(repository, proof.clone(), asked);
            Ok(proof)
        };
        self.owners.share(repository, lookup).await
    }

    /// Prove that this node still owns a repository that a peer found here.
    ///
    /// Only its own Cell can tell that. The last known owner may be the peer that asks.
    async fn still_owner(&self, client: &CellClient, repository: Uuid) -> Confirmation {
        let lookup = async {
            let asked = Moment::now();
            let proof = client.repository_owner(repository).await?;
            self.remember(repository, proof.clone(), asked);
            Ok(proof)
        };
        self.own.share(repository, lookup).await
    }

    /// Note a proof that its owner gave after `asked`.
    fn remember(&self, repository: Uuid, proof: OwnerProof, asked: Moment) {
        let mut known = self.known();
        // Proofs can arrive in another order than their Cells gave them.
        let last = known.get(&repository);
        let last = last.map(|last| (last.proof.epoch, last.asked.steady));
        if last > Some((proof.epoch, asked.steady)) {
            return;
        }
        if known.len() >= KNOWN_OWNERS {
            known.clear();
        }
        known.insert(repository, Known { proof, asked });
    }

    /// Note that a commit proved this node's ownership in `epoch` after `asked`.
    pub(crate) fn renew(&self, repository: Uuid, epoch: u64, asked: Moment) {
        let node = self.node.clone();
        self.remember(repository, OwnerProof { node, epoch }, asked);
    }

    /// The owner, if it answered a moment ago.
    fn recent(&self, repository: Uuid) -> Option<OwnerProof> {
        let known = self.known();
        let known = known.get(&repository)?;
        let is_recent = known.asked.is_within(self.limits.recent);
        is_recent.then(|| known.proof.clone())
    }

    /// The owner that a request can rely on without another lookup.
    fn assumed(&self, repository: Uuid, surface: Surface, request: &Request) -> Option<OwnerProof> {
        let known = self.known();
        let known = known.get(&repository)?;
        let is_recent = || known.asked.is_within(self.limits.recent);
        let is_assumed = if !self.is_local(&known.proof) {
            // The peer checks each request on arrival, and a read can run again elsewhere.
            is_read(surface, request) || is_recent()
        } else if is_push(surface, request) {
            // The commit of a push proves the owner in the Cell. A push that fails asks then.
            is_recent()
        } else {
            // The next owner shows nothing newer while this lease lasts.
            reads_refs(surface, request) && known.asked.is_within(self.limits.lease)
        };
        is_assumed.then(|| known.proof.clone())
    }

    /// Send a request to an owner that did not confirm its proof for it. The request
    /// comes back if that peer did not take it. So does one that this node has not
    /// checked, if the peer refused it.
    async fn send(
        &self,
        replies: &Replies,
        binding: Binding,
        request: Request,
        is_checked: bool,
    ) -> Dispatch {
        if !can_keep(&request) {
            return Dispatch::Local(request);
        }
        let is_read = is_read(binding.surface, &request);
        let is_fetch = is_fetch(binding.surface, &request);
        let (parts, body) = request.into_parts();
        let body = axum::body::to_bytes(body, MAX_KEPT_BODY);
        let Ok(Ok(body)) = tokio::time::timeout(BODY_BUDGET, body).await else {
            return Dispatch::Response(StatusCode::REQUEST_TIMEOUT.into_response());
        };
        let copy = || Request::from_parts(parts.clone(), Body::from(body.clone()));
        let repository = binding.repository;
        let relay = if is_fetch {
            Some(replies.relay(repository, &parts, &body).await)
        } else {
            None
        };
        // Only a read can go to a node that may have stopped long ago. Its client should
        // not wait for a whole lease then.
        let may_have_stopped = is_read && self.recent(repository).is_none();
        let limit = if may_have_stopped {
            ASK_BUDGET
        } else {
            SERVING_LEASE
        };
        match forward(self, &binding, copy(), relay, limit).await {
            Ok(Some(response)) => {
                // The peer checks every request, so this only tells whom to ask first.
                if let Some(known) = self.known().get_mut(&repository)
                    && known.proof == binding.proof
                {
                    known.asked = Moment::now();
                }
                let is_refused = matches!(
                    response.status(),
                    StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
                );
                if is_refused && !is_checked {
                    return Dispatch::Local(copy());
                }
                return Dispatch::Response(response);
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(%repository, %error, "Repository owner transport failed");
                // The peer may have run the request, and only a read can run again.
                if !is_read {
                    return Dispatch::Response(unavailable());
                }
            }
        }
        self.known().remove(&repository);
        Dispatch::Local(copy())
    }

    /// Wait until a peer answers nothing for `limit`. A request can take longer, so this
    /// asks for something that needs no Cell.
    async fn silence(&self, peer: &OwnerNode, limit: Duration) {
        let url = format!("https://{}{PATH}", peer.advertise);
        let mut heard = Instant::now();
        while heard.elapsed() < limit {
            tokio::time::sleep(PATIENCE).await;
            let answer = self.client.head(&url).timeout(limit).send();
            if answer.await.is_ok() {
                heard = Instant::now();
            }
        }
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
        let url = format!("https://{}{PATH}/{repository}/flush", peer.advertise);
        let answer = self.client.post(url).timeout(FLUSH_BUDGET).send().await;
        answer
            .and_then(reqwest::Response::error_for_status)
            .map_err(|error| unreachable(error.without_url()))?;
        Ok(())
    }

    async fn ask(&self, peer: &OwnerNode, repository: Uuid) -> Option<OwnerProof> {
        let url = format!("https://{}{PATH}/{repository}", peer.advertise);
        let answer = async {
            let response = self.client.get(url).send().await?;
            response.error_for_status()?.bytes().await
        };
        let answer = tokio::time::timeout(ASK_BUDGET, answer).await.ok()?;
        serde_json::from_slice(&answer.ok()?).ok()
    }

    fn known(&self) -> MutexGuard<'_, HashMap<Uuid, Known>> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn admitted(&self) -> MutexGuard<'_, HashMap<blake3::Hash, Instant>> {
        self.admitted.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn admit(&self, repository: Uuid, headers: &HeaderMap) {
        let Some(admission) = admission(repository, headers) else {
            return;
        };
        let mut admitted = self.admitted();
        if admitted.len() >= MAX_ADMISSIONS {
            admitted.retain(|_, admitted| admitted.elapsed() < ADMISSION);
        }
        if admitted.len() >= MAX_ADMISSIONS {
            admitted.clear();
        }
        admitted.insert(admission, Instant::now());
    }

    fn admitted_lately(&self, repository: Uuid, headers: &HeaderMap) -> bool {
        admission(repository, headers).is_some_and(|admission| {
            let admitted = self.admitted();
            let admitted = admitted.get(&admission);
            admitted.is_some_and(|admitted| admitted.elapsed() < ADMISSION)
        })
    }
}

fn unreachable(source: impl std::error::Error + Send + Sync + 'static) -> crate::Error {
    crate::Error::RepositoryOwner(Box::new(source))
}

fn can_keep(request: &Request) -> bool {
    http_body::Body::size_hint(request.body())
        .exact()
        .is_some_and(|size| size <= MAX_KEPT_BODY as u64)
}

/// Whether a request can run twice.
fn is_read(surface: Surface, request: &Request) -> bool {
    matches!(*request.method(), Method::GET | Method::HEAD) || is_fetch(surface, request)
}

fn is_fetch(surface: Surface, request: &Request) -> bool {
    request.method() == Method::POST && git_tail(surface, request) == Some("git-upload-pack")
}

fn is_push(surface: Surface, request: &Request) -> bool {
    request.method() == Method::POST && git_tail(surface, request) == Some("git-receive-pack")
}

/// Whether a request only lists refs or fetches what they reach.
fn reads_refs(surface: Surface, request: &Request) -> bool {
    let lists_refs =
        request.method() == Method::GET && git_tail(surface, request) == Some("info/refs");
    lists_refs || is_fetch(surface, request)
}

fn git_tail(surface: Surface, request: &Request) -> Option<&str> {
    let is_public = surface == Surface::Public;
    is_public.then(|| crate::git::transport_tail(request.uri().path()))?
}

pub(crate) enum Dispatch {
    Local(Request),
    Response(Response),
}

/// Note that this node admitted the client of a Git request to a repository.
pub(crate) fn admit(server: &Server, repository: Uuid, headers: &HeaderMap) {
    if let Some(routing) = &server.owner_routing {
        routing.admit(repository, headers);
    }
}

/// Let the last known owner of a repository answer a Git request that this node has not
/// checked. The owner checks each request itself.
///
/// The request comes back if this node has to check it first, or if the owner refused it.
/// Its name can have moved to another repository since. A client that this node has not
/// admitted lately could tell from the time or the kind of an answer that the repository
/// exists.
pub(crate) async fn relay(server: &Server, repository: Uuid, request: Request) -> Dispatch {
    let surface = Surface::Public;
    let peer = server.owner_routing.as_ref().and_then(|routing| {
        let proof = routing.assumed(repository, surface, &request)?;
        let is_peer = !routing.is_local(&proof);
        (is_peer && routing.admitted_lately(repository, request.headers()))
            .then_some((routing, proof))
    });
    let Some((routing, proof)) = peer else {
        return Dispatch::Local(request);
    };
    let binding = Binding {
        repository,
        proof,
        surface,
    };
    routing.send(&server.replies, binding, request, false).await
}

/// Whether [`dispatch`] will look up the owner of a repository for a Git request.
pub(crate) fn needs_proof(server: &Server, repository: Uuid, request: &Request) -> bool {
    let routing = server.owner_routing.as_ref();
    routing.is_some_and(|routing| {
        let assumed = routing.assumed(repository, Surface::Public, request);
        assumed.is_none()
    })
}

/// Look up the owner of a repository while a request for it is still being checked, so
/// that [`dispatch`] can rely on the proof.
pub(crate) async fn prove_ahead(server: &Server, repository: Uuid) {
    if let (Some(routing), Some(client)) = (&server.owner_routing, server.cells())
        && let Err(error) = routing.owner(&client, repository).await
    {
        tracing::debug!(%repository, %error, "Repository owner is unknown");
    }
}

pub(crate) async fn dispatch(
    server: &Server,
    mut request: Request,
    repository: Option<Uuid>,
    surface: Surface,
) -> Dispatch {
    let forwarded = request.extensions().get::<Forwarded>().cloned();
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
    let expected = forwarded.as_ref().map(|forwarded| &*forwarded.0);
    if expected.is_some_and(|binding| binding.repository != repo || binding.surface != surface) {
        return Dispatch::Response(StatusCode::NOT_FOUND.into_response());
    }
    let Some(client) = server.cells() else {
        return Dispatch::Response(unavailable());
    };
    let mut assumed = routing.assumed(repo, surface, &request);
    if let Some(proof) = assumed.take_if(|proof| !routing.is_local(proof))
        && expected.is_none()
    {
        let binding = Binding {
            repository: repo,
            proof,
            surface,
        };
        request = match routing.send(&server.replies, binding, request, true).await {
            Dispatch::Local(request) => request,
            response => return response,
        };
    }
    let entry = server.repositories.by_id(repo);
    let assumed = assumed.filter(|proof| {
        expected.is_none_or(|binding| binding.proof == *proof)
            && entry
                .as_ref()
                .is_some_and(|entry| entry.push_log.serves(proof.epoch))
    });
    let confirmed = assumed.is_none();
    let started = Instant::now();
    let proof = if let Some(proof) = assumed {
        Ok(proof)
    } else if expected.is_some() {
        routing.still_owner(&client, repo).await
    } else {
        routing.owner(&client, repo).await
    };
    let proof = match proof {
        Ok(proof) => proof,
        Err(error) => {
            tracing::warn!(repository = %repo, %error, "Repository owner could not be confirmed");
            let response = if expected.is_some() {
                refused()
            } else {
                unavailable()
            };
            return Dispatch::Response(response);
        }
    };
    // An election can invalidate even a newly acquired proof before the
    // peer admits the request. Keep one bounded copy for a fresh lookup.
    // send() never returns a push on an ambiguous transport failure.
    let proof = if client.durability == crate::CellDurabilityMode::Quorum
        && expected.is_none()
        && !routing.is_local(&proof)
        && (is_push(surface, &request) || reads_refs(surface, &request))
        && can_keep(&request)
    {
        let binding = Binding {
            repository: repo,
            proof,
            surface,
        };
        request = match routing.send(&server.replies, binding, request, true).await {
            Dispatch::Local(request) => request,
            response => return response,
        };
        tracing::debug!(repository = %repo, "Refreshing refused Git owner proof");
        match routing.still_owner(&client, repo).await {
            Ok(proof) => proof,
            Err(error) => {
                tracing::warn!(repository = %repo, %error, "Repository owner refresh failed");
                return Dispatch::Response(unavailable());
            }
        }
    } else {
        proof
    };
    let local = routing.is_local(&proof);
    if confirmed {
        tracing::debug!(
            repository = %repo,
            local,
            elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
            "Repository owner confirmed"
        );
    }
    if let Some(binding) = expected {
        // Every forwarded request re-enters the public boundary. Binding the
        // proof to this process and epoch prevents forwarding loops and stale
        // owners from starting a handler after a handoff.
        if !local || binding.proof != proof {
            return Dispatch::Response(refused());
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
        if let Some(entry) = entry
            && let Err(error) = entry.push_log.observe(server, &entry, proof.epoch).await
        {
            tracing::warn!(repository = %repo, %error, "Accepted Git pushes are not installed yet");
            return Dispatch::Response(unavailable());
        }
        let admission = Admission {
            confirmed,
            ..Admission::new(repo, proof)
        };
        request.extensions_mut().insert(Arc::new(admission));
        return Dispatch::Local(request);
    }
    let binding = Binding {
        repository: repo,
        proof,
        surface,
    };
    let response = match forward(routing, &binding, request, None, SERVING_LEASE).await {
        Ok(Some(response)) => response,
        Ok(None) => {
            routing.known().remove(&repo);
            tracing::warn!(repository = %repo, "Repository owner did not admit the request");
            unavailable()
        }
        Err(error) => {
            tracing::warn!(repository = %repo, %error, "Repository owner transport failed");
            unavailable()
        }
    };
    Dispatch::Response(response)
}

fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [(header::RETRY_AFTER, "1")],
    )
        .into_response()
}

/// Answer a peer's request that this node did not start.
fn refused() -> Response {
    let mut response = unavailable();
    let headers = response.headers_mut();
    headers.insert(REFUSED, HeaderValue::from_static("1"));
    response
}

/// Send a request to the peer in its binding, unless that node answers nothing for
/// `limit`. Without a response, the peer did not start the request.
async fn forward(
    routing: &Routing,
    binding: &Binding,
    request: Request,
    relay: Option<Relay<'_>>,
    limit: Duration,
) -> crate::Result<Option<Response>> {
    let (mut parts, body) = request.into_parts();
    let target = parts
        .uri
        .path_and_query()
        .map_or("/", |value| value.as_str());
    let target = HeaderValue::from_str(target)
        .map_err(|_| crate::Error::Config("repository request target cannot be forwarded"))?;
    let token = serde_json::to_string(binding)?;
    end_to_end(&mut parts.headers);
    if let Some(relay) = &relay {
        parts.headers.insert(replies::TAG, relay.tag());
    }
    let endpoint = format!("https://{}{PATH}", binding.proof.node.advertise);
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
    let lost = |source: Box<dyn std::error::Error + Send + Sync>| crate::Error::PeerTls {
        context: "repository owner HTTP dispatch",
        source,
    };
    let answer = tokio::select! {
        answer = request.send() => answer,
        // After a whole lease, the peer has lost all repositories.
        () = routing.silence(&binding.proof.node, limit) => {
            return Err(lost("the owner stopped answering".into()));
        }
    };
    let response = match answer {
        Ok(response) => response,
        Err(error) if error.is_connect() => return Ok(None),
        Err(error) => return Err(lost(Box::new(error.without_url()))),
    };
    let mut headers = response.headers().clone();
    if headers.contains_key(REFUSED) {
        return Ok(None);
    }
    let tag = headers.remove(replies::TAG);
    end_to_end(&mut headers);
    let status = response.status();
    let mut response = Response::new(Body::from_stream(response.bytes_stream()));
    *response.headers_mut() = headers;
    *response.status_mut() = status;
    if let (Some(relay), Some(tag)) = (relay, tag) {
        let complete = relay.complete(response, &tag).await;
        response = complete.map_err(|error| lost(Box::new(error)))?;
    }
    Ok(Some(response))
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
        replies::TAG.as_str(),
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
    use futures_util::future::join_all;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn proof(epoch: u64) -> OwnerProof {
        OwnerProof {
            epoch,
            node: OwnerNode {
                name: "owner".into(),
                advertise: "localhost".into(),
                generation: "one".into(),
            },
        }
    }

    /// The owner can change after a lookup began, and accept pushes.
    #[tokio::test(start_paused = true)]
    async fn requests_share_only_a_lookup_that_begins_after_them() {
        let (lookups, repo) = (Lookups::default(), Uuid::now_v7());
        let number = AtomicU64::new(0);
        let lookup = async || {
            let proof = proof(number.fetch_add(1, Ordering::Relaxed));
            tokio::time::sleep(Duration::from_millis(10)).await;
            Ok(proof)
        };
        let crowd = std::iter::repeat_n(repo, LOOKUPS + 2);
        let requests = crowd.chain([Uuid::now_v7()]);
        let found = join_all(requests.map(|repo| lookups.share(repo, lookup()))).await;
        let found = found.into_iter().map(|found| found.unwrap().epoch);
        // Four look at once, and two of the crowd wait. Another repository has its own.
        assert_eq!(found.collect::<Vec<_>>(), [0, 1, 2, 3, 5, 5, 4]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_lookup_fails_only_for_the_requests_that_share_it() {
        let (lookups, repo) = (Lookups::default(), Uuid::now_v7());
        let fail = async || {
            tokio::task::yield_now().await;
            Err(crate::cells::Error::Unavailable)
        };
        let failed = (0..LOOKUPS + 2).map(|_| lookups.share(repo, fail()));
        let failed = join_all(failed).await.into_iter().map(Result::unwrap_err);
        let mut failed = failed.collect::<Vec<_>>();
        failed.dedup_by(|next, last| Arc::ptr_eq(next, last));
        assert_eq!(failed.len(), LOOKUPS + 1);
    }

    /// A node that is gone answers nothing until the request has no time left.
    #[tokio::test(start_paused = true)]
    async fn a_lookup_waits_only_briefly_for_others_that_hang() {
        let (lookups, repo) = (Lookups::default(), Uuid::now_v7());
        let hanging = (0..LOOKUPS).map(|_| lookups.share(repo, std::future::pending()));
        let started = tokio::time::Instant::now();
        tokio::select! {
            biased;
            _ = join_all(hanging) => {}
            _ = lookups.share(repo, async { Ok(proof(1)) }) => {}
        }
        assert_eq!(started.elapsed(), ASK_BUDGET);
    }

    #[test]
    fn a_moment_passes_on_either_clock() {
        let (now, ago) = (Moment::now(), Duration::from_secs(120));
        let steady = now.steady - ago;
        // The second wall clock was set back.
        let [past, future] = [now.wall - ago, now.wall + ago];
        let moments = [
            now,
            Moment { steady, ..now },
            Moment { wall: past, ..now },
            Moment {
                wall: future,
                ..now
            },
        ];
        let recent = moments.map(|moment| moment.is_within(ago / 2));
        assert_eq!(recent, [true, false, false, false]);
    }

    #[test]
    fn a_proof_that_arrives_late_ends_no_lease() {
        let node = |name: &str| OwnerNode {
            name: name.into(),
            advertise: "localhost".into(),
            generation: "one".into(),
        };
        let mut routing = Routing::new(node("here"), reqwest::Client::new());
        routing.limits.lease = Duration::from_secs(60);
        let repo = Uuid::now_v7();
        routing.renew(repo, 2, Moment::now());
        let outdated = OwnerProof {
            node: node("peer"),
            epoch: 1,
        };
        routing.remember(repo, outdated, Moment::now());
        let list = Request::builder().uri("/team/repo.git/info/refs");
        let list = list.body(Body::empty()).unwrap();
        let owner = routing.assumed(repo, Surface::Public, &list);
        assert_eq!(owner.map(|proof| proof.epoch), Some(2));
    }

    /// A node that listens here, but answers nothing yet.
    async fn listen() -> (tokio::net::TcpListener, OwnerNode) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let node = OwnerNode {
            name: "peer".into(),
            advertise: listener.local_addr().unwrap().to_string(),
            generation: "one".into(),
        };
        (listener, node)
    }

    /// Give every request of a peer the same reply.
    fn answer(
        listener: tokio::net::TcpListener,
        reply: impl Fn() -> Response + Clone + Send + Sync + 'static,
    ) -> (
        reqwest::Client,
        tokio::task::JoinHandle<std::io::Result<()>>,
    ) {
        let files = crate::tests::tls::IdentityFiles::generate();
        let config = files.config("https://localhost:8789".parse().unwrap());
        let tls = crate::peer::tls::LoadedPeerTls::load(&config).unwrap();
        let client = crate::peer::PeerTransport::new(&tls).unwrap().stream_http;
        let app = Router::new().route(PATH, any(move || std::future::ready(reply())));
        let answers = axum::serve(tls.listener(listener), app);
        (client, tokio::spawn(answers.into_future()))
    }

    #[tokio::test]
    async fn only_a_pre_admission_refusal_returns_the_push_for_rerouting() {
        for before_admission in [true, false] {
            let (listener, node) = listen().await;
            let (client, answers) = answer(listener, move || {
                if before_admission {
                    refused()
                } else {
                    unavailable()
                }
            });
            let routing = Routing::new(node.clone(), client);
            let binding = Binding {
                repository: Uuid::now_v7(),
                proof: OwnerProof { node, epoch: 1 },
                surface: Surface::Public,
            };
            let request = Request::post("/git/team/repo.git/git-receive-pack")
                .body(Body::from("push"))
                .unwrap();
            let result = routing.send(&Replies::new(0), binding, request, true).await;
            match result {
                Dispatch::Local(request) => {
                    assert!(before_admission);
                    assert_eq!(
                        axum::body::to_bytes(request.into_body(), 8).await.unwrap(),
                        "push"
                    );
                }
                Dispatch::Response(response) => {
                    assert!(!before_admission);
                    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
                }
            }
            answers.abort();
        }
    }

    /// The name of a repository can have moved, which its last owner does not tell.
    #[tokio::test]
    async fn a_refusal_counts_only_after_this_node_checked_the_request() {
        let (listener, node) = listen().await;
        let (client, answers) = answer(listener, || StatusCode::NOT_FOUND.into_response());
        let routing = Routing::new(node.clone(), client);
        let replies = Replies::new(0);
        let send = async |is_checked| {
            let binding = Binding {
                repository: Uuid::now_v7(),
                proof: OwnerProof {
                    node: node.clone(),
                    epoch: 1,
                },
                surface: Surface::Public,
            };
            let request = Request::post("/team/repo.git/git-upload-pack");
            let request = request.body(Body::from("0000")).unwrap();
            routing.send(&replies, binding, request, is_checked).await
        };
        let checked = match send(true).await {
            Dispatch::Response(response) => response.status(),
            Dispatch::Local(_) => panic!("the refusal was ignored"),
        };
        assert_eq!(checked, StatusCode::NOT_FOUND);
        let unchecked = match send(false).await {
            Dispatch::Local(request) => request.into_body(),
            Dispatch::Response(response) => panic!("refused with {}", response.status()),
        };
        assert_eq!(axum::body::to_bytes(unchecked, 8).await.unwrap(), "0000");
        answers.abort();
    }

    #[tokio::test]
    async fn only_a_peer_that_answers_nothing_loses_its_requests() {
        let (busy, busy_node) = listen().await;
        let (_frozen, frozen_node) = listen().await;
        let (client, answers) = answer(busy, || StatusCode::BAD_REQUEST.into_response());

        let routing = Routing::new(busy_node.clone(), client);
        let limit = Duration::from_millis(500);
        let silence = async |node: &OwnerNode| {
            let silence = routing.silence(node, limit);
            tokio::time::timeout(PATIENCE * 3, silence).await.is_ok()
        };
        let (busy, frozen) = tokio::join!(silence(&busy_node), silence(&frozen_node));
        assert_eq!((busy, frozen), (false, true));
        answers.abort();
    }
}
