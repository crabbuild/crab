use super::*;
use crate::{
    cells::repository::deploy_tokens::AuditStatus,
    tests::http::{Harness, organizations},
};
use reqwest::Method;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

#[tokio::test(flavor = "multi_thread")]
async fn only_one_background_sweep_can_reuse_a_recent_catalog_refresh() {
    use crab_storage::{Store, test_support::CountingObjectStore};
    let reads = Arc::new(CountingObjectStore::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    let h = Harness::new_with_store(false, false, Store::new(reads.clone())).await;
    let catalog = h.server.catalog().unwrap();
    let path = catalog.fixture_path().to_string();
    let (document, _) = catalog.load_snapshot().await.unwrap();
    let interval = super::super::background::CATALOG_INTERVAL;
    let (publish, mut updates) = watch::channel(None);
    for (manual, age, expected) in [
        (false, Some(std::time::Duration::ZERO), 0),
        (false, None, 1),
        (false, Some(interval), 1),
        (true, Some(std::time::Duration::ZERO), 1),
    ] {
        if let Some(age) = age {
            publish.send_replace(Some((Instant::now() - age, document.clone())));
        }
        let trigger = if manual {
            Trigger::Manual
        } else {
            Trigger::Background(&mut updates)
        };
        reads.reset();
        let progress = reconcile(&h.server, trigger).await.unwrap();
        assert!(progress.sweep_complete);
        assert_eq!(progress.failed, 0);
        assert_eq!(
            reads
                .requests()
                .iter()
                .filter(|r| r.location == path)
                .count(),
            expected
        );
    }
    // A refresh completing during the sweep must replace the expired
    // snapshot without a second catalog read or a lock on the audit cursor.
    publish.send_replace(Some((Instant::now() - interval, document.clone())));
    reads.reset();
    {
        let mut sweep = std::pin::pin!(reconcile(&h.server, Trigger::Background(&mut updates)));
        assert!(futures_util::poll!(sweep.as_mut()).is_pending());
        publish.send_replace(Some((Instant::now(), document)));
        assert!(sweep.await.unwrap().sweep_complete);
    }
    assert!(!reads.requests().iter().any(|read| read.location == path));
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn deleted_repository_delivery_survives_disabled_auth_and_no_auth_worker_stays_alive() {
    let h = Harness::new(false).await;
    let (organization, _, _) = organizations::bootstrap(&h).await;
    let cookie = h.login().await;
    let created: Value = h
        .write(
            Method::POST,
            &format!("/api/organizations/{organization}/repositories/creation"),
            &cookie,
            json!({"request_id":Uuid::new_v4(),"name":"audit-target","description":""}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let repository: Uuid = created["id"].as_str().unwrap().parse().unwrap();
    let owner = created["owner"].as_str().unwrap();
    // Harness::write pins the default repository; this request targets the new UUID.
    let session = h.json("/api/session", &cookie).await;
    h.http
        .post(format!(
            "{}/api/repos/{owner}/audit-target/settings/deploy-tokens",
            h.origin
        ))
        .header("cookie", &cookie)
        .header("origin", &h.origin)
        .header("x-csrf-token", session["csrf"].as_str().unwrap())
        .header("x-crab-repository-id", repository.to_string())
        .json(&json!({"expected_version":0,"edit":{"kind":"create","name":"Checkout","days":7}}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    h.write(Method::DELETE, &format!("/api/repositories/{repository}/deletion"), &cookie,
        json!({"request_id":Uuid::new_v4(),"version":0,"confirmation":format!("{owner}/audit-target")})).await.error_for_status().unwrap();
    let catalog = h.server.catalog().unwrap();
    assert!(
        catalog
            .load_snapshot()
            .await
            .unwrap()
            .0
            .deleted_repository(repository)
            .is_some()
    );
    let cells = h.server.cells().unwrap();
    let before = cells
        .query::<deploy_tokens::GetAuditStatus>(repository, None, ())
        .await
        .unwrap()
        .output;
    assert_eq!(before, AuditStatus::Ready { pending: 1 });
    app::command_output(
        cells
            .command::<sink::Prepare>(Address::Directory, app::mutation_identity().unwrap(), ())
            .await,
    )
    .unwrap();
    let blocked: Value = h
        .write(
            Method::POST,
            &format!("/api/organizations/{organization}/repositories/creation"),
            &cookie,
            json!({"request_id":Uuid::new_v4(),"name":"blocked-audit","description":""}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let blocked: Uuid = blocked["id"].as_str().unwrap().parse().unwrap();
    // Inject malformed source bytes in an initialized, empty repository. Its
    // failed visit must advance rather than starve the deleted source behind it.
    app::command_output(
        cells
            .command::<crate::cells::repository::deploy_tokens::tests::Seed>(
                blocked,
                app::mutation_identity().unwrap(),
                json!({"format":999}),
            )
            .await,
    )
    .unwrap();
    let (snapshot, _) = catalog.load_snapshot().await.unwrap();
    let visits = snapshot
        .repositories
        .iter()
        .filter(|record| record.application == RepositoryApplicationState::CellReady)
        .count()
        + snapshot.deleted_repositories.len();
    let mut service = Server::for_test(
        crate::repository::catalog::RepositoryIndex::new(0, BTreeMap::new()).into(),
        crate::transfer_admission::TransferAdmission::new(
            catalog.root().store.clone(),
            "audit/no-auth/admission".into(),
            4,
        ),
    );
    service.cells = Some(cells.clone());
    service.catalog = Some(catalog);
    assert!(service.auth.is_none());
    let service = Arc::new(service);
    let mut failed = 0;
    let mut acknowledged = 0;
    for visit in 1..=visits {
        let progress = reconcile(&service, Trigger::Manual).await.unwrap();
        assert_eq!(progress.attempted, 1);
        assert_eq!(progress.sweep_complete, visit == visits);
        failed += progress.failed;
        acknowledged += progress.acknowledged;
    }
    assert_eq!(failed, 1);
    assert_eq!(acknowledged, 1);
    assert_eq!(
        cells
            .query::<deploy_tokens::GetAuditStatus>(repository, None, ())
            .await
            .unwrap()
            .output,
        AuditStatus::Ready { pending: 0 }
    );
    let page = cells
        .query::<sink::Export>(
            Address::Directory,
            None,
            sink::PageInput {
                filter: Default::default(),
                continuation: None,
            },
        )
        .await
        .unwrap()
        .output;
    let event = page.entries.iter().find(|entry| matches!(entry.event.delta.change, sink::Change::DeployTokenIssued{repository_id,..} if repository_id==repository)).unwrap();
    assert!(event.event.target.is_none());
    assert!(matches!(
        event.event.delta.initiator,
        sink::Initiator::Browser { .. }
    ));
    let mut worker = std::pin::pin!(super::super::background::sweep_account_audit(
        service.clone(),
        watch::channel(None).1
    ));
    assert!(
        futures_util::poll!(worker.as_mut()).is_pending(),
        "no-auth delivery must not terminate the supervised worker"
    );
    service.cancellation.cancel();
    worker.await.unwrap();
    crate::tests::server::close(&service).await;
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn acknowledgement_for_another_queued_delta_cannot_clear_the_source() {
    let h = Harness::new(false).await;
    let cookie = h.login().await;
    let repository = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap()
        .id;
    let cells = h.server.cells().unwrap();
    let mut first = None;
    for version in 0..2 {
        h.write(
            Method::POST,
            "/api/repos/team/private/settings/deploy-tokens",
            &cookie,
            json!({"expected_version":version,"edit":{"kind":"create","name":"Checkout","days":7}}),
        )
        .await
        .error_for_status()
        .unwrap();
        if version == 0 {
            first = cells
                .query::<deploy_tokens::PendingAudit>(repository, None, ())
                .await
                .unwrap()
                .output;
        }
    }
    let first = first.unwrap();
    let append = sink::AppendInput {
        event: first.event.clone(),
        digest: first.digest,
    };
    let first_ack = app::command_output(
        cells
            .command::<sink::Append>(
                Address::Directory,
                app::mutation_identity().unwrap(),
                append,
            )
            .await,
    )
    .unwrap();
    // Another deliverer finishes the first event while this sender still owns
    // its capture. The second ACK is valid, but belongs to a different request.
    app::command_output(
        cells
            .command::<deploy_tokens::Acknowledge>(
                repository,
                app::mutation_identity().unwrap(),
                first_ack,
            )
            .await,
    )
    .unwrap();
    let second = cells
        .query::<deploy_tokens::PendingAudit>(repository, None, ())
        .await
        .unwrap()
        .output
        .unwrap();
    let second_ack = app::command_output(
        cells
            .command::<sink::Append>(
                Address::Directory,
                app::mutation_identity().unwrap(),
                sink::AppendInput {
                    event: second.event.clone(),
                    digest: second.digest,
                },
            )
            .await,
    )
    .unwrap();
    assert_ne!(first.event.delta.id, second.event.delta.id);
    let expected = (first.event.delta.id, first.digest);
    assert!(
        acknowledge(cells.as_ref(), repository, expected, second_ack.clone())
            .await
            .is_err()
    );
    let expected = (second.event.delta.id, second.digest);
    let mut wrong = second_ack.clone();
    wrong.digest[0] ^= 1;
    assert!(
        acknowledge(cells.as_ref(), repository, expected, wrong)
            .await
            .is_err()
    );
    let mut zero = second_ack.clone();
    zero.sequence = 0;
    assert!(
        acknowledge(cells.as_ref(), repository, expected, zero)
            .await
            .is_err()
    );
    let retained = cells
        .query::<deploy_tokens::PendingAudit>(repository, None, ())
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(retained.event, second.event);
    assert_eq!(retained.digest, second.digest);
    acknowledge(cells.as_ref(), repository, expected, second_ack)
        .await
        .unwrap();
    assert!(
        cells
            .query::<deploy_tokens::PendingAudit>(repository, None, ())
            .await
            .unwrap()
            .output
            .is_none()
    );
    h.close().await;
}
