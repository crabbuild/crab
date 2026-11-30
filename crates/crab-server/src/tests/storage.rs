use crab_lfs::{
    LfsLockManager, LockAuthority,
    lock::preparation::{CertificationAction, Certify, Operator},
};
use crab_storage::Store;
use std::sync::Arc;

pub(crate) fn bind_origin(store: Store) -> Store {
    if store.target_identity().is_some() {
        return store;
    }
    // These in-process stores have no cloud transport. Clones must retain the
    // same fixture origin, including when a harness reopens retained data.
    let origin = Arc::as_ptr(store.inner()) as *const () as usize;
    let identity = blake3::derive_key(
        "crab in-process fixture storage origin v1",
        &origin.to_ne_bytes(),
    );
    store.with_target_identity(identity)
}

pub(crate) async fn prepare_empty_locks(store: &Store, prefix: &str) {
    for manager in [
        LfsLockManager::lfs(store.clone(), prefix),
        LfsLockManager::native(store.clone(), prefix),
    ] {
        // Retained or malformed certificates belong to the negative case's
        // real admission boundary, not to this empty-fixture initializer.
        if !matches!(manager.preparation_status().await, Ok(None)) {
            continue;
        }
        let Ok(frame) = manager.inspect_preparation(None).await else {
            continue;
        };
        // Reopened retained fixtures require their explicit migration. This
        // initializer only performs the real maintenance steps on empty data.
        if !frame.entries.is_empty() {
            continue;
        }
        for expected_revision in [0, 1] {
            manager
                .certify_preparation(Certify {
                    source: frame.source,
                    expected_revision,
                    action: CertificationAction::Advance,
                    operator: Operator {
                        authority: LockAuthority::Local,
                        reason: "Initialize empty fixture lock namespaces".into(),
                    },
                    writers_drained: true,
                })
                .await
                .unwrap();
        }
    }
}

pub(crate) async fn prepare_empty_publications(
    store: &Store,
    layout: &crab_storage::StoreLayout<Store>,
    repository: uuid::Uuid,
) {
    use crate::repository::publication_previews::preparation as previews;
    let cancel = tokio_util::sync::CancellationToken::new();
    if !matches!(previews::status(store, layout, repository).await, Ok(None)) {
        return;
    }
    let Ok(frame) = previews::inspect(store, layout, repository, None, &cancel).await else {
        return;
    };
    if !frame.entries.is_empty() || frame.next.is_some() {
        return;
    }
    previews::initialize_unpublished(store, layout, repository, &cancel)
        .await
        .unwrap();
}

pub(crate) async fn prepare_resources(server: &Arc<crate::server::Server>, actor: uuid::Uuid) {
    use crate::{
        cells::{
            Address,
            directory::{AccountsExist, notifications::email},
            repository::{
                actors::preparation as actors, collaboration::watches::preparation as watches,
            },
        },
        tests::http::management::request,
    };
    use axum::http::StatusCode;
    use serde_json::json;

    let cells = server.cells().unwrap();
    assert_eq!(
        cells
            .query::<AccountsExist>(Address::Directory, None, vec![actor])
            .await
            .unwrap()
            .output,
        [true]
    );
    let consent = cells
        .query::<email::preparation::GetState>(Address::Directory, None, ())
        .await
        .unwrap()
        .output;
    assert!(
        consent.fresh && consent.complete && consent.source.is_none(),
        "Retained email consent requires explicit preparation"
    );
    let catalog = server.catalog().unwrap();
    if catalog.audit_preparation_status().await.unwrap().is_none() {
        catalog
            .initialize_canonical_audit_preparation(&server.cancellation)
            .await
            .unwrap();
    }
    assert!(
        catalog.audits_prepared().await.unwrap(),
        "Fixture audit sources require actual canonical or explicit retained qualification"
    );
    let (document, _) = catalog.load().await.unwrap();
    assert!(
        document.deleted_repositories.is_empty(),
        "Retained deleted resources require explicit preparation"
    );
    for record in document.repositories {
        let status = cells
            .query::<actors::GetStatus>(Address::Repository(record.id), None, ())
            .await
            .unwrap()
            .output;
        assert!(
            matches!(
                status,
                actors::PreparationStatus::Ready {
                    source: None,
                    copied: 0
                }
            ),
            "Retained actor state requires explicit preparation"
        );
        let status = cells
            .query::<watches::GetState>(Address::Repository(record.id), None, ())
            .await
            .unwrap()
            .output;
        assert!(
            status.fresh && status.complete && status.source.is_none(),
            "Retained watch state requires explicit preparation"
        );
        let prefix = catalog.root().repository_prefix(&record.prefix).unwrap();
        let layout = catalog.root().repository_layout(prefix.clone());
        let publication = crate::repository::publication_previews::preparation::status(
            &catalog.root().store,
            &layout,
            record.id,
        )
        .await
        .unwrap()
        .unwrap();
        assert!(
            matches!(
                publication.phase,
                crate::repository::publication_previews::preparation::Phase::Complete {
                    records: 0,
                    ..
                }
            ),
            "Fresh fixture publication namespaces require actual empty certification"
        );
        for locks in [
            LfsLockManager::lfs(catalog.root().store.clone(), &prefix),
            LfsLockManager::native(catalog.root().store.clone(), &prefix),
        ] {
            let frame = locks.inspect_preparation(None).await.unwrap();
            assert!(
                frame.entries.is_empty() && frame.next.is_none(),
                "Fresh fixture qualification must not adopt retained lock records"
            );
            let certificate = locks.preparation_status().await.unwrap().unwrap();
            assert!(
                matches!(
                    certificate.phase,
                    crab_lfs::lock::preparation::Phase::Complete { records: 0, .. }
                ),
                "Empty lock namespaces require their real complete inventory first"
            );
        }
    }
    let endpoint = "/internal/identities/resources/certificate";
    let source = crate::server::identity_preparation::resources::source(server).unwrap();
    let (status, mut certificate) = request(server, "GET", endpoint, json!(null)).await;
    assert_eq!(status, StatusCode::OK, "{certificate}");
    if !certificate.is_null() {
        assert_eq!(certificate["source"], source);
        if certificate["phase"]["state"] == "complete" {
            return;
        }
        assert_eq!(certificate["actor"], json!(actor));
        assert_eq!(
            certificate["reason"],
            "Qualify freshly initialized fixture resources"
        );
    }
    // Every fixture uses the actual bounded copy/verification protocol. No
    // account, roster, owner companion or ready marker is synthesized here.
    for _ in 0..2502 {
        let revision = certificate["revision"].as_u64().unwrap_or(0);
        let (status,next) = request(server,"PUT",endpoint,json!({"expected_source":source,"expected_revision":revision,"actor":actor,"reason":"Qualify freshly initialized fixture resources","writers_drained":true,"action":"advance"})).await;
        assert_eq!(status, StatusCode::OK, "{next}");
        certificate = next;
        if certificate["phase"]["state"] == "complete" {
            return;
        }
    }
    panic!("Fresh resource inventory did not finish its bounded two passes");
}
