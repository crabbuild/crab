use serde_json::{Value, json};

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
    let first_window = now();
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
    let (_, last_window, reserved) = billing
        .cells
        .query::<crate::cells::billing::Window>(crate::cells::Address::Billing, None, payer)
        .await
        .unwrap()
        .output
        .unwrap();
    let windows = last_window - first_window + 1;
    assert!(windows >= 5);
    assert_eq!(reserved, 12);
    drop(listener);
    // A known Content-Length lets a client return while the server is
    // still flushing its final delivery checkpoint.
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let mut attempts: Vec<_> = billing
                .deliveries(payer)
                .await
                .into_iter()
                .map(|a| (a.surface.unwrap(), a.confirmed_bytes, a.terminal))
                .collect();
            attempts.sort();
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
            let checkpoint = billing
                .deliveries(payer)
                .await
                .into_iter()
                .find(|a| a.surface.as_deref() == Some("lfs") && a.terminal)
                .map(|a| a.confirmed_bytes);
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
        billing.seed_service(org).await;
    }
    let target = |organization| Delivery {
        organization,
        repository: Uuid::now_v7(),
        ownership_epoch: 1,
        placement_generation: 1,
        repository_name: "cutover".into(),
    };
    let cutoff = now() + 2;
    // Restore an exhausted window through the first export second. This queues
    // the response across the cutoff while another payer continues to read.
    super::super::write::<crate::cells::billing::ImportEgress>(
        &billing.cells,
        vec![(payer, 1, cutoff, 1), (peer, 1, 0, 0)],
    )
    .await
    .unwrap();
    query("UPDATE crab_billing_accounts SET cancellation_at=$2,export_ends_at=$3 WHERE organization=$1")
        .bind(payer).bind(cutoff).bind(cutoff+4).execute(&billing.pool).await.unwrap();
    billing.seed_service(payer).await;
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
                .bind(cutoff).execute(&billing.pool) => { slept.unwrap(); }
        }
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
    let mut segments: Vec<_> = billing
        .deliveries(payer)
        .await
        .into_iter()
        .filter(|a| a.terminal)
        .map(|a| (a.export, a.confirmed_bytes))
        .collect();
    segments.sort();
    assert_eq!(segments, vec![(false, 0), (true, delivered.len() as i64)]);
    harness.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn streamed_payload_and_latest_footprint_share_a_cellar_usage_page() {
    use crate::{
        billing::{delivery, write},
        cells::{
            Address,
            billing::{checkout, meter, service, usage},
        },
        tests::http::Harness,
    };
    let h = Harness::new(false).await;
    assert!(h.server.billing.is_none());
    let cells = h.server.cells().unwrap();
    cells.initialize(Address::Billing).await.unwrap();
    let organization = Uuid::now_v7();
    let start = now() - 5;
    let setup = checkout::Setup {
        organization,
        actor: Uuid::now_v7(),
        attempt: Uuid::now_v7(),
        created: start,
        customer: None,
        session: None,
        ready: true,
    };
    let service = service::Legacy {
        payer: organization,
        paid_ms: Some(start * 1000),
        retry_ms: 0,
        activated: Some(start),
        cancel: None,
        end: None,
    };
    write::<service::Fixture>(&cells, (setup, service))
        .await
        .unwrap();
    let target = Delivery {
        organization,
        repository: Uuid::now_v7(),
        ownership_epoch: 1,
        placement_generation: 1,
        repository_name: "sample".into(),
    };
    let repository = target.repository;
    let at = now();
    let period = Period::at(OffsetDateTime::now_utc()).unwrap();
    for (observed_at, git_bytes) in [(at, 14), (at - 1, 99)] {
        let sample = meter::Sample {
            source: target.source(1).unwrap(),
            observed_at,
            state_digest: "a".repeat(64),
            git_bytes,
            xet_bytes: 28,
            lfs_bytes: 42,
        };
        write::<meter::Observe>(&cells, sample).await.unwrap();
    }
    let response = Response::new(Body::from("hello"));
    let body = delivery::observe(&cells, target, Surface::Browser, response)
        .await
        .into_body();
    assert_eq!(body.collect().await.unwrap().to_bytes(), "hello");
    let input = (organization, period.start, period.start, period.end);
    let totals = cells
        .query::<usage::Measure>(Address::Billing, None, input)
        .await
        .unwrap()
        .output;
    assert!(!totals.incomplete && !totals.open);
    assert_eq!(totals.download.as_deref(), Some("5"));
    let rows = cells
        .query::<usage::History>(Address::Billing, None, (organization, period.start, None))
        .await
        .unwrap()
        .output;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.repository, repository);
    assert_eq!(row.bytes.as_deref(), Some("5"));
    assert_eq!(
        (row.git_bytes, row.xet_bytes, row.lfs_bytes),
        (Some(14), Some(28), Some(42))
    );
    h.close().await;
}
