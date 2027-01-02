//! One-use Cell owner offers and bounded, verified peer responses.
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{ConnectInfo, Request, State},
    http::{StatusCode, uri::Authority},
    response::Response,
    routing::post,
};
use cellule::fleet::management::NodeView;
use crab_coordination::read_retention_runtime::RetainedRead;
use crab_remote_git::GeneratedPack;
use futures_util::{StreamExt, TryStreamExt};
use tokio::{
    sync::{Mutex as AsyncMutex, OwnedMutexGuard, Semaphore},
    time::{Instant, timeout, timeout_at},
};
use tokio_util::sync::CancellationToken;

use super::{
    GitError,
    assembly::Binding,
    retention::{self, WORK_LIMIT},
    snapshot::{Claim, Frame, Header, MAX_FRAME, Snapshot},
};
use crate::{metrics::AssemblyEvent, peer::tls::PeerTlsIdentity, server::Server};

const BUILD: &str = "/internal/git/assembly/v2";
const CONFIRM: &str = "/internal/git/assembly/v2/confirm";
const ADMISSION: Duration = Duration::from_secs(5);
const PREFIX: usize = 8 + 32;
const JOB: &str = "x-crab-assembly-job";
const DIGEST: &str = "x-crab-assembly-digest";
const MAX_RESPONSE: u64 = 256 << 20;
const BUSY: StatusCode = StatusCode::TOO_MANY_REQUESTS;
const FAILED: StatusCode = StatusCode::SERVICE_UNAVAILABLE;

// A worker may keep a recently adopted claim for a short burst. This
// absolute window never slides on access. The worker's retention session
// owns renewal, cancellation and release, including during shutdown.
const HOLD: Duration = Duration::from_secs(8);
const MAX_HELD: usize = 16;

// Limit head-of-line blocking behind a large or stalled first selection.
// On timeout the caller can still issue its own independent checkpoint.
const OPEN_WAIT: Duration = Duration::from_secs(1);

#[derive(PartialEq, Eq, Hash)]
struct Destination {
    binding: Binding,
    worker: String,
    generation: String,
}

pub(super) struct Hint {
    expires: Instant,
    claim: Claim,
}

type Slot = Arc<AsyncMutex<Option<Hint>>>;
pub(super) type Opening = OwnedMutexGuard<Option<Hint>>;

struct Held {
    header: Header,
    sources: blake3::Hash,
    retained: RetainedRead,
    expires: Instant,
}

pub(crate) struct Dispatch {
    pending: Mutex<HashSet<blake3::Hash>>,
    hints: Mutex<HashMap<Destination, Slot>>,
    held: Arc<Mutex<HashMap<String, Held>>>,
    slots: Arc<Semaphore>,
}

impl Dispatch {
    pub(crate) fn new(slots: usize) -> Self {
        Self {
            pending: Mutex::default(),
            hints: Mutex::default(),
            held: Arc::default(),
            slots: Arc::new(Semaphore::new(slots)),
        }
    }

    fn slot(&self, binding: Binding, peer: &NodeView) -> Option<Slot> {
        let key = Destination {
            binding,
            worker: peer.id.clone(),
            generation: peer.generation.clone(),
        };
        let mut hints = self.hints.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(slot) = hints.get(&key) {
            return Some(slot.clone());
        }
        if hints.len() >= MAX_HELD {
            hints.retain(|_, slot| {
                Arc::strong_count(slot) > 1
                    || slot.try_lock().is_ok_and(|state| {
                        state
                            .as_ref()
                            .is_some_and(|hint| Instant::now() < hint.expires)
                    })
            });
            if hints.len() >= MAX_HELD {
                return None;
            }
        }
        let slot = Slot::default();
        hints.insert(key, slot.clone());
        Some(slot)
    }

