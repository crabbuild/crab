use super::*;
use crate::auth::Identity;
use crab_storage::Store;
use serde_json::json;

#[tokio::test]
async fn durable_import_jobs_replay_across_instances_and_expire_without_a_worker() {
    let root = StorageRoot::memory(
        Store::new(Arc::new(object_store::memory::InMemory::new())),
        "import-status",
    );
    let identity = |subject: &str| Identity {
        issuer: "issuer".into(),
        subject: subject.into(),
        name: subject.into(),
    };
    let catalog = CatalogStore::new(root.clone());
    let jobs = Jobs::new(&catalog, &identity("alice"));
    let second = Jobs::new(&catalog, &identity("alice"));
    let other = Jobs::new(&catalog, &identity("bob"));
    let import = ValidatedImport {
        fork_source: None,
        fork_head: None,
        default_branch_only: false,
        mirror: false,
        include_issues_and_pulls: false,
        source: "https://example.com/repo.git".into(),
        owner: "example".into(),
        name: "repo".into(),
        description: "description".into(),
        visibility: Visibility::Public,
        properties: [(Uuid::now_v7(), PropertyValue::Boolean(false))].into(),
        token: Some("fixture-secret".into()),
    };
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
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&saved).unwrap()["capture_format"],
        2,
        "new pre-pin jobs must be distinguishable from legacy missing snapshots"
    );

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

#[tokio::test]
async fn ready_publication_waits_for_active_worker_and_recovers_expired_outcome_read_only() {
    use crate::catalog::{BrowserNamespace, GitImportReservation, MembershipActor};
    use futures_util::TryStreamExt;
    use object_store::{ObjectStore, ObjectStoreExt};

    async fn objects(
        backend: &object_store::memory::InMemory,
    ) -> BTreeMap<String, (object_store::ObjectMeta, Bytes)> {
        let mut result = BTreeMap::new();
        for meta in backend.list(None).try_collect::<Vec<_>>().await.unwrap() {
            let bytes = backend
                .get(&meta.location)
                .await
                .unwrap()
                .bytes()
                .await
                .unwrap();
            result.insert(meta.location.to_string(), (meta, bytes));
        }
        result
    }

    for format in [1, 2] {
        for expires in [false, true] {
            let backend = Arc::new(object_store::memory::InMemory::new());
            let root = StorageRoot::memory(Store::new(backend.clone()), "ready-import");
            let catalog = CatalogStore::new(root.clone());
            let actor = Identity {
                issuer: "issuer".into(),
                subject: "alice".into(),
                name: "Alice".into(),
            };
            let jobs = Jobs::new(&catalog, &actor);
            let request = ValidatedImport {
                fork_source: None,
                fork_head: None,
                default_branch_only: false,
                mirror: false,
                include_issues_and_pulls: false,
                source: "https://example.com/repo.git".into(),
                owner: "example".into(),
                name: "repo".into(),
                description: "Original import".into(),
                visibility: Visibility::Public,
                properties: BTreeMap::new(),
                token: None,
            };
            let id = Uuid::now_v7();
            let writer = jobs.create(id, &request, None).await.unwrap().unwrap();
            let writer = if format == 1 {
                // Historical jobs omitted capture_format and the complete map.
                // Their committed catalog outcome still has read-only recovery.
                let (mut document, etag) = jobs.document(id).await.unwrap().unwrap();
                document.capture_format = 1;
                let etag = root
                    .store
                    .update(
                        &jobs.path(id),
                        Bytes::from(encode_bounded(&document, MAX_JOB_BYTES as usize).unwrap()),
                        etag,
                    )
                    .await
                    .unwrap();
                Writer::new(catalog.clone(), jobs.key(id), jobs.path(id), document, etag)
            } else {
                writer
            };
            catalog
                .reserve_git_import(
                    BrowserNamespace::Personal(request.owner.clone()),
                    GitImportReservation {
                        id: jobs.repository_id(id).unwrap(),
                        name: request.name.clone(),
                        description: request.description.clone(),
                        visibility: request.visibility,
                        forked_from: None,
                        mirror: None,
                    },
                    MembershipActor {
                        issuer: actor.issuer,
                        subject: actor.subject,
                    },
                    Vec::new(),
                )
                .await
                .unwrap();
            catalog
                .mark_cell_ready(jobs.repository_id(id).unwrap())
                .await
                .unwrap();

            // Publication precedes local runtime installation. Do not offer the
            // repository link while its live worker is still making it available.
            let before = objects(&backend).await;
            let queued = jobs.status(id).await.unwrap();
            assert!(
                queued.state == State::Queued,
                "live queued worker was promoted"
            );
            assert!(queued.repository.is_none());
            assert_eq!(objects(&backend).await, before);
            writer
                .update(State::Running, "Making repository available")
                .await
                .unwrap();
            let before = objects(&backend).await;
            let running = jobs.status(id).await.unwrap();
            assert!(
                running.state == State::Running,
                "live installing worker was promoted"
            );
            assert_eq!(running.message, "Making repository available");
            assert!(running.repository.is_none());
            assert_eq!(objects(&backend).await, before);

            if expires {
                jobs.expire(id).await;
            } else {
                writer
                    .update(State::Succeeded, "Repository imported")
                    .await
                    .unwrap();
            }
            let before = objects(&backend).await;
            let status = jobs.status(id).await.unwrap();
            assert!(status.state == State::Succeeded);
            assert!(!status.resumable);
            assert_eq!(status.repository.unwrap().name, request.name);
            assert!(jobs.replay(id, &request).await.unwrap().unwrap().state == State::Succeeded);
            let (status, resume) = jobs
                .resume_request(id, None, &["example.com".into()])
                .await
                .unwrap();
            assert!(status.state == State::Succeeded);
            assert!(resume.is_none());
            // InMemory assigns a new ETag on each successful write. Complete
            // metadata/body equality detects even identical-byte job rewrites.
            assert_eq!(objects(&backend).await, before);
        }
    }
}

