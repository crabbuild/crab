use super::*;
use crate::cells::{
    directory::{GetDirectoryRevision, RegisterAccounts},
    repository::worker_accounts::tests::{Raw, Seed, SeedInput, legacy},
};
use axum::http::StatusCode;
use serde_json::{Value, json};

async fn request(
    server: &Arc<Server>,
    method: &str,
    repository: Uuid,
    suffix: &str,
    input: Value,
) -> (StatusCode, Value) {
    let path = format!("/internal/identities/repositories/{repository}/workers{suffix}");
    crate::tests::http::management::request(server, method, &path, input).await
}

fn frame(report: &Value, actor: Uuid) -> Value {
    json!({"query":report["page"]["query"],"expected":report["page"]["digest"],"expected_source":report["source"]["fingerprint"],"actor":actor,"reason":"Prepare retained worker account authority"})
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unenrolled_retained_worker_remains_unchanged_and_cannot_create_an_origin_after_preparation()
 {
    let h = crate::tests::http::Harness::new(false).await;
    let cells = h.server.cells().unwrap();
    let actor = h.account_id("alice-id").await;
    let repository = h.server.repositories.values()[0].id;
    let issuer = h.server.auth.as_ref().unwrap().original_client().issuer();
    let old = legacy(
        native::Kind::ActiveMerge,
        repository,
        1,
        issuer,
        "retained-unenrolled-worker",
    );
    cells
        .command::<Seed>(
            repository,
            app::mutation_identity().unwrap(),
            SeedInput {
                kind: native::Kind::ActiveMerge,
                rows: vec![(1, old.clone())],
            },
        )
        .await
        .unwrap();
    let query = json!({"kind":"active_merge","after":null});
    let revision = cells
        .query::<GetDirectoryRevision>(Address::Directory, None, ())
        .await
        .unwrap()
        .output;
    let catalog = h.server.catalog().unwrap().load().await.unwrap().0;
    let (status, missing) = request(&h.server, "POST", repository, "", query).await;
    assert_eq!(status, StatusCode::OK, "{missing}");
    assert_eq!(
        missing["issues"],
        json!([{"pull":1,"kind":"missing_account"}])
    );
    assert_eq!(
        request(&h.server, "PUT", repository, "", frame(&missing, actor))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let identity = crate::cells::directory::IdentityKey {
        issuer: issuer.into(),
        subject: "retained-unenrolled-worker".into(),
    };
    assert!(matches!(
        cells
            .command::<RegisterAccounts>(
                Address::Directory,
                app::mutation_identity().unwrap(),
                vec![identity.clone()]
            )
            .await,
        Err(crate::cells::Error::Invalid(_))
    ));
    assert_eq!(
        cells
            .query::<LookupAccounts>(Address::Directory, None, vec![identity])
            .await
            .unwrap()
            .output,
        vec![None]
    );
    assert_eq!(
        cells
            .query::<GetDirectoryRevision>(Address::Directory, None, ())
            .await
            .unwrap()
            .output,
        revision
    );
    assert_eq!(
        cells
            .query::<Raw>(
                repository,
                None,
                native::Query {
                    kind: native::Kind::ActiveMerge,
                    after: None
                }
            )
            .await
            .unwrap()
            .output,
        vec![old]
    );
    assert_eq!(h.server.catalog().unwrap().load().await.unwrap().0, catalog);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn private_worker_preparation_requires_registered_accounts_and_keeps_publication_and_catalog_data()
 {
    let h =
        crate::tests::http::Harness::with_retained_accounts(false, &["retained-unenrolled-worker"])
            .await;
    let cookie = h.login().await;
    let server = &h.server;
    let cells = server.cells().unwrap();
    let issuer = server.auth.as_ref().unwrap().original_client().issuer();
    let actor = h.account_id("alice-id").await;
    let repository = server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap()
        .id;
    let query = json!({"kind":"active_merge","after":null});
    let old = legacy(
        native::Kind::ActiveMerge,
        repository,
        1,
        issuer,
        "retained-unenrolled-worker",
    );
    cells
        .command::<Seed>(
            repository,
            app::mutation_identity().unwrap(),
            SeedInput {
                kind: native::Kind::ActiveMerge,
                rows: vec![(1, old.clone())],
            },
        )
        .await
        .unwrap();
    let account = h.retained_account_id("retained-unenrolled-worker").await;
    let (status, ready) = request(server, "POST", repository, "", query.clone()).await;
    assert_eq!(status, StatusCode::OK, "{ready}");
    assert_eq!(ready["issues"], json!([]));
    assert_eq!(
        ready["mappings"][0]["authority"],
        json!({"kind":"account","account":account})
    );
    let mut stale = frame(&ready, actor);
    stale["expected_source"] = json!("0".repeat(64));
    assert_eq!(
        request(server, "PUT", repository, "", stale).await.0,
        StatusCode::CONFLICT
    );
    let public = h
        .write(
            reqwest::Method::PUT,
            &format!("/internal/identities/repositories/{repository}/workers"),
            &cookie,
            frame(&ready, actor),
        )
        .await;
    assert!(matches!(
        public.status(),
        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
    ));
    let before = server.catalog().unwrap().load().await.unwrap().0;
    let (status, applied) = request(server, "PUT", repository, "", frame(&ready, actor)).await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert_eq!(
        applied["entries"][0]["authority"],
        json!({"kind":"account","account":account})
    );
    let raw = cells
        .query::<Raw>(
            repository,
            None,
            native::Query {
                kind: native::Kind::ActiveMerge,
                after: None,
            },
        )
        .await
        .unwrap()
        .output;
    let mut expected = old;
    expected["account"] = json!(account);
    assert_eq!(raw, vec![expected]);
    assert_eq!(server.catalog().unwrap().load().await.unwrap().0, before);
    let (_, read) = request(server, "POST", repository, "", query).await;
    assert_eq!(read["mappings"], json!([]));
    assert_eq!(
        request(server, "PUT", repository, "", frame(&read, actor))
            .await
            .0,
        StatusCode::OK
    );
    let (status, audit) = request(server, "GET", repository, "/audit", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{audit}");
    assert_eq!(audit["events"].as_array().unwrap().len(), 1);
    assert_eq!(audit["events"][0]["actor"], json!(actor));
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn worker_recovery_refuses_foreign_issuers_and_never_reassigns_a_bound_account() {
    let h = crate::tests::http::Harness::new(false).await;
    let cookie = h.login().await;
    let server = &h.server;
    let cells = server.cells().unwrap();
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(axum::http::header::COOKIE, cookie.parse().unwrap());
    let actor = server
        .auth
        .as_ref()
        .unwrap()
        .principal(&headers)
        .await
        .unwrap()
        .account_id()
        .unwrap();
    let repository = server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap()
        .id;
    let kind = native::Kind::ActiveMerge;
    let mut old = legacy(
        kind,
        repository,
        1,
        "https://another-provider.test",
        "alice-id",
    );
    cells
        .command::<Seed>(
            repository,
            app::mutation_identity().unwrap(),
            SeedInput {
                kind,
                rows: vec![(1, old.clone())],
            },
        )
        .await
        .unwrap();
    let query = json!({"kind":"active_merge","after":null});
    let (_, outside) = request(server, "POST", repository, "", query.clone()).await;
    assert_eq!(
        outside["issues"],
        json!([{"pull":1,"kind":"issuer_outside_source"}])
    );
    assert_eq!(
        request(server, "PUT", repository, "", frame(&outside, actor))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let unknown = Uuid::now_v7();
    old["account"] = json!(unknown);
    old["actor"]["issuer"] = json!(server.auth.as_ref().unwrap().original_client().issuer());
    cells
        .command::<Seed>(
            repository,
            app::mutation_identity().unwrap(),
            SeedInput {
                kind,
                rows: vec![(1, old.clone())],
            },
        )
        .await
        .unwrap();
    let (_, bound) = request(server, "POST", repository, "", query).await;
    assert_eq!(
        bound["issues"],
        json!([{"pull":1,"kind":"missing_bound_account"}])
    );
    assert_eq!(
        request(server, "PUT", repository, "", frame(&bound, actor))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        cells
            .query::<Raw>(repository, None, native::Query { kind, after: None })
            .await
            .unwrap()
            .output,
        vec![old]
    );
    assert!(
        cells
            .query::<native::Audit>(repository, None, None)
            .await
            .unwrap()
            .output
            .events
            .is_empty()
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn local_worker_preparation_preserves_explicit_local_cleanup_authority_without_enrollment() {
    let server = crate::tests::server::fixture().await;
    let cells = server.cells().unwrap();
    cells.initialize(Address::Directory).await.unwrap();
    let local = app::account(&Principal::local()).unwrap();
    let actor = cells
        .command::<RegisterAccounts>(
            Address::Directory,
            app::mutation_identity().unwrap(),
            vec![local.clone()],
        )
        .await
        .unwrap()
        .output[0];
    let revision = cells
        .query::<GetDirectoryRevision>(Address::Directory, None, ())
        .await
        .unwrap()
        .output;
    let repository = server.repositories.values()[0].id;
    let kind = native::Kind::PreparedCleanup;
    let old = legacy(kind, repository, 1, &local.issuer, &local.subject);
    cells
        .command::<Seed>(
            repository,
            app::mutation_identity().unwrap(),
            SeedInput {
                kind,
                rows: vec![(1, old.clone())],
            },
        )
        .await
        .unwrap();
    let query = json!({"kind":"prepared_cleanup","after":null});
    let (_, ready) = request(&server, "POST", repository, "", query).await;
    assert_eq!(ready["source"]["kind"], "local");
    assert_eq!(ready["mappings"][0]["authority"], json!({"kind":"local"}));
    let (status, applied) = request(&server, "PUT", repository, "", frame(&ready, actor)).await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    let mut expected = old;
    expected["plan"]["authority"] = json!({"kind":"local"});
    assert_eq!(
        cells
            .query::<Raw>(repository, None, native::Query { kind, after: None })
            .await
            .unwrap()
            .output,
        vec![expected]
    );
    assert_eq!(
        cells
            .query::<GetDirectoryRevision>(Address::Directory, None, ())
            .await
            .unwrap()
            .output,
        revision
    );
    crate::tests::server::close(&server).await;
}