    // Only a cold opener keeps the async guard through verification. A failed
    // or cancelled opener drops an empty slot. Hits never serialize pack work.
    pub(super) async fn registration(
        &self,
        binding: Binding,
        peer: &NodeView,
        rejected: Option<&Claim>,
        cancel: &CancellationToken,
    ) -> Result<(Option<Claim>, Option<Opening>), GitError> {
        let Some(slot) = self.slot(binding, peer) else {
            return Ok((None, None));
        };
        let started = Instant::now();
        let result = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(GitError::Cancelled),
            result = timeout(OPEN_WAIT, slot.lock_owned()) => result,
        };
        tracing::debug!(target: "crab_server::git::assembly",
            registration_wait_us = started.elapsed().as_micros() as u64, "Git registration wait");
        let Ok(mut state) = result else {
            return Ok((None, None));
        };
        if let Some(hint) = state.as_ref().filter(|hint| Instant::now() < hint.expires) {
            match rejected {
                None => return Ok((Some(hint.claim.clone()), None)),
                // A late miss must not erase a newer verified registration.
                Some(old) if *old != hint.claim => return Ok((None, None)),
                Some(_) => {}
            }
        }
        *state = None;
        Ok((None, Some(state)))
    }

    pub(super) fn keep(&self, snapshot: &Snapshot, retained: RetainedRead) {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        if held.len() >= MAX_HELD {
            return;
        }
        let expires = Instant::now() + HOLD;
        let key = snapshot.header.claim.owner.clone();
        let entry = Held {
            header: snapshot.header.clone(),
            sources: snapshot.sources,
            retained,
            expires,
        };
        held.insert(key.clone(), entry);
        let entries = Arc::downgrade(&self.held);
        tokio::spawn(async move {
            tokio::time::sleep_until(expires).await;
            if let Some(entries) = entries.upgrade() {
                entries
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&key);
            }
        });
    }

    fn retained(&self, snapshot: &Snapshot) -> Result<Option<RetainedRead>, StatusCode> {
        let mut header = snapshot.header.clone();
        if header.reuse.take().is_none() {
            return Ok(None);
        }
        let held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = held
            .get(&header.claim.owner)
            .filter(|entry| Instant::now() < entry.expires)
            .ok_or(StatusCode::PRECONDITION_FAILED)?;
        if entry.header != header || entry.sources != snapshot.sources {
            return Err(StatusCode::FORBIDDEN);
        }
        // Stay alive across confirmation and generation. Timed eviction must
        // not close a live reader, and a lost lease still fails at pin().
        Ok(Some(entry.retained.clone()))
    }

    fn register(&self, id: blake3::Hash) -> Result<Pending<'_>, GitError> {
        if !self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id)
        {
            return Err(GitError::Busy);
        }
        Ok(Pending { dispatch: self, id })
    }

    fn take(&self, id: &blake3::Hash) -> bool {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id)
    }
}

// Only elected producers register, while holding a transfer permit. Dropping
// the request withdraws an unconsumed offer, including on transport failure.
struct Pending<'a> {
    dispatch: &'a Dispatch,
    id: blake3::Hash,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.dispatch.take(&self.id);
    }
}

fn millis() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_millis()
        .try_into()
        .ok()
}

fn remaining(expires: u64, now: u64) -> Option<Duration> {
    let left = Duration::from_millis(expires.checked_sub(now)?);
    (!left.is_zero() && left <= WORK_LIMIT).then_some(left)
}

// The frame includes a unique private claim incarnation, issuing node,
// repository and epoch. A different worker or expiry requires a new offer.
fn job_id(name: &str, generation: &str, expires: u64, frame: blake3::Hash) -> blake3::Hash {
    let mut hash = blake3::Hasher::new_derive_key("crab git assembly offer v2");
    for s in [name, generation] {
        hash.update(&(s.len() as u64).to_be_bytes());
        hash.update(s.as_bytes());
    }
    hash.update(&expires.to_be_bytes());
    hash.update(frame.as_bytes());
    hash.finalize()
}

fn endpoint(address: &str, path: &str) -> Option<String> {
    let authority = address.parse::<Authority>().ok()?;
    if authority.as_str().contains('@') || authority.host().is_empty() {
        return None;
    }
    Some(format!("https://{authority}{path}"))
}

pub(super) enum Outcome {
    Miss,
    Local,
    Lost,
    Verified(GeneratedPack),
}

// Only definite transport loss before a response may start another attempt.
// TLS validation errors, HTTP failures and partial bodies fail closed.
fn lost(error: &reqwest::Error) -> bool {
    use std::io::ErrorKind;
    let mut cause = std::error::Error::source(error);
    while let Some(source) = cause {
        if let Some(io) = source.downcast_ref::<std::io::Error>() {
            return matches!(
                io.kind(),
                ErrorKind::ConnectionRefused
                    | ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::BrokenPipe
            );
        }
        cause = source.source();
    }
    false
}

