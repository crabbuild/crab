use super::*;
use crate::cells::{Address, CellClient, catalog};

fn mutation() -> MutationIdentity {
    let now = crate::cells::unix_now_ms().unwrap();
    MutationIdentity {
        request_id: Uuid::now_v7(),
        issued_at_ms: now,
        expires_at_ms: now + 60_000,
    }
}

async fn resolve(client: &CellClient, name: &catalog::RouteName) -> Option<Box<catalog::Metadata>> {
    let query = catalog::Query::Resolve(name.clone());
    let address = Address::Catalog(query.partition().unwrap());
    let response = client
        .query::<catalog::Get>(address, None, query)
        .await
        .unwrap();
    let catalog::Observation::Resolved(record) = response.output else {
        panic!("catalog lookup returned a partition record instead of a repository");
    };
    record
}

#[tokio::test(flavor = "multi_thread")]
async fn named_catalog_lookup_routes_to_repository_owner_and_replays_after_handoff() {
    let local = tempfile::tempdir().unwrap();
    let bucket = Bucket::open_dev(&local.path().join("objects.sqlite")).unwrap();
    let buckets = (bucket.clone(), bucket);
    let files = crate::tests::tls::IdentityFiles::generate();
    let durability = crate::CellDurabilityMode::Object;
    let first = Host::start(
        local.path(),
        "catalog-route-owner",
        &files,
        buckets.clone(),
        durability,
    )
    .await;
    let repository = Uuid::now_v7();
    let name = catalog::RouteName::new("Team", "Project").unwrap();
    let routes = Address::Catalog(catalog::Query::Route(name.clone()).partition().unwrap());
    let metadata = Address::Catalog(catalog::Partition::metadata(repository));
    for target in [routes, Address::Repository(repository)] {
        first.cells.client.initialize(target).await.unwrap();
    }
    let second = Host::start(local.path(), "catalog-ingress", &files, buckets, durability).await;
    second.cells.client.initialize(metadata).await.unwrap();
    assert!(resolve(&second.cells.client, &name).await.is_none());

    let record = serde_json::from_value(serde_json::json!({
        "id": repository,
        "owner": "Team",
        "name": "Project",
        "prefix": "team/project",
        "placement_generation": 1,
        "application": "cell_ready",
        "description": "",
        "members": [],
        "protected_branches": [],
    }))
    .unwrap();
    let intent = catalog::Change::PublishName(Box::new(catalog::NameIntent {
        operation: Uuid::now_v7(),
        record,
        expected_revision: 0,
        expected_generation: 0,
    }));
    assert_eq!(
        second
            .cells
            .client
            .command::<catalog::Apply>(metadata, mutation(), intent)
            .await
            .unwrap()
            .output,
        catalog::Outcome::NameDecision(catalog::NameDecision::Pending)
    );
    let resolved = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            if let Some(record) = resolve(&second.cells.client, &name).await {
                break record;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("catalog name intent did not commit");
    assert_eq!(resolved.record.id, repository);

    let uncommitted = catalog::RouteName::new("Team", "Uncommitted").unwrap();
    let target = Address::Catalog(
        catalog::Query::Route(uncommitted.clone())
            .partition()
            .unwrap(),
    );
    first.cells.client.initialize(target).await.unwrap();
    let claim = second
        .cells
        .client
        .command::<catalog::Apply>(
            target,
            mutation(),
            catalog::Change::Reserve {
                name: uncommitted.clone(),
                repository,
                operation: Uuid::now_v7(),
                expected_generation: 0,
            },
        )
        .await
        .unwrap();
    let catalog::Outcome::Reserved(binding) = claim.output else {
        panic!("expected a reservation for an unused name");
    };
    assert_eq!(
        second
            .cells
            .client
            .command::<catalog::Apply>(
                target,
                mutation(),
                catalog::Change::Settle {
                    name: uncommitted.clone(),
                    binding,
                    commit: true,
                },
            )
            .await
            .unwrap()
            .output,
        catalog::Outcome::Settled
    );
    assert!(resolve(&second.cells.client, &uncommitted).await.is_none());

    let submission = mutation();
    let issue = || CreateIssueInput {
        metadata: Default::default(),
        submission_id: *submission.request_id.as_bytes(),
        author: RepositoryAuthor {
            issuer: "https://identity.test".into(),
            subject: "alice".into(),
            name: "Alice".into(),
        },
        title: "Issue through native name routing".into(),
        body: String::new(),
    };
    let target = Address::Repository(resolved.record.id);
    let created = second
        .cells
        .client
        .command::<CreateIssue>(target, submission, issue())
        .await
        .unwrap();
    assert!(matches!(&created.output, CreateIssueOutcome::Created(record) if record.number == 1));

    first.stop(ShutdownMode::Handoff).await;
    let relocated = resolve(&second.cells.client, &name).await.unwrap();
    assert_eq!(relocated.record.id, resolved.record.id);
    let target = Address::Repository(relocated.record.id);
    let replay = second
        .cells
        .client
        .command::<CreateIssue>(target, submission, issue())
        .await
        .unwrap();
    assert_eq!(replay, created);
    assert!(
        second
            .cells
            .client
            .query::<GetIssue>(target, Some(replay.receipt), 2)
            .await
            .unwrap()
            .output
            .is_none()
    );
    second.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn public_http_uses_the_cellar_catalog_and_executes_on_the_current_owner() {
    use axum::http::StatusCode;
    use crab_storage::Store;
    use serde_json::{Value, json};

    let local = tempfile::tempdir().unwrap();
    let bucket = Bucket::open_dev(&local.path().join("objects.sqlite")).unwrap();
    let buckets = (bucket.clone(), bucket);
    let files = crate::tests::tls::IdentityFiles::generate();
    let durability = crate::CellDurabilityMode::Object;
    let root = crate::storage_root::StorageRoot::memory(
        Store::new(Arc::new(object_store::memory::InMemory::new())),
        "catalog-cutover",
    );
    let first = Host::start_with_catalog(
        local.path(),
        "public-owner",
        &files,
        buckets.clone(),
        durability,
        Some(root.clone()),
    )
    .await;
    let first_server = first.server.as_ref().unwrap();
    let catalog = first_server.catalog().unwrap();
    assert!(catalog.load().await.unwrap().0.repositories.is_empty());
    let new = catalog
        .create_repository(
            "team".into(),
            "project".into(),
            "team/project".into(),
            "main".into(),
            String::new(),
            Vec::new(),
        )
        .await
        .unwrap();
    catalog.initialize_repository(new.id).await.unwrap();
    first
        .cells
        .client
        .initialize(Address::Directory)
        .await
        .unwrap();
    first_server
        .install_catalog(catalog.load().await.unwrap().0)
        .await
        .unwrap();
    let retired_catalog = root.path(".crab/http-server/v1/catalog.json");
    assert!(matches!(
        root.store.head(&retired_catalog).await,
        Err(crab_storage::StorageError::NotFound { .. })
    ));
    root.store
        .put_exact(&retired_catalog, bytes::Bytes::from_static(b"invalid"))
        .await
        .unwrap();

    let second = Host::start_with_catalog(
        local.path(),
        "public-ingress",
        &files,
        buckets,
        durability,
        Some(root),
    )
    .await;
    assert_eq!(
        second
            .cells
            .client
            .repository_owner(new.id)
            .await
            .unwrap()
            .node
            .name,
        "public-owner"
    );
    // The second public router was materialized from the same Cellar catalog.
    // Count private dispatches at the receiver to distinguish HTTP handler
    // execution from a command merely reaching the owner through CellClient.
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let issue_path = format!("{}/api/repos/team/project/issues", second.origin);
    let submission = json!({
        "request_id": Uuid::now_v7(),
        "title": "Public request routed to the repository owner",
        "body": "Keep the same submission on retry.",
    });
    let write = || {
        http.post(&issue_path)
            .header("x-crab-repository-id", new.id.to_string())
            .json(&submission)
    };
    let response = write().send().await.unwrap();
    let status = response.status();
    let created = response.json::<Value>().await.unwrap();
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let issue = http.get(format!("{issue_path}/1")).send().await.unwrap();
    assert_eq!(issue.status(), StatusCode::OK);
    assert_eq!(first.owner_requests.load(Ordering::Relaxed), 2);
    assert_eq!(second.owner_requests.load(Ordering::Relaxed), 0);

    let advertisement = http
        .get(format!(
            "{}/git/team/project.git/info/refs?service=git-upload-pack",
            second.origin
        ))
        .header("git-protocol", "version=2")
        .send()
        .await
        .unwrap();
    assert_eq!(advertisement.status(), StatusCode::OK);
    assert!(!advertisement.bytes().await.unwrap().is_empty());
    assert_eq!(first.owner_requests.load(Ordering::Relaxed), 3);

    let batch = http
        .post(format!(
            "{}/git/team/project.git/info/lfs/objects/batch",
            second.origin
        ))
        .json(&json!({"operation": "download", "objects": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(batch.status(), StatusCode::OK);
    assert_eq!(first.owner_requests.load(Ordering::Relaxed), 4);

    let mirror = http
        .post(format!(
            "{}/api/repositories/{}/mirror/sync",
            second.origin, new.id
        ))
        .send()
        .await
        .unwrap();
    // This ordinary repository has no mirror. The owner returns that decision.
    assert_eq!(mirror.status(), StatusCode::NOT_FOUND);
    assert_eq!(first.owner_requests.load(Ordering::Relaxed), 5);

    let proof = second.cells.client.repository_owner(new.id).await.unwrap();
    let before_handoff = crate::server::http::owner::Admission::new(new.id, proof.clone());
    before_handoff.verify(first_server).await.unwrap();
    let mut stale = proof;
    stale.epoch += 1;
    let rejected = second
        .transport
        .stream_http
        .post(format!(
            "http://{}/internal/repository-owner",
            stale.node.advertise
        ))
        .header("host", url::Url::parse(&second.origin).unwrap().authority())
        .header("x-crab-peer-target", "/api/repos/team/project/issues")
        .header(
            "x-crab-peer-repository",
            json!({
                "proof": stale,
                "repository": new.id,
                "surface": "Public",
            })
            .to_string(),
        )
        .header("x-crab-repository-id", new.id.to_string())
        .json(&json!({
            "request_id": Uuid::now_v7(),
            "title": "Reject a request bound to the wrong owner epoch",
            "body": "",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), StatusCode::SERVICE_UNAVAILABLE);

    first.stop(ShutdownMode::Handoff).await;
    assert!(matches!(
        before_handoff.verify(second.server.as_ref().unwrap()).await,
        Err(crate::cells::Error::Unavailable)
    ));
    assert_eq!(
        second
            .cells
            .client
            .repository_owner(new.id)
            .await
            .unwrap()
            .node
            .name,
        "public-ingress"
    );
    let response = write().send().await.unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let replayed = response.json::<Value>().await.unwrap();
    for field in ["number", "created_at", "title", "body", "version"] {
        assert_eq!(replayed[field], created[field], "issue field {field}");
    }
    assert_eq!(
        http.get(format!("{issue_path}/2"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND,
    );
    assert_eq!(second.owner_requests.load(Ordering::Relaxed), 0);
    second.stop(ShutdownMode::Preserve).await;
}
