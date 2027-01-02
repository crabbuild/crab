//! Replies that carry a small pack in one piece, from memory.
//!
//! Many clients fetch one commit at about the same time. Servers keep such a reply, so
//! that they read its pack once. A server that relays these fetches also gets it only once
//! from the repository's owner: the owner still checks every request, but only names the
//! reply if the other server has it.

use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use axum::{
    body::{Body, Bytes},
    http::{HeaderName, HeaderValue, header, request::Parts},
    response::Response,
};
use blake3::Hash;
use crab_remote_git::GeneratedPack;
use futures_util::StreamExt as _;
use tokio::{
    sync::{OnceCell, OwnedSemaphorePermit, Semaphore},
    time::Instant,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// Tag of the reply that a server has for the fetch it relays, or nothing. The owner
/// answers with the tag of its own reply, and without a body if they are equal.
pub(crate) const TAG: HeaderName = HeaderName::from_static("x-crab-peer-reply");
/// Largest pack in such a reply. Any other one is streamed from disk.
pub(super) const SMALL: u64 = 4 * 1024 * 1024;
/// Replies that a server keeps at once.
const MAX_KEPT: usize = 256;
// A large stream or a slow peer may never produce a cacheable reply.
// Give an overlapping small fill one short opportunity, even in a burst.
const FILL_WAIT: Duration = Duration::from_millis(10);
const RETENTION: Duration = Duration::from_secs(5 * 60);
// A small pack has at most 65 sideband packets. One KiB covers their
// five-byte prefixes and the final flush, even at a reservation boundary.
const FRAMING: u64 = 1024;
const WIRE_TAG: &str = "b3-";

pub(crate) struct Replies {
    /// Memory for all of them, in KiB.
    room: Arc<Semaphore>,
    capacity: usize,
    cache: Mutex<Cache>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    Pack(Hash),
    Request(Hash),
}

#[derive(Default)]
struct Cache {
    kept: VecDeque<Kept>,
    filling: HashMap<Key, CancellationToken>,
}

impl Cache {
    fn find(&mut self, key: Key) -> Option<Kept> {
        while self
            .kept
            .front()
            .is_some_and(|entry| entry.created.elapsed() >= RETENTION)
        {
            self.kept.pop_front();
        }
        self.kept.iter().find(|kept| kept.key == key).cloned()
    }
}

/// Wakes followers on every exit, including cancellation and streaming fallback.
struct Fill<'a> {
    replies: &'a Replies,
    key: Key,
}

impl Drop for Fill<'_> {
    fn drop(&mut self) {
        let finished = self.replies.cache().filling.remove(&self.key);
        if let Some(finished) = finished {
            finished.cancel();
        }
    }
}

#[derive(Clone)]
struct Kept {
    key: Key,
    created: Instant,
    tag: Arc<OnceCell<HeaderValue>>,
    reply: Bytes,
}

/// A reply that is complete before any of it is sent.
pub(super) struct Whole {
    pub(super) body: Bytes,
    /// Names the reply if other clients may ask for it too.
    tag: Option<Arc<OnceCell<HeaderValue>>>,
}

impl Whole {
    /// Hash the framed reply once, only when a peer actually requests it.
    pub(super) async fn tag(&self) -> Result<Option<HeaderValue>, axum::Error> {
        let Some(tag) = &self.tag else {
            return Ok(None);
        };
        let tag = tag.get_or_try_init(|| wire_tag(&self.body)).await?;
        Ok(Some(tag.clone()))
    }
}

impl Replies {
    pub(crate) fn new(bytes: u64) -> Self {
        let size = usize::try_from(bytes / 1024).unwrap_or(usize::MAX);
        let capacity = size.min(Semaphore::MAX_PERMITS);
        Self {
            room: Arc::new(Semaphore::new(capacity)),
            capacity,
            cache: Mutex::default(),
        }
    }

    /// Put a reply together: `head`, the pack in packets and the end.
    ///
    /// Returns `None` if the pack is not small, or if slow clients hold all the memory.
    pub(super) async fn whole(
        &self,
        pack: &GeneratedPack,
        head: &[u8],
        is_shared: bool,
    ) -> crab_remote_git::Result<Option<Whole>> {
        if pack.size() > SMALL {
            return Ok(None);
        }
        let key = is_shared.then(|| {
            let mut digest = blake3::Hasher::new();
            Key::Pack(digest.update(pack.content_hash()).update(head).finalize())
        });
        let (kept, _fill) = match key {
            Some(key) => self.lookup(key).await,
            None => (None, None),
        };
        if let Some(kept) = kept {
            let (body, tag) = (kept.reply, Some(kept.tag));
            return Ok(Some(Whole { body, tag }));
        }
        let Some(room) = self.reserve(pack.size() + head.len() as u64 + FRAMING) else {
            return Ok(None);
        };
        let mut reply = pack.read_sideband(head.to_vec()).await?;
        reply.extend_from_slice(b"0000");
        let body = Bytes::from_owner(Reply { reply, _room: room });
        let tag = key.map(|key| self.keep(key, None, &body));
        Ok(Some(Whole { body, tag }))
    }

