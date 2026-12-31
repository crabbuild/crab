use axum::{body::to_bytes, http::Request};

use super::*;

async fn relay<'a>(replies: &'a Replies, body: &[u8]) -> Relay<'a> {
    let request = Request::post("/git/team/repo.git/git-upload-pack");
    let (request, ()) = request.body(()).unwrap().into_parts();
    replies.relay(Uuid::nil(), &request, body).await
}

fn tag(bytes: &[u8]) -> HeaderValue {
    HeaderValue::from_str(&format!("b3-{}", blake3::hash(bytes))).unwrap()
}

fn response(body: impl Into<Body>, length: usize) -> Response {
    let mut response = Response::new(body.into());
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    response
}

async fn relayed(relay: Relay<'_>, approved: &str, sent: &str) -> Bytes {
    let response = response(sent.to_owned(), sent.len());
    let response = relay
        .complete(response, &tag(approved.as_bytes()))
        .await
        .unwrap();
    to_bytes(response.into_body(), usize::MAX).await.unwrap()
}

#[tokio::test]
async fn a_shared_reply_hashes_the_exact_wire_bytes_on_first_peer_use() {
    let replies = Replies::new(128 * 1024);
    let body = Bytes::from(vec![7; 80 * 1024]);
    let key = Key::Pack(blake3::hash(b"local lookup key"));
    let cell = replies.keep(key, None, &body);
    assert!(cell.get().is_none());
    let whole = Whole {
        body: body.clone(),
        tag: Some(cell),
    };
    let (first, second) = tokio::join!(whole.tag(), whole.tag());
    assert_eq!(first.unwrap(), Some(tag(&body)));
    assert_eq!(
        second.unwrap().as_ref(),
        replies.cache().find(key).unwrap().tag.get()
    );
}

#[tokio::test]
async fn a_relayed_reply_is_kept_until_its_owner_has_another_one() {
    let replies = Replies::new(1 << 20);
    for (known, approved, sent) in [
        ("", "first", "first"),
        ("first", "first", ""),
        ("first", "second", "second"),
        ("second", "second", ""),
    ] {
        let relay = relay(&replies, b"clone").await;
        let known = if known.is_empty() {
            HeaderValue::from_static("")
        } else {
            tag(known.as_bytes())
        };
        assert_eq!(relay.tag(), known);
        assert_eq!(relayed(relay, approved, sent).await, approved);
    }
}

#[tokio::test]
async fn a_partial_oversized_or_corrupt_reply_is_never_retained() {
    let replies = Replies::new(1024);
    for body in ["smal", "larger", "wrong"] {
        let attempt = relay(&replies, b"clone").await;
        let result = attempt.complete(response(body, 5), &tag(b"right")).await;
        assert!(result.is_err(), "{body}");
        assert!(relay(&replies, b"clone").await.kept.is_none());
        assert_eq!(replies.room.available_permits(), 1);
    }
}

#[tokio::test]
async fn confirmation_requires_success_and_an_empty_body() {
    let replies = Replies::new(1024);
    relayed(relay(&replies, b"clone").await, "first", "first").await;
    let mut denial = response("denied", 6);
    *denial.status_mut() = axum::http::StatusCode::FORBIDDEN;
    let denied = relay(&replies, b"clone")
        .await
        .complete(denial, &tag(b"first"))
        .await
        .unwrap();
    assert_eq!(to_bytes(denied.into_body(), 6).await.unwrap(), "denied");
    for (body, length) in [("extra", 5), ("extra", 0), ("", 5)] {
        let result = relay(&replies, b"clone")
            .await
            .complete(response(body, length), &tag(b"first"))
            .await;
        assert!(result.is_err());
    }
}

#[tokio::test]
async fn cancellation_during_a_fill_releases_room_without_caching() {
    let replies = Replies::new(1024);
    let body = Body::from_stream(futures_util::stream::pending::<Result<Bytes, std::io::Error>>());
    let first = tag(b"first");
    {
        let fill = relay(&replies, FETCH)
            .await
            .complete(response(body, 5), &first);
        tokio::pin!(fill);
        assert!(futures_util::poll!(&mut fill).is_pending());
        assert_eq!(replies.room.available_permits(), 0);
    }
    assert_eq!(replies.room.available_permits(), 1);
    assert!(replies.cache().filling.is_empty());
    assert!(relay(&replies, FETCH).await.kept.is_none());
}

#[tokio::test(start_paused = true)]
async fn expiry_stops_reuse_without_revoking_an_active_reader() {
    let replies = Replies::new(1024);
    let reader = relayed(relay(&replies, b"clone").await, "first", "first").await;
    tokio::time::advance(RETENTION).await;
    assert!(relay(&replies, b"clone").await.kept.is_none());
    assert_eq!(replies.room.available_permits(), 0);
    assert_eq!(reader, "first");
    drop(reader);
    assert_eq!(replies.room.available_permits(), 1);
}

#[tokio::test]
async fn the_oldest_replies_give_way_to_the_next() {
    let replies = Replies::new(2 * 1024);
    let reply = "x".repeat(1024);
    for request in [b"1", b"2", b"3"] {
        relayed(relay(&replies, request).await, &reply, &reply).await;
    }
    for (request, expected) in [(b"1", false), (b"2", true), (b"3", true)] {
        assert_eq!(relay(&replies, request).await.kept.is_some(), expected);
    }
}

