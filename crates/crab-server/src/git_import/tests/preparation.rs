use super::*;
use bytes::Bytes;
use crab_lfs::{LfsLockManager, LockAuthority, lock::preparation as locks};
use futures_util::TryStreamExt;
use object_store::path::Path;

async fn harness() -> Harness {
    Harness::new_with_store_and_prefix(
        false,
        false,
        crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new())),
        "import-lock-preparation",
    )
    .await
}

async fn reserve(
    catalog: &crate::catalog::CatalogStore,
    h: &Harness,
    name: &str,
) -> crate::catalog::CatalogRecord {
    catalog
        .reserve_git_import(
            BrowserNamespace::Unmanaged("team".into()),
            GitImportReservation {
                id: Uuid::now_v7(),
                name: name.into(),
                description: String::new(),
                visibility: Visibility::Private,
                forked_from: None,
                mirror: None,
            },
            AccountActor::local(),
            h.server.repositories.values()[0].config.members.clone(),
        )
        .await
        .unwrap()
}

fn managers(
    catalog: &crate::catalog::CatalogStore,
    record: &crate::catalog::CatalogRecord,
) -> [LfsLockManager; 2] {
    let root = catalog.root();
    let prefix = root.repository_prefix(&record.prefix).unwrap();
    [
        LfsLockManager::lfs(root.store.clone(), &prefix),
        LfsLockManager::native(root.store.clone(), &prefix),
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn opening_quarantine_prepares_empty_locks_before_git_and_resumes_only_its_first_pass() {
    let h = harness().await;
    let catalog = h.server.catalog().unwrap();
    let snapshot = jobs::Snapshot::new("main".into(), &BTreeMap::new());
    for interrupted in [false, true] {
        let record = reserve(
            &catalog,
            &h,
            if interrupted { "interrupted" } else { "fresh" },
        )
        .await;
        catalog.initialize_git(&record, "main", true).await.unwrap();
        let stores = managers(&catalog, &record);
        if interrupted {
            let first = stores[0]
                .certify_preparation(locks::Certify {
                    source: stores[0].preparation_source().unwrap(),
                    expected_revision: 0,
                    action: locks::CertificationAction::Advance,
                    operator: locks::Operator {
                        authority: LockAuthority::Local,
                        reason: "Initialize an empty unpublished repository namespace".into(),
                    },
                    writers_drained: true,
                })
                .await
                .unwrap();
            assert!(matches!(
                first.phase,
                locks::Phase::Verifying {
                    records: 0,
                    captured_records: 0,
                    ..
                }
            ));
        }
        let repository = open_destination(&catalog, &record, &snapshot)
            .await
            .unwrap();
        assert!(repository.open_ref_view().await.unwrap().refs().is_empty());
        let mut receipts = Vec::new();
        for manager in &stores {
            let certificate = manager.preparation_status().await.unwrap().unwrap();
            assert_eq!(certificate.revision, 2);
            assert!(matches!(
                certificate.phase,
                locks::Phase::Complete { records: 0, .. }
            ));
            assert!(manager.list().await.unwrap().is_empty());
            receipts.push(certificate);
        }
        let prefix = catalog.root().repository_prefix(&record.prefix).unwrap();
        let inventory = Path::from(format!("{prefix}/.crab/lock-authority-v2"));
        let keys = catalog
            .root()
            .store
            .inner()
            .list(Some(&inventory))
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        let mut originals = Vec::new();
        for key in keys {
            let bytes = catalog
                .root()
                .store
                .get_with_etag_bounded(&key.location, 64 * 1024)
                .await
                .unwrap();
            originals.push((key.location, bytes));
        }
        open_destination(&catalog, &record, &snapshot)
            .await
            .unwrap();
        for (key, original) in originals {
            assert_eq!(
                catalog
                    .root()
                    .store
                    .get_with_etag_bounded(&key, 64 * 1024)
                    .await
                    .unwrap(),
                original
            );
        }
        for (manager, original) in stores.iter().zip(receipts) {
            assert_eq!(
                manager.preparation_status().await.unwrap().unwrap(),
                original
            );
        }
        let (document, _) = catalog.load().await.unwrap();
        assert_eq!(
            document
                .repositories
                .iter()
                .find(|saved| saved.id == record.id)
                .unwrap()
                .application,
            crate::catalog::RepositoryApplicationState::GitImportPending
        );
    }
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn quarantine_open_refuses_retained_locks_without_rewriting_them_or_preparing_the_namespace()
{
    let h = harness().await;
    let catalog = h.server.catalog().unwrap();
    let snapshot = jobs::Snapshot::new("main".into(), &BTreeMap::new());
    for namespace in ["lfs/locks", "locks/files"] {
        let record = reserve(
            &catalog,
            &h,
            if namespace == "lfs/locks" {
                "legacy-lfs"
            } else {
                "legacy-native"
            },
        )
        .await;
        // The capsule already owns the prefix before the retained lock appears.
        catalog.initialize_git(&record, "main", true).await.unwrap();
        let prefix = catalog.root().repository_prefix(&record.prefix).unwrap();
        let file = "assets/model.bin";
        let key = Path::from(format!(
            "{prefix}/{namespace}/{}",
            blake3::hash(file.as_bytes()).to_hex()
        ));
        let original = Bytes::from(serde_json::to_vec(&json!({"path":file,"owner":"retained-uploader","locked_at":1,"id":Uuid::now_v7().to_string(),"expires_at":null,"released_at":null})).unwrap());
        catalog
            .root()
            .store
            .create_strict(&key, original.clone())
            .await
            .unwrap();
        let before = catalog
            .root()
            .store
            .get_with_etag_bounded(&key, 64 * 1024)
            .await
            .unwrap();
        assert!(matches!(
            open_destination(&catalog, &record, &snapshot).await,
            Err(ImportError::Setup(crate::Error::Config(
                "Retained lock records require explicit preparation before repository publication"
            )))
        ));
        assert_eq!(
            catalog
                .root()
                .store
                .get_with_etag_bounded(&key, 64 * 1024)
                .await
                .unwrap(),
            before
        );
        let stores = managers(&catalog, &record);
        let manager = &stores[usize::from(namespace != "lfs/locks")];
        assert!(manager.preparation_status().await.unwrap().is_none());
        assert_eq!(
            manager.inspect_preparation(None).await.unwrap().entries[0].state,
            locks::EntryState::RetirementRequired
        );
    }
    h.close().await;
}
