//! Replies that carry a small pack in one piece, from memory.
//!
//! Many clients fetch one commit at about the same time. Servers keep such a reply, so
//! that they read its pack once. A server that relays these fetches also gets it only once
//! from the repository's owner: the owner still checks every request, but only names the
//! reply if the other server has it.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use axum::{
    body::{Body, Bytes},
    http::{HeaderName, HeaderValue, header, request::Parts},
    response::Response,
};
use blake3::Hash;
use crab_remote_git::GeneratedPack;
use futures_util::StreamExt as _;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

/// Tag of the reply that a server has for the fetch it relays, or nothing. The owner
/// answers with the tag of its own reply, and without a body if they are equal.
pub(crate) const TAG: HeaderName = HeaderName::from_static("x-crab-peer-reply");
/// Largest pack in such a reply. Any other one is streamed from disk.
pub(super) const SMALL: u64 = 4 * 1024 * 1024;
/// Replies that a server keeps at once.
const MAX_KEPT: usize = 256;

pub(crate) struct Replies {
    /// Memory for all of them, in KiB.
    room: Arc<Semaphore>,
    /// Those for the next clients that ask the same, oldest first.
    kept: Mutex<VecDeque<Kept>>,
}

#[derive(Clone)]
struct Kept {
    /// Digest of the request that it answers, or of the reply itself if it was made here.
    key: Hash,
    tag: HeaderValue,
    reply: Bytes,
}

/// A reply that is complete before any of it is sent.
pub(super) struct Whole {
    pub(super) body: Bytes,
    /// Names the reply if other clients may ask for it too.
    pub(super) tag: Option<HeaderValue>,
}

impl Replies {
    pub(crate) fn new(bytes: u64) -> Self {
        let size = usize::try_from(bytes / 1024).unwrap_or(usize::MAX);
        Self {
            room: Arc::new(Semaphore::new(size.min(Semaphore::MAX_PERMITS))),
            kept: Mutex::default(),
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
            digest.update(pack.content_hash()).update(head).finalize()
        });
        if let Some(kept) = key.and_then(|key| self.find(key)) {
            let (body, tag) = (kept.reply, Some(kept.tag));
            return Ok(Some(Whole { body, tag }));
        }
        let Some(room) = self.reserve(pack.size() + head.len() as u64) else {
            return Ok(None);
        };
        let mut reply = pack.read_sideband(head.to_vec()).await?;
        reply.extend_from_slice(b"0000");
        let body = Bytes::from_owner(Reply { reply, _room: room });
        let tag = key.and_then(|key| {
            let tag = HeaderValue::from_str(&key.to_hex()).ok()?;
            self.keep(key, &tag, &body);
            Some(tag)
        });
        Ok(Some(Whole { body, tag }))
    }

    /// Relay a fetch to the owner of `repository`. Its reply may be one that is kept here.
    pub(crate) fn relay(&self, repository: Uuid, request: &Parts, body: &[u8]) -> Relay<'_> {
        let mut digest = blake3::Hasher::new();
        digest.update(repository.as_bytes());
        let protocol = request.headers.get("git-protocol");
        for part in [
            request.uri.path().as_bytes(),
            protocol.map_or(b"", HeaderValue::as_bytes),
        ] {
            digest.update(&part.len().to_le_bytes()).update(part);
        }
        let key = digest.update(body).finalize();
        Relay {
            replies: self,
            key,
            kept: self.find(key),
        }
    }

    fn find(&self, key: Hash) -> Option<Kept> {
        self.kept().iter().find(|kept| kept.key == key).cloned()
    }

    fn keep(&self, key: Hash, tag: &HeaderValue, reply: &Bytes) {
        let (tag, reply) = (tag.clone(), reply.clone());
        let mut kept = self.kept();
        // Another client of the same moment may have been faster.
        let last = kept.iter().position(|kept| kept.key == key);
        let last = last.and_then(|last| kept.remove(last));
        kept.push_back(Kept { key, tag, reply });
        let surplus = (kept.len() > MAX_KEPT).then(|| kept.pop_front());
        drop(kept);
        drop((last, surplus));
    }

    /// Take memory for a reply. Kept ones give way, unless a client still gets them.
    fn reserve(&self, bytes: u64) -> Option<OwnedSemaphorePermit> {
        let size = u32::try_from(bytes.div_ceil(1024)).ok()?;
        loop {
            if let Ok(room) = Arc::clone(&self.room).try_acquire_many_owned(size) {
                return Some(room);
            }
            let oldest = self.kept().pop_front()?;
            drop(oldest);
        }
    }

    fn kept(&self) -> MutexGuard<'_, VecDeque<Kept>> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Leave no memory as long as the result lives.
    #[cfg(test)]
    pub(crate) fn fill(&self) -> OwnedSemaphorePermit {
        self.kept().clear();
        let size = u32::try_from(self.room.available_permits()).unwrap();
        Arc::clone(&self.room).try_acquire_many_owned(size).unwrap()
    }

    /// Make every kept reply another one, to see who sends it.
    #[cfg(test)]
    pub(crate) fn replace_kept(&self, reply: &'static [u8]) {
        for kept in self.kept().iter_mut() {
            kept.reply = Bytes::from_static(reply);
        }
    }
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
    key: Hash,
    kept: Option<Kept>,
}