// The catalog fixture owns real retirement and a distinct replacement. Keep
// private job reconstruction here so tests exercise the canonical job owner.
pub(crate) async fn assert_retired_attempt_is_fenced_after_admission(
    catalog: &CatalogStore,
    key: &JobKey,
    layout: &crab_storage::StoreLayout<Store>,
) {
    let (original, etag) = catalog
        .root()
        .store
        .get_with_etag_bounded(&key.path(catalog.root()), MAX_JOB_BYTES)
        .await
        .unwrap();
    let document: Document = serde_json::from_slice(&original).unwrap();
    let request = ValidatedImport {
        source: document.status.source.clone(),
        owner: document.status.owner.clone(),
        name: document.status.name.clone(),
        description: document.description.clone().unwrap(),
        visibility: document.status.visibility,
        properties: document.status.properties.clone(),
        fork_source: document.status.fork_source,
        fork_head: document.status.fork_head.clone(),
        default_branch_only: document.status.default_branch_only,
        mirror: document.status.mirror,
        include_issues_and_pulls: document.status.github.is_some(),
        token: None,
    };
    let writer = Writer::new(
        catalog.clone(),
        key.clone(),
        key.path(catalog.root()),
        document,
        etag,
    );
    let jobs = Jobs {
        catalog: catalog.clone(),
        root: catalog.root().clone(),
        scope: key.scope.clone(),
        viewer: None,
    };
    let (resume, next) = jobs
        .resume_request(key.id, None, &["example.com".into()])
        .await
        .unwrap();
    assert!(next.is_none());
    for status in [
        jobs.status(key.id).await.unwrap(),
        jobs.replay(key.id, &request).await.unwrap().unwrap(),
        resume,
    ] {
        let json = serde_json::to_value(status).unwrap();
        assert_eq!(json["state"], "abandoned");
        assert_eq!(json["resumable"], false);
        assert!(json["repository"].is_null());
    }
    assert!(jobs.claim(key.id, &request).await.unwrap().is_none());
    assert!(matches!(
        jobs.create(key.id, &request, None).await,
        Err(ImportError::Catalog(crate::catalog::CatalogError::Conflict))
    ));
    let entered = std::sync::atomic::AtomicBool::new(false);
    let result = crab_remote::publication::with_leases(
        &catalog.root().store,
        layout,
        ["refs/heads/main".to_owned()],
        Duration::from_secs(60),
        &tokio_util::sync::CancellationToken::new(),
        |_, _| {
            entered.store(true, std::sync::atomic::Ordering::SeqCst);
            async { writer.verify().await }
        },
    )
    .await;
    assert!(entered.load(std::sync::atomic::Ordering::SeqCst));
    assert!(
        matches!(
            result,
            Err(ImportError::Catalog(crate::catalog::CatalogError::Conflict))
        ),
        "retirement must reject before the expired-job check"
    );
    assert!(matches!(
        writer.heartbeat().await,
        Err(ImportError::Catalog(crate::catalog::CatalogError::Conflict))
    ));
    assert_eq!(
        catalog
            .root()
            .store
            .get_with_etag_bounded(&key.path(catalog.root()), MAX_JOB_BYTES)
            .await
            .unwrap()
            .0,
        original
    );
}

#[tokio::test]
async fn github_lease_expiry_preserves_git_success_and_the_next_page() {
    let catalog = CatalogStore::new(StorageRoot::memory(
        Store::new(Arc::new(object_store::memory::InMemory::new())),
        "github-expiry",
    ));
    let jobs = Jobs::new(
        &catalog,
        &Identity {
            issuer: "issuer".into(),
            subject: "actor".into(),
            name: "actor".into(),
        },
    );
    let hosts = ["github.com".into()];
    let request = source::validate_request(
        serde_json::from_value(json!({
            "owner": "team", "name": "repo", "source": "team/project",
            "include_issues_and_pulls": true,
        }))
        .unwrap(),
        None,
        &hosts,
    )
    .unwrap();
    let id = Uuid::now_v7();
    let writer = jobs.create(id, &request, None).await.unwrap().unwrap();
    writer.update(State::Succeeded, "Ready").await.unwrap();
    assert!(matches!(writer.verify().await, Err(ImportError::LeaseLost)));
    writer.verify_github().await.unwrap();
    let mut progress = writer.status().await.github.unwrap();
    progress.page = 2;
    progress.counts.issues = 97;
    writer.github_progress(&progress).await.unwrap();
    jobs.expire(id).await;
    let (interrupted, request) = jobs.resume_request(id, None, &hosts).await.unwrap();
    assert!(interrupted.state == State::Succeeded && interrupted.resumable);
    assert!(interrupted.github.unwrap().state == State::Interrupted);
    let replacement = jobs.claim(id, &request.unwrap()).await.unwrap().unwrap();
    assert!(matches!(
        writer.verify_github().await,
        Err(ImportError::LeaseLost)
    ));
    let resumed = replacement.status().await;
    assert!(resumed.state == State::Succeeded && resumed.repository.is_some());
    let github = resumed.github.unwrap();
    assert_eq!((github.page, github.counts.issues), (2, 97));
}
