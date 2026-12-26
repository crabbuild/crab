use serde_json::{Value, json};
use sha2::Digest as _;
use tower::ServiceExt as _;

use super::*;
use crate::billing::{Billing, uploads::Limits};
use crate::repository::Repository;
use crate::tests::{
    http::{Harness, organizations},
    s3,
};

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
    let second = Billing::open(&restoration::billing_config(), billing.cells.clone())
        .await
        .unwrap();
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

async fn upload_fixture() -> (Harness, Uuid, String, Arc<Repository>) {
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
    (h, payer, owner, repo)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires disposable PostgreSQL and authorized Stripe test credentials"]
async fn lfs_disconnect_releases_capacity_for_signed_s3_and_browser_uploads() {
    let (h, payer, owner, repo) = upload_fixture().await;
    let billing = h.server.billing.as_ref().unwrap();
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
    let reservation = Arc::new(
        h.server
            .reserve_staging(
                &repo,
                original,
                std::time::Duration::ZERO,
                &h.server.cancellation,
            )
            .await
            .unwrap(),
    );
    let scratch = h.server.local_staging.scratch(reservation.clone());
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
            |_, _| Ok(None),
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
    assert_eq!(reservation.bytes(), original);
    assert_eq!(
        billing
            .upload_limits(payer)
            .await
            .unwrap()
            .unwrap()
            .reserved_bytes,
        original as i64
    );
    drop(reservation);
    drained(billing, payer).await;
    drop(repo);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires disposable PostgreSQL and authorized Stripe test credentials"]
async fn multipart_sweep_retries_fenced_sessions_without_blocking_other_uploads() {
    use crate::s3::multipart::sweep_once;
    use reqwest::Method;
    let (h, payer, owner, repo) = upload_fixture().await;
    let billing = h.server.billing.as_ref().unwrap();
    billing
        .set_upload_limits(
            payer,
            &Limits {
                max_concurrent: 4,
                staging_bytes: 1024 * 1024,
            },
        )
        .await
        .unwrap();
    let key = s3::create_key(&h, &owner, "write").await;
    let listener = s3::serve(&h).await;
    let object = format!(
        "{}/{}/{}/main/retry.txt",
        listener.endpoint, repo.config.owner, repo.config.name
    );
    let start = || async {
        let (status, body) = s3::text(s3::signed(
            &h,
            Method::POST,
            &format!("{object}?uploads"),
            b"",
            &key,
        ))
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let upload = s3::xml_value(&body, "UploadId");
        let url = format!("{object}?uploadId={upload}");
        let response = s3::signed(
            &h,
            Method::PUT,
            &format!("{url}&partNumber=1"),
            b"payload",
            &key,
        )
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
        let etag = response.headers()["etag"].to_str().unwrap().to_owned();
        (Uuid::parse_str(&upload).unwrap(), url, etag)
    };
    let (aborted, abort_url, _) = start().await;
    let (completed, complete_url, etag) = start().await;
    let (open, open_url, _) = start().await;
    let writer = async |upload| {
        let ticket = h.server.reserve_upload(&repo, 1).await.unwrap().unwrap();
        ticket.bind_part(upload, "draining").await.unwrap();
        ticket
    };
    let active = writer(aborted).await;
    let finishing = writer(completed).await;
    let abort = || s3::signed(&h, Method::DELETE, &abort_url, b"", &key).send();
    assert_eq!(
        abort().await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    let xml = format!(
        "<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>{etag}</ETag></Part></CompleteMultipartUpload>"
    );
    let complete = || {
        s3::text(s3::signed(
            &h,
            Method::POST,
            &complete_url,
            xml.as_bytes(),
            &key,
        ))
    };
    let (status, body) = complete().await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let published = s3::xml_value(&body, "ETag");
    finishing.retain_part(completed, 1).await.unwrap();
    drop(finishing);
    let orphan = Uuid::now_v7();
    billing
        .open_multipart(payer, repo.id, orphan, 1)
        .await
        .unwrap();
    let catalog = h.server.catalog().unwrap();
    let root = catalog.root();
    let parts = |id: Uuid| {
        root.path(&format!(
            ".crab/http-server/v1/s3-uploads/parts/{}",
            id.simple()
        ))
    };
    let sessions = [aborted, completed, open, orphan];
    // Even an advanced expiry cutoff may never cascade an active or stored ticket.
    billing
        .prune_empty_multipart(u64::try_from(now() + 60).unwrap())
        .await
        .unwrap();
    assert_eq!(
        billing.multipart_sessions(&sessions).await.unwrap().len(),
        3
    );
    sweep_once(&h.server).await.unwrap();
    let saved = billing.multipart_sessions(&sessions).await.unwrap();
    assert_eq!(saved.len(), 2);
    assert!(saved[&aborted]);
    assert!(!saved[&open]);
    assert!(
        root.store
            .list_prefix(&parts(completed))
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        !root
            .store
            .list_prefix(&parts(aborted))
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        billing
            .upload_limits(payer)
            .await
            .unwrap()
            .unwrap()
            .reserved_bytes,
        15
    );
    active.retain_part(aborted, 1).await.unwrap();
    drop(active);
    for _ in 0..2 {
        sweep_once(&h.server).await.unwrap();
        assert_eq!(
            billing
                .upload_limits(payer)
                .await
                .unwrap()
                .unwrap()
                .reserved_bytes,
            7
        );
    }
    assert_eq!(abort().await.unwrap().status(), StatusCode::NOT_FOUND);
    assert!(
        root.store
            .list_prefix(&parts(aborted))
            .await
            .unwrap()
            .is_empty()
    );
    let (status, body) = complete().await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(s3::xml_value(&body, "ETag"), published);
    assert_eq!(
        transfer::download(&h, &owner, &repo, "retry.txt").await,
        &b"payload"[..]
    );
    s3::signed(&h, Method::DELETE, &open_url, b"", &key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    drained(billing, payer).await;
    drop(listener);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires disposable PostgreSQL and authorized Stripe test credentials"]
async fn reviewed_upload_recovery_holds_multipart_bytes_until_s3_cleanup() {
    use reqwest::Method;

    let (h, payer, owner, repo) = upload_fixture().await;
    let billing = h.server.billing.as_ref().unwrap();
    billing
        .set_upload_limits(
            payer,
            &Limits {
                max_concurrent: 2,
                staging_bytes: 1024,
            },
        )
        .await
        .unwrap();
    let key = s3::create_key(&h, &owner, "write").await;
    let listener = s3::serve(&h).await;
    let object = format!(
        "{}/{}/{}/main/abandoned",
        listener.endpoint, repo.config.owner, repo.config.name
    );
    let (status, body) = s3::text(s3::signed(
        &h,
        Method::POST,
        &format!("{object}?uploads"),
        b"",
        &key,
    ))
    .await;
    assert_eq!(status, StatusCode::OK);
    let id = s3::xml_value(&body, "UploadId");
    let upload = Uuid::parse_str(&id).unwrap();
    let url = format!("{object}?uploadId={id}");
    s3::signed(
        &h,
        Method::PUT,
        &format!("{url}&partNumber=1"),
        b"payload",
        &key,
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();

    let crashed = Billing::open(&restoration::billing_config(), billing.cells.clone())
        .await
        .unwrap();
    // Simulate losing the worker after its durable writes, before it
    // receives the guards that schedule automatic release on drop.
    use crate::cells::billing::{
        Reserve, Ticket,
        custody::{Multipart, Part},
    };
    let worker = crashed.worker;
    let ticket = || Ticket {
        payer,
        repository: repo.id,
        worker,
        attempt: Uuid::now_v7(),
    };
    let plain = ticket();
    let part = ticket();
    for input in [(plain, 10), (part, 20)] {
        assert_eq!(
            crate::billing::write::<Reserve>(&crashed.cells, input)
                .await
                .unwrap()
                .output,
            Some(true)
        );
    }
    assert!(
        crate::billing::write::<Multipart>(
            &crashed.cells,
            Part::Bind(part, upload, "uncertain".into())
        )
        .await
        .unwrap()
        .output
    );
    crashed.pool.close().await;
    drop(crashed);
    let private = crate::server::management::router(h.server.clone(), axum::Router::new());
    let path = |org| format!("/internal/organizations/{org}/billing/recover-upload");
    let endpoint = path(payer);
    assert_eq!(
        h.http
            .get(format!("{}{endpoint}", h.origin))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let pending = || async {
        let response = private
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri(&endpoint)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        serde_json::from_slice::<Value>(&response.into_body().collect().await.unwrap().to_bytes())
            .unwrap()
    };
    let review = |org, process, input: &Value| {
        let mut input = input.clone();
        input["worker"] = json!(process);
        private.clone().oneshot(
            axum::http::Request::builder()
                .method("PUT")
                .uri(path(org))
                .header("content-type", "application/json")
                .body(Body::from(input.to_string()))
                .unwrap(),
        )
    };
    let first = pending().await;
    assert_eq!(first["repository"], repo.id.to_string());
    assert_eq!(first["worker"], worker.to_string());
    assert_eq!(first["reserved_bytes"], 10);
    let input =
        json!({"attempt":first["attempt"],"reserved_bytes":10,"audit_digest":"a".repeat(64)});
    for (org, process) in [
        (Uuid::now_v7(), worker),
        (payer, Uuid::now_v7()),
        (payer, billing.worker),
    ] {
        assert_eq!(
            review(org, process, &input).await.unwrap().status(),
            StatusCode::CONFLICT
        );
    }
    for (field, value) in [
        ("reserved_bytes", json!(11)),
        ("multipart", json!(upload)),
        ("audit_digest", json!("invalid")),
    ] {
        let mut stale = input.clone();
        stale[field] = value;
        assert_eq!(
            review(payer, worker, &stale).await.unwrap().status(),
            StatusCode::CONFLICT
        );
    }
    let (a, b) = tokio::join!(review(payer, worker, &input), review(payer, worker, &input));
    for response in [a, b] {
        assert_eq!(response.unwrap().status(), StatusCode::OK);
    }
    let mut changed = input.clone();
    changed["audit_digest"] = json!("b".repeat(64));
    assert_eq!(
        review(payer, worker, &changed).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    let next = pending().await;
    assert_eq!(next["multipart"], upload.to_string());
    let mut bound =
        json!({"attempt":next["attempt"],"reserved_bytes":20,"audit_digest":"b".repeat(64)});
    assert_eq!(
        review(payer, worker, &bound).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    let status = billing.upload_limits(payer).await.unwrap().unwrap();
    assert_eq!(
        (
            status.active,
            status.reserved_bytes,
            status.stored_part_bytes
        ),
        (1, 27, 7)
    );
    let abort = || s3::signed(&h, Method::DELETE, &url, b"", &key).send();
    assert_eq!(
        abort().await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    bound["multipart"] = json!(upload);
    assert_eq!(
        review(payer, worker, &bound).await.unwrap().status(),
        StatusCode::OK
    );
    assert!(pending().await.is_null());
    let status = billing.upload_limits(payer).await.unwrap().unwrap();
    assert_eq!(
        (
            status.active,
            status.reserved_bytes,
            status.stored_part_bytes
        ),
        (0, 27, 27)
    );
    crate::s3::multipart::sweep_once(&h.server).await.unwrap();
    drained(billing, payer).await;
    assert_eq!(abort().await.unwrap().status(), StatusCode::NOT_FOUND);
    assert_eq!(
        review(payer, worker, &bound).await.unwrap().status(),
        StatusCode::OK
    );
    drop(listener);
    h.close().await;
}
