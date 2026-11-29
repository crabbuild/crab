use super::*;
use crab_storage::Store;
use serde_json::json;

fn root() -> StorageRoot {
    StorageRoot::memory(
        Store::new(Arc::new(object_store::memory::InMemory::new())),
        "import-status",
    )
}

fn request() -> ValidatedImport {
    ValidatedImport {
        fork_source: None,
        default_branch_only: false,
        mirror: false,
        source: "https://example.com/repo.git".into(),
        owner: "example".into(),
        name: "repo".into(),
        description: "description".into(),
        visibility: Visibility::Public,
        properties: [(Uuid::from_bytes([8; 16]), PropertyValue::Boolean(false))].into(),
        token: Some("fixture-secret".into()),
    }
}

#[tokio::test]
async fn account_local_and_organization_imports_have_independent_ownership() {
    let root = root();
    let account = Uuid::from_bytes([1; 16]);
    let owners = [
        Jobs::new(&root, AccountAuthority::Account { account }),
        Jobs::new(&root, AccountAuthority::Local),
        Jobs::for_organization(&root, account),
    ];
    let request = request();
    let id = Uuid::now_v7();
    let mut destinations = std::collections::BTreeSet::new();
    for jobs in owners {
        let writer = jobs.create(id, &request, None).await.unwrap().unwrap();
        destinations.insert(writer.repository_id().await);
    }
    assert_eq!(destinations.len(), 3);
}

#[tokio::test]
async fn resume_preserves_the_persisted_import_intent() {
    let root = root();
    let jobs = Jobs::new(
        &root,
        AccountAuthority::Account {
            account: Uuid::from_bytes([1; 16]),
        },
    );
    let request = request();
    let id = Uuid::now_v7();
    let writer = jobs.create(id, &request, None).await.unwrap().unwrap();
    let snapshot = Snapshot::new(
        "main".into(),
        &[("refs/heads/main".into(), "a".repeat(40))].into(),
    );
    writer.pin(&snapshot).await.unwrap();
    let (mut document, etag) = jobs.document(id).await.unwrap().unwrap();
    // Explicit preparation supplies an existing destination rather than the
    // recipe for a new job. Resume must retain that persisted publication target.
    let destination = Uuid::from_bytes([9; 16]);
    document.destination = destination;
    document.expires_at_ms = 0;
    root.store
        .update(
            &jobs.path(id),
            Bytes::from(serde_json::to_vec(&document).unwrap()),
            etag,
        )
        .await
        .unwrap();
    let resumed = jobs.claim(id, &request).await.unwrap().unwrap();
    assert_eq!(
        (resumed.repository_id().await, resumed.snapshot().await),
        (destination, Some(snapshot))
    );
}

#[tokio::test]
async fn a_stored_scope_mismatch_cannot_replay_an_import() {
    let root = root();
    let jobs = Jobs::new(
        &root,
        AccountAuthority::Account {
            account: Uuid::from_bytes([1; 16]),
        },
    );
    let request = request();
    let id = Uuid::now_v7();
    jobs.create(id, &request, None).await.unwrap().unwrap();
    let (mut document, etag) = jobs.document(id).await.unwrap().unwrap();
    document.scope = Scope::Organization {
        organization: Uuid::from_bytes([1; 16]),
    };
    root.store
        .update(
            &jobs.path(id),
            Bytes::from(serde_json::to_vec(&document).unwrap()),
            etag,
        )
        .await
        .unwrap();
    assert!(matches!(
        jobs.replay(id, &request).await,
        Err(ImportError::Unavailable)
    ));
}

#[tokio::test]
async fn durable_import_jobs_replay_across_instances_and_expire_without_a_worker() {
    let root = root();
    let alice = AccountAuthority::Account {
        account: Uuid::from_bytes([1; 16]),
    };
    let bob = AccountAuthority::Account {
        account: Uuid::from_bytes([2; 16]),
    };
    let jobs = Jobs::new(&root, alice);
    let second = Jobs::new(&root, alice);
    let other = Jobs::new(&root, bob);
    let import = request();
    let id = Uuid::now_v7();
    let writer = jobs.create(id, &import, None).await.unwrap().unwrap();
    assert!(second.create(id, &import, None).await.unwrap().is_none());
    assert!(matches!(other.status(id).await, Err(ImportError::NotFound)));
    assert_eq!(
        serde_json::to_value(second.status(id).await.unwrap()).unwrap()["state"],
        "queued"
    );
    writer.update(State::Running, "Copying").await.unwrap();
    let (saved, _) = root
        .store
        .get_with_etag_bounded(&jobs.path(id), MAX_JOB_BYTES)
        .await
        .unwrap();
    assert!(!String::from_utf8_lossy(&saved).contains("fixture-secret"));

    second.expire(id).await;
    let interrupted = second.replay(id, &import).await.unwrap().unwrap();
    assert_eq!(
        serde_json::to_value(interrupted).unwrap()["state"],
        "interrupted"
    );
    let mut changed = import.clone();
    changed.visibility = Visibility::Private;
    assert!(matches!(
        second.replay(id, &changed).await,
        Err(ImportError::SubmissionConflict)
    ));
    let (_, resumed) = second
        .resume_request(id, Some("fresh-token".into()), &["example.com".into()])
        .await
        .unwrap();
    let resumed = resumed.unwrap();
    assert_eq!(resumed.visibility, Visibility::Public);
    assert_eq!(resumed.properties, import.properties);
    assert!(second.create(id, &import, None).await.unwrap().is_none());

    let (left, right) = tokio::join!(jobs.claim(id, &import), second.claim(id, &import));
    let left = left.unwrap();
    let right = right.unwrap();
    assert_ne!(left.is_some(), right.is_some());
    let replacement = left.or(right).unwrap();
    assert!(matches!(writer.verify().await, Err(ImportError::LeaseLost)));
    assert!(matches!(
        writer.heartbeat().await,
        Err(ImportError::LeaseLost)
    ));
    assert!(matches!(
        writer
            .update(State::Succeeded, "Stale worker completed")
            .await,
        Err(ImportError::LeaseLost)
    ));
    replacement
        .update(State::Succeeded, "Import complete")
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(second.status(id).await.unwrap()).unwrap()["repository"],
        json!({"owner":"example","name":"repo"})
    );
}
