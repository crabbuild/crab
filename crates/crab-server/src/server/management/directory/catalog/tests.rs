use super::*;
use crate::{
    cells::directory::GetDirectoryRevision,
    tests::http::{Harness, management::request},
};
use axum::http::{StatusCode, header};
use bytes::Bytes;
use std::sync::atomic::Ordering;

async fn retain_schema_three(h: &Harness) -> Value {
    let repository = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    // Frozen old wire fields; use only the actual native repository UUID from
    // setup. No current DTO serialization or request-body conversion adapter.
    let value = json!({"schema_version":3,"version":12,"repositories":[{
        "id":repository.id,"owner":"team","name":"private","prefix":"test",
        "placement_generation":1,"application":"cell_ready","description":"Retained project",
        "members":[
            {"subject":"alice-id","name":"Alice","access":"admin"},
            {"subject":"bob-id","name":"Bob","access":"read"}
        ],"groups":[],"protected_branches":[]
    }]});
    let catalog = h.server.catalog().unwrap();
    catalog
        .root()
        .store
        .put_overwrite(
            &catalog.root().path(".crab/http-server/v1/catalog.json"),
            Bytes::from(serde_json::to_vec(&value).unwrap()),
        )
        .await
        .unwrap();
    h.server.preparation.set_catalog(false);
    value
}

async fn revision(h: &Harness) -> u64 {
    h.server
        .cells()
        .unwrap()
        .query::<GetDirectoryRevision>(Address::Directory, None, ())
        .await
        .unwrap()
        .output
}

