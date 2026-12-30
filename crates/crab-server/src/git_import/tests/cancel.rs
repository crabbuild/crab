use super::native::harness;
use super::*;
use crate::git_import::mirror;
use bytes::Bytes;
use crab_storage::StorageError;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use uuid::Uuid;

async fn resolve_personal_account(h: &Harness, cookie: &str) -> ImportAccount {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(axum::http::header::COOKIE, cookie.parse().unwrap());
    let principal = h.server.auth.as_ref().unwrap().principal(&headers).await;
    ImportAccount::resolve(&h.server, &principal, None)
        .await
        .unwrap()
}

async fn wait_for_terminal(h: &Harness, cookie: &str, path: &str, expected: &str) -> Value {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            let status = h.json(path, cookie).await;
            if status["state"].as_str() == Some(expected) {
                return status;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_failed_pre_reservation_import_abandons_job_and_allows_reimport() {
    crate::tests::server::init_test_tracing();
    let h = harness("cancel-failed-pre-res").await;
    let cookie = h.login().await;

    let first_id = Uuid::now_v7();
    let started = h
        .write(
            Method::POST,
            "/api/imports/git",
            &cookie,
            json!({
                "request_id": first_id,
                "source": "https://127.0.0.1:1/unreachable.git",
                "owner": "team",
                "name": "fern",
                "visibility": "private",
            }),
        )
        .await;
    assert_eq!(started.status(), StatusCode::ACCEPTED);
    let path = format!("/api/imports/git/{first_id}");
    let failed = wait_for_terminal(&h, &cookie, &path, "failed").await;
    assert_eq!(failed["resumable"], true);

    let cancelled = h
        .write(Method::POST, &format!("{path}/cancel"), &cookie, json!({}))
        .await;
    assert_eq!(cancelled.status(), StatusCode::OK);
    let cancelled: Value = cancelled.json().await.unwrap();
    assert_eq!(cancelled["id"], first_id.to_string());
    assert_eq!(cancelled["state"], "abandoned");
    assert_eq!(cancelled["resumable"], false);

    // Repeat cancel is idempotent.
    let repeated = h
        .write(Method::POST, &format!("{path}/cancel"), &cookie, json!({}))
        .await;
    assert_eq!(repeated.status(), StatusCode::OK);
    assert_eq!(
        repeated.json::<Value>().await.unwrap()["state"],
        "abandoned"
    );

    // Resuming an abandoned job never re-queues it.
    let resumed = h
        .write(Method::POST, &format!("{path}/resume"), &cookie, json!({}))
        .await;
    assert_eq!(resumed.status(), StatusCode::ACCEPTED);
    let resumed: Value = resumed.json().await.unwrap();
    assert_eq!(resumed["state"], "abandoned");
    assert_eq!(resumed["resumable"], false);

    // Starting a new import for the same owner/name is unblocked.
    let second_id = Uuid::now_v7();
    let second = h
        .write(
            Method::POST,
            "/api/imports/git",
            &cookie,
            json!({
                "request_id": second_id,
                "source": "https://127.0.0.1:1/another.git",
                "owner": "team",
                "name": "fern",
                "visibility": "private",
            }),
        )
        .await;
    assert_eq!(second.status(), StatusCode::ACCEPTED);
    assert_eq!(
        second.json::<Value>().await.unwrap()["id"],
        second_id.to_string()
    );
    wait_for_terminal(
        &h,
        &cookie,
        &format!("/api/imports/git/{second_id}"),
        "failed",
    )
    .await;
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_post_reservation_import_cleans_catalog_staging_snapshot_mirror_and_repo_prefix() {
    crate::tests::server::init_test_tracing();
    let h = harness("cancel-cleanup-artifacts").await;
    let cookie = h.login().await;
    let session = h.json("/api/session", &cookie).await;
    let actor = Identity {
        issuer: session["user"]["issuer"].as_str().unwrap().into(),
        subject: session["user"]["subject"].as_str().unwrap().into(),
        name: session["user"]["name"].as_str().unwrap().into(),
    };
    let catalog = h.server.catalog().unwrap();
    let root = catalog.root().clone();
    let account = resolve_personal_account(&h, &cookie).await;
    let api_jobs = account.jobs(&catalog);

    let id = Uuid::now_v7();
    let repository_id = api_jobs.repository_id(id).unwrap();
    let request = ValidatedImport {
        fork_source: None,
        fork_head: None,
        default_branch_only: false,
        mirror: true,
        include_issues_and_pulls: false,
        source: "https://127.0.0.1:1/mirror.git".into(),
        owner: "team".into(),
        name: "cleanup-target".into(),
        description: "Cleanup target".into(),
        visibility: Visibility::Private,
        properties: Default::default(),
        token: None,
    };
    let writer = Arc::new(api_jobs.create(id, &request, None).await.unwrap().unwrap());

    let source = fixture_mirror().await;
    let git_dir = source.path().join(".git");
    let cancellation = CancellationToken::new();
    let refs = mirror_refs(&git_dir, &cancellation).await.unwrap();
    let snapshot = writer
        .capture(&crate::git_import::native::Discovered {
            head: default_branch(&git_dir, &refs, &cancellation)
                .await
                .unwrap(),
            refs: refs.clone(),
            peeled: Default::default(),
        })
        .await
        .unwrap();
    writer.pin(&snapshot).await.unwrap();

    let record = catalog
        .reserve_git_import(
            BrowserNamespace::Personal(request.owner.clone()),
            GitImportReservation {
                id: repository_id,
                name: request.name.clone(),
                description: request.description.clone(),
                visibility: request.visibility,
                forked_from: None,
                mirror: Some(crate::catalog::PullMirror {
                    source: request.source.clone(),
                }),
            },
            MembershipActor {
                issuer: actor.issuer.clone(),
                subject: actor.subject.clone(),
            },
            vec![RepositoryMember {
                subject: actor.subject.clone(),
                name: actor.name.clone(),
                access: RepositoryAccess::Admin,
            }],
        )
        .await
        .unwrap();
    let _repo = open_destination(&catalog, &record, &snapshot)
        .await
        .unwrap();

    let staging_path = root.path(&format!(
        ".crab/http-server/v1/git-imports/staging/{repository_id}.pack"
    ));
    root.store
        .put_overwrite(&staging_path, Bytes::from_static(b"PACK"))
        .await
        .unwrap();
    let cred_path = root.path(&format!(
        ".crab/http-server/v1/git-mirrors/{repository_id}/credential.json"
    ));
    let status_path = root.path(&format!(
        ".crab/http-server/v1/git-mirrors/{repository_id}/status.json"
    ));
    root.store
        .put_overwrite(&cred_path, Bytes::from_static(b"{}"))
        .await
        .unwrap();
    root.store
        .put_overwrite(&status_path, Bytes::from_static(b"{}"))
        .await
        .unwrap();

    // Shared xorb under .crab/xorbs/ must never be removed by import cancellation.
    let shared_xorb = root.path(".crab/xorbs/0123456789abcdef");
    root.store
        .put_overwrite(&shared_xorb, Bytes::from_static(b"xorb"))
        .await
        .unwrap();

    writer
        .update(jobs::State::Failed, "Source failed")
        .await
        .unwrap();

    let response = h
        .write(
            Method::POST,
            &format!("/api/imports/git/{id}/cancel"),
            &cookie,
            json!({}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["state"], "abandoned");
    assert_eq!(body["resumable"], false);

    // Pending catalog reservation was removed, freeing owner/name.
    let (doc, _) = catalog.load().await.unwrap();
    assert!(doc.repository_by_id(repository_id).is_none());
    assert!(doc.retired_imports.is_empty());

    // Staging pack, snapshots, mirror credentials/status, and repo prefix objects were deleted.
    assert!(matches!(
        root.store.head(&staging_path).await,
        Err(StorageError::NotFound { .. })
    ));
    assert!(matches!(
        root.store.head(&cred_path).await,
        Err(StorageError::NotFound { .. })
    ));
    assert!(matches!(
        root.store.head(&status_path).await,
        Err(StorageError::NotFound { .. })
    ));
    assert!(
        root.store
            .list_prefix(&jobs::snapshots_prefix(&root, &api_jobs.key(id)))
            .await
            .unwrap()
            .is_empty()
    );
    let repo_prefix = root
        .repository_prefix(&format!("git-imports/{repository_id}"))
        .unwrap();
    assert!(
        root.store
            .list_prefix(&object_store::path::Path::from(format!("{repo_prefix}/")))
            .await
            .unwrap()
            .is_empty()
    );

    // Shared xorb remains untouched.
    assert!(root.store.head(&shared_xorb).await.is_ok());

    // Re-importing the exact same owner/name succeeds without Conflict.
    let fresh_id = Uuid::now_v7();
    let restart = h
        .write(
            Method::POST,
            "/api/imports/git",
            &cookie,
            json!({
                "request_id": fresh_id,
                "source": "https://127.0.0.1:1/new-upstream.git",
                "owner": "team",
                "name": "cleanup-target",
                "visibility": "private",
            }),
        )
        .await;
    assert_eq!(restart.status(), StatusCode::ACCEPTED);
    wait_for_terminal(
        &h,
        &cookie,
        &format!("/api/imports/git/{fresh_id}"),
        "failed",
    )
    .await;
    let _ = mirror::remove_artifacts(&root, repository_id).await;
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_running_import_cancels_worker_and_fences_lease() {
    crate::tests::server::init_test_tracing();
    let h = harness("cancel-running-worker").await;
    let cookie = h.login().await;
    let catalog = h.server.catalog().unwrap();
    let account = resolve_personal_account(&h, &cookie).await;
    let jobs = account.jobs(&catalog);
    let id = Uuid::now_v7();
    let request = ValidatedImport {
        fork_source: None,
        fork_head: None,
        default_branch_only: false,
        mirror: false,
        include_issues_and_pulls: false,
        source: "https://127.0.0.1:1/slow.git".into(),
        owner: "team".into(),
        name: "stalled".into(),
        description: String::new(),
        visibility: Visibility::Private,
        properties: Default::default(),
        token: None,
    };
    let writer = Arc::new(jobs.create(id, &request, None).await.unwrap().unwrap());
    writer
        .update(jobs::State::Running, "Fetching Git history")
        .await
        .unwrap();

    let context = h.server.git_import.as_ref().unwrap().clone();
    let slot = context.admission.admit(&request).unwrap();
    let worker_cancel = CancellationToken::new();
    let guard = context.track_job(writer.key().clone(), worker_cancel.clone());
    let worker = tokio::spawn(async move {
        let _guard = guard;
        let _slot = slot;
        worker_cancel.cancelled().await;
    });

    let response = h
        .write(
            Method::POST,
            &format!("/api/imports/git/{id}/cancel"),
            &cookie,
            json!({}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["state"], "abandoned");

    worker.await.unwrap();
    // Stale worker cannot overwrite the cancelled job state or re-admit via lease.
    assert!(matches!(writer.verify().await, Err(ImportError::LeaseLost)));
    assert!(matches!(
        writer
            .update(jobs::State::Succeeded, "Late completion")
            .await,
        Err(ImportError::LeaseLost)
    ));
    // Admission slot was released before cancel returned.
    assert!(context.admission.admit(&request).is_ok());
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_refuses_succeeded_import_with_conflict_and_preserves_repository() {
    crate::tests::server::init_test_tracing();
    let h = harness("cancel-refuses-succeeded").await;
    let cookie = h.login().await;
    let session = h.json("/api/session", &cookie).await;
    let actor = Identity {
        issuer: session["user"]["issuer"].as_str().unwrap().into(),
        subject: session["user"]["subject"].as_str().unwrap().into(),
        name: session["user"]["name"].as_str().unwrap().into(),
    };
    let catalog = h.server.catalog().unwrap();
    let root = catalog.root().clone();
    let account = resolve_personal_account(&h, &cookie).await;
    let jobs = account.jobs(&catalog);
    let id = Uuid::now_v7();
    let repository_id = jobs.repository_id(id).unwrap();
    let request = ValidatedImport {
        fork_source: None,
        fork_head: None,
        default_branch_only: false,
        mirror: false,
        include_issues_and_pulls: false,
        source: "https://127.0.0.1:1/ready.git".into(),
        owner: "team".into(),
        name: "ready".into(),
        description: String::new(),
        visibility: Visibility::Private,
        properties: Default::default(),
        token: None,
    };
    let writer = jobs.create(id, &request, None).await.unwrap().unwrap();
    catalog
        .reserve_git_import(
            BrowserNamespace::Personal(request.owner),
            GitImportReservation {
                id: repository_id,
                name: request.name,
                description: request.description,
                visibility: request.visibility,
                forked_from: None,
                mirror: None,
            },
            MembershipActor {
                issuer: actor.issuer,
                subject: actor.subject.clone(),
            },
            vec![RepositoryMember {
                subject: actor.subject,
                name: actor.name,
                access: RepositoryAccess::Admin,
            }],
        )
        .await
        .unwrap();
    catalog.mark_cell_ready(repository_id).await.unwrap();
    let repo_prefix = root
        .repository_prefix(&format!("git-imports/{repository_id}"))
        .unwrap();
    let layout_path = object_store::path::Path::from(format!("{repo_prefix}/layout"));
    root.store
        .put_overwrite(&layout_path, Bytes::from_static(b"live"))
        .await
        .unwrap();
    writer
        .update(jobs::State::Succeeded, "Repository imported")
        .await
        .unwrap();

    let response = h
        .write(
            Method::POST,
            &format!("/api/imports/git/{id}/cancel"),
            &cookie,
            json!({}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"]["code"], "import_already_succeeded");
    assert!(root.store.head(&layout_path).await.is_ok());
    assert!(
        catalog
            .load()
            .await
            .unwrap()
            .0
            .repository_by_id(repository_id)
            .is_some()
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_refuses_legacy_format_one_job_and_retains_evidence() {
    crate::tests::server::init_test_tracing();
    let h = harness("cancel-refuses-legacy").await;
    let cookie = h.login().await;
    let catalog = h.server.catalog().unwrap();
    let root = catalog.root().clone();
    let account = resolve_personal_account(&h, &cookie).await;
    let jobs = account.jobs(&catalog);
    let id = Uuid::now_v7();
    let request = ValidatedImport {
        fork_source: None,
        fork_head: None,
        default_branch_only: false,
        mirror: false,
        include_issues_and_pulls: false,
        source: "https://127.0.0.1:1/legacy.git".into(),
        owner: "team".into(),
        name: "legacy".into(),
        description: String::new(),
        visibility: Visibility::Private,
        properties: Default::default(),
        token: None,
    };
    let _writer = jobs.create(id, &request, None).await.unwrap().unwrap();
    let job_path = jobs.key(id).path(&root);
    let (body, _) = root
        .store
        .get_with_etag_bounded(&job_path, 144 * 1024)
        .await
        .unwrap();
    let mut legacy: Value = serde_json::from_slice(&body).unwrap();
    legacy.as_object_mut().unwrap().remove("capture_format");
    legacy["status"]["state"] = json!("failed");
    root.store
        .put_overwrite(&job_path, Bytes::from(serde_json::to_vec(&legacy).unwrap()))
        .await
        .unwrap();

    let response = h
        .write(
            Method::POST,
            &format!("/api/imports/git/{id}/cancel"),
            &cookie,
            json!({}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(
        response.json::<Value>().await.unwrap()["error"]["code"],
        "legacy_snapshot_unavailable"
    );
    assert_eq!(
        h.json(&format!("/api/imports/git/{id}"), &cookie).await["state"],
        "failed"
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_enforces_authorization_across_accounts() {
    crate::tests::server::init_test_tracing();
    let h = harness("cancel-authz").await;
    let alice = h.login().await;
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;

    let id = Uuid::now_v7();
    let started = h
        .write(
            Method::POST,
            "/api/imports/git",
            &alice,
            json!({
                "request_id": id,
                "source": "https://127.0.0.1:1/private.git",
                "owner": "team",
                "name": "secret-repo",
                "visibility": "private",
            }),
        )
        .await;
    assert_eq!(started.status(), StatusCode::ACCEPTED);
    wait_for_terminal(&h, &alice, &format!("/api/imports/git/{id}"), "failed").await;

    let denied = h
        .write(
            Method::POST,
            &format!("/api/imports/git/{id}/cancel"),
            &bob,
            json!({}),
        )
        .await;
    assert_eq!(denied.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        h.json(&format!("/api/imports/git/{id}"), &alice).await["state"],
        "failed"
    );
    h.close().await;
}
