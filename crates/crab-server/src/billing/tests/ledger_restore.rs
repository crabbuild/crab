use crate::cells::runtime;
use axum::{
    Extension,
    body::{Body, to_bytes},
    http::{HeaderMap, StatusCode, header},
};
use crab_storage::Store;
use serde_json::{Value, json};
use tower::ServiceExt as _;
use uuid::Uuid;

use super::*;
use crate::{storage_root::StorageRoot, tests::http::Harness};

#[tokio::test]
#[ignore = "requires Stripe test credentials"]
async fn stripe_test_recovers_paid_invoice_after_ledger_backup_restore() {
    exercise_ledger_restore(false).await;
}

#[tokio::test]
#[ignore = "requires Stripe test credentials"]
async fn stripe_test_recovers_partial_draft_after_ledger_backup_restore() {
    exercise_ledger_restore(true).await;
}

async fn exercise_ledger_restore(partial: bool) {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let root = StorageRoot::memory(store, "billing-restore-fixture");
    let config = restoration::billing_config();
    let scratch = tempfile::tempdir().unwrap();
    let backup = tempfile::tempdir().unwrap();
    let address = "127.0.0.1:8788".parse().unwrap();
    let first = runtime::test_node(scratch.path(), address).await;
    let original =
        Harness::with_billing_client(config.clone(), root.clone(), Some(first.client.clone()))
            .await;
    let billing = original.server.billing.as_ref().unwrap();
    let (organization, actor, _) = crate::tests::http::organizations::bootstrap(&original).await;
    billing.setup(organization, actor).await.unwrap();
    let customer = billing
        .account(organization)
        .await
        .unwrap()
        .unwrap()
        .stripe_customer
        .unwrap();
    let card: Id = billing
        .stripe
        .post(
            "payment_methods/pm_card_visa/attach",
            None,
            &[("customer", &customer)],
        )
        .await
        .unwrap();
    let _: Id = billing
        .stripe
        .post(
            &format!("customers/{customer}"),
            None,
            &[("invoice_settings[default_payment_method]", &card.id)],
        )
        .await
        .unwrap();

    let current = Period::at(OffsetDateTime::now_utc()).unwrap();
    let previous =
        Period::at(OffsetDateTime::from_unix_timestamp(current.start - 1).unwrap()).unwrap();
    billing.fixture_active(organization, previous.start).await;
    if partial {
        billing
            .fixture_attempts(vec![fixtures::delivery(
                organization,
                Uuid::now_v7(),
                previous.start,
                i64::try_from(251 * GIB).unwrap(),
            )])
            .await;
    }
    certify_empty_storage(&original, organization, previous).await;
    billing
        .approve_delivery_coverage(
            organization,
            Approval {
                period_start: previous.start,
                audit_digest: "a".repeat(64),
            },
        )
        .await
        .unwrap();
    billing.certify_delivery_period().await.unwrap();
    billing.seal_ready_period().await.unwrap();
    billing.set_collection_paused(true).await.unwrap();

    // Snapshot only the durable object bucket before Stripe receives any
    // collection calls. The new owner cannot reuse local journals.
    let source = scratch.path().join("objects.sqlite");
    let target = backup.path().join("objects.sqlite");
    tokio::task::spawn_blocking(move || {
        rusqlite::Connection::open(source)
            .unwrap()
            .execute("VACUUM INTO ?1", [target.to_str().unwrap()])
            .unwrap();
    })
    .await
    .unwrap();
    billing.set_collection_paused(false).await.unwrap();
    let id = if partial {
        let intent = super::super::invoicing::intent(organization, previous.start);
        billing.stripe.lose_reply_for(format!("{intent}-line-team"));
        assert!(matches!(
            billing.collect_next().await,
            Err(super::super::Error::LostStripeReply)
        ));
        let observed = existing_invoice(billing, &customer).await;
        assert_eq!(observed.status, "draft");
        assert_eq!(observed.lines.data.len(), 1);
        assert_eq!(observed.total, 3900);
        observed.id
    } else {
        billing.collect_next().await.unwrap();
        let id = existing_invoice(billing, &customer).await.id;
        pay_invoice(billing, &id).await;
        let credit: super::super::credit_notes::CreditNote = billing
            .stripe
            .post(
                "credit_notes",
                None,
                &[
                    ("invoice", &id),
                    ("amount", "100"),
                    ("refund_amount", "100"),
                    ("email_type", "none"),
                ],
            )
            .await
            .unwrap();
        assert_eq!(credit.invoice, id);
        id
    };
    billing.set_collection_paused(true).await.unwrap();

    let issued = sealed(billing, organization, previous.start).await;
    assert_eq!(issued.invoice.as_deref(), (!partial).then_some(id.as_str()));
    tokio::time::sleep(runtime::SERVING_LEASE + std::time::Duration::from_secs(1)).await;
    let recovered = runtime::test_node(backup.path(), address).await;
    let owner = original.login().await;
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, owner.parse().unwrap());
    let principal = original
        .server
        .auth
        .as_ref()
        .unwrap()
        .principal(&headers)
        .await;
    let mut server = crate::server::Server::for_test(
        std::collections::BTreeMap::<_, crate::repository::Repository>::new().into(),
        root.store.clone(),
        4,
    );
    server.cells = Some(recovered.client.clone());
    let billing = Arc::new(
        super::super::Billing::open(&config, recovered.client.clone())
            .await
            .unwrap(),
    );
    server.billing = Some(billing.clone());
    let restored = Arc::new(server);
    assert!(
        attempts(&billing, organization, previous.start)
            .await
            .is_empty()
    );
    let saved = sealed(&billing, organization, previous.start).await;
    assert!(saved.invoice.is_none());
    assert_eq!(saved.evidence, issued.evidence);
    assert!(billing.collection_paused().await.unwrap());
    billing.collect_next().await.unwrap();

    let private = crate::server::management::router(restored.clone(), axum::Router::new());
    let path = format!(
        "/internal/organizations/{organization}/billing/recover-invoice/{}",
        previous.start
    );
    let recover = |invoice: &str| {
        private.clone().oneshot(
            axum::http::Request::post(path.as_str())
                .header("content-type", "application/json")
                .body(Body::from(json!({"invoice": invoice}).to_string()))
                .unwrap(),
        )
    };
    assert_eq!(
        original
            .write(reqwest::Method::POST, &path, &owner, json!({"invoice": id}))
            .await
            .status(),
        StatusCode::METHOD_NOT_ALLOWED,
    );
    billing.set_collection_paused(false).await.unwrap();
    assert_eq!(recover(&id).await.unwrap().status(), StatusCode::CONFLICT);
    billing.set_collection_paused(true).await.unwrap();
    assert!(!recover("in_other").await.unwrap().status().is_success());
    assert_eq!(recover(&id).await.unwrap().status(), StatusCode::NO_CONTENT);
    assert_eq!(recover(&id).await.unwrap().status(), StatusCode::NO_CONTENT);
    assert!(billing.collection_paused().await.unwrap());

    let owner_routes = super::super::http::owner_routes()
        .layer(Extension(principal))
        .with_state(restored.clone());
    if partial {
        let draft = existing_invoice(&billing, &customer).await;
        assert_eq!(draft.id, id);
        assert_eq!(draft.status, "draft");
        assert!(!draft.auto_advance);
        assert_eq!(draft.lines.data.len(), 1);
        let item = attempts(&billing, organization, previous.start)
            .await
            .into_iter()
            .find(|a| a.step == "line-team")
            .unwrap()
            .receipt
            .unwrap();
        let owner_view = owned_invoices(&owner_routes, organization).await;
        assert!(owner_view["items"].as_array().unwrap().is_empty());

        let path = format!("invoiceitems/{item}");
        let _: Id = billing
            .stripe
            .post(&path, None, &[("description", "Changed after recovery")])
            .await
            .unwrap();
        assert!(!recover(&id).await.unwrap().status().is_success());
        billing.set_collection_paused(false).await.unwrap();
        assert!(matches!(
            billing.collect_next().await,
            Err(super::super::Error::StripeMismatch)
        ));
        assert_eq!(
            existing_invoice(&billing, &customer).await.lines.data.len(),
            1
        );
        let _: Id = billing
            .stripe
            .post(&path, None, &[("description", "Crab Team")])
            .await
            .unwrap();
        schedule(&billing, organization, previous.start, 0).await;
        billing.collect_next().await.unwrap();
        pay_invoice(&billing, &id).await;
        billing.refresh_invoice(&id).await.unwrap();
    }

    let view = owned_invoices(&owner_routes, organization).await;
    assert_eq!(view["items"].as_array().unwrap().len(), 1);
    assert_eq!(view["items"][0]["status"], "paid");
    let (total, credit) = if partial { (3908, 0) } else { (3900, 100) };
    assert_eq!(view["items"][0]["total_cents"], total);
    assert_eq!(view["items"][0]["credited_cents"], credit);
    assert_eq!(view["items"][0]["standalone_refund_cents"], 0);
    billing.set_collection_paused(false).await.unwrap();
    billing.collect_next().await.unwrap();
    let invoice = existing_invoice(&billing, &customer).await;
    assert_eq!(invoice.id, id);
    assert_eq!(invoice.lines.data.len(), if partial { 2 } else { 1 });
    restored.cancellation.cancel();
    restored.finish_maintenance().await.unwrap();
    restored.shutdown_runtimes().await.unwrap();
    original.close().await;
    for node in [recovered.node, first.node] {
        runtime::finish_shutdown(
            node.shutdown(cellule::sdk::ShutdownMode::Preserve)
                .await
                .unwrap(),
        )
        .unwrap();
    }
}

async fn pay_invoice(billing: &super::super::Billing, id: &str) {
    let invoice: super::super::stripe::Invoice = billing
        .stripe
        .post(&format!("invoices/{id}/pay"), None, &[])
        .await
        .unwrap();
    assert_eq!(invoice.status, "paid");
}

async fn owned_invoices(routes: &axum::Router, organization: Uuid) -> Value {
    let response = routes
        .clone()
        .oneshot(
            axum::http::Request::get(format!(
                "/api/organizations/{organization}/billing/invoices"
            ))
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    serde_json::from_slice(&to_bytes(response.into_body(), 16 * 1024).await.unwrap()).unwrap()
}

async fn existing_invoice(
    billing: &super::super::Billing,
    customer: &str,
) -> super::super::stripe::Invoice {
    let invoices: super::super::stripe::Page<super::super::stripe::Invoice> = billing
        .stripe
        .get(&format!("invoices?customer={customer}"))
        .await
        .unwrap();
    assert_eq!(invoices.data.len(), 1);
    invoices.data.into_iter().next().unwrap()
}
