use super::*;
use crate::{
    cells::directory::GetDirectoryRevision,
    git_import::identity_preparation::tests::{JOB, seed},
    tests::http::{Harness, management::request},
};
use serde_json::Value;

async fn revision(h: &Harness) -> u64 {
    h.server
        .cells()
        .unwrap()
        .query::<GetDirectoryRevision>(Address::Directory, None, ())
        .await
        .unwrap()
        .output
}

fn query(h: &Harness, subject: &str) -> Origin {
    Origin::Account {
        identity: crate::cells::directory::IdentityKey {
            issuer: h.provider.issuer.clone(),
            subject: subject.into(),
        },
    }
}

fn apply(report: &Value, actor: Uuid) -> Value {
    json!({"query":report["frame"]["query"],"expected":report["frame"]["digest"],"expected_source":report["source"]["fingerprint"],"actor":actor,"reason":"Preserve retained imports"})
}

#[tokio::test(flavor = "multi_thread")]
async fn private_preparation_preserves_the_job_and_exposes_it_only_to_its_account() {
    let h = Harness::new(false).await;
    let alice = h.login().await;
    let catalog = h.server.catalog().unwrap();
    let (input, original, path) = seed(catalog.root(), query(&h, "alice-id")).await;
    let before = revision(&h).await;
    let (status, inventory) = request(
        &h.server,
        "POST",
        "/internal/identities/imports/inventory",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{inventory}");
    assert_eq!(inventory["page"]["entries"][0]["job"], json!(JOB));
    assert_eq!(inventory["page"]["scanned"], 1);
    assert!(inventory["page"]["next"].is_null());
    let public = h
        .write(
            reqwest::Method::POST,
            "/internal/identities/imports/inventory",
            &alice,
            json!({}),
        )
        .await;
    assert!(matches!(
        public.status(),
        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
    ));
    let (status, report) = request(
        &h.server,
        "POST",
        "/internal/identities/imports",
        json!(input),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["frame"]["issues"], json!([]));
    let actor = h.account_id("alice-id").await;
    let input = apply(&report, actor);
    let public = h
        .write(
            reqwest::Method::PUT,
            "/internal/identities/imports",
            &alice,
            input.clone(),
        )
        .await;
    assert!(matches!(
        public.status(),
        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
    ));
    let (status, receipt) = request(
        &h.server,
        "PUT",
        "/internal/identities/imports",
        input.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{receipt}");
    assert_eq!(receipt["complete"], true);
    let (status, covered) = request(
        &h.server,
        "POST",
        "/internal/identities/imports/inventory",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{covered}");
    assert_eq!(
        covered["page"]["entries"][0]["preparation"],
        json!({"state":"prepared","frame":receipt["digest"],"destination":report["frame"]["entries"][0]["destination"]})
    );
    let mut certification = json!({
        "expected_source":report["source"]["fingerprint"],"expected_revision":0,
        "actor":actor,"reason":"Certify the drained source inventory","writers_drained":true,
    });
    let endpoint = "/internal/identities/imports/certificate";
    let public = h
        .write(
            reqwest::Method::PUT,
            endpoint,
            &alice,
            certification.clone(),
        )
        .await;
    assert!(matches!(
        public.status(),
        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
    ));
    let (status, captured) = request(&h.server, "PUT", endpoint, certification.clone()).await;
    assert_eq!(status, StatusCode::OK, "{captured}");
    assert_eq!(captured["phase"]["state"], "verifying");
    assert_eq!(captured["inventory_count"], 1);
    assert_eq!(
        request(&h.server, "GET", endpoint, json!({})).await,
        (StatusCode::OK, captured.clone())
    );
    assert_eq!(
        request(&h.server, "PUT", endpoint, certification.clone()).await,
        (StatusCode::OK, captured)
    );
    certification["expected_revision"] = 1.into();
    let (status, certified) = request(&h.server, "PUT", endpoint, certification.clone()).await;
    assert_eq!(status, StatusCode::OK, "{certified}");
    assert_eq!(certified["phase"]["state"], "complete");
    certification["actor"] = json!(Uuid::now_v7());
    assert_eq!(
        request(&h.server, "PUT", endpoint, certification).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(&h.server, "GET", endpoint, json!({})).await,
        (StatusCode::OK, certified)
    );
    let status = h.json(&format!("/api/imports/git/{JOB}"), &alice).await;
    assert_eq!(
        (status["state"].clone(), status["name"].clone()),
        (json!("failed"), json!("retained"))
    );
    let repeated = request(
        &h.server,
        "PUT",
        "/internal/identities/imports",
        input.clone(),
    )
    .await;
    assert_eq!(repeated, (StatusCode::OK, receipt.clone()));
    let mut changed = input;
    changed["reason"] = "Different request".into();
    assert_eq!(
        request(&h.server, "PUT", "/internal/identities/imports", changed)
            .await
            .0,
        StatusCode::CONFLICT
    );
    let untouched = catalog
        .root()
        .store
        .get_with_etag_bounded(&path, 144 * 1024)
        .await
        .unwrap()
        .0;
    assert_eq!((untouched, revision(&h).await), (original, before));
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    let response = h
        .http
        .get(format!("{}/api/imports/git/{JOB}", h.origin))
        .header(axum::http::header::COOKIE, bob)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_import_owners_are_reported_without_enrollment_or_copying() {
    let h = Harness::new(false).await;
    let catalog = h.server.catalog().unwrap();
    let (input, _, _) = seed(catalog.root(), query(&h, "retained-unenrolled-import")).await;
    let before = revision(&h).await;
    let (status, report) = request(
        &h.server,
        "POST",
        "/internal/identities/imports",
        json!(input),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(
        report["frame"]["issues"],
        json!([{"kind":"missing_account"}])
    );
    let actor = h.account_id("alice-id").await;
    assert_eq!(
        request(
            &h.server,
            "PUT",
            "/internal/identities/imports",
            apply(&report, actor)
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(revision(&h).await, before);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn provider_source_cannot_prepare_local_jobs_or_replay_as_a_missing_operator() {
    let h = Harness::new(false).await;
    let (status, _) = request(
        &h.server,
        "POST",
        "/internal/identities/imports",
        json!({"origin":{"kind":"local"},"jobs":[JOB]}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let catalog = h.server.catalog().unwrap();
    let (input, _, _) = seed(catalog.root(), query(&h, "alice-id")).await;
    let (_, report) = request(
        &h.server,
        "POST",
        "/internal/identities/imports",
        json!(input),
    )
    .await;
    let actor = h.account_id("alice-id").await;
    let input = apply(&report, actor);
    let (status, receipt) = request(
        &h.server,
        "PUT",
        "/internal/identities/imports",
        input.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{receipt}");
    let mut unknown = input;
    unknown["actor"] = json!(Uuid::now_v7());
    assert_eq!(
        request(&h.server, "PUT", "/internal/identities/imports", unknown)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_prepared_import_resumes_the_original_published_repository() {
    use crate::{
        RepositoryAccess, RepositoryMember,
        catalog::{
            BrowserNamespace, GitImportReservation, RepositoryApplicationState,
            visibility::Visibility,
        },
        tests::git::git,
    };
    crate::tests::server::init_test_tracing();
    // Production requires a nonempty root; Git publication leases reject a leading slash.
    let h = Harness::new_with_store_and_prefix(
        false,
        false,
        crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new())),
        "retained-import-recovery",
    )
    .await;
    let alice = h.login().await;
    let catalog = h.server.catalog().unwrap();
    catalog
        .mark_cell_ready(h.server.repositories.values()[0].id)
        .await
        .unwrap();
    let origin = query(&h, "alice-id");
    let destination = origin.destination(JOB);
    let account = h.account_id("alice-id").await;
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(axum::http::header::COOKIE, alice.parse().unwrap());
    let principal = h
        .server
        .auth
        .as_ref()
        .unwrap()
        .principal(&headers)
        .await
        .unwrap();
    let actor = app::catalog_actor(&h.server, &principal).await.unwrap();
    let record = catalog
        .reserve_git_import(
            BrowserNamespace::Unmanaged("team".into()),
            GitImportReservation {
                id: destination,
                name: "retained".into(),
                description: "Retained description".into(),
                visibility: Visibility::Private,
                forked_from: None,
                mirror: None,
            },
            actor,
            vec![RepositoryMember {
                account,
                name: "Alice".into(),
                access: RepositoryAccess::Admin,
            }],
        )
        .await
        .unwrap();
    catalog.initialize_git(&record, "main", true).await.unwrap();
    h.server
        .initialize_catalog_repository(destination, RepositoryApplicationState::GitImportPending)
        .await
        .unwrap();
    h.server
        .install_catalog(catalog.load().await.unwrap().0)
        .await
        .unwrap();

    // Publish before preparation: the retained job lost its terminal response,
    // but its original repository and Git content already exist.
    let token: Value = h
        .write(
            reqwest::Method::POST,
            "/api/git-token",
            &alice,
            json!({"owner":"team","repository":"retained","access":"write"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut remote = url::Url::parse(&format!("{}/git/team/retained.git", h.origin)).unwrap();
    remote.set_username("crab").unwrap();
    remote.set_password(token["token"].as_str()).unwrap();
    let source = tempfile::tempdir().unwrap();
    assert!(
        git(source.path(), &["init", "--initial-branch=main"])
            .await
            .status
            .success()
    );
    std::fs::write(source.path().join("retained.txt"), b"retained payload\n").unwrap();
    assert!(
        git(source.path(), &["add", "retained.txt"])
            .await
            .status
            .success()
    );
    assert!(
        git(source.path(), &["commit", "-m", "Retained publication"])
            .await
            .status
            .success()
    );
    let pushed = git(
        source.path(),
        &["push", remote.as_str(), "HEAD:refs/heads/main"],
    )
    .await;
    assert!(pushed.status.success(), "stock Git publication failed");

    // The old installation published before its retained job lost the reply.
    // Introduce the frozen source only after that real publication is complete.
    let (input, original, original_path) = seed(catalog.root(), origin).await;
    let (status, report) = request(
        &h.server,
        "POST",
        "/internal/identities/imports",
        json!(input),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(
        report["frame"]["entries"][0]["destination"],
        json!(destination)
    );
    let (status, receipt) = request(
        &h.server,
        "PUT",
        "/internal/identities/imports",
        apply(&report, account),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{receipt}");
    for expected_revision in 0..2 {
        let (status, certificate) = request(
            &h.server, "PUT", "/internal/identities/imports/certificate", json!({
                "expected_source":report["source"]["fingerprint"],"expected_revision":expected_revision,
                "actor":account,"reason":"Certify retained publication recovery","writers_drained":true,
            }),
        ).await;
        assert_eq!(status, StatusCode::OK, "{certificate}");
    }
    let path = format!("/api/imports/git/{JOB}");
    let response = h
        .write(
            reqwest::Method::POST,
            &format!("{path}/resume"),
            &alice,
            json!({}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            let job = h.json(&path, &alice).await;
            if job["state"] == "succeeded" {
                break;
            }
            assert_ne!(
                job["state"], "failed",
                "prepared import failed to recover its existing destination"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let clone = tempfile::tempdir().unwrap();
    let fetched = git(clone.path(), &["clone", remote.as_str(), "repository"]).await;
    assert!(fetched.status.success(), "stock Git readback failed");
    let bytes = std::fs::read(clone.path().join("repository/retained.txt")).unwrap();
    let repository = h
        .server
        .repositories
        .get(&("team".into(), "retained".into()))
        .unwrap();
    assert_eq!(
        (repository.id, bytes.as_slice()),
        (destination, b"retained payload\n".as_slice())
    );
    let untouched = catalog
        .root()
        .store
        .get_with_etag_bounded(&original_path, 144 * 1024)
        .await
        .unwrap()
        .0;
    assert_eq!(untouched, original);
    h.close().await;
}
