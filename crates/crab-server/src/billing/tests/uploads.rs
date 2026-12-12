use serde_json::{Value, json};
use sha2::Digest as _;
use tower::ServiceExt as _;

use super::*;
use crate::billing::{Billing, uploads::Limits};
use crate::tests::{http::organizations, s3};

async fn drained(billing: &Billing, payer: Uuid) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let status = billing.upload_limits(payer).await.unwrap().unwrap();
            if status.active == 0 {
                assert_eq!(status.reserved_bytes, 0);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires disposable PostgreSQL and authorized Stripe test credentials"]
async fn upload_limits_serialize_growth_across_workers_and_isolate_payers() {
    let h = restoration::billing_harness().await;
    let billing = h.server.billing.as_ref().unwrap();
    let (payer, actor, _) = organizations::bootstrap(&h).await;
    let (other, _, _) = organizations::bootstrap(&h).await;
    for organization in [payer, other] {
        billing.setup(organization, actor).await.unwrap();
        billing
            .set_upload_limits(
                organization,
                &Limits {
                    max_concurrent: 4,
                    staging_bytes: 12,
                },
            )
            .await
            .unwrap();
    }
    let second = Billing::open(&restoration::billing_config()).await.unwrap();
    let tracker = &h.server.receives;
    let mut attempts = stream::iter(0..32)
        .map(|i| {
            let worker = if i % 2 == 0 {
                billing.as_ref()
            } else {
                &second
            };
            worker.reserve_upload(tracker, payer, Uuid::now_v7(), 3)
        })
        .buffer_unordered(32);
    let mut admitted = Vec::new();
    while let Some(result) = attempts.next().await {
        match result {
            Ok(Some(upload)) => admitted.push(upload),
            Err(crate::local_disk::Error::Busy(None)) => {}
            _ => panic!("unexpected admission result"),
        }
    }
    drop(attempts);
    assert_eq!(admitted.len(), 4);
    let isolated = second
        .reserve_upload(tracker, other, Uuid::now_v7(), 12)
        .await
        .unwrap()
        .unwrap();
    admitted[0].resize(1).await.unwrap();
    assert!(matches!(
        second
            .reserve_upload(tracker, payer, Uuid::now_v7(), 1)
            .await,
        Err(crate::local_disk::Error::Busy(None))
    ));
    let (first, second_growth) = tokio::join!(admitted[1].resize(5), admitted[2].resize(5));
    assert_ne!(first.is_ok(), second_growth.is_ok());
    let status = billing.upload_limits(payer).await.unwrap().unwrap();
    assert_eq!((status.active, status.reserved_bytes), (4, 12));
    billing
        .set_upload_limits(
            payer,
            &Limits {
                max_concurrent: 1,
                staging_bytes: 1,
            },
        )
        .await
        .unwrap();
    admitted[3].resize(1).await.unwrap();
    assert_eq!(
        second
            .upload_limits(payer)
            .await
            .unwrap()
            .unwrap()
            .reserved_bytes,
        10
    );
    drop(admitted);
    drop(isolated);
    drained(billing, payer).await;
    drained(billing, other).await;
    second.pool.close().await;
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires disposable PostgreSQL and authorized Stripe test credentials"]
async fn lfs_disconnect_releases_capacity_for_signed_s3_and_browser_uploads() {
    let h = restoration::billing_harness().await;
    let billing = h.server.billing.as_ref().unwrap();
    let (payer, actor, _) = organizations::bootstrap(&h).await;
    let owner = h.login().await;
    billing.setup(payer, actor).await.unwrap();
    let created: Value = h
        .write(
            reqwest::Method::POST,
            &format!("/api/organizations/{payer}/repositories/creation"),
            &owner,
            json!({"request_id":Uuid::now_v7(),"name":"uploads","description":"",
            "visibility":"private","add_readme":true}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = serde_json::from_value(created["id"].clone()).unwrap();
    let repo = h.server.repositories.by_id(id).unwrap();
    assert!(h.server.reserve_upload(&repo, 32).await.unwrap().is_none());
    let private = crate::server::management::router(h.server.clone(), axum::Router::new());
    let path = format!("/internal/organizations/{payer}/billing/uploads");
    let configure = |count: i32, bytes: i64| {
        private.clone().oneshot(
            axum::http::Request::builder()
                .method("PUT")
                .uri(&path)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"max_concurrent":count,"staging_bytes":bytes}).to_string(),
                ))
                .unwrap(),
        )
    };
    assert!(configure(1, 0).await.unwrap().status().is_client_error());
    assert_eq!(configure(1, 16).await.unwrap().status(), StatusCode::OK);
    let credential: Value = h
        .write(
            reqwest::Method::POST,
            "/api/git-token",
            &owner,
            json!({
                "owner":repo.config.owner,"repository":repo.config.name,"access":"write",
            }),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let git_url = format!(
        "{}/git/{}/{}.git",
        h.origin, repo.config.owner, repo.config.name
    );
    let payload = b"abcdefgh";
    let oid = format!("{:x}", Sha256::digest(payload));
    let lfs = || {
        h.http
            .put(format!("{git_url}/info/lfs/objects/{oid}?size=8"))
            .basic_auth("crab", credential["token"].as_str())
    };
    let key = s3::create_key(&h, &owner, "write").await;
    let listener = s3::serve(&h).await;
    let object = format!(
        "{}/{}/{}/main/data.txt",
        listener.endpoint, repo.config.owner, repo.config.name
    );
    let put = || s3::signed(&h, reqwest::Method::PUT, &object, payload, &key).send();

    let body = stream::once(async { Ok::<_, std::io::Error>(Bytes::from_static(b"a")) })
        .chain(stream::pending());
    let request = tokio::spawn(lfs().body(reqwest::Body::wrap_stream(body)).send());
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while billing.upload_limits(payer).await.unwrap().unwrap().active == 0 {
            assert!(!request.is_finished());
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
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
    let status: Value =
        serde_json::from_slice(&status.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        status,
        json!({"max_concurrent":1,"staging_bytes":16,"active":1,"reserved_bytes":8,"stored_part_bytes":0})
    );
    let refused = put().await.unwrap();
    assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(refused.text().await.unwrap().contains("SlowDown"));
    assert_eq!(configure(2, 15).await.unwrap().status(), StatusCode::OK);
    assert_eq!(
        put().await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        lfs().body(payload.to_vec()).send().await.unwrap().status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    request.abort();
    let _ = request.await;
    drained(billing, payer).await;
    let response = put().await.unwrap();
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        response.text().await.unwrap()
    );
    drained(billing, payer).await;
    assert_eq!(
        transfer::download(&h, &owner, &repo, "data.txt").await,
        &payload[..]
    );
    restoration::attach_note(&h, &repo, &owner, payload).await;
    drained(billing, payer).await;
    assert_eq!(
        lfs().body(payload.to_vec()).send().await.unwrap().status(),
        StatusCode::OK
    );
    drained(billing, payer).await;
    assert_eq!(configure(2, 16).await.unwrap().status(), StatusCode::OK);
    let start = s3::signed(
        &h,
        reqwest::Method::POST,
        &format!("{object}?uploads"),
        b"",
        &key,
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap()
    .text()
    .await
    .unwrap();
    let upload = s3::xml_value(&start, "UploadId");
    let part = format!("{object}?partNumber=1&uploadId={upload}");
    for (bytes, expected) in [(b"original", 8), (b"original", 8), (b"replaced", 16)] {
        s3::signed(&h, reqwest::Method::PUT, &part, bytes, &key)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let status = billing.upload_limits(payer).await.unwrap().unwrap();
        assert_eq!(
            (
                status.active,
                status.reserved_bytes,
                status.stored_part_bytes
            ),
            (0, expected, expected)
        );
    }
    assert_eq!(
        put().await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    s3::signed(
        &h,
        reqwest::Method::DELETE,
        &format!("{object}?uploadId={upload}"),
        b"",
        &key,
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    drained(billing, payer).await;
    drop(listener);

    // The compressed wire body fits, but its private Git scratch needs
    // more room. Refusing growth must leave the original reservation intact.
    assert_eq!(configure(1, 4096).await.unwrap().status(), StatusCode::OK);
    let mut wire = Vec::new();
    let data = vec![b'x'; 512 * 1024];
    crab_git::pack_writer::write_pack(
        &mut wire,
        [Ok((
            gix_object::Kind::Blob,
            data.len() as u64,
            std::io::Cursor::new(data),
        ))]
        .into_iter(),
        1024 * 1024,
        || false,
    )
    .unwrap();
    assert!(wire.len() < 4096);
    let original = wire.len() as u64;
    let dir = Arc::new(
        h.server
            .stage_upload(&repo, original, &h.server.cancellation)
            .await
            .unwrap(),
    );
    std::fs::write(dir.path().join("receive"), &wire).unwrap();
    let scratch = h.server.local_staging.scratch(dir.clone()).unwrap();
    let status = tokio::task::spawn_blocking(move || {
        let error = crab_git::incoming_pack::quarantine(
            std::io::Cursor::new(wire),
            &scratch,
            crab_git::incoming_pack::ReceiveLimits {
                max_pack_bytes: 1024 * 1024,
                max_objects: 1,
                max_object_bytes: 1024 * 1024,
                max_inflated_bytes: 2 * 1024 * 1024,
                max_delta_depth: 8,
            },
            || false,
            |_| Ok(None),
        )
        .err()
        .unwrap();
        crate::git::receive::ReceiveError::from(error)
            .into_response()
            .status()
    })
    .await
    .unwrap();
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(dir.reserved_bytes(), original);
    assert_eq!(
        billing
            .upload_limits(payer)
            .await
            .unwrap()
            .unwrap()
            .reserved_bytes,
        original as i64
    );
    drop(dir);
    drained(billing, payer).await;
    drop(repo);
    h.close().await;
}
