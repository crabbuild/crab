//! `list_datasets` over the catalog: filters, order, grants and pages.

use axum::http::{StatusCode, header};
use reqwest::Method;
use serde_json::{Value, json};

use super::{Client, alice, personal_token, serve};
use crate::tests::http::Harness;

/// Every dataset id a listing returns, following `rel="next"` links, and
/// the number of pages.
async fn follow(
    h: &Harness,
    endpoint: &str,
    query: &str,
    token: Option<&str>,
) -> (Vec<String>, usize) {
    let first = format!("{endpoint}/api/datasets{query}");
    let (mut ids, mut pages, mut next) = (Vec::new(), 0, Some(first));
    while let Some(url) = next.take() {
        let mut request = h.http.get(&url);
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{url}");
        next = response
            .headers()
            .get(header::LINK)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix('<'))
            .and_then(|value| value.strip_suffix(">; rel=\"next\""))
            .map(str::to_owned);
        let page: Value = response.json().await.unwrap();
        ids.extend(
            page.as_array()
                .unwrap()
                .iter()
                .map(|item| item["id"].as_str().unwrap().to_owned()),
        );
        pages += 1;
    }
    (ids, pages)
}

#[tokio::test]
async fn hub_lists_readable_datasets_with_hub_filters_order_and_pages() {
    let h = Harness::with_ci_key("huggingface").await;
    let alice_token = alice(&h).await;
    let listener = serve(&h).await;
    let hub = Client {
        h: &h,
        endpoint: &listener.endpoint,
        token: &alice_token,
    };
    for (name, visibility) in [
        ("beta", "public"),
        ("alpha", "public"),
        ("secret", "private"),
        ("gamma-set", "public"),
    ] {
        let (status, created) = hub
            .json(
                Method::POST,
                "/api/repos/create",
                json!({"name": name, "type": "dataset", "visibility": visibility}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{created}");
    }
    *h.provider.mode.lock().await = "member".into();
    let bob_session = h.login().await;
    h.choose_username(&bob_session, "bob").await;
    let bob_token = personal_token(&h, &bob_session).await;
    let bob = Client {
        token: &bob_token,
        ..hub
    };
    let (status, _) = bob
        .json(
            Method::POST,
            "/api/repos/create",
            json!({"name": "alpha-two", "type": "dataset", "visibility": "public"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let endpoint = listener.endpoint.as_str();

    // The harness also provisions the private `team/private`, which alice reads.
    let (ids, _) = follow(&h, endpoint, "", Some(&alice_token)).await;
    assert_eq!(
        ids,
        [
            "alice/alpha",
            "alice/beta",
            "alice/gamma-set",
            "alice/secret",
            "bob/alpha-two",
            "team/private"
        ]
    );
    let (_, page) = hub
        .json(Method::GET, "/api/datasets?search=secret", Value::Null)
        .await;
    assert_eq!(
        (
            &page[0]["private"],
            &page[0]["author"],
            &page[0]["downloads"]
        ),
        (&json!(true), &json!("alice"), &json!(0))
    );
    // Bob reads `team/private` through his grant but never alice's private
    // dataset, and an anonymous client sees public datasets only.
    let public = [
        "alice/alpha",
        "alice/beta",
        "alice/gamma-set",
        "bob/alpha-two",
    ];
    assert_eq!(
        follow(&h, endpoint, "", Some(&bob_token)).await.0,
        [&public[..], &["team/private"]].concat()
    );
    assert_eq!(follow(&h, endpoint, "", None).await.0, public);

    assert_eq!(
        follow(&h, endpoint, "?search=ALPHA", None).await.0,
        ["alice/alpha", "bob/alpha-two"]
    );
    assert_eq!(
        follow(&h, endpoint, "?search=alpha&search=bob%2F", None)
            .await
            .0,
        ["bob/alpha-two"]
    );
    assert_eq!(
        follow(&h, endpoint, "?author=Bob", None).await.0,
        ["bob/alpha-two"]
    );
    assert_eq!(
        follow(&h, endpoint, "?gated=true", None).await.0,
        Vec::<String>::new()
    );
    let mut reversed = public.to_vec();
    reversed.reverse();
    assert_eq!(
        follow(&h, endpoint, "?sort=id&direction=-1", None).await.0,
        reversed
    );
    // Counters are all 0, so these sorts tie and keep the id order.
    assert_eq!(
        follow(&h, endpoint, "?sort=downloads", None).await.0,
        public
    );

    let created = |ascending: bool| {
        let mut model: Vec<_> = public
            .iter()
            .map(|id| {
                let (owner, name) = id.split_once('/').unwrap();
                let repository = h
                    .server
                    .repositories
                    .get(&(owner.into(), name.into()))
                    .unwrap();
                (repository.created_at_ms, id.to_string())
            })
            .collect();
        model.sort_by(|left, right| {
            let time = left.0.cmp(&right.0);
            let time = if ascending { time } else { time.reverse() };
            time.then(left.1.cmp(&right.1))
        });
        model.into_iter().map(|(_, id)| id).collect::<Vec<_>>()
    };
    assert_eq!(
        follow(&h, endpoint, "?sort=createdAt", None).await.0,
        created(false)
    );
    assert_eq!(
        follow(&h, endpoint, "?sort=createdAt&direction=1", None)
            .await
            .0,
        created(true)
    );

    // Links carry every parameter, and pages cover the listing exactly once.
    let (ids, pages) = follow(&h, endpoint, "?limit=2&sort=createdAt", None).await;
    assert_eq!((ids, pages), (created(false), 2));
    let (ids, pages) = follow(&h, endpoint, "?limit=1&search=alice%2F", Some(&alice_token)).await;
    assert_eq!(
        (ids, pages),
        (
            vec![
                "alice/alpha".to_owned(),
                "alice/beta".into(),
                "alice/gamma-set".into(),
                "alice/secret".into()
            ],
            4
        )
    );

    let first = h
        .http
        .get(format!("{endpoint}/api/datasets?limit=1"))
        .send()
        .await
        .unwrap();
    let link = first.headers()[header::LINK].to_str().unwrap().to_owned();
    let cursor = link
        .split("cursor=")
        .nth(1)
        .unwrap()
        .split('>')
        .next()
        .unwrap();
    for query in [
        format!("?sort=createdAt&cursor={cursor}"),
        "?cursor=not-a-cursor".to_owned(),
        "?limit=0".to_owned(),
        "?sort=stars".to_owned(),
    ] {
        let response = h
            .http
            .get(format!("{endpoint}/api/datasets{query}"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{query}");
    }
    h.close().await;
}
