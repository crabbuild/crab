use axum::{
    Extension,
    body::{Body, to_bytes},
    http::{HeaderMap, StatusCode, header},
};
use crab_storage::Store;
use serde_json::{Value, json};
use sqlx_core::sql_str::AssertSqlSafe;
use tokio::process::Command;
use tower::ServiceExt as _;
use uuid::Uuid;

use super::*;
use crate::{storage_root::StorageRoot, tests::http::Harness};

#[tokio::test]
#[ignore = "requires disposable PostgreSQL with CREATEDB, pg_dump, pg_restore and Stripe test credentials"]
async fn stripe_test_recovers_paid_invoice_after_ledger_backup_restore() {
    exercise_ledger_restore(false).await;
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL with CREATEDB, pg_dump, pg_restore and Stripe test credentials"]
async fn stripe_test_recovers_partial_draft_after_ledger_backup_restore() {
    exercise_ledger_restore(true).await;
}

async fn exercise_ledger_restore(partial: bool) {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let root = StorageRoot::memory(store, "billing-restore-fixture");
    let mut config = restoration::billing_config();
    let scratch = tempfile::tempdir().unwrap();
    let backup = scratch.path().join("ledger.dump");
    let mut database: url::Url = std::fs::read_to_string(&config.database_url_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let administrator = sqlx_postgres::PgPoolOptions::new()
        .connect(database.as_str())
        .await
        .unwrap();
    // Database identifiers cannot be bound. Generate both names from a
    // fixed prefix and UUID hex and use a separate database for each role.
    let target = format!("crab_restore_{}", Uuid::now_v7().simple());
    let source = format!("{target}_source");
    for name in [&source, &target] {
        query(AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&administrator)
            .await
            .unwrap();
    }
    database.set_path(&source);
    config.database_url_file = scratch.path().join("source-url");
    std::fs::write(&config.database_url_file, database.as_str()).unwrap();
    let password = database.password().unwrap_or_default().to_owned();
    database.set_password(None).unwrap();

    let original = Harness::with_billing_on_root(config.clone(), root.clone()).await;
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
    query(
        "UPDATE crab_billing_accounts SET payment_ready=true,activated_at=$2 WHERE organization=$1",
    )
    .bind(organization)
    .bind(previous.start)
    .execute(&billing.pool)
    .await
    .unwrap();
    if partial {
        query(
            "INSERT INTO crab_billing_deliveries
               (attempt,organization,repository,ownership_epoch,period_start,admitted_at,confirmed_bytes,
                terminal,placement_generation,meter_revision,surface)
             VALUES ($1,$2,$3,1,$4,$4,$5,true,1,$6,'browser')",
        )
        .bind(Uuid::now_v7()).bind(organization).bind(Uuid::now_v7()).bind(previous.start)
        .bind(i64::try_from(251 * GIB).unwrap()).bind(METER_REVISION)
        .execute(&billing.pool).await.unwrap();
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

    assert!(
        postgres_tool("pg_dump", &database, &password)
            .arg("--format=custom")
            .stdout(std::fs::File::create(&backup).unwrap())
            .status()
            .await
            .unwrap()
            .success()
    );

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

    // Restore the whole database into a new name, keeping the original ledger
    // and its post-backup Stripe evidence available for comparison.
    database.set_path(&target);
    assert!(
        postgres_tool("pg_restore", &database, &password)
            .args([
                "--exit-on-error",
                "--single-transaction",
                "--no-owner",
                "--no-privileges"
            ])
            .stdin(std::fs::File::open(&backup).unwrap())
            .status()
            .await
            .unwrap()
            .success()
    );
    if !password.is_empty() {
        database.set_password(Some(&password)).unwrap();
    }
    config.database_url_file = scratch.path().join("restored-url");
    std::fs::write(&config.database_url_file, database.as_str()).unwrap();

    let original_pool = billing.pool.clone();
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
    // Only the financial database is restored. The owner and organization
    // still use the original test identity provider and native Cells.
    let mut server = crate::server::Server::for_test(
        std::collections::BTreeMap::<_, crate::repository::Repository>::new().into(),
        crate::transfer_admission::TransferAdmission::new(
            root.store.clone(),
            "restored-fixture".into(),
            4,
        ),
    );
    server.cells = original.server.cells();
    let billing = Arc::new(super::super::Billing::open(&config).await.unwrap());
    server.billing = Some(billing.clone());
    let restored = Arc::new(server);
    let before: (Option<String>, i64) = sqlx_core::query_as::query_as(
        "SELECT stripe_invoice, (SELECT COUNT(*) FROM crab_billing_invoice_operations
           WHERE organization=$1 AND period_start=$2)
         FROM crab_billing_periods WHERE organization=$1 AND period_start=$2",
    )
    .bind(organization)
    .bind(previous.start)
    .fetch_one(&billing.pool)
    .await
    .unwrap();
    assert_eq!(before, (None, 0));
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
        let item: String = query_scalar(
            "SELECT stripe_invoice_item FROM crab_billing_invoice_operations
             WHERE organization=$1 AND period_start=$2 AND step='line-team'",
        )
        .bind(organization)
        .bind(previous.start)
        .fetch_one(&billing.pool)
        .await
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
        query("UPDATE crab_billing_periods SET collection_retry_after=NOW() WHERE organization=$1")
            .bind(organization)
            .execute(&billing.pool)
            .await
            .unwrap();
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
    billing.pool.close().await;
    restored.cancellation.cancel();
    restored.finish_maintenance().await.unwrap();
    restored.shutdown_runtimes().await.unwrap();
    original.close().await;
    original_pool.close().await;
    for name in [&target, &source] {
        query(AssertSqlSafe(format!("DROP DATABASE {name}")))
            .execute(&administrator)
            .await
            .unwrap();
    }
    administrator.close().await;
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

fn postgres_tool(tool: &str, database: &url::Url, password: &str) -> Command {
    let mut command = Command::new(tool);
    command
        .env("PGPASSWORD", password)
        .args(["--no-password", "--dbname", database.as_str()]);
    command
}