    /// Relay a fetch to the owner of `repository`. Its reply may be one that is kept here.
    pub(crate) async fn relay(&self, repository: Uuid, request: &Parts, body: &[u8]) -> Relay<'_> {
        let mut digest = blake3::Hasher::new();
        digest.update(repository.as_bytes());
        let protocol = request.headers.get("git-protocol");
        for part in [
            request.uri.path().as_bytes(),
            protocol.map_or(b"", HeaderValue::as_bytes),
        ] {
            digest.update(&part.len().to_le_bytes()).update(part);
        }
        let key = Key::Request(digest.update(body).finalize());
        // A Git POST can also list refs or probe credentials. Only a fetch
        // can benefit from waiting. The owner still parses and admits it.
        let fetch = body
            .get(4..)
            .is_some_and(|args| args.starts_with(b"command=fetch"));
        let (kept, fill) = if fetch {
            self.lookup(key).await
        } else {
            (self.cache().find(key), None)
        };
        Relay {
            replies: self,
            key,
            kept,
            _fill: fill,
        }
    }

    /// A waiter can only reuse bytes after a successful fill. On relay it
    /// must also present their tag to the owner in its own authenticated request.
    async fn lookup(&self, key: Key) -> (Option<Kept>, Option<Fill<'_>>) {
        let pending = {
            let mut cache = self.cache();
            if let Some(kept) = cache.find(key) {
                return (Some(kept), None);
            }
            if let Some(pending) = cache.filling.get(&key) {
                pending.clone()
            } else {
                if self.capacity == 0 || cache.filling.len() >= MAX_KEPT {
                    return (None, None);
                }
                cache.filling.insert(key, CancellationToken::new());
                return (None, Some(Fill { replies: self, key }));
            }
        };
        let start = Instant::now();
        let wait = tokio::time::timeout(FILL_WAIT, pending.cancelled()).await;
        let kept = self.cache().find(key);
        if matches!(key, Key::Request(_)) {
            let outcome = match (kept.is_some(), wait.is_ok()) {
                (true, _) => "found",
                (false, true) => "miss",
                (false, false) => "timeout",
            };
            tracing::debug!(target: "crab_server::git::assembly",
                outcome, elapsed_us = start.elapsed().as_micros(), "Git relay wait");
        }
        (kept, None)
    }

    fn keep(
        &self,
        key: Key,
        tag: Option<HeaderValue>,
        reply: &Bytes,
    ) -> Arc<OnceCell<HeaderValue>> {
        let tag = Arc::new(OnceCell::new_with(tag));
        let reply = reply.clone();
        let mut cache = self.cache();
        let kept = &mut cache.kept;
        // Another client of the same moment may have been faster.
        let last = kept.iter().position(|kept| kept.key == key);
        let last = last.and_then(|last| kept.remove(last));
        kept.push_back(Kept {
            key,
            created: Instant::now(),
            tag: Arc::clone(&tag),
            reply,
        });
        let surplus = (kept.len() > MAX_KEPT).then(|| kept.pop_front());
        drop(cache);
        drop((last, surplus));
        tag
    }

    /// Take memory for a reply. Kept ones give way, unless a client still gets them.
    fn reserve(&self, bytes: u64) -> Option<OwnedSemaphorePermit> {
        let size = u32::try_from(bytes.div_ceil(1024)).ok()?;
        // An impossible reservation must not evict every hot reply.
        if size as usize > self.capacity {
            return None;
        }
        loop {
            if let Ok(room) = Arc::clone(&self.room).try_acquire_many_owned(size) {
                return Some(room);
            }
            let oldest = self.cache().kept.pop_front()?;
            drop(oldest);
        }
    }

    fn cache(&self) -> MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Leave no memory as long as the result lives.
    #[cfg(test)]
    pub(crate) fn fill(&self) -> OwnedSemaphorePermit {
        self.cache().kept.clear();
        let size = u32::try_from(self.room.available_permits()).unwrap();
        Arc::clone(&self.room).try_acquire_many_owned(size).unwrap()
    }

    /// Make every kept reply another one, to see who sends it.
    #[cfg(test)]
    pub(crate) fn replace_kept(&self, reply: &'static [u8]) {
        for kept in self.cache().kept.iter_mut() {
            kept.reply = Bytes::from_static(reply);
        }
    }
}

