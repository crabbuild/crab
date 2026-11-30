use super::super::{Identity, Session, key, now_epoch};
use crate::tests::http::Harness;
use axum::http::{HeaderMap, StatusCode, header};
use reqwest::Method;
use serde_json::{Value, json};
use std::sync::{Arc, atomic::AtomicBool};
use uuid::Uuid;

const STAR: &str = "/api/repos/team/private/star";

async fn session(h: &Harness, account: Uuid, identity: Identity) -> String {
    let auth = h.server.auth.as_ref().unwrap();
    let token = Uuid::now_v7().to_string();
    // These controlled aliases isolate stable ownership. Provider linking is
    // a separate protocol; no raw claim is used to resolve this account UUID.
    auth.store_session(Arc::new(Session {
        account,
        identity,
        groups: vec![],
        csrf: format!("{token}-csrf"),
        expires_at: now_epoch().unwrap() + 120,
        session_key: key(&token),
        revoked: AtomicBool::new(false),
    }))
    .await
    .unwrap();
    format!("{}={token}", auth.cookie_name(false))
}

async fn set(h: &Harness, cookie: &str, starred: bool, version: u64) -> Value {
    h.write(
        Method::PUT,
        STAR,
        cookie,
        json!({"starred":starred,"version":version}),
    )
    .await
    .error_for_status()
    .unwrap()
    .json()
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn stars_use_account_uuid_across_aliases_and_github_metadata_reads() {
    let h = Harness::new(false).await;
    // REST repository details resolve Git refs through the catalog materializer.
    let catalog = h.server.catalog().unwrap();
    catalog
        .mark_cell_ready(h.server.repositories.values()[0].id)
        .await
        .unwrap();
    h.server
        .install_catalog(catalog.load().await.unwrap().0)
        .await
        .unwrap();
    let original = h.login().await;
    let auth = h.server.auth.as_ref().unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, original.parse().unwrap());
    let principal = auth.principal(&headers).await;
    let account = principal.account_id().unwrap();
    let identity = principal.identity().unwrap();
    let alias = session(
        &h,
        account,
        Identity {
            issuer: identity.issuer.clone(),
            subject: "another-star-login".into(),
            name: "Renamed account".into(),
        },
    )
    .await;
    let collision = session(&h, h.account_id("bob-id").await, identity).await;
    assert_eq!(
        set(&h, &original, true, 0).await,
        json!({"count":1,"starred":true,"version":1})
    );
    assert_eq!(
        h.json(STAR, &alias).await,
        json!({"count":1,"starred":true,"version":1})
    );
    assert_eq!(
        h.json(STAR, &collision).await,
        json!({"count":1,"starred":false,"version":0})
    );
    assert_eq!(
        set(&h, &alias, true, 0).await,
        json!({"count":1,"starred":true,"version":1})
    );
    assert_eq!(
        set(&h, &collision, true, 0).await,
        json!({"count":2,"starred":true,"version":1})
    );
    assert_eq!(
        set(&h, &alias, false, 1).await,
        json!({"count":1,"starred":false,"version":2})
    );
    assert_eq!(
        h.write(
            Method::PUT,
            STAR,
            &original,
            json!({"starred":true,"version":1})
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        h.json(STAR, &original).await,
        json!({"count":1,"starred":false,"version":2})
    );

    let token: Value = h
        .write(
            Method::POST,
            "/api/personal-access-tokens",
            &original,
            json!({"name":"Star metadata","scopes":["repo"],"expires_in_days":1}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let graphql: Value = h.http.post(format!("{}/api/graphql", h.origin))
        .bearer_auth(token["token"].as_str().unwrap())
        .json(&json!({"query":"{ repository(owner:\"team\", name:\"private\") { viewerHasStarred stargazerCount } }"}))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert!(graphql.get("errors").is_none(), "{graphql}");
    assert_eq!(
        graphql["data"]["repository"],
        json!({"viewerHasStarred":false,"stargazerCount":1})
    );
    let rest: Value = h
        .http
        .get(format!("{}/api/v3/repos/team/private", h.origin))
        .bearer_auth(token["token"].as_str().unwrap())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rest["stargazers_count"], 1);
    assert_eq!(rest["watchers_count"], 1);
    h.close().await;
}
