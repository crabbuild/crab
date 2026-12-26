use serde_json::{Value, json};
use sqlx_core::query_as::query_as;
use tower::ServiceExt as _;

use crate::tests::{http::organizations, s3};

use super::*;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires disposable PostgreSQL and authorized Stripe test credentials"]
async fn shared_egress_paces_http_and_catalog_across_pools_but_charges_only_delivery() {
    let harness = restoration::billing_harness().await;
    let billing = harness.server.billing.as_ref().unwrap();
    let (payer, actor, _) = organizations::bootstrap(&harness).await;
    let owner = harness.login().await;
    billing.setup(payer, actor).await.unwrap();
    let created: Value = harness
        .write(
            reqwest::Method::POST,
            &format!("/api/organizations/{payer}/repositories/creation"),
            &owner,
            json!({"request_id":Uuid::now_v7(),"name":"paced","description":"",
               "visibility":"private","add_readme":true}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let id: Uuid = serde_json::from_value(created["id"].clone()).unwrap();
    let repo = harness.server.repositories.by_id(id).unwrap();
    let payload = "abcdefghijklabcdefghijkl";
    restoration::publish_file(&harness, &repo, &owner, "payload.txt", payload).await;

    let private = crate::server::management::router(harness.server.clone(), axum::Router::new());
    let path = format!("/internal/organizations/{payer}/billing/egress");
    let configure = |rate: i64| {
        private.clone().oneshot(
            axum::http::Request::builder()
                .method("PUT")
                .uri(&path)
                .header("content-type", "application/json")
                .body(Body::from(json!({"bytes_per_second":rate}).to_string()))
                .unwrap(),
        )
    };
    assert!(configure(0).await.unwrap().status().is_client_error());
    assert_eq!(configure(12).await.unwrap().status(), StatusCode::OK);
    let status = private
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri(&path)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(status.status(), StatusCode::OK);
    let rate: Value =
        serde_json::from_slice(&status.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(rate, json!({"bytes_per_second":12}));
    assert!(
        !harness
            .http
            .get(format!("{}{path}", harness.origin))
            .header("cookie", &owner)
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );

    // This independent instance opens its own PostgreSQL connections after the
    // limit is set. A process-local permit would give each pool a fresh window.
    let second = Arc::new(
        super::super::Billing::open(&restoration::billing_config(), billing.cells.clone())
            .await
            .unwrap(),
    );
    assert_eq!(second.egress_limit(payer).await.unwrap(), Some(12));
    let target = || Delivery::for_repository(&repo).unwrap();
    let reader = s3::create_key(&harness, &owner, "read").await;
    let listener = s3::serve(&harness).await;
    let object = format!(
        "{}/{}/{}/main/payload.txt",
        listener.endpoint, repo.config.owner, repo.config.name
    );
    let head = s3::signed(&harness, reqwest::Method::HEAD, &object, b"", &reader)
        .send()
        .await
        .unwrap();
    assert_eq!(head.status(), StatusCode::OK);
    let range = async {
        let response = s3::signed(&harness, reqwest::Method::GET, &object, b"", &reader)
            .header("range", "bytes=4-15")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        response.bytes().await.unwrap()
    };
    let git = second
        .observe(target(), Surface::Git, Response::new(Body::from(payload)))
        .await;
    let first_window: i64 =
        query_scalar("SELECT floor(EXTRACT(epoch FROM clock_timestamp()))::bigint")
            .fetch_one(&billing.pool)
            .await
            .unwrap();
    let (http, catalog, git) = tokio::join!(
        transfer::download(&harness, &owner, &repo, "payload.txt"),
        range,
        git.into_body().collect()
    );
    assert_eq!(http, payload);
    assert_eq!(catalog, &payload[4..16]);
    assert_eq!(git.unwrap().to_bytes(), payload);
    // Both edge windows can be partial. Measure the ledger's UTC windows
    // rather than treating them as five full seconds on the client clock.
    let (last_window, reserved): (i64, i64) = query_as(
        "SELECT epoch_second,reserved_bytes FROM crab_billing_egress WHERE organization=$1",
    )
    .bind(payer)
    .fetch_one(&billing.pool)
    .await
    .unwrap();
    let windows = last_window - first_window + 1;
    assert!(windows >= 5);
    assert_eq!(reserved, 12);
    drop(listener);
    // A known Content-Length lets a client return while the server is
    // still flushing its final delivery checkpoint.
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let attempts: Vec<(String, i64, bool)> = query_as(
                "SELECT surface,confirmed_bytes,terminal FROM crab_billing_deliveries
                WHERE organization=$1 ORDER BY surface",
            )
            .bind(payer)
            .fetch_all(&billing.pool)
            .await
            .unwrap();
            if attempts.iter().all(|row| row.2) {
                assert_eq!(
                    attempts,
                    vec![
                        ("browser".into(), 24, true),
                        ("catalog_s3".into(), 12, true),
                        ("git".into(), 24, true)
                    ]
                );
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();

    // Dropping a split frame must not count the unsent remainder.
    assert_eq!(configure(1024).await.unwrap().status(), StatusCode::OK);
    let mut stream = second
        .observe(
            target(),
            Surface::Lfs,
            Response::new(Body::from("x".repeat(2048))),
        )
        .await
        .into_body()
        .into_data_stream();
    let prefix = stream.next().await.unwrap().unwrap();
    assert!(prefix.len() <= 1024 && !prefix.is_empty());
    drop(stream);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let checkpoint: Option<i64> = query_scalar(
                "SELECT confirmed_bytes FROM crab_billing_deliveries
                WHERE organization=$1 AND surface='lfs' AND terminal",
            )
            .bind(payer)
            .fetch_optional(&billing.pool)
            .await
            .unwrap();
            if let Some(bytes) = checkpoint {
                assert_eq!(bytes, prefix.len() as i64);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    second.pool.close().await;
    drop(repo);
    harness.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires disposable PostgreSQL and authorized Stripe test credentials"]
async fn a_queued_grant_cannot_cross_the_paid_or_export_cutoff() {
    let harness = restoration::billing_harness().await;
    let billing = harness.server.billing.as_ref().unwrap();
    let payer = Uuid::now_v7();
    let peer = Uuid::now_v7();
    for org in [payer, peer] {
        query("INSERT INTO crab_billing_accounts
              (organization,authorizing_actor,setup_attempt,created_at,plan_revision,payment_ready,activated_at)
               VALUES ($1,$2,$3,$4,1,true,$4)")
            .bind(org).bind(Uuid::now_v7()).bind(Uuid::now_v7()).bind(now()-60)
            .execute(&billing.pool).await.unwrap();
        billing.set_egress_limit(org, 1).await.unwrap();
    }
    let target = |organization| Delivery {
        organization,
        repository: Uuid::now_v7(),
        ownership_epoch: 1,
        placement_generation: 1,
        repository_name: "cutover".into(),
    };
    let mut fence = billing.pool.begin().await.unwrap();
    query("SELECT organization FROM crab_billing_egress WHERE organization=$1 FOR UPDATE")
        .bind(payer)
        .fetch_one(&mut *fence)
        .await
        .unwrap();
    let cutoff = now() + 2;
    query("UPDATE crab_billing_accounts SET cancellation_at=$2,export_ends_at=$3 WHERE organization=$1")
        .bind(payer).bind(cutoff).bind(cutoff+4).execute(&billing.pool).await.unwrap();
    let mut response = billing
        .observe(
            target(payer),
            Surface::Git,
            Response::new(Body::from("0123456789")),
        )
        .await
        .into_body()
        .into_data_stream();
    let mut delivered = {
        let first = response.next();
        tokio::pin!(first);
        tokio::select! {
            _ = &mut first => panic!("unreserved bytes left the payer"),
            other = billing.observe(target(peer),Surface::Lfs,Response::new(Body::from("x"))) => {
                let other = other.into_body().collect().await.unwrap();
                assert_eq!(other.to_bytes(),"x");
            }
        }
        tokio::select! {
            _ = &mut first => panic!("unreserved bytes left the payer"),
            slept = query("SELECT pg_sleep(GREATEST(0, $1::bigint - EXTRACT(epoch FROM clock_timestamp()) + 0.05))")
                .bind(cutoff).execute(&mut *fence) => { slept.unwrap(); }
        }
        fence.commit().await.unwrap();
        first.await.unwrap().unwrap().to_vec()
    };
    loop {
        match response.next().await {
            Some(Ok(bytes)) => delivered.extend_from_slice(&bytes),
            Some(Err(error)) => {
                assert_eq!(
                    error.to_string(),
                    crate::billing::Error::ExportExpired.to_string()
                );
                break;
            }
            None => panic!("completed past the export cutoff"),
        }
    }
    assert!((1..=4).contains(&delivered.len()));
    assert_eq!(delivered, &b"0123456789"[..delivered.len()]);
    let segments: Vec<(bool, i64)> = query_as(
        "SELECT export,confirmed_bytes FROM crab_billing_deliveries
        WHERE organization=$1 AND terminal ORDER BY export",
    )
    .bind(payer)
    .fetch_all(&billing.pool)
    .await
    .unwrap();
    assert_eq!(segments, vec![(false, 0), (true, delivered.len() as i64)]);
    harness.close().await;
}