async fn wire_tag(body: &Bytes) -> Result<HeaderValue, axum::Error> {
    let digest = if body.len() < 64 * 1024 {
        blake3::hash(body)
    } else {
        let bytes = body.clone();
        tokio::task::spawn_blocking(move || blake3::hash(&bytes))
            .await
            .map_err(axum::Error::new)?
    };
    HeaderValue::from_str(&format!("{WIRE_TAG}{digest}")).map_err(axum::Error::new)
}

/// Takes up its room until the last client has it.
struct Reply {
    reply: Vec<u8>,
    _room: OwnedSemaphorePermit,
}

impl AsRef<[u8]> for Reply {
    fn as_ref(&self) -> &[u8] {
        &self.reply
    }
}

/// One fetch on its way to the owner of its repository.
pub(crate) struct Relay<'a> {
    replies: &'a Replies,
    key: Key,
    kept: Option<Kept>,
    _fill: Option<Fill<'a>>,
}

impl Relay<'_> {
    /// Names the reply that is kept here for the owner.
    pub(crate) fn tag(&self) -> HeaderValue {
        self.kept
            .as_ref()
            .and_then(|kept| kept.tag.get())
            .cloned()
            .unwrap_or_else(|| HeaderValue::from_static(""))
    }

    /// Complete the owner's reply, whose tag is `tag`. Other clients may ask for it too.
    ///
    /// # Errors
    ///
    /// Fails if the staged bytes differ from the owner's length or digest,
    /// or a confirmation includes a payload.
    pub(crate) async fn complete(
        self,
        mut response: Response,
        tag: &HeaderValue,
    ) -> Result<Response, axum::Error> {
        // Only an authorized, complete fetch can populate or reuse a reply.
        // An opaque tag from a peer cannot verify the bytes, so just relay it.
        if response.status() != axum::http::StatusCode::OK
            || !tag.as_bytes().starts_with(WIRE_TAG.as_bytes())
        {
            return Ok(response);
        }
        let invalid = || {
            axum::Error::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "Git owner reply differs from its tag or length",
            ))
        };
        let length = response
            .headers()
            .get(header::CONTENT_LENGTH)
            .map(|value| {
                value
                    .to_str()
                    .ok()
                    .and_then(|s| s.parse::<u64>().ok())
                    .ok_or_else(invalid)
            })
            .transpose()?;
        if let Some(kept) = self.kept.filter(|kept| kept.tag.get() == Some(tag)) {
            if length.is_some_and(|length| length != 0) {
                return Err(invalid());
            }
            // A confirmation must carry no payload. Drain it before releasing
            // the cached bytes so a failed stream cannot look successful.
            let body = std::mem::take(response.body_mut());
            axum::body::to_bytes(body, 0).await?;
            response.headers_mut().remove(header::CONTENT_LENGTH);
            tracing::debug!(target: "crab_server::git::assembly",
                reused = true, bytes = kept.reply.len(), "Git relay reply");
            *response.body_mut() = Body::from(kept.reply);
            return Ok(response);
        }
        let Some(length) = length else {
            return Ok(response);
        };
        if length == 0 {
            return Err(invalid());
        }
        let Some(room) = self.replies.reserve(length) else {
            return Ok(response);
        };
        let length = usize::try_from(length).map_err(|_| invalid())?;
        let mut reply = Vec::with_capacity(length);
        let mut chunks = std::mem::take(response.body_mut()).into_data_stream();
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk?;
            if chunk.len() > length - reply.len() {
                return Err(invalid());
            }
            reply.extend_from_slice(&chunk);
        }
        let reply = Bytes::from_owner(Reply { reply, _room: room });
        if reply.len() != length || wire_tag(&reply).await? != *tag {
            return Err(invalid());
        }
        tracing::debug!(target: "crab_server::git::assembly",
            reused = false, bytes = reply.len(), "Git relay reply");
        self.replies.keep(self.key, Some(tag.clone()), &reply);
        *response.body_mut() = Body::from(reply);
        Ok(response)
    }
}

/// Leave out the body of the reply that a peer already has, whose tag is `known`. Only
/// peers learn the tag of a reply.
///
/// Call this on the final headers: a reply that started early has no tag, and its body
/// already contains more than the reply that the tag would name.
pub(super) fn confirm(mut response: Response, known: Option<&HeaderValue>) -> Response {
    if known.is_none() || response.status() != axum::http::StatusCode::OK {
        response.headers_mut().remove(TAG);
    } else if response.headers().get(TAG) == known {
        response.headers_mut().remove(header::CONTENT_LENGTH);
        *response.body_mut() = Body::empty();
    }
    response
}

#[cfg(test)]
#[path = "replies_tests.rs"]
mod tests;