#[tokio::test]
async fn a_reply_without_room_is_relayed_but_not_kept() {
    let replies = Replies::new(1024);
    let _room = replies.fill();
    let reply = relayed(relay(&replies, b"clone").await, "first", "first").await;
    assert_eq!(reply, "first");
    assert!(relay(&replies, b"clone").await.kept.is_none());
}

#[tokio::test]
async fn an_uncacheable_reply_cannot_displace_an_existing_one() {
    let replies = Replies::new(1024);
    relayed(relay(&replies, b"hot").await, "first", "first").await;
    let large = "a".repeat(1025);
    assert_eq!(
        relayed(relay(&replies, b"cold").await, &large, &large).await,
        large
    );
    assert_eq!(relay(&replies, b"hot").await.tag(), tag(b"first"));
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

#[tokio::test]
async fn an_opaque_tag_never_allows_reuse() {
    let replies = Replies::new(1024);
    let old = HeaderValue::from_static("opaque");
    let response = relay(&replies, b"clone")
        .await
        .complete(response("first", 5), &old)
        .await
        .unwrap();
    assert_eq!(to_bytes(response.into_body(), 5).await.unwrap(), "first");
    assert!(relay(&replies, b"clone").await.kept.is_none());
}

#[tokio::test]
async fn different_git_requests_cannot_claim_a_cached_confirmation() {
    let replies = Replies::new(1024);
    relayed(relay(&replies, b"first").await, "pack", "pack").await;
    let next = relay(&replies, b"other").await;
    assert_eq!(next.tag(), "");
    assert!(next.complete(response("", 0), &tag(b"pack")).await.is_err());
}

const FETCH: &[u8] = b"0012command=fetch\n00010009done\n0000";

#[tokio::test(start_paused = true)]
async fn simultaneous_relays_wait_for_one_verified_copy_and_each_ask_the_owner() {
    let replies = Replies::new(1024);
    let first = relay(&replies, FETCH).await;
    let waiting = futures_util::future::join_all((0..15).map(|_| relay(&replies, FETCH)));
    tokio::pin!(waiting);
    assert!(futures_util::poll!(&mut waiting).is_pending());
    assert_eq!(replies.cache().filling.len(), 1);
    assert_eq!(relayed(first, "pack", "pack").await, "pack");
    for (n, pending) in waiting.await.into_iter().enumerate() {
        assert_eq!(pending.tag(), tag(b"pack"));
        if n == 0 {
            let mut refusal = response("denied", 6);
            *refusal.status_mut() = axum::http::StatusCode::FORBIDDEN;
            let refused = pending.complete(refusal, &tag(b"pack")).await.unwrap();
            assert_eq!(to_bytes(refused.into_body(), 6).await.unwrap(), "denied");
        } else {
            assert_eq!(relayed(pending, "pack", "").await, "pack");
        }
    }
    assert!(replies.cache().filling.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_slow_or_cancelled_relay_cannot_hold_followers() {
    let replies = Replies::new(1024);
    let first = relay(&replies, FETCH).await;
    let start = Instant::now();
    let next = relay(&replies, FETCH).await;
    assert_eq!(next.tag(), "");
    assert_eq!(start.elapsed(), FILL_WAIT);
    let later = relay(&replies, FETCH);
    tokio::pin!(later);
    assert!(futures_util::poll!(&mut later).is_pending());
    drop(first);
    assert_eq!(later.await.tag(), "");
    assert_eq!(start.elapsed(), FILL_WAIT);
    assert!(replies.cache().filling.is_empty());
}

#[tokio::test(start_paused = true)]
async fn packet_fills_share_bytes_without_waiting_for_an_ingress_request() {
    let replies = Replies::new(1024);
    let digest = blake3::hash(b"lookup");
    let key = Key::Pack(digest);
    let (_, owner) = replies.lookup(key).await;
    let (_, ingress) = replies.lookup(Key::Request(digest)).await;
    assert!(owner.is_some() && ingress.is_some());
    let second = replies.lookup(key);
    tokio::pin!(second);
    assert!(futures_util::poll!(&mut second).is_pending());
    let bytes = Bytes::from_static(b"pack");
    replies.keep(key, None, &bytes);
    drop(owner);
    let (hit, fill) = second.await;
    assert!(fill.is_none());
    assert_eq!(hit.unwrap().reply.as_ptr(), bytes.as_ptr());
    drop(ingress);
    assert!(replies.cache().filling.is_empty());
}

#[tokio::test(start_paused = true)]
async fn cold_requests_bound_the_number_of_fills_and_skip_discovery() {
    let replies = Replies::new(1024);
    let discovery = relay(&replies, b"0014command=ls-refs\n0000").await;
    assert!(discovery._fill.is_none());
    let mut leaders = Vec::new();
    for index in 0..MAX_KEPT {
        let key = Key::Pack(blake3::hash(&index.to_le_bytes()));
        leaders.push(replies.lookup(key).await.1.unwrap());
    }
    let extra = relay(&replies, FETCH).await;
    assert!(extra._fill.is_none());
    assert_eq!(replies.cache().filling.len(), MAX_KEPT);
    drop(leaders);
    assert!(replies.cache().filling.is_empty());
}
