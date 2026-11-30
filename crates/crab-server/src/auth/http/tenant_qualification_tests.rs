use crate::{
    cells::{
        Address,
        directory::{GetDirectoryRevision, IdentityKey, identities},
        tenant::connections::{DraftKey, qualification},
    },
    tests::http::{Harness, management::request},
};
use axum::http::{StatusCode, header};
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::atomic::Ordering};
use uuid::Uuid;

struct Connection {
    tenant: Uuid,
    connection: Uuid,
    actor: Uuid,
    base: String,
    client: Value,
}

async fn create(h: &Harness, subject: &str) -> Connection {
    let actor = h.account_id(subject).await;
    let tenant = Uuid::now_v7();
    let (status, created) = request(
        &h.server,
        "POST",
        &format!("/internal/tenants/{tenant}"),
        json!({"owner":{"issuer":h.provider.issuer,"subject":subject},"name":"Qualification tenant"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["administrator"], json!(actor));
    let connection = Uuid::now_v7();
    let base = format!("/internal/tenants/{tenant}/connections/{connection}");
    let client = serde_json::to_value(h.initial_connection().await.evidence.client).unwrap();
    let (status, saved) = request(
        &h.server,
        "PUT",
        &base,
        json!({"actor":actor,"expected_version":0,"name":"Tenant browser qualification","client":client}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    Connection {
        tenant,
        connection,
        actor,
        base,
        client,
    }
}

async fn status(h: &Harness, connection: &Connection) -> Value {
    let (status, body) = request(
        &h.server,
        "GET",
        &format!(
            "{}/qualification?actor={}",
            connection.base, connection.actor
        ),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

async fn start(h: &Harness, connection: &Connection) -> (Uuid, String) {
    let current = status(h, connection).await;
    let (status, started) = request(
        &h.server,
        "POST",
        &format!("{}/test", connection.base),
        json!({"actor":connection.actor,"expected_version":current["version"],"expected_draft_version":current["draft_version"],"reason":"Earn tenant protocol evidence through actual OIDC"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{started}");
    (
        serde_json::from_value(started["test"].clone()).unwrap(),
        started["authorization_url"].as_str().unwrap().into(),
    )
}

async fn finish(h: &Harness, callback: &str, cookie: &str) -> reqwest::Response {
    h.http
        .get(callback)
        .header(header::COOKIE, cookie)
        .send()
        .await
        .unwrap()
}

fn refused(response: &reqwest::Response) {
    assert!(
        response.status().is_client_error()
            || (response.status() == StatusCode::SEE_OTHER
                && response.headers()[header::LOCATION]
                    .to_str()
                    .unwrap()
                    .starts_with("/-/sign-in?auth_error=")),
        "unexpected refusal status: {}",
        response.status()
    );
}

fn keys(value: &Value) -> BTreeSet<&str> {
    value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn actual_tenant_oidc_qualification_earns_redacted_evidence_without_serving_authority() {
    let h = Harness::new(false).await;
    let connection = create(&h, "alice-id").await;
    let cells = h.server.cells().unwrap();
    let identity = identities::Identity {
        connection: connection.connection,
        identity: IdentityKey {
            issuer: h.provider.issuer.clone(),
            subject: "alice-id".into(),
        },
    };
    let before = status(&h, &connection).await;
    assert_eq!(before["tested"], Value::Null);
    assert_eq!(before["matches_current"], false);
    let directory_revision = cells
        .query::<GetDirectoryRevision>(Address::Directory, None, ())
        .await
        .unwrap()
        .output;
    assert!(
        cells
            .query::<identities::LookupIdentity>(Address::Directory, None, identity.clone())
            .await
            .unwrap()
            .output
            .is_none()
    );
    let (test, url) = start(&h, &connection).await;
    let (callback, cookie) = h.begin_connection_test(&url).await;
    let exchanges = h.provider.exchanges.load(Ordering::SeqCst);
    let response = finish(&h, &callback, &cookie).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        !response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .any(|value| { value.to_str().unwrap().starts_with("crab_session=") })
    );
    assert!(
        response
            .text()
            .await
            .unwrap()
            .contains("Tenant connection test succeeded.")
    );
    assert_eq!(h.provider.exchanges.load(Ordering::SeqCst), exchanges + 1);
    let current = status(&h, &connection).await;
    assert_eq!(
        keys(&current),
        BTreeSet::from([
            "tenant",
            "connection",
            "version",
            "draft_version",
            "tested",
            "tested_draft_version",
            "matches_current"
        ])
    );
    assert_eq!(current["tenant"], json!(connection.tenant));
    assert_eq!(current["connection"], json!(connection.connection));
    assert_eq!(
        current["version"].as_u64().unwrap(),
        before["version"].as_u64().unwrap() + 1
    );
    assert_eq!(current["tested"], json!(test));
    assert_eq!(current["tested_draft_version"], current["draft_version"]);
    assert_eq!(current["matches_current"], true);
    let native = cells
        .query::<qualification::GetStatus>(
            Address::Tenant(connection.tenant),
            None,
            DraftKey {
                actor: connection.actor,
                connection: connection.connection,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(current, serde_json::to_value(native).unwrap());
    let receipt_path = format!(
        "{}/tests/{test}?actor={}",
        connection.base, connection.actor
    );
    let (code, receipt) = request(&h.server, "GET", &receipt_path, Value::Null).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(
        keys(&receipt),
        BTreeSet::from([
            "id",
            "tenant",
            "connection",
            "draft_version",
            "actor",
            "reason",
            "created_at_ms",
            "status"
        ])
    );
    assert_eq!(receipt["id"], json!(test));
    assert_eq!(receipt["status"], current);
    let native_receipt = cells
        .query::<qualification::GetTestReceipt>(
            Address::Tenant(connection.tenant),
            None,
            qualification::TestKey {
                actor: connection.actor,
                connection: connection.connection,
                test,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(native_receipt.id, test);
    assert_eq!(
        serde_json::to_value(native_receipt.evidence.client).unwrap(),
        connection.client
    );
    assert!(
        cells
            .query::<identities::LookupIdentity>(Address::Directory, None, identity)
            .await
            .unwrap()
            .output
            .is_none()
    );
    assert_eq!(
        cells
            .query::<GetDirectoryRevision>(Address::Directory, None, ())
            .await
            .unwrap()
            .output,
        directory_revision
    );
    assert_eq!(h.json("/api/session", "").await["authenticated"], false);
    assert_eq!(
        h.http
            .get(format!("{}/api/repos", h.origin))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let choices = h.json("/auth/connections", "").await;
    assert!(
        !choices["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == json!(connection.connection))
    );
    let login = h
        .http
        .get(format!(
            "{}/auth/connections/{}/login",
            h.origin, connection.connection
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(
        login.headers()[header::LOCATION],
        "/-/sign-in?auth_error=connection_unavailable"
    );
    refused(&finish(&h, &callback, &cookie).await);
    assert_eq!(h.provider.exchanges.load(Ordering::SeqCst), exchanges + 1);
    let (code, repeated) = request(&h.server, "GET", &receipt_path, Value::Null).await;
    assert_eq!((code, repeated), (StatusCode::OK, receipt.clone()));
    let mut replacement = connection.client.clone();
    replacement["client_id"] = json!("replacement-tenant-client");
    let (code, draft) = request(&h.server, "PUT", &connection.base, json!({"actor":connection.actor,"expected_version":current["draft_version"],"name":"Changed tenant client","client":replacement})).await;
    assert_eq!(code, StatusCode::OK, "{draft}");
    let stale = status(&h, &connection).await;
    assert_eq!(stale["matches_current"], false);
    let (code, history) = request(&h.server, "GET", &receipt_path, Value::Null).await;
    assert_eq!((code, history), (StatusCode::OK, receipt));
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn tenant_qualification_requires_current_admin_and_the_exact_callback_connection() {
    let h = Harness::new(false).await;
    let first = create(&h, "alice-id").await;
    let second = create(&h, "bob-id").await;
    let current = status(&h, &first).await;
    let exchanges = h.provider.exchanges.load(Ordering::SeqCst);
    for (path, actor, expected) in [
        (
            format!("{}/test", first.base),
            second.actor,
            StatusCode::FORBIDDEN,
        ),
        (
            format!(
                "/internal/tenants/{}/connections/{}/test",
                second.tenant, first.connection
            ),
            second.actor,
            StatusCode::NOT_FOUND,
        ),
    ] {
        let (code, _) = request(&h.server, "POST", &path, json!({"actor":actor,"expected_version":current["version"],"expected_draft_version":current["draft_version"],"reason":"Verify tenant connection scope"})).await;
        assert_eq!(code, expected);
    }
    assert_eq!(h.provider.exchanges.load(Ordering::SeqCst), exchanges);
    let (test, url) = start(&h, &first).await;
    let (callback, cookie) = h.begin_connection_test(&url).await;
    let mut wrong = url::Url::parse(&callback).unwrap();
    wrong.set_path(&format!("/auth/connections/{}/callback", second.connection));
    refused(&finish(&h, wrong.as_str(), &cookie).await);
    assert_eq!(h.provider.exchanges.load(Ordering::SeqCst), exchanges);
    assert_eq!(
        finish(&h, &callback, &cookie).await.status(),
        StatusCode::OK
    );
    assert_eq!(h.provider.exchanges.load(Ordering::SeqCst), exchanges + 1);
    for path in [
        format!("{}/qualification?actor={}", first.base, second.actor),
        format!("{}/tests/{test}?actor={}", first.base, second.actor),
    ] {
        assert_eq!(
            request(&h.server, "GET", &path, Value::Null).await.0,
            StatusCode::FORBIDDEN
        );
    }
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn changed_drafts_and_reapproved_admins_cannot_exchange_captured_tenant_test_codes() {
    for change in ["draft", "administrator"] {
        let h = Harness::new(false).await;
        let connection = create(&h, "alice-id").await;
        let second = h.account_id("bob-id").await;
        if change == "administrator" {
            let (code, account) = request(&h.server,"PUT",&format!("/internal/tenants/{}/accounts/{second}",connection.tenant),json!({"actor":connection.actor,"expected_version":0,"active":true,"administrator":true})).await;
            assert_eq!(code, StatusCode::OK, "{account}");
        }
        let before = status(&h, &connection).await;
        let (_, url) = start(&h, &connection).await;
        let (callback, cookie) = h.begin_connection_test(&url).await;
        let exchanges = h.provider.exchanges.load(Ordering::SeqCst);
        if change == "draft" {
            let mut client = connection.client.clone();
            client["client_id"] = json!("changed-before-callback");
            let (code, draft) = request(&h.server,"PUT",&connection.base,json!({"actor":connection.actor,"expected_version":before["draft_version"],"name":"Changed before callback","client":client})).await;
            assert_eq!(code, StatusCode::OK, "{draft}");
        } else {
            let path = format!(
                "/internal/tenants/{}/accounts/{}",
                connection.tenant, connection.actor
            );
            for (expected_version, active) in [(1, false), (2, true)] {
                let (code, account) = request(&h.server,"PUT",&path,json!({"actor":second,"expected_version":expected_version,"active":active,"administrator":active})).await;
                assert_eq!(code, StatusCode::OK, "{account}");
                assert_eq!(account["version"], expected_version + 1);
                assert_eq!(account["incarnation"], if active { 2 } else { 1 });
            }
        }
        refused(&finish(&h, &callback, &cookie).await);
        assert_eq!(
            h.provider.exchanges.load(Ordering::SeqCst),
            exchanges,
            "{change}"
        );
        let after = status(&h, &connection).await;
        assert_eq!(after["tested"], Value::Null);
        assert_eq!(after["matches_current"], false);
        h.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn invalid_oidc_signatures_cannot_earn_tenant_qualification_receipts() {
    let h = Harness::new(false).await;
    let connection = create(&h, "alice-id").await;
    let before = status(&h, &connection).await;
    let (_, url) = start(&h, &connection).await;
    let (callback, cookie) = h.begin_connection_test(&url).await;
    let exchanges = h.provider.exchanges.load(Ordering::SeqCst);
    *h.provider.mode.lock().await = "signature".into();
    refused(&finish(&h, &callback, &cookie).await);
    assert_eq!(h.provider.exchanges.load(Ordering::SeqCst), exchanges + 1);
    assert_eq!(status(&h, &connection).await, before);
    h.close().await;
}
