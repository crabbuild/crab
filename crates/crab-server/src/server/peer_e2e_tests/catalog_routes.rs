use super::*;
use crate::cells::Address;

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
    first
        .cells
        .client
        .initialize(Address::Directory)
        .await
        .unwrap();
    let new = first.create_repository("project").await;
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
    // Any server knows what its Git service can do.
    assert_eq!(first.owner_requests.load(Ordering::Relaxed), 2);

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
    assert_eq!(first.owner_requests.load(Ordering::Relaxed), 3);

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
    assert_eq!(first.owner_requests.load(Ordering::Relaxed), 4);

    let proof = second.cells.client.repository_owner(new.id).await.unwrap();
    let before_handoff = crate::server::http::owner::Admission::new(new.id, proof.clone());
    before_handoff.verify(first_server).await.unwrap();
    let mut stale = proof;
    stale.epoch += 1;
    let rejected = second
        .transport
        .stream_http
        .post(format!(
            "https://{}/internal/repository-owner",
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
    let server = second.server.as_ref().unwrap();
    let catalog = server.catalog().unwrap();
    let (authorized, _) = catalog.load().await.unwrap();
    let request = Uuid::now_v7();
    let rename = || crate::catalog::Rename {
        repository: new.id,
        expected_version: 0,
        request,
        name: "renamed".into(),
    };
    let renamed = catalog
        .rename_repository(&authorized, rename())
        .await
        .unwrap();
    assert_eq!(
        catalog.named_binding("team", "project").await.unwrap(),
        Some((new.id, false))
    );
    assert_eq!(
        catalog.named_binding("team", "renamed").await.unwrap(),
        Some((new.id, true))
    );
    assert_eq!(
        catalog
            .rename_repository(&renamed, rename())
            .await
            .unwrap()
            .version,
        renamed.version
    );
    let collision = catalog
        .create_repository(
            "other".into(),
            "nested".into(),
            "team/project/nested".into(),
            "main".into(),
            String::new(),
            Vec::new(),
        )
        .await;
    assert!(matches!(
        collision,
        Err(crate::catalog::CatalogError::Invalid(
            "repository storage prefixes overlap"
        ))
    ));
    let follow = http.get(format!("{issue_path}/1")).send().await.unwrap();
    assert_eq!(follow.status(), StatusCode::OK);
    assert!(follow.url().path().starts_with("/api/repos/team/renamed/"));
    second.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_browser_change_finds_a_repository_created_on_another_replica() {
    let local = tempfile::tempdir().unwrap();
    let bucket = Bucket::open_dev(&local.path().join("objects.sqlite")).unwrap();
    let files = crate::tests::tls::IdentityFiles::generate();
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let root = crate::storage_root::StorageRoot::memory(store, "late-repository");
    let start = |name| {
        let buckets = (bucket.clone(), bucket.clone());
        let durability = crate::CellDurabilityMode::Object;
        let root = Some(root.clone());
        Host::start_with_catalog(local.path(), name, &files, buckets, durability, root)
    };
    let creator = start("creator").await;
    let replica = start("replica").await;
    let new = creator.create_repository("late").await;
    let stale = replica.server.as_ref().unwrap();
    assert!(stale.repositories.by_id(new.id).is_none());
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let changed = http
        .put(format!("{}/api/repos/team/late/rulesets", replica.origin))
        .header("x-crab-repository-id", new.id.to_string())
        .json(&serde_json::json!({"expected_version": 0, "rulesets": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(changed.status(), axum::http::StatusCode::OK);
    replica.stop(ShutdownMode::Preserve).await;
    creator.stop(ShutdownMode::Preserve).await;
}
