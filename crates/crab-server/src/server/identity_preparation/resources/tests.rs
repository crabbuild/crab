use super::*;
use crate::{
    catalog::{CatalogRecord, CatalogStore},
    server::identity_preparation::Preparation,
    tests::http::{Harness, management::request},
};
use axum::http::StatusCode;
use object_store::path::Path;
use serde_json::{Value, json};

const ENDPOINT: &str = "/internal/identities/resources/certificate";

async fn pending(h: &Harness, name: &str) -> CatalogRecord {
    h.server
        .catalog()
        .unwrap()
        .create_repository(
            "team".into(),
            name.into(),
            format!("fresh-{name}"),
            "main".into(),
            String::new(),
            h.server.repositories.values()[0].config.members.clone(),
        )
        .await
        .unwrap()
}
fn managers(catalog: &CatalogStore, record: &CatalogRecord) -> [LfsLockManager; 2] {
    let root = catalog.root();
    let prefix = root.repository_prefix(&record.prefix).unwrap();
    [
        LfsLockManager::lfs(root.store.clone(), &prefix),
        LfsLockManager::native(root.store.clone(), &prefix),
    ]
}
fn fresh_operator() -> locks::Operator {
    locks::Operator {
        authority: crab_lfs::LockAuthority::Local,
        reason: "Initialize an empty unpublished repository namespace".into(),
    }
}
async fn get_certificate(h: &Harness) -> Value {
    let (status, body) = request(&h.server, "GET", ENDPOINT, json!(null)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}
fn intent(h: &Harness, actor: Uuid, revision: u64, reason: &str, action: &str) -> Value {
    json!({"expected_source":source(&h.server).unwrap(),"expected_revision":revision,"actor":actor,"reason":reason,"writers_drained":true,"action":action})
}
async fn certify(h: &Harness, input: Value) -> Value {
    let (status, body) = request(&h.server, "PUT", ENDPOINT, input).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}
async fn close_lock_preparation(h: &Harness, repository: Uuid, actor: Uuid) {
    let catalog = h.server.catalog().unwrap();
    let (document, _) = catalog.load().await.unwrap();
    let record = document
        .repositories
        .iter()
        .find(|record| record.id == repository)
        .unwrap();
    let manager = managers(&catalog, record).into_iter().next().unwrap();
    let current = manager.preparation_status().await.unwrap().unwrap();
    manager
        .certify_preparation(locks::Certify {
            source: manager.preparation_source().unwrap(),
            expected_revision: current.revision,
            action: locks::CertificationAction::Restart,
            operator: locks::Operator {
                authority: crab_lfs::LockAuthority::Account { account: actor },
                reason: "Reinspect one dependency before resumed certification".into(),
            },
            writers_drained: true,
        })
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn prior_resource_completion_stays_immutable_and_requires_new_domain_qualification() {
    let h = Harness::new(false).await;
    let actor = h.account_id("alice-id").await;
    let catalog = h.server.catalog().unwrap();
    let root = catalog.root();
    let mut prior = get_certificate(&h).await;
    prior["format"] = json!(1);
    prior.as_object_mut().unwrap().remove("audit");
    let bytes = Bytes::from(serde_json::to_vec(&prior).unwrap());
    let old = root.path(".crab/http-server/v1/resource-identity-inventory.json");
    root.store.create_strict(&old, bytes.clone()).await.unwrap();
    let original = root
        .store
        .get_with_etag_bounded(&old, 16 * 1024)
        .await
        .unwrap();
    root.store.delete(&root.path(KEY)).await.unwrap();
    assert!(status(&h.server).await.unwrap().is_none());
    assert!(!admitted(&h.server).await.unwrap());
    h.server.preparation.refresh(&h.server).await;
    assert!(!h.server.preparation.ready());
    let mut certificate = json!(null);
    for _ in 0..4 {
        if certificate["phase"]["state"] == "complete" {
            break;
        }
        let revision = certificate["revision"].as_u64().unwrap_or(0);
        certificate = certify(
            &h,
            intent(
                &h,
                actor,
                revision,
                "Qualify every current identity domain",
                "advance",
            ),
        )
        .await;
    }
    assert_eq!(certificate["format"], FORMAT);
    assert_eq!(certificate["phase"]["state"], "complete");
    assert!(certificate["audit"].is_string());
    assert!(admitted(&h.server).await.unwrap());
    assert_eq!(
        root.store
            .get_with_etag_bounded(&old, 16 * 1024)
            .await
            .unwrap(),
        original
    );
    assert_eq!(original.0, bytes);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unpublished_empty_namespaces_are_certified_by_two_real_passes_and_resume_after_the_first()
{
    let h = Harness::new(false).await;
    let catalog = h.server.catalog().unwrap();
    for interrupted in [false, true] {
        let record = pending(&h, if interrupted { "interrupted" } else { "new" }).await;
        let stores = managers(&catalog, &record);
        assert!(stores[0].preparation_status().await.unwrap().is_none());
        assert!(stores[1].preparation_status().await.unwrap().is_none());
        if interrupted {
            let first = stores[0]
                .certify_preparation(locks::Certify {
                    source: stores[0].preparation_source().unwrap(),
                    expected_revision: 0,
                    action: locks::CertificationAction::Advance,
                    operator: fresh_operator(),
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
            assert_eq!(first.revision, 1);
        }
        initialize_repository(
            &catalog,
            record.id,
            RepositoryApplicationState::EmptyCellPending,
        )
        .await
        .unwrap();
        for manager in stores {
            let certificate = manager.preparation_status().await.unwrap().unwrap();
            assert_eq!(certificate.revision, 2);
            assert_eq!(certificate.source, manager.preparation_source().unwrap());
            assert!(matches!(
                certificate.phase,
                locks::Phase::Complete { records: 0, .. }
            ));
            assert!(manager.list().await.unwrap().is_empty());
        }
        let (document, _) = catalog.load().await.unwrap();
        assert_eq!(
            document
                .repositories
                .iter()
                .find(|stored| stored.id == record.id)
                .unwrap()
                .application,
            RepositoryApplicationState::EmptyCellPending
        );
    }
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unpublished_namespaces_with_retained_locks_refuse_automatic_preparation_and_keep_exact_originals()
 {
    let h = Harness::new(false).await;
    let catalog = h.server.catalog().unwrap();
    for namespace in ["lfs/locks", "locks/files"] {
        let record = pending(
            &h,
            if namespace == "lfs/locks" {
                "legacy-lfs"
            } else {
                "legacy-native"
            },
        )
        .await;
        let prefix = catalog.root().repository_prefix(&record.prefix).unwrap();
        let file = "assets/model.bin";
        let key = Path::from(format!(
            "{prefix}/{namespace}/{}",
            blake3::hash(file.as_bytes()).to_hex()
        ));
        let original = Bytes::from(serde_json::to_vec(&json!({"path":file,"owner":"original-operator@example.test","locked_at":1,"id":Uuid::now_v7().to_string(),"expires_at":null,"released_at":null})).unwrap());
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
        assert!(
            initialize_repository(
                &catalog,
                record.id,
                RepositoryApplicationState::EmptyCellPending
            )
            .await
            .is_err()
        );
        assert_eq!(
            catalog
                .root()
                .store
                .get_with_etag_bounded(&key, 64 * 1024)
                .await
                .unwrap(),
            before
        );
        let manager = if namespace == "lfs/locks" {
            LfsLockManager::lfs(catalog.root().store.clone(), &prefix)
        } else {
            LfsLockManager::native(catalog.root().store.clone(), &prefix)
        };
        assert!(manager.preparation_status().await.unwrap().is_none());
        let frame = manager.inspect_preparation(None).await.unwrap();
        assert_eq!(frame.entries.len(), 1);
        assert_eq!(
            frame.entries[0].state,
            locks::EntryState::RetirementRequired
        );
    }
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn private_inventory_pages_require_two_passes_and_uncertain_reply_reuses_the_persisted_checkpoint()
 {
    let h = Harness::new(false).await;
    for number in 0..9 {
        h.add_repository(&format!("inventory-{number}")).await;
    }
    let actor = h.account_id("alice-id").await;
    let (status, page) = request(
        &h.server,
        "POST",
        "/internal/identities/resources",
        json!({"after":null}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(
        (
            page["scanned"].as_u64(),
            page["entries"].as_array().unwrap().len()
        ),
        (Some(10), 8)
    );
    assert!(page["next"].is_string());
    let before = get_certificate(&h).await;
    let mut certificate = certify(
        &h,
        intent(
            &h,
            actor,
            before["revision"].as_u64().unwrap(),
            "Requalify every initialized resource",
            "restart",
        ),
    )
    .await;
    assert!(!admitted(&h.server).await.unwrap());
    let first = intent(
        &h,
        actor,
        certificate["revision"].as_u64().unwrap(),
        "Requalify every initialized resource",
        "advance",
    );
    certificate = certify(&h, first.clone()).await;
    assert_eq!(certificate["phase"]["pass"]["count"], 8);
    assert_eq!(certify(&h, first).await, certificate);
    assert_eq!(get_certificate(&h).await, certificate);
    let mut phases = vec![certificate["phase"]["state"].clone()];
    while certificate["phase"]["state"] != "complete" {
        certificate = certify(
            &h,
            intent(
                &h,
                actor,
                certificate["revision"].as_u64().unwrap(),
                "Requalify every initialized resource",
                "advance",
            ),
        )
        .await;
        phases.push(certificate["phase"]["state"].clone());
    }
    assert_eq!(
        phases,
        json!(["capturing", "verifying", "verifying", "complete"])
            .as_array()
            .unwrap()
            .clone()
    );
    assert_eq!(certificate["phase"]["summary"]["count"], 10);
    assert!(admitted(&h.server).await.unwrap());
    let restored = Preparation::new(true, true, true, false);
    restored.refresh(&h.server).await;
    assert!(restored.ready());
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_changes_registered_operator_and_persists_the_closed_checkpoint_before_dependency_failure()
 {
    let h = Harness::new(false).await;
    h.add_repository("retained-resource").await;
    let actor = h.account_id("alice-id").await;
    let replacement = h.account_id("bob-id").await;
    let initial = get_certificate(&h).await;
    let root = h.server.catalog().unwrap().root().clone();
    let (original, _) = root
        .store
        .get_with_etag_bounded(&root.path(KEY), 16 * 1024)
        .await
        .unwrap();
    let unknown = intent(
        &h,
        Uuid::now_v7(),
        initial["revision"].as_u64().unwrap(),
        "Transfer reviewed preparation responsibility",
        "restart",
    );
    assert_eq!(
        request(&h.server, "PUT", ENDPOINT, unknown).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(get_certificate(&h).await, initial);
    let repository = h.server.repositories.values()[0].id;
    close_lock_preparation(&h, repository, actor).await;
    let restart = intent(
        &h,
        replacement,
        initial["revision"].as_u64().unwrap(),
        "Transfer reviewed preparation responsibility",
        "restart",
    );
    let closed = certify(&h, restart.clone()).await;
    assert_eq!(closed["actor"], json!(replacement));
    assert_eq!(closed["phase"]["state"], "capturing");
    assert_eq!(certify(&h, restart).await, closed);
    let history = root.path(&format!(
        ".crab/http-server/v2/resource-identity-history/{}.json",
        blake3::hash(&original).to_hex()
    ));
    assert_eq!(
        root.store
            .get_with_etag_bounded(&history, 16 * 1024)
            .await
            .unwrap()
            .0,
        original
    );
    let wrong_operator = intent(
        &h,
        actor,
        closed["revision"].as_u64().unwrap(),
        "Transfer reviewed preparation responsibility",
        "advance",
    );
    assert_eq!(
        request(&h.server, "PUT", ENDPOINT, wrong_operator).await.0,
        StatusCode::CONFLICT
    );
    let failing = intent(
        &h,
        replacement,
        closed["revision"].as_u64().unwrap(),
        "Transfer reviewed preparation responsibility",
        "advance",
    );
    assert_eq!(
        request(&h.server, "PUT", ENDPOINT, failing).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(get_certificate(&h).await, closed);
    assert!(!admitted(&h.server).await.unwrap());
    let restored = Preparation::new(true, true, true, true);
    restored.refresh(&h.server).await;
    assert!(!restored.ready());
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn complete_aggregate_refuses_domain_mutation_before_any_lock_certificate_write() {
    let h = Harness::new(false).await;
    h.add_repository("protected-domain").await;
    let actor = h.account_id("alice-id").await;
    let repository = h.server.repositories.values()[0].id;
    let path = format!("/internal/identities/repositories/{repository}/locks/lfs");
    let (status, before) = request(&h.server, "GET", &path, json!(null)).await;
    assert_eq!(status, StatusCode::OK, "{before}");
    let aggregate = get_certificate(&h).await;
    let input = json!({"source":before["source"],"expected_revision":before["revision"],"action":"restart","operator":{"authority":{"kind":"account","account":actor},"reason":"Attempt a domain change before restart"},"writers_drained":true});
    let (status, _) = request(&h.server, "POST", &format!("{path}/certificate"), input).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        request(&h.server, "GET", &path, json!(null)).await.1,
        before
    );
    assert_eq!(get_certificate(&h).await, aggregate);
    assert!(admitted(&h.server).await.unwrap());
    h.close().await;
}
