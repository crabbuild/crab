use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use axum::http::{HeaderMap, StatusCode};
use bytes::Bytes;
use crab_metadata::capsule_protocol::PointerCatalog;

use super::*;
use crate::{
    auth::Principal,
    tests::{git, http::Harness, xet::publish_history},
};

/// A Hub over `team/private` with `train.csv` at `main` and a different
/// commit at tag `v1`. Returns both commit IDs.
async fn hub() -> (Harness, Hub, String, String) {
    let h = Harness::new(false).await;
    let layout = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap()
        .layout
        .clone();
    let publish = async |name, body: &[u8]| {
        let history = git::history_with_entries(&[("train.csv", 0o100644, body)]);
        publish_history(&layout, name, history, PointerCatalog::new()).await
    };
    let head = publish("refs/heads/main", b"id\n1\n").await;
    let tagged = publish("refs/tags/v1", b"id\n2\n").await;
    let hub = Hub {
        server: h.server.clone(),
        native: crate::github::Dispatch(crate::server::http::router(h.server.clone())),
        cas: Arc::default(),
        staging: Arc::default(),
        dedup: Arc::default(),
        viewer: Arc::default(),
    };
    (h, hub, head, tagged)
}

struct Reply {
    status: StatusCode,
    commit: Option<String>,
    code: Option<String>,
    body: Bytes,
}

/// A body naming the pinned commit, counting how often it runs.
struct Commit(AtomicUsize);

impl Body for Commit {
    async fn answer(&self, _hub: &Hub, request: &Request) -> Result<Answer, ViewerError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let body = Bytes::from(request.snapshot.commit().to_string());
        Ok(Answer { body, stable: true })
    }
}

/// Serves `/splits` with `calls` as its body.
async fn splits(hub: &Hub, principal: Principal, query: &str, calls: &Commit) -> Reply {
    let caller = Ok(Caller(principal));
    let headers = HeaderMap::new();
    let response = serve(hub, Endpoint::Splits, calls, caller, &headers, Some(query)).await;
    reply(response).await
}