fn header(response: &reqwest::Response, name: &str) -> Result<blake3::Hash, GitError> {
    let mut values = response.headers().get_all(name).iter();
    let value = values.next().ok_or(GitError::Busy)?;
    if values.next().is_some() {
        return Err(GitError::Busy);
    }
    blake3::Hash::from_hex(value.as_bytes()).map_err(|_| GitError::Busy)
}

fn envelope(
    response: &reqwest::Response,
    id: blake3::Hash,
) -> Result<(u64, blake3::Hash), GitError> {
    if response.status() != StatusCode::OK || header(response, JOB)? != id {
        return Err(GitError::Busy);
    }
    let size = response
        .content_length()
        .filter(|size| (32..=MAX_RESPONSE).contains(size))
        .ok_or(GitError::Busy)?;
    Ok((size, header(response, DIGEST)?))
}

pub(super) async fn target(
    server: &Server,
    cancel: &CancellationToken,
) -> Result<Option<NodeView>, GitError> {
    let started = Instant::now();
    let Some(fleet) = &server.iceberg.fleet else {
        return Ok(None);
    };
    if server.billing.is_some() || !server.accepts_query_work() {
        return Ok(None);
    }

    // The shared Fleet observation excludes expired, draining and pressured
    // nodes and orders remaining candidates by memory use. Try one only.
    let peers = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(GitError::Cancelled),
        peers = fleet.peers() => peers,
    };
    tracing::debug!(target: "crab_server::git::assembly",
        placement_us = started.elapsed().as_micros() as u64, "Git peer discovery finished");
    Ok(peers.into_iter().next())
}

pub(super) async fn offer(
    server: &Server,
    peer: &NodeView,
    frame: &Frame,
    opening: Option<Opening>,
    cancel: &CancellationToken,
) -> Result<Outcome, GitError> {
    let fleet = server.iceberg.fleet.as_ref().ok_or(GitError::Busy)?;
    if !server.accepts_query_work() {
        return Ok(Outcome::Local);
    }
    // Verification inflates objects on the owner. Share CPU and memory
    // admission with inbound builds and never queue holding a peer slot.
    let Ok(slot) = server.pack_dispatch.slots.clone().try_acquire_owned() else {
        return Ok(Outcome::Local);
    };
    let address = endpoint(&peer.address, BUILD).ok_or(GitError::Busy)?;
    let expires = millis()
        .and_then(|m| m.checked_add(WORK_LIMIT.as_millis() as u64))
        .ok_or(GitError::Busy)?;
    let id = job_id(&peer.id, &peer.generation, expires, frame.expected);
    let pending = server.pack_dispatch.register(id)?;
    let mut body = Vec::with_capacity(PREFIX + frame.bytes.len());
    body.extend_from_slice(&expires.to_be_bytes());
    body.extend_from_slice(id.as_bytes());
    body.extend_from_slice(&frame.bytes);
    tracing::debug!(target: "crab_server::git::assembly",
            frame_bytes = body.len(), "Git peer assembly offered");
    server.metrics.assembly(AssemblyEvent::Offered);
    let offered = Instant::now();
    let send = fleet.client.post(address).body(body).send();
    let response = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(GitError::Cancelled),
        () = server.cancellation.cancelled() => return Err(GitError::Cancelled),
        result = timeout(WORK_LIMIT, send) => result.map_err(|_| GitError::Cancelled)?,
    };
    let response = match response {
        Ok(response) => response,
        Err(error) if lost(&error) => return Ok(Outcome::Lost),
        Err(_) => return Err(GitError::Busy),
    };
    let unclaimed = pending.dispatch.take(&id);
    if response.status() == StatusCode::PRECONDITION_FAILED && unclaimed {
        return Ok(Outcome::Miss);
    }
    if response.status() == BUSY && unclaimed {
        server.metrics.assembly(AssemblyEvent::Refused);
        return Ok(Outcome::Local);
    }
    if unclaimed {
        return Err(GitError::Busy);
    }
    let (size, hash) = envelope(&response, id)?;
    tracing::debug!(target: "crab_server::git::assembly",
        dispatch_us = offered.elapsed().as_micros() as u64, "Git peer returned headers");
    let reservation = server
        .local_staging
        .reserve(1, cancel)
        .map_err(|_| GitError::Busy)?;
    let scratch = server.local_staging.scratch(Arc::new(reservation));
    let disk = Arc::new(server.local_staging.clone());
    let frame = frame.clone();
    let stop = cancel.child_token();
    let _guard = stop.clone().drop_guard();
    // A dropped producer must interrupt even a blocked network read. The
    // blocking task owns both disk charges until verification unwinds.
    let stream = response
        .bytes_stream()
        .map_err(std::io::Error::other)
        .take_until(stop.clone().cancelled_owned());
    let reader = tokio_util::io::StreamReader::new(Box::pin(stream));
    let reader = tokio_util::io::SyncIoBridge::new(reader);
    let (pack, header) = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let snapshot = frame.decode()?;
        let pack = GeneratedPack::verify_response(
            reader,
            size,
            *hash.as_bytes(),
            &snapshot.selection.objects,
            disk,
            &scratch,
            &stop,
        )?;
        Ok::<_, GitError>((pack, snapshot.header))
    })
    .await??;
    // The issuer remembers no lease, only a short-lived hint after exact
    // verification. Starting its clock at dispatch leaves room for transit.
    if let Some(mut state) = opening {
        if header.reuse.is_some() {
            return Err(GitError::Busy);
        }
        *state = Some(Hint {
            expires: offered + HOLD - Duration::from_secs(1),
            claim: header.claim,
        });
    }
    Ok(Outcome::Verified(pack))
}

