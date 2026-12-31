use super::*;
use tokio_util::sync::CancellationToken;

async fn legacy_placement(
    catalog: &CatalogStore,
    prefix: &str,
) -> crab_storage::StoreLayout<crab_storage::Store> {
    let layout = catalog
        .root
        .repository_layout(catalog.root.repository_prefix(prefix).unwrap());
    let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../crates/crab-metadata/tests/fixtures/capsule-v1/repository");
    let mut pending = vec![directory.clone()];
    while let Some(path) = pending.pop() {
        for entry in std::fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                pending.push(entry.path());
                continue;
            }
            let path = entry.path();
            let relative = path.strip_prefix(&directory).unwrap().to_str().unwrap();
            layout
                .store()
                .put_overwrite(
                    &layout.repo_path(relative),
                    std::fs::read(path).unwrap().into(),
                )
                .await
                .unwrap();
        }
    }
    layout
}

#[tokio::test(flavor = "multi_thread")]
async fn offline_format_upgrade_preserves_adopted_identity_and_other_placements() {
    let catalog = catalog();
    let layout = legacy_placement(&catalog, "imports/source").await;
    let unrelated = legacy_placement(&catalog, "imports/other").await;
    let before = crab_metadata::capsule_protocol::load_root(&layout)
        .await
        .unwrap();
    let other = crab_metadata::capsule_protocol::load_root(&unrelated)
        .await
        .unwrap();
    let record = catalog
        .adopt_repository(
            "team".into(),
            "project".into(),
            "imports/source".into(),
            String::new(),
            vec![],
        )
        .await
        .unwrap();
    catalog.mark_cell_ready(record.id).await.unwrap();
    assert_ne!(
        before.record().root().repository_id(),
        blake3::hash(record.id.as_bytes()).to_hex().as_str()
    );
    let snapshot = catalog.load().await.unwrap();
    let upgraded = catalog
        .upgrade_repository_format("team", "project", &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(upgraded.record().root().format(), 2);
    assert_eq!(
        upgraded.record().root().repository_id(),
        before.record().root().repository_id()
    );
    assert_ne!(
        upgraded.record().root().ref_epoch(),
        before.record().root().ref_epoch()
    );
    let retry = catalog
        .upgrade_repository_format("team", "project", &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(retry.record().digest(), upgraded.record().digest());
    assert_eq!(catalog.load().await.unwrap(), snapshot);
    assert_eq!(
        crab_metadata::capsule_protocol::load_root(&unrelated)
            .await
            .unwrap()
            .record()
            .digest(),
        other.record().digest()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn offline_format_upgrade_rejects_missing_addresses_and_cancelled_targets_without_writes() {
    let catalog = catalog();
    let layout = legacy_placement(&catalog, "imports/source").await;
    let before = crab_metadata::capsule_protocol::load_root(&layout)
        .await
        .unwrap();
    let record = catalog
        .adopt_repository(
            "team".into(),
            "project".into(),
            "imports/source".into(),
            String::new(),
            vec![],
        )
        .await
        .unwrap();
    assert!(matches!(
        catalog
            .upgrade_repository_format("team", "absent", &CancellationToken::new())
            .await,
        Err(CatalogError::NotFound)
    ));
    assert_eq!(
        record.application,
        RepositoryApplicationState::EmptyCellPending
    );
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(matches!(
        catalog
            .upgrade_repository_format("team", "project", &cancel)
            .await,
        Err(CatalogError::FormatUpgrade(source)) if matches!(source.as_ref(), crab_remote::checkpoint::CheckpointError::Cancelled)
    ));
    assert_eq!(
        crab_metadata::capsule_protocol::load_root(&layout)
            .await
            .unwrap()
            .record()
            .digest(),
        before.record().digest()
    );
}

async fn pending_import(catalog: &CatalogStore) -> CatalogRecord {
    catalog
        .reserve_git_import(
            BrowserNamespace::Personal("team".into()),
            GitImportReservation {
                id: Uuid::now_v7(),
                name: "pending".into(),
                description: String::new(),
                visibility: visibility::Visibility::Private,
                forked_from: None,
                mirror: None,
            },
            actor(),
            vec![],
        )
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn offline_format_upgrade_preserves_pending_import_state_and_reserved_identity() {
    let catalog = catalog();
    let record = pending_import(&catalog).await;
    let layout = catalog
        .root
        .repository_layout(catalog.root.repository_prefix(&record.prefix).unwrap());
    let identity = blake3::hash(record.id.as_bytes()).to_hex().to_string();
    let root =
        crab_metadata::capsule_protocol::RepositoryRoot::initial(&identity, "refs/heads/main")
            .unwrap();
    let mut value = serde_json::to_value(root).unwrap();
    value["version"] = serde_json::json!(1);
    let legacy =
        crab_metadata::capsule_protocol::RootRecord::encode(serde_json::from_value(value).unwrap())
            .unwrap();
    layout
        .store()
        .put_overwrite(&layout.capsule_root_path(), legacy.bytes().clone())
        .await
        .unwrap();
    let before = catalog.load().await.unwrap();
    let upgraded = catalog
        .upgrade_repository_format("team", "pending", &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(upgraded.record().root().format(), 2);
    assert_eq!(upgraded.record().root().repository_id(), identity);
    assert_eq!(catalog.load().await.unwrap(), before);
    assert_eq!(
        before.0.repositories[0].application,
        RepositoryApplicationState::GitImportPending
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn offline_format_upgrade_does_not_create_a_missing_reserved_root() {
    let catalog = catalog();
    let record = pending_import(&catalog).await;
    let layout = catalog
        .root
        .repository_layout(catalog.root.repository_prefix(&record.prefix).unwrap());
    let before = catalog.load().await.unwrap();
    assert!(matches!(
        catalog
            .upgrade_repository_format("team", "pending", &CancellationToken::new())
            .await,
        Err(CatalogError::UpgradeRootMissing(
            StorageError::NotFound { .. }
        ))
    ));
    assert!(matches!(
        layout.store().head(&layout.capsule_root_path()).await,
        Err(StorageError::NotFound { .. })
    ));
    assert_eq!(catalog.load().await.unwrap(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn offline_format_upgrade_rejects_a_foreign_pending_import_root() {
    let catalog = catalog();
    let record = pending_import(&catalog).await;
    let layout = legacy_placement(&catalog, &record.prefix).await;
    let before = crab_metadata::capsule_protocol::load_root(&layout)
        .await
        .unwrap();
    assert!(matches!(
        catalog
            .upgrade_repository_format("team", "pending", &CancellationToken::new())
            .await,
        Err(CatalogError::Invalid(
            "reserved Git prefix contains another repository"
        ))
    ));
    assert_eq!(
        crab_metadata::capsule_protocol::load_root(&layout)
            .await
            .unwrap()
            .record()
            .digest(),
        before.record().digest()
    );
}