async fn reply(response: Response) -> Reply {
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .map(|value| value.to_str().unwrap().to_owned())
    };
    let (status, commit, code) = (
        response.status(),
        header("x-crab-commit"),
        header("x-error-code"),
    );
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    Reply {
        status,
        commit,
        code,
        body,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn revision_pins_the_answer_and_x_crab_commit_names_it() {
    let (h, hub, head, tagged) = hub().await;
    let calls = Commit(AtomicUsize::new(0));
    let mut pinned = Vec::new();
    for query in [
        "dataset=team/private".to_owned(),
        format!("dataset=team/private&revision={tagged}"),
        "dataset=team/private&revision=v1".to_owned(),
    ] {
        let reply = splits(&hub, Principal::local(), &query, &calls).await;
        pinned.push((reply.status, reply.commit, reply.body));
    }
    let expect = |commit: &str| {
        (
            StatusCode::OK,
            Some(commit.to_owned()),
            Bytes::from(commit.to_owned()),
        )
    };
    assert_eq!(pinned, [expect(&head), expect(&tagged), expect(&tagged)]);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cached_answers_are_reused_only_after_authorization() {
    let (h, hub, ..) = hub().await;
    let calls = Commit(AtomicUsize::new(0));
    let query = "dataset=team/private";
    let first = splits(&hub, Principal::local(), query, &calls).await;
    let again = splits(&hub, Principal::local(), query, &calls).await;
    let refused = splits(&hub, Principal::anonymous(), query, &calls).await;
    assert_eq!(
        (
            first.body == again.body,
            refused.status,
            calls.0.load(Ordering::SeqCst)
        ),
        (true, StatusCode::NOT_FOUND, 1)
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unreadable_dataset_answers_exactly_like_a_missing_one() {
    let (h, hub, ..) = hub().await;
    let calls = Commit(AtomicUsize::new(0));
    let unreadable = splits(&hub, Principal::anonymous(), "dataset=team/private", &calls).await;
    let missing = splits(&hub, Principal::anonymous(), "dataset=team/missing", &calls).await;
    let view = |reply: Reply| (reply.status, reply.code, reply.commit, reply.body);
    assert_eq!(
        view(unreadable),
        (
            StatusCode::NOT_FOUND,
            Some("ResponseNotFound".into()),
            None,
            view(missing).3
        )
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ignored_and_repeated_parameters_share_one_cached_answer() {
    let (h, hub, ..) = hub().await;
    let calls = Commit(AtomicUsize::new(0));
    for query in [
        "dataset=team/private&config=default",
        "offset=5&dataset=team/private&config=other&config=default&ignored=1",
        "dataset=team/private&config=other",
    ] {
        splits(&hub, Principal::local(), query, &calls).await;
    }
    assert_eq!(calls.0.load(Ordering::SeqCst), 2);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn rejected_credentials_answer_in_the_viewer_shape() {
    let (h, hub, ..) = hub().await;
    let caller = Err(HubError::new(
        StatusCode::UNAUTHORIZED,
        "Invalid credentials",
    ));
    let calls = Commit(AtomicUsize::new(0));
    let query = Some("dataset=team/private");
    let response = serve(
        &hub,
        Endpoint::Rows,
        &calls,
        caller,
        &HeaderMap::new(),
        query,
    )
    .await;
    let reply = reply(response).await;
    assert_eq!(
        (
            reply.status,
            reply.code.as_deref(),
            calls.0.load(Ordering::SeqCst)
        ),
        (
            StatusCode::UNAUTHORIZED,
            Some("ExternalUnauthenticatedError"),
            0
        )
    );
    h.close().await;
}

#[test]
fn query_requires_a_dataset_address_and_keeps_only_endpoint_parameters() {
    let parse = |query: &str| Query::parse(Endpoint::Rows, Some(query)).map_err(|e| e.to_string());
    let cases = [
        (
            "config=default",
            Err("Parameter 'dataset' is required".into()),
        ),
        (
            "dataset=&config=default",
            Err("Parameter 'dataset' is required".into()),
        ),
        ("dataset=gsm8k", Err(ViewerError::Dataset.to_string())),
        (
            "dataset=team%2Fdata&revision=main&split=train&offset=&where=x&split=test",
            Ok(Query {
                owner: "team".into(),
                name: "data".into(),
                revision: Some("main".into()),
                parameters: BTreeMap::from([("split", "test".into())]),
            }),
        ),
    ];
    for (query, expected) in cases {
        assert_eq!(parse(query), expected, "{query}");
    }
}

#[test]
fn cache_evicts_the_least_recent_answers_past_its_byte_bound() {
    let cache = Cache::default();
    let key = |index: u8| Key {
        repository: Uuid::nil(),
        commit: ObjectId::null(gix_hash::Kind::Sha1),
        pinned: false,
        endpoint: Endpoint::Rows,
        owner: "team".into(),
        name: "data".into(),
        parameters: BTreeMap::from([("offset", index.to_string())]),
    };
    let body = Bytes::from(vec![0; CACHE_BYTES / 2]);
    cache.put(key(0), body.clone());
    cache.put(key(1), body.clone());
    cache.get(&key(0));
    cache.put(key(2), body);
    let kept: Vec<_> = (0..3)
        .map(|index| cache.get(&key(index)).is_some())
        .collect();
    assert_eq!(kept, [true, false, true]);
}

#[tokio::test(flavor = "multi_thread")]
async fn pinned_and_floating_links_at_the_same_commit_do_not_share_a_cache_entry() {
    let (h, hub, head, _) = hub().await;
    let calls = Commit(AtomicUsize::new(0));
    for suffix in [
        String::new(),
        format!("&revision={head}"),
        "&revision=main".into(),
    ] {
        let query = format!("dataset=team/private{suffix}");
        let response = serve(
            &hub,
            Endpoint::Parquet,
            &calls,
            Ok(Caller(Principal::local())),
            &HeaderMap::new(),
            Some(&query),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
    }
    assert_eq!(calls.0.load(Ordering::SeqCst), 2);
    h.close().await;
}