pub(crate) fn router(server: Arc<Server>) -> Router {
    Router::new()
        .route(BUILD, post(receive))
        .route(CONFIRM, post(confirm))
        .with_state(server)
}

async fn confirm(
    State(server): State<Arc<Server>>,
    ConnectInfo(_): ConnectInfo<PeerTlsIdentity>,
    request: Request,
) -> Result<StatusCode, StatusCode> {
    let bytes = timeout(ADMISSION, to_bytes(request.into_body(), 32))
        .await
        .map_err(|_| FAILED)?
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    let id = blake3::Hash::from_bytes(
        bytes
            .as_ref()
            .try_into()
            .map_err(|_| StatusCode::BAD_REQUEST)?,
    );
    if server.cancellation.is_cancelled() || !server.pack_dispatch.take(&id) {
        return Err(StatusCode::FORBIDDEN);
    }
    server.metrics.assembly(AssemblyEvent::Accepted);
    Ok(StatusCode::NO_CONTENT)
}

async fn receive(
    State(server): State<Arc<Server>>,
    ConnectInfo(_): ConnectInfo<PeerTlsIdentity>,
    request: Request,
) -> Result<Response, StatusCode> {
    let fleet = server.iceberg.fleet.as_ref().ok_or(FAILED)?;
    if server.billing.is_some() || !server.accepts_new_cells() || !server.accepts_query_work() {
        return Err(BUSY);
    }
    let slot = server
        .pack_dispatch
        .slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| BUSY)?;
    let cancel = server.cancellation.child_token();
    let transfer = server.acquire_transfer(&cancel).await.map_err(|_| BUSY)?;
    let bytes = timeout(ADMISSION, to_bytes(request.into_body(), MAX_FRAME + PREFIX))
        .await
        .map_err(|_| FAILED)?
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    let (prefix, body) = bytes
        .split_at_checked(PREFIX)
        .ok_or(StatusCode::BAD_REQUEST)?;
    let expires = u64::from_be_bytes(
        prefix[..8]
            .try_into()
            .map_err(|_| StatusCode::BAD_REQUEST)?,
    );
    let now = millis().ok_or(FAILED)?;
    let deadline = Instant::now() + remaining(expires, now).ok_or(StatusCode::REQUEST_TIMEOUT)?;
    let expected = blake3::hash(body);
    let id = job_id(&fleet.node.name, &fleet.node.generation, expires, expected);
    if id.as_bytes() != &prefix[8..] {
        return Err(StatusCode::FORBIDDEN);
    }
    let frame = Frame {
        expected,
        bytes: body.to_vec(),
    };
    let admitting = Instant::now();
    let admission = async {
        let snapshot = tokio::task::spawn_blocking(move || frame.decode())
            .await
            .map_err(|_| FAILED)?
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        let header = &snapshot.header;
        let entry = server
            .repositories
            .by_id(header.binding.repository)
            .ok_or(StatusCode::FORBIDDEN)?;
        if server.owns_repository(&header.issuer) {
            return Err(StatusCode::FORBIDDEN);
        }
        retention::verify_issuer(&server, &entry, header)
            .await
            .map_err(|_| StatusCode::FORBIDDEN)?;
        let retained = server.pack_dispatch.retained(&snapshot)?;
        // The builder charges actual pack growth separately through PackSpace.
        let scratch = server
            .local_staging
            .reserve(MAX_FRAME as u64, &cancel)
            .map_err(|_| BUSY)?;
        // A fleet may share a TLS certificate. Only the proven Cell owner's
        // live producer can confirm this exact offer, once, on its own listener.
        let url = endpoint(&header.issuer.node.advertise, CONFIRM).ok_or(FAILED)?;
        let checking = Instant::now();
        let reply = fleet
            .client
            .post(url)
            .body(id.as_bytes().to_vec())
            .send()
            .await
            .map_err(|_| FAILED)?;
        if reply.status() != StatusCode::NO_CONTENT {
            return Err(StatusCode::FORBIDDEN);
        }
        tracing::debug!(target: "crab_server::git::assembly",
            admission_us = (checking - admitting).as_micros() as u64,
            confirm_us = checking.elapsed().as_micros() as u64, "Git worker admitted offer");
        Ok((snapshot, scratch, retained))
    };
    let (snapshot, scratch, retained) =
        timeout_at(deadline.min(Instant::now() + ADMISSION), admission)
            .await
            .map_err(|_| FAILED)??;
    if Instant::now() >= deadline || cancel.is_cancelled() {
        return Err(FAILED);
    }
    // HTTP disconnect drops this handler. The task keeps every reservation
    // through cancellation and drain. Shutdown waits for the transfer permit.
    let stop = cancel.clone().drop_guard();
    let mut task = tokio::spawn(async move {
        let held = (slot, transfer, scratch);
        let build = retention::build(&server, snapshot, retained, &cancel);
        tokio::pin!(build);
        let pack = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                // Record the stop before draining. The pinned read and its
                // reservations must outlive any outstanding provider work.
                server.metrics.assembly(AssemblyEvent::WorkerCancelled);
                let _ = build.await;
                return Err(FAILED);
            }
            result = &mut build => result.map_err(|_| FAILED)?,
        };
        if pack.size() > MAX_RESPONSE {
            return Err(FAILED);
        }
        let file = tokio::fs::File::open(pack.path())
            .await
            .map_err(|_| FAILED)?;
        Ok((held, pack, file))
    });
    let (held, pack, file) = timeout_at(deadline, &mut task)
        .await
        .map_err(|_| FAILED)?
        .map_err(|_| FAILED)??;
    let (send, recv) = tokio::sync::mpsc::channel(2);
    let body = futures_util::stream::unfold(recv, |mut recv| async {
        recv.recv().await.map(|chunk| (chunk, recv))
    });
    let response = Response::builder()
        .header(JOB, id.to_hex().as_str())
        .header(
            DIGEST,
            blake3::Hash::from_bytes(*pack.content_hash())
                .to_hex()
                .as_str(),
        )
        .header(axum::http::header::CONTENT_LENGTH, pack.size())
        .body(Body::from_stream(body))
        .map_err(|_| FAILED)?;
    let cancel = stop.disarm();
    // A stalled peer may stop polling the HTTP body entirely. Enforce the
    // deadline independently and let a short Content-Length fail the owner.
    tokio::spawn(async move {
        let _held = (held, pack);
        let mut chunks = tokio_util::io::ReaderStream::with_capacity(file, 64 * 1024);
        let copy = async {
            while let Some(chunk) = chunks.next().await {
                if send.send(chunk).await.is_err() {
                    break;
                }
            }
        };
        tokio::select! {
            () = cancel.cancelled() => {}
            () = send.closed() => {}
            _ = timeout_at(deadline, copy) => {}
        }
    });
    Ok(response)
}

#[cfg(test)]
#[path = "dispatch_tests.rs"]
mod tests;
