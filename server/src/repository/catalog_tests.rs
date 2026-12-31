use super::*;
use crab_storage::Store;

#[tokio::test]
async fn background_scan_continues_after_catalog_replacement_and_wraps() {
    let catalog = CatalogStore::new(crate::storage_root::StorageRoot::memory(
        Store::new(Arc::new(object_store::memory::InMemory::new())),
        "catalog-scan",
    ));
    for name in ["a", "b", "c"] {
        let record = catalog
            .create_repository(
                "team".into(),
                name.into(),
                format!("team/{name}"),
                "main".into(),
                String::new(),
                Vec::new(),
            )
            .await
            .unwrap();
        catalog.mark_cell_ready(record.id).await.unwrap();
    }
    let (mut document, _) = catalog.load().await.unwrap();
    let repositories = RepositorySet::from(materialize(&catalog, document.clone()).await.unwrap());
    let mut cursor = None;
    let page = repositories.next_batch(&mut cursor, 2);
    assert_eq!(
        page.iter()
            .map(|repo| repo.config.name.as_str())
            .collect::<Vec<_>>(),
        ["a", "b"]
    );
    document.repositories.retain(|record| record.name != "b");
    document.version += 1;
    repositories.replace(materialize(&catalog, document).await.unwrap());
    let page = repositories.next_batch(&mut cursor, 2);
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].config.name, "c");
    assert!(cursor.is_none());
    let page = repositories.next_batch(&mut cursor, 2);
    assert_eq!(
        page.iter()
            .map(|repo| repo.config.name.as_str())
            .collect::<Vec<_>>(),
        ["a", "c"]
    );
    assert!(cursor.is_none());
}

#[tokio::test]
async fn catalog_refresh_reuses_unchanged_repositories() {
    let storage = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let catalog = CatalogStore::new(crate::storage_root::StorageRoot::memory(
        storage,
        "catalog-refresh",
    ));
    let mut records = Vec::new();
    for name in ["unchanged", "edited"] {
        let record = catalog
            .create_repository(
                "team".into(),
                name.into(),
                format!("team/{name}"),
                "main".into(),
                String::new(),
                Vec::new(),
            )
            .await
            .unwrap();
        catalog.mark_cell_ready(record.id).await.unwrap();
        records.push(record);
    }
    let (initial, _) = catalog.load().await.unwrap();
    let previous = materialize(&catalog, initial).await.unwrap();
    let unchanged = &previous.catalog[&records[0].id].repository;
    // The refreshed edit must still install if an unrelated Git placement
    // is temporarily unavailable. The reused runtime can report that error.
    unchanged
        .store
        .delete(&unchanged.layout.capsule_root_path())
        .await
        .unwrap();
    catalog
        .set_members(
            "team",
            "edited",
            vec![crate::RepositoryMember {
                subject: "maintainer".into(),
                name: "Maintainer".into(),
                access: crate::RepositoryAccess::Write,
            }],
            false,
        )
        .await
        .unwrap();
    let (document, _) = catalog.load().await.unwrap();
    let refreshed = materialize_with_previous(&catalog, document, &previous.catalog)
        .await
        .unwrap();
    assert!(Arc::ptr_eq(
        unchanged,
        &refreshed.catalog[&records[0].id].repository
    ));
    assert_eq!(
        refreshed.catalog[&records[1].id].repository.config.members[0].subject,
        "maintainer"
    );
}

#[tokio::test]
async fn delayed_catalog_materialization_preserves_newer_membership() {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let catalog = CatalogStore::new(crate::storage_root::StorageRoot::memory(
        store,
        "catalog-ordering",
    ));
    let member = crate::RepositoryMember {
        subject: "revoked-member".into(),
        name: "Member".into(),
        access: crate::RepositoryAccess::Write,
    };
    let record = catalog
        .create_repository(
            "team".into(),
            "project".into(),
            "team/project".into(),
            "main".into(),
            String::new(),
            vec![member],
        )
        .await
        .unwrap();
    catalog.mark_cell_ready(record.id).await.unwrap();
    // Import and periodic refresh both load a document before awaiting Git
    // metadata. An older import may finish after refresh installs revocation.
    let (delayed, _) = catalog.load().await.unwrap();
    catalog
        .set_members("team", "project", Vec::new(), false)
        .await
        .unwrap();
    let (current, _) = catalog.load().await.unwrap();
    let repositories = RepositorySet::from(materialize(&catalog, current).await.unwrap());
    repositories.replace(materialize(&catalog, delayed).await.unwrap());
    assert!(
        repositories
            .by_id(record.id)
            .unwrap()
            .config
            .members
            .is_empty()
    );
}