#[tokio::test(flavor = "multi_thread")]
async fn private_preparation_uses_existing_origins_commits_a_receipt_and_recovers_an_exact_retry() {
    let h = Harness::new(false).await;
    let cookie = h.login().await;
    let before = revision(&h).await;
    let retained = retain_schema_three(&h).await;
    let (status, report) = request(
        &h.server,
        "POST",
        "/internal/directory/catalog-identities",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert!(
        report["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["issues"] == json!([]))
    );
    let alice = report["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["identity"]["subject"] == "alice-id")
        .unwrap()["account"]
        .clone();
    let input = json!({"expected_catalog":report["catalog_digest"],"expected_source":report["source"]["fingerprint"],"actor":alice,"reason":"Verified original source and backups"});
    let (status, receipt) = request(
        &h.server,
        "PUT",
        "/internal/directory/catalog-identities",
        input.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{receipt}");
    assert!(h.server.preparation.ready());
    let document = h.server.catalog().unwrap().load().await.unwrap().0;
    assert_eq!(document.version, 13);
    assert_eq!(
        json!(document.repositories[0].id),
        retained["repositories"][0]["id"]
    );
    assert_eq!(json!(document.repositories[0].members[0].account), alice);
    let (status, repeated) = request(
        &h.server,
        "PUT",
        "/internal/directory/catalog-identities",
        input.clone(),
    )
    .await;
    assert_eq!((status, repeated), (StatusCode::OK, receipt.clone()));
    let mut changed = input;
    changed["reason"] = "Different request".into();
    assert_eq!(
        request(
            &h.server,
            "PUT",
            "/internal/directory/catalog-identities",
            changed
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        h.server.catalog().unwrap().load().await.unwrap().0,
        document
    );
    assert_eq!(revision(&h).await, before);
    let members = h.json("/api/repos/team/private/members", &cookie).await;
    assert_eq!(members["can_admin"], true);
    assert_eq!(members["members"][0]["account"], alice);
    assert_eq!(
        request(
            &h.server,
            "GET",
            "/internal/directory/catalog-identities",
            json!(null)
        )
        .await
        .1["receipt"],
        receipt
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn maintenance_denies_all_public_effect_paths_before_authentication_and_keeps_logout_available()
 {
    let h = Harness::scim().await;
    h.http
        .post(format!("{}/scim/v2/Users", h.origin))
        .bearer_auth(crate::tests::http::TEST_SCIM_TOKEN)
        .json(&json!({
            "schemas":["urn:ietf:params:scim:schemas:core:2.0:User"],
            "externalId":"alice-id","userName":"alice@example.test","active":true,
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let cookie = h.login().await;
    let session = h.json("/api/session", &cookie).await;
    let before = revision(&h).await;
    let exchanges = h.provider.exchanges.load(Ordering::SeqCst);
    let retained = retain_schema_three(&h).await;
    for (method, path) in [
        ("GET", "/"),
        ("GET", "/auth/login"),
        ("GET", "/auth/callback?code=untrusted&state=untrusted"),
        ("GET", "/api/session"),
        ("POST", "/api/profile"),
        ("GET", "/api/repos/team/private"),
        ("PUT", "/api/repos/team/private/members"),
        ("GET", "/api/v3/user"),
        ("POST", "/api/graphql"),
        ("GET", "/team/private.git/info/refs?service=git-upload-pack"),
        ("POST", "/team/private.git/git-receive-pack"),
        ("POST", "/scim/v2/Users"),
        ("POST", "/api/integrations/github/webhook"),
    ] {
        let response = h
            .http
            .request(method.parse().unwrap(), format!("{}{path}", h.origin))
            .header(header::COOKIE, &cookie)
            .body("invalid input must not be reached")
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "{method} {path}"
        );
        assert_eq!(response.headers()[header::RETRY_AFTER], "5");
        assert!(!response.headers().contains_key("x-crab-write-outcome"));
    }
    assert_eq!(h.provider.exchanges.load(Ordering::SeqCst), exchanges);
    assert_eq!(revision(&h).await, before);
    let catalog = h.server.catalog().unwrap();
    let bytes = catalog
        .root()
        .store
        .get_with_etag_bounded(
            &catalog.root().path(".crab/http-server/v1/catalog.json"),
            8 * 1024 * 1024,
        )
        .await
        .unwrap()
        .0;
    assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), retained);
    assert_eq!(
        h.http
            .get(format!("{}/livez", h.origin))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let response = h
        .http
        .post(format!("{}/auth/logout", h.origin))
        .header(header::COOKIE, &cookie)
        .header(header::ORIGIN, &h.origin)
        .header("x-csrf-token", session["csrf"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(
        h.server
            .auth
            .as_ref()
            .unwrap()
            .principal(&{
                let mut headers = axum::http::HeaderMap::new();
                headers.insert(header::COOKIE, cookie.parse().unwrap());
                headers
            })
            .await
            .unwrap()
            .is_anonymous()
    );
    assert_eq!(
        request(
            &h.server,
            "POST",
            "/internal/directory/catalog-identities",
            json!({})
        )
        .await
        .0,
        StatusCode::OK
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_mapping_or_changed_source_leaves_the_original_catalog_and_directory_untouched() {
    let h = Harness::new(false).await;
    let retained = retain_schema_three(&h).await;
    let catalog = h.server.catalog().unwrap();
    let path = catalog.root().path(".crab/http-server/v1/catalog.json");
    let (status, original) = request(
        &h.server,
        "POST",
        "/internal/directory/catalog-identities",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{original}");
    let actor = original["items"][0]["account"].clone();
    let mut missing = retained.clone();
    missing["repositories"][0]["members"][1]["subject"] = "unregistered".into();
    catalog
        .root()
        .store
        .put_overwrite(&path, Bytes::from(serde_json::to_vec(&missing).unwrap()))
        .await
        .unwrap();
    assert_eq!(
        request(
            &h.server,
            "POST",
            "/internal/directory/catalog-identities",
            json!({"expected_catalog":original["catalog_digest"]})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let (status, report) = request(
        &h.server,
        "POST",
        "/internal/directory/catalog-identities",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert!(
        report["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["issues"] == json!(["missing_account"]))
    );
    let before = revision(&h).await;
    let source = catalog
        .root()
        .store
        .get_with_etag_bounded(&path, 8 * 1024 * 1024)
        .await
        .unwrap();
    let input = json!({"expected_catalog":report["catalog_digest"],"expected_source":report["source"]["fingerprint"],"actor":actor,"reason":"Reviewed source"});
    assert_eq!(
        request(
            &h.server,
            "PUT",
            "/internal/directory/catalog-identities",
            input
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        catalog
            .root()
            .store
            .get_with_etag_bounded(&path, 8 * 1024 * 1024)
            .await
            .unwrap(),
        source
    );
    assert_eq!(revision(&h).await, before);
    assert!(!h.server.preparation.ready());
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn known_legacy_catalog_selects_maintenance_but_corruption_and_other_versions_fail_startup() {
    let h = Harness::new(false).await;
    retain_schema_three(&h).await;
    let catalog = h.server.catalog().unwrap();
    let (index, prepared) = crate::server::initial_catalog(&catalog).await.unwrap();
    assert!(!prepared);
    let repositories = crate::repository::catalog::RepositorySet::from(index);
    assert!(repositories.values().is_empty());
    let path = catalog.root().path(".crab/http-server/v1/catalog.json");
    for body in [
        Bytes::from_static(b"corrupt JSON"),
        Bytes::from_static(br#"{"schema_version":2}"#),
    ] {
        catalog
            .root()
            .store
            .put_overwrite(&path, body)
            .await
            .unwrap();
        assert!(crate::server::initial_catalog(&catalog).await.is_err());
    }
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn explicit_owner_recovery_uses_an_existing_account_without_restoring_removed_repository_access()
 {
    let h = Harness::new(false).await;
    let alice = h.login().await;
    let actor = h.account_id("alice-id").await;
    let before = revision(&h).await;
    let mut retained = retain_schema_three(&h).await;
    // Captured original namespace recipe; keep the fixture independent of the
    // preparation implementation and its current serialized owner DTO.
    let hash = blake3::Hash::from_bytes(blake3::derive_key(
        "crab personal repository namespace v1",
        format!("{}\0alice-id", h.provider.issuer).as_bytes(),
    ));
    let owner = format!("user-{}", &hash.to_hex()[..32]);
    retained["repositories"][0]["owner"] = owner.clone().into();
    retained["repositories"][0]["members"] =
        json!([{"subject":"bob-id","name":"Bob","access":"read"}]);
    let repository = retained["repositories"][0]["id"].clone();
    let catalog = h.server.catalog().unwrap();
    let path = catalog.root().path(".crab/http-server/v1/catalog.json");
    catalog
        .root()
        .store
        .put_overwrite(&path, Bytes::from(serde_json::to_vec(&retained).unwrap()))
        .await
        .unwrap();
    assert_eq!(
        request(
            &h.server,
            "POST",
            "/internal/directory/catalog-identities",
            json!({})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let claims = json!([{"repository":repository,"identity":{"issuer":h.provider.issuer,"subject":"alice-id"}}]);
    let (status, report) = request(
        &h.server,
        "POST",
        "/internal/directory/catalog-identities",
        json!({"owner_claims":claims}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    let input = json!({"expected_catalog":report["catalog_digest"],"expected_source":report["source"]["fingerprint"],"actor":actor,"reason":"Recover verified original owner","owner_claims":claims});
    let (status, receipt) = request(
        &h.server,
        "PUT",
        "/internal/directory/catalog-identities",
        input.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{receipt}");
    assert_eq!(
        request(
            &h.server,
            "PUT",
            "/internal/directory/catalog-identities",
            input.clone()
        )
        .await,
        (StatusCode::OK, receipt)
    );
    let mut changed = input;
    changed["owner_claims"] = json!([]);
    assert_eq!(
        request(
            &h.server,
            "PUT",
            "/internal/directory/catalog-identities",
            changed
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let saved = catalog.load().await.unwrap().0;
    assert_eq!(
        saved.repositories[0].personal_namespace(),
        Some(crate::auth::AccountAuthority::Account { account: actor })
    );
    assert_eq!(saved.repositories[0].members.len(), 1);
    let endpoint = format!("{}/api/repos/{owner}/private/labels", h.origin);
    assert_eq!(
        h.http
            .get(&endpoint)
            .header(header::COOKIE, &alice)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    assert_eq!(
        h.http
            .get(&endpoint)
            .header(header::COOKIE, &bob)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(revision(&h).await, before);
    h.close().await;
}
