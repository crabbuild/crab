use serde_json::{Value, json};
use sha2::Digest as _;
use tower::ServiceExt as _;

use super::*;
use crate::billing::{Billing, Error};
use crate::tests::{http::organizations, s3};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires disposable PostgreSQL and authorized Stripe test credentials"]
async fn storage_limits_serialize_claims_and_block_publication_without_blocking_reads() {
    let h = restoration::billing_harness().await;
    let billing = h.server.billing.as_ref().unwrap();
    let (payer, actor, _) = organizations::bootstrap(&h).await;
    let owner = h.login().await;
    billing.setup(payer, actor).await.unwrap();
    let created: Value = h
        .write(
            reqwest::Method::POST,
            &format!("/api/organizations/{payer}/repositories/creation"),
            &owner,
            json!({"request_id":Uuid::now_v7(),"name":"capacity","description":"",
            "visibility":"private","add_readme":true}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = serde_json::from_value(created["id"].clone()).unwrap();
    let repo = h.server.repositories.by_id(id).unwrap();
    let management = crate::server::management::router(h.server.clone(), axum::Router::new());
    let endpoint = format!("/internal/organizations/{payer}/billing/storage");
    let configure = |bytes: i64| {
        management.clone().oneshot(
            axum::http::Request::builder()
                .method("PUT")
                .uri(&endpoint)
                .header("content-type", "application/json")
                .body(Body::from(json!({"max_bytes":bytes}).to_string()))
                .unwrap(),
        )
    };
    let before = billing.storage_limit(payer).await.unwrap().reserved_bytes;
    assert!(before > 0);
    assert!(configure(0).await.unwrap().status().is_client_error());
    assert_eq!(
        configure(before + 8).await.unwrap().status(),
        StatusCode::OK
    );
    // A checkpoint larger than a Cell request must be checked as a
    // single reservation, including keys from the final page.
    let checkpoint = || {
        (0..5000).map(|n| {
            let path = format!("checkpoint/{n}/{}", "x".repeat(880));
            (object_store::path::Path::from(path), 1)
        })
    };
    assert!(matches!(
        billing.reserve_objects(&repo, checkpoint()).await,
        Err(Error::StorageLimit)
    ));
    assert_eq!(
        billing.storage_limit(payer).await.unwrap().reserved_bytes,
        before
    );
    let second = Billing::open(&restoration::billing_config(), billing.cells.clone())
        .await
        .unwrap();
    let (left, right) = tokio::join!(
        billing.protect_lfs_uploads(&repo, &[([1; 32], 8)]),
        second.protect_lfs_uploads(&repo, &[([2; 32], 8)])
    );
    let winner = match (left, right) {
        (Ok(()), Err(Error::StorageLimit)) => [1; 32],
        (Err(Error::StorageLimit), Ok(())) => [2; 32],
        _ => panic!("exactly one worker should acquire the last eight bytes"),
    };
    assert_eq!(configure(1).await.unwrap().status(), StatusCode::OK);
    use crate::cells::billing::physical::Change;
    let key = crab_lfs::LfsObjectStore::object_path_for_prefix(repo.layout.repo_prefix(), &winner)
        .to_string();
    let scope = crate::billing::capacity::target(&repo).unwrap();
    let digest = "a".repeat(64);
    billing
        .change_claims(scope, Change::Mark(vec![key.clone()], digest.clone()))
        .await
        .unwrap();
    second
        .protect_lfs_uploads(&repo, &[(winner, 8)])
        .await
        .unwrap();
    // A delayed acknowledgement from the old collector cannot consume the
    // writer's renewed claim, even if the object key and size are identical.
    billing
        .change_claims(
            scope,
            Change::Resolve {
                digest,
                removed: vec![key],
                inspected: Vec::new(),
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        billing.protect_lfs_uploads(&repo, &[(winner, 7)]).await,
        Err(Error::Reconcile)
    ));
    second.pool.close().await;
    let credential: Value = h
        .write(
            reqwest::Method::POST,
            "/api/git-token",
            &owner,
            json!({"owner":repo.config.owner,"repository":repo.config.name,"access":"write"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let payload = b"abcdefgh";
    let oid = format!("{:x}", Sha256::digest(payload));
    let lfs = || {
        h.http
            .put(format!(
                "{}/git/{}/{}.git/info/lfs/objects/{oid}?size=8",
                h.origin, repo.config.owner, repo.config.name
            ))
            .basic_auth("crab", credential["token"].as_str())
            .body(payload.to_vec())
            .send()
    };
    assert_eq!(
        lfs().await.unwrap().status(),
        StatusCode::INSUFFICIENT_STORAGE
    );
    let branch = "refs/heads/main";
    let head = repo.ref_oid(branch).await.unwrap().unwrap();
    let key = s3::create_key(&h, &owner, "write").await;
    let listener = s3::serve(&h).await;
    let object = format!(
        "{}/{}/{}/main/data.txt",
        listener.endpoint, repo.config.owner, repo.config.name
    );
    let put = || s3::signed(&h, reqwest::Method::PUT, &object, payload, &key).send();
    let refused = put().await.unwrap();
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    assert!(
        refused
            .text()
            .await
            .unwrap()
            .contains("Organization storage limit exceeded")
    );
    assert_eq!(repo.ref_oid(branch).await.unwrap().unwrap(), head);
    assert!(
        !transfer::download(&h, &owner, &repo, "README.md")
            .await
            .is_empty()
    );
    let status = management
        .oneshot(
            axum::http::Request::builder()
                .uri(&endpoint)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status: Value =
        serde_json::from_slice(&status.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(status, json!({"max_bytes":1,"reserved_bytes":before+8}));
    billing.set_storage_limit(payer, before + 16).await.unwrap();
    for _ in 0..2 {
        assert_eq!(lfs().await.unwrap().status(), StatusCode::OK);
    }
    assert_eq!(
        billing.storage_limit(payer).await.unwrap().reserved_bytes,
        before + 16
    );
    billing.set_storage_limit(payer, i64::MAX).await.unwrap();
    put().await.unwrap().error_for_status().unwrap();
    assert_eq!(
        transfer::download(&h, &owner, &repo, "data.txt").await,
        &payload[..]
    );
    assert!(billing.storage_limit(payer).await.unwrap().reserved_bytes > before + 16);
    drop(listener);
    h.close().await;
}
