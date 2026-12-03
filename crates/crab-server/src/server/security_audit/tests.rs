use super::*;
use crate::{
    cells::repository::deploy_tokens::AuditStatus,
    tests::http::{Harness, organizations},
};
use reqwest::Method;
use serde_json::{Value, json};
use std::sync::Arc;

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
    h.write(
        Method::POST,
        &format!("/api/repos/{owner}/audit-target/settings/deploy-tokens"),
        &cookie,
        json!({"expected_version":0,"edit":{"kind":"create","name":"Checkout","days":7}}),
    )
    .await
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
    let mut service = Server::for_test(
        Default::default(),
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
    let failed = reconcile(&service).await.unwrap();
    assert_eq!(failed.attempted, 1);
    assert_eq!(failed.failed, 1);
    let progress = reconcile(&service).await.unwrap();
    assert_eq!(progress.attempted, 1);
    assert_eq!(progress.acknowledged, 1);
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
        service.clone()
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