impl Relay<'_> {
    /// Names the reply that is kept here for the owner.
    pub(crate) fn tag(&self) -> HeaderValue {
        let kept = self.kept.as_ref();
        kept.map_or(HeaderValue::from_static(""), |kept| kept.tag.clone())
    }

    /// Complete the owner's reply, whose tag is `tag`. Other clients may ask for it too.
    ///
    /// # Errors
    ///
    /// Fails if the owner does not send all of it.
    pub(crate) async fn complete(
        self,
        mut response: Response,
        tag: &HeaderValue,
    ) -> Result<Response, axum::Error> {
        let headers = response.headers_mut();
        if let Some(kept) = self.kept.filter(|kept| kept.tag == tag) {
            headers.remove(header::CONTENT_LENGTH);
            *response.body_mut() = Body::from(kept.reply);
            return Ok(response);
        }
        let length = headers.get(header::CONTENT_LENGTH);
        let length = length.and_then(|length| length.to_str().ok()?.parse::<u64>().ok());
        let room = length.and_then(|length| Some((length, self.replies.reserve(length)?)));
        let Some((length, room)) = room else {
            return Ok(response);
        };
        // Its connection fails if the owner sends less than it announced.
        let mut reply = Vec::with_capacity(length as usize);
        let mut chunks = std::mem::take(response.body_mut()).into_data_stream();
        while let Some(chunk) = chunks.next().await {
            reply.extend_from_slice(&chunk?);
        }
        let reply = Bytes::from_owner(Reply { reply, _room: room });
        self.replies.keep(self.key, tag, &reply);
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
    if known.is_none() {
        response.headers_mut().remove(TAG);
    } else if response.headers().get(TAG) == known {
        *response.body_mut() = Body::empty();
    }
    response
}

#[cfg(test)]
mod tests {
    use axum::{body::to_bytes, http::Request};

    use super::*;

    fn relay<'a>(replies: &'a Replies, body: &[u8]) -> Relay<'a> {
        let request = Request::post("/git/team/repo.git/git-upload-pack");
        let (request, ()) = request.body(()).unwrap().into_parts();
        replies.relay(Uuid::nil(), &request, body)
    }

    /// What the client of a relayed fetch gets when its owner answers with `body`.
    async fn relayed(relay: Relay<'_>, tag: &'static str, body: &str) -> Bytes {
        let mut response = Response::new(Body::from(body.to_owned()));
        let length = HeaderValue::from(body.len());
        response
            .headers_mut()
            .insert(header::CONTENT_LENGTH, length);
        let tag = HeaderValue::from_static(tag);
        let response = relay.complete(response, &tag).await.unwrap();
        to_bytes(response.into_body(), usize::MAX).await.unwrap()
    }

    #[tokio::test]
    async fn a_relayed_reply_is_kept_until_its_owner_has_another_one() {
        let replies = Replies::new(1 << 20);
        for (known, tag, sent, received) in [
            ("", "a", "first", "first"),
            ("a", "a", "", "first"),
            ("a", "b", "second", "second"),
            ("b", "b", "", "second"),
        ] {
            let relay = relay(&replies, b"clone");
            assert_eq!(relay.tag(), known);
            assert_eq!(relayed(relay, tag, sent).await, received);
        }
    }

    #[tokio::test]
    async fn the_oldest_replies_give_way_to_the_next() {
        let replies = Replies::new(2 * 1024);
        let reply = "x".repeat(1024);
        for request in [b"1", b"2", b"3"] {
            relayed(relay(&replies, request), "tag", &reply).await;
        }
        let kept = [b"1", b"2", b"3"].map(|request| relay(&replies, request).kept.is_some());
        assert_eq!(kept, [false, true, true]);
    }

    #[tokio::test]
    async fn a_reply_without_room_is_relayed_but_not_kept() {
        let replies = Replies::new(1024);
        let _room = replies.fill();
        let reply = relayed(relay(&replies, b"clone"), "a", "first").await;
        assert_eq!(reply, "first");
        assert!(relay(&replies, b"clone").kept.is_none());
    }

    #[tokio::test]
    async fn only_a_peer_learns_the_tag_and_may_get_no_body() {
        for (known, tag, body) in [
            (None, None, "reply"),
            (Some(""), Some("a"), "reply"),
            (Some("b"), Some("a"), "reply"),
            (Some("a"), Some("a"), ""),
        ] {
            let mut response = Response::new(Body::from("reply"));
            let headers = response.headers_mut();
            headers.insert(TAG, HeaderValue::from_static("a"));
            let known = known.map(HeaderValue::from_static);
            let response = confirm(response, known.as_ref());
            let sent = response.headers().get(TAG).cloned();
            assert_eq!(sent, tag.map(HeaderValue::from_static), "{known:?}");
            let reply = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            assert_eq!(reply, body, "{known:?}");
        }
    }
}
