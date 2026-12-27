use super::*;
use crate::{
    cells::{
        directory::{IdentityKey, RegisterAccounts},
        organization::{Bootstrap, BootstrapInput},
    },
    tests::http::Harness,
};
use axum::http::{StatusCode, header};
use reqwest::Method;

mod asset_intervals;
mod audit;
mod automation;
mod codeowners;
mod creation;
mod issue_types;
mod logged_pushes;
mod managed_projection;
mod offboarding;
mod repositories;
mod repository_access;
mod review_workload;
mod team_hierarchy;

#[tokio::test]
#[ignore = "requires disposable PostgreSQL and Stripe test credentials"]
async fn stripe_checkout_uses_the_native_owner_session_and_meters_repository_downloads() {
    crate::tests::server::init_test_tracing();
    let root = std::path::PathBuf::from(std::env::var_os("CRAB_BILLING_TEST_SECRETS").unwrap());
    let h = Harness::with_billing(crate::BillingConfig {
        database_url_file: root.join("database-url"),
        stripe_key_file: root.join("stripe-key"),
        stripe_webhook_secret_file: root.join("webhook-secret"),
        stripe_account: std::env::var("CRAB_BILLING_TEST_ACCOUNT").unwrap(),
        public_url: "http://localhost:8788".parse().unwrap(),
    })
    .await;
    let (organization, _, _) = crate::tests::http::organizations::bootstrap(&h).await;
    let owner = h.login().await;
    let billing = format!("/api/organizations/{organization}/billing");
    let path = format!("{billing}/setup");
    let input = json!({"accepted_pilot_pricing": true});
    let missing_csrf = h
        .http
        .post(format!("{}{path}", h.origin))
        .header(header::COOKIE, &owner)
        .json(&input)
        .send()
        .await
        .unwrap();
    assert_eq!(missing_csrf.status(), StatusCode::FORBIDDEN);
    let checkout: serde_json::Value = h
        .write(Method::POST, &path, &owner, input)
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let url = url::Url::parse(checkout["url"].as_str().unwrap()).unwrap();
    assert_eq!(url.host_str(), Some("checkout.stripe.com"));
    let read_billing = |suffix: &str| {
        let url = format!("{}{billing}{suffix}", h.origin);
        let client = &h.http;
        let cookie = &owner;
        async move {
            let response = client
                .get(url)
                .header(header::COOKIE, cookie)
                .send()
                .await
                .unwrap();
            assert_eq!(
                response.headers()[header::CACHE_CONTROL],
                "private, no-store"
            );
            response
                .error_for_status()
                .unwrap()
                .json::<serde_json::Value>()
                .await
                .unwrap()
        }
    };
    assert_eq!(read_billing("").await["status"], "setup_pending");

    let created: serde_json::Value = h
        .write(
            Method::POST,
            &format!("/api/organizations/{organization}/repositories/creation"),
            &owner,
            json!({"request_id": Uuid::now_v7(), "name": "billing-meter", "description": "", "visibility": "private"}),
        )
        .await
        .error_for_status().unwrap().json().await.unwrap();
    let id: Uuid = serde_json::from_value(created["id"].clone()).unwrap();
    let namespace = created["owner"].as_str().unwrap();
    for path in [
        "/api/iceberg/v1/config".to_owned(),
        format!("/api/owners/{namespace}/package-registries"),
        format!("/pkg/{namespace}/registry/npm/package-name"),
        format!("/pkg/{namespace}/registry/pypi/simple/package-name"),
        format!("/pkg/{namespace}/registry/cargo/config.json"),
        format!("/v2/{namespace}/registry/manifests/latest"),
    ] {
        let response = h
            .http
            .get(format!("{}{path}", h.origin))
            .header(header::COOKIE, &owner)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
    let registry_write = h
        .write(
            Method::POST,
            &format!("/api/owners/{namespace}/package-registries"),
            &owner,
            json!({"name":"unqualified registry"}),
        )
        .await;
    assert_eq!(registry_write.status(), StatusCode::METHOD_NOT_ALLOWED);
    for suffix in ["tables", "tables/rows", "tables/maintenance"] {
        let response = h
            .http
            .get(format!(
                "{}/api/repos/{namespace}/billing-meter/{suffix}",
                h.origin
            ))
            .header(header::COOKIE, &owner)
            .send()
            .await
            .unwrap();
        assert!(response.status().is_client_error(), "{suffix}");
    }
    assert_eq!(
        h.json(&format!("/api/repositories/{id}/transfer"), &owner)
            .await["can_transfer"],
        false
    );
    let repository = h.server.repositories.by_id(id).unwrap();
    let payload = b"actual repository payload";
    let image = b"\x89PNG\r\n\x1a\nfixture";
    use sha2::{Digest, Sha256};
    let originals = b"original shared LFS object";
    let original_oid: [u8; 32] = Sha256::digest(originals).into();
    let lfs =
        crab_lfs::LfsObjectStore::new(repository.store.clone(), repository.layout.repo_prefix());
    lfs.put(&original_oid, bytes::Bytes::from_static(originals))
        .await
        .unwrap();
    let pointer = crab_git::LfsPointer {
        oid: original_oid,
        size: originals.len() as u64,
        extensions: Vec::new(),
    }
    .serialize();
    let history = crate::tests::git::history_with_entries(&[
        ("asset", 0o100644, payload.as_slice()),
        ("image.png", 0o100644, image.as_slice()),
        ("sample.parquet", 0o100644, payload.as_slice()),
        ("one.lfs", 0o100644, &pointer),
        ("two.lfs", 0o100644, &pointer),
    ]);
    let commit = crate::tests::xet::publish_history(
        &repository.layout,
        "refs/heads/main",
        history,
        crab_metadata::capsule_protocol::PointerCatalog::new(),
    )
    .await;
    let archive = h
        .http
        .get(format!(
            "{}/api/repos/{namespace}/billing-meter/archive?rev=main",
            h.origin
        ))
        .header(header::COOKIE, &owner)
        .header("x-crab-repository-id", id.to_string())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(&archive.headers()[header::CONTENT_TYPE], "application/zip");
    let body = archive.bytes().await.unwrap();
    assert!(body.starts_with(b"PK"));
    let database_url = std::fs::read_to_string(root.join("database-url")).unwrap();
    let pool = sqlx_postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(database_url.trim())
        .await
        .unwrap();
    let wait_for_delivery = |expected, export| {
        let billing = h.server.billing.as_ref().unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async move {
            loop {
                let bytes = billing
                    .deliveries(organization)
                    .await
                    .into_iter()
                    .filter(|a| a.source.repository == id && a.terminal && a.export == export)
                    .map(|a| a.confirmed_bytes)
                    .sum::<i64>();
                if bytes >= expected {
                    break bytes;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
    };
    let archive_bytes = body.len() as i64;
    assert_eq!(
        wait_for_delivery(archive_bytes, false).await.unwrap(),
        archive_bytes
    );
    let browser_download = |method, tail: &str| {
        h.http
            .request(
                method,
                format!("{}/api/repos/{namespace}/billing-meter/{tail}", h.origin),
            )
            .header(header::COOKIE, &owner)
            .header("x-crab-repository-id", id.to_string())
    };
    let blob = "blob?rev=main&path=asset";
    assert_eq!(
        browser_download(Method::HEAD, blob)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let range = browser_download(Method::GET, blob)
        .header(header::RANGE, "bytes=0-5")
        .send()
        .await
        .unwrap();
    assert_eq!(range.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(range.bytes().await.unwrap().as_ref(), &payload[..6]);
    let dataset = format!(
        "datasets/content/{commit}/git/{}.parquet",
        crate::api::encode_hex(b"sample.parquet")
    );
    for (tail, expected) in [
        (blob, payload.as_slice()),
        ("asset?rev=main&path=image.png", image.as_slice()),
        (dataset.as_str(), payload.as_slice()),
    ] {
        let bytes = browser_download(Method::GET, tail)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert_eq!(bytes.as_ref(), expected, "{tail}");
    }
    let browser_bytes = archive_bytes + (6 + payload.len() * 2 + image.len()) as i64;
    assert_eq!(
        wait_for_delivery(browser_bytes, false).await.unwrap(),
        browser_bytes
    );
    let usage = read_billing("/usage").await;
    assert_eq!(usage["items"][0]["repository"], json!(id));
    assert_eq!(usage["items"][0]["name"], "billing-meter");

    use crate::tests::s3::{create_key, serve, signed, text};
    let writer = create_key(&h, &owner, "write").await;
    let s3 = serve(&h).await;
    let table_path = format!(
        "{}/{}--tables/{}/data/part.parquet",
        s3.endpoint,
        id.simple(),
        Uuid::now_v7()
    );
    for (method, path) in [
        (Method::GET, table_path.clone()),
        (Method::PUT, table_path.clone()),
        (Method::POST, format!("{table_path}?uploads")),
    ] {
        let (status, body) = text(signed(&h, method, &path, b"", &writer)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert!(body.contains("NoSuchBucket"), "{body}");
    }
    let file = format!("{}/{namespace}/billing-meter/main/asset", s3.endpoint);
    let (status, body) = text(signed(&h, Method::GET, &file, b"", &writer)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, "actual repository payload");
    let expected_bytes = browser_bytes + body.len() as i64;
    assert_eq!(
        wait_for_delivery(expected_bytes, false).await.unwrap(),
        expected_bytes
    );
    let added = format!(
        "{}/{namespace}/billing-meter/main/retention-anchor",
        s3.endpoint
    );
    let (status, response) = text(signed(
        &h,
        Method::PUT,
        &added,
        b"numbered publication",
        &writer,
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");

    let backend = h.server.billing.as_ref().unwrap();
    let capture = tokio_util::sync::CancellationToken::new();
    backend
        .capture_retained_payloads(&h.server, &repository, &capture)
        .await
        .unwrap();
    let replacement = b"second shared LFS object";
    for name in ["one.lfs", "two.lfs"] {
        let url = format!("{}/{namespace}/billing-meter/main/{name}", s3.endpoint);
        let (status, response) = text(signed(&h, Method::PUT, &url, replacement, &writer)).await;
        assert_eq!(status, StatusCode::OK, "{response}");
    }
    // Both publications are already live at the origin before the sweep.
    // The intermediate frontier must come from the recorded activation.
    backend
        .capture_retained_payloads(&h.server, &repository, &capture)
        .await
        .unwrap();
    backend.capture_payloads(&h.server).await.unwrap();
    asset_intervals::verify_payload_intervals(
        backend,
        &repository,
        &original_oid,
        replacement,
        &pool,
    )
    .await;

    let asset = b"retained attachment fixture";
    let attachment = Uuid::now_v7();
    let asset_digest = format!("{:x}", Sha256::digest(asset));
    let csrf = h.json("/api/session", &owner).await;
    let repo_api = format!("/api/repos/{namespace}/billing-meter");
    let upload = |attachment: Uuid| {
        h.http
            .post(format!("{}{repo_api}/discussion-attachments", h.origin))
            .query(&[
                ("id", attachment.to_string()),
                ("name", "notes.txt".into()),
                ("size", asset.len().to_string()),
                ("sha256", asset_digest.clone()),
            ])
            .header(header::COOKIE, &owner)
            .header(header::ORIGIN, &h.origin)
            .header(header::CONTENT_TYPE, "text/plain")
            .header("x-csrf-token", csrf["csrf"].as_str().unwrap())
            .header("x-crab-repository-id", id.to_string())
            .body(asset.as_slice())
            .send()
    };
    let uploaded: serde_json::Value = upload(attachment)
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let link = uploaded["url"].as_str().unwrap();
    let receipts = async || {
        h.server
            .cells()
            .unwrap()
            .query::<crate::cells::billing::assets::Receipts>(
                crate::cells::Address::Billing,
                None,
                (id, 0, None),
            )
            .await
            .unwrap()
            .output
    };
    let routed = h.server.cells().unwrap().repository(id).unwrap();
    let before = routed
        .client
        .query::<crate::cells::repository::asset_retention::List>(id, None, 0)
        .await
        .unwrap()
        .output;
    assert!(before.receipts.is_empty());
    h.http.post(format!("{}{repo_api}/issues", h.origin))
        .header(header::COOKIE, &owner)
        .header(header::ORIGIN, &h.origin)
        .header("x-csrf-token", csrf["csrf"].as_str().unwrap())
        .header("x-crab-repository-id", id.to_string())
        .json(&json!({"request_id": Uuid::now_v7(), "title":"Usage fixture", "body": format!("[Notes]({link})")}))
        .send().await.unwrap().error_for_status().unwrap();
    upload(Uuid::now_v7())
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let object = crate::api::discussion_attachments::object_path(&repository, attachment);
    repository.store.delete(&object).await.unwrap();
    backend.capture_assets(&h.server).await.unwrap();
    let baseline_state =
        || {
            sqlx_core::query_as::query_as::<_, (Uuid, i64, bool)>(
            "SELECT id, head_sequence, completed_at IS NOT NULL FROM crab_billing_asset_baselines
             WHERE repository = $1 AND organization = $2",
        ).bind(id).bind(organization).fetch_one(&pool)
        };
    let (baseline, sequence, complete) = baseline_state().await.unwrap();
    assert_eq!((sequence, complete), (1, false));
    repository
        .store
        .put(&object, bytes::Bytes::from_static(asset))
        .await
        .unwrap();
    backend.capture_assets(&h.server).await.unwrap();
    assert_eq!(baseline_state().await.unwrap(), (baseline, 1, true));
    let captured = h
        .server
        .cells()
        .unwrap()
        .query::<crate::cells::billing::assets::Intervals>(
            crate::cells::Address::Billing,
            None,
            (baseline, sequence, None, false),
        )
        .await
        .unwrap()
        .output
        .into_iter()
        .map(|r| {
            (
                r.reference,
                r.object_key,
                r.metadata.sha256,
                r.metadata.encoded_bytes,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        captured,
        vec![(
            format!("discussion/{attachment}"),
            object.to_string(),
            asset_digest.clone(),
            asset.len() as i64
        )]
    );
    let first = receipts().await;
    let [receipt] = first.as_slice() else {
        panic!("The published attachment must have one mirrored receipt");
    };
    let record = &receipt.receipt;
    assert_eq!(
        record["asset"],
        json!({"kind":"discussion", "id": attachment})
    );
    assert_eq!(record["sha256"], asset_digest);
    assert_eq!(record["size"], asset.len() as u64);
    backend.capture_assets(&h.server).await.unwrap();
    assert_eq!(receipts().await, first);
    assert_eq!(baseline_state().await.unwrap(), (baseline, 1, true));
    asset_intervals::verify(&h, &repository, &owner, &commit, baseline).await;
    asset_intervals::verify_restoration(&h, &repository, &owner, baseline, &pool).await;
    let restored = h.server.repositories.by_id(id).unwrap();
    asset_intervals::verify_checkpoint_receipt(&h, &restored, None).await;
    let later = format!(
        "{}/{namespace}/billing-meter/main/after-checkpoint",
        s3.endpoint
    );
    let (status, response) = text(signed(
        &h,
        Method::PUT,
        &later,
        b"second checkpoint source",
        &writer,
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    asset_intervals::verify_checkpoint_receipt(
        &h,
        &restored,
        Some(asset_intervals::CheckpointFault::AfterWrite),
    )
    .await;
    backend.capture_payloads(&h.server).await.unwrap();
    asset_intervals::verify_checkpoint_replay(backend, &restored, &pool).await;
    let (status, response) = text(signed(
        &h,
        Method::PUT,
        &later,
        b"third checkpoint source",
        &writer,
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    asset_intervals::verify_checkpoint_receipt(
        &h,
        &restored,
        Some(asset_intervals::CheckpointFault::BeforeWrite),
    )
    .await;

    sqlx_core::query::query(
        "UPDATE crab_billing_accounts SET payment_ready = true,
                activated_at = floor(EXTRACT(epoch FROM statement_timestamp()))::bigint - 60
         WHERE organization = $1",
    )
    .bind(organization)
    .execute(&pool)
    .await
    .unwrap();
    backend.seed_service(organization).await;
    let dates: serde_json::Value = h
        .write(
            Method::POST,
            &format!("{billing}/cancel"),
            &owner,
            json!({}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        dates["export_ends_at"].as_i64().unwrap() - dates["cancellation_at"].as_i64().unwrap(),
        30 * 86_400
    );
    let deadlines = |ended: bool| {
        let pool = &pool;
        async move {
            sqlx_core::query::query(
                "UPDATE crab_billing_accounts SET
                    cancellation_at = floor(EXTRACT(epoch FROM statement_timestamp()))::bigint - 120,
                    export_ends_at = floor(EXTRACT(epoch FROM statement_timestamp()))::bigint + $2
                 WHERE organization = $1",
            ).bind(organization).bind(if ended { -60i64 } else { 600 })
                .execute(pool).await.unwrap();
            backend.seed_service(organization).await;
        }
    };
    deadlines(false).await;
    let overview = read_billing("").await;
    assert_eq!(overview["status"], "export");
    assert_eq!(
        overview["export_ends_at"].as_i64().unwrap()
            - overview["cancellation_at"].as_i64().unwrap(),
        720
    );
    let fetch_archive = || {
        h.http
            .get(format!("{}{repo_api}/archive?rev=main", h.origin))
            .header(header::COOKIE, &owner)
            .header("x-crab-repository-id", id.to_string())
            .send()
    };
    let exported = fetch_archive()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let (status, payload) = text(signed(&h, Method::GET, &file, b"", &writer)).await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert_eq!(payload, "actual repository payload");
    let export_bytes = (exported.len() + payload.len()) as i64;
    assert_eq!(
        wait_for_delivery(export_bytes, true).await.unwrap(),
        export_bytes
    );
    assert_eq!(read_billing("").await["export_download_gib"], "0.000");
    let mut totals = std::collections::BTreeMap::new();
    for a in backend
        .deliveries(organization)
        .await
        .into_iter()
        .filter(|a| a.source.repository == id && a.terminal && a.export)
    {
        let group = (
            a.surface.unwrap(),
            a.source.placement_generation.unwrap(),
            a.meter_revision.unwrap(),
        );
        *totals.entry(group).or_insert(0_i64) += a.confirmed_bytes;
    }
    let attributed: Vec<_> = totals
        .into_iter()
        .map(|((surface, placement, revision), bytes)| (surface, bytes, placement, revision))
        .collect();
    let placement = i64::try_from(restored.identity.placement_generation()).unwrap();
    assert_eq!(
        attributed,
        [
            ("browser".into(), exported.len() as i64, placement, 1),
            ("catalog_s3".into(), payload.len() as i64, placement, 1),
        ]
    );
    let (status, _) = text(signed(&h, Method::PUT, &file, b"read-only", &writer)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let denied_creation = h.write(
        Method::POST,
        &format!("/api/organizations/{organization}/repositories/creation"),
        &owner,
        json!({"request_id": Uuid::now_v7(), "name": "during-export", "description": "", "visibility": "private"}),
    ).await;
    assert_eq!(denied_creation.status(), StatusCode::FORBIDDEN);

    deadlines(true).await;
    let expired = fetch_archive().await.unwrap();
    assert_eq!(expired.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        expired.json::<serde_json::Value>().await.unwrap()["error"]["code"],
        "repository_export_expired"
    );
    let (status, denied) = text(signed(&h, Method::GET, &file, b"", &writer)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    assert!(denied.contains("AccessDenied"));
    assert_eq!(read_billing("").await["status"], "canceled");
    assert!(
        crab_write::capsule_protocol::open_root(&repository.layout)
            .await
            .is_ok()
    );

    pool.close().await;
    h.close().await;
}

#[tokio::test]
async fn billing_overview_requires_current_organization_owner() {
    let h = Harness::new(false).await;
    let (id, _, member) = crate::tests::http::organizations::bootstrap(&h).await;
    let owner = h.login().await;
    *h.provider.mode.lock().await = "member".into();
    let member_session = h.login().await;
    let root = format!("/api/organizations/{id}");
    h.write(
        Method::PUT,
        &format!("{root}/invitations/{member}"),
        &owner,
        json!({"version": 0, "role": "member"}),
    )
    .await
    .error_for_status()
    .unwrap();
    h.write(
        Method::POST,
        &format!("{root}/invitation"),
        &member_session,
        json!({"version": 1, "accept": true}),
    )
    .await
    .error_for_status()
    .unwrap();
    let billing = format!("{root}/billing");
    let url = format!("{}{billing}", h.origin);
    for session in ["", member_session.as_str()] {
        let response = h
            .http
            .get(&url)
            .header(header::COOKIE, session)
            .send()
            .await
            .unwrap();
        assert!(matches!(
            response.status(),
            StatusCode::UNAUTHORIZED | StatusCode::NOT_FOUND
        ));
    }
    let response = h
        .http
        .get(&url)
        .header(header::COOKIE, owner)
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.headers()[header::CACHE_CONTROL],
        "private, no-store"
    );
    assert_eq!(
        response.json::<serde_json::Value>().await.unwrap()["status"],
        "disabled"
    );
    h.close().await;
}

#[tokio::test]
async fn people_search_filters_current_profiles_roles_teams_and_invitation_status() {
    let h = Harness::new(false).await;
    let (id, alice_actor, bob_actor) = crate::tests::http::organizations::bootstrap(&h).await;
    let alice = h.login().await;
    let owned = h.json("/api/organizations", &alice).await;
    assert_eq!(owned["items"][0]["organization"]["id"], json!(id));
    assert_eq!(owned["items"][0]["actor"], json!(alice_actor));
    assert_eq!(owned["items"][0]["role"], "owner");
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    h.write(
        Method::POST,
        "/api/profile",
        &bob,
        json!({"request_id":Uuid::now_v7(),"handle":"bob","name":"Bob Engineer"}),
    )
    .await
    .error_for_status()
    .unwrap();
    let root = format!("/api/organizations/{id}");
    h.write(
        Method::PUT,
        &format!("{root}/invitations/{bob_actor}"),
        &alice,
        json!({"version":0,"role":"member"}),
    )
    .await
    .error_for_status()
    .unwrap();
    let pending = format!("{root}/invitations?status=pending&role=member&q=engineer");
    assert_eq!(
        h.json(&pending, &alice).await["items"][0]["invitation"]["recipient"],
        json!(bob_actor)
    );
    assert_eq!(
        h.json("/api/organizations", &bob).await["items"][0]["kind"],
        "invitation"
    );
    h.write(
        Method::POST,
        &format!("{root}/invitation"),
        &bob,
        json!({"version":1,"accept":true}),
    )
    .await
    .error_for_status()
    .unwrap();
    assert_eq!(h.json(&pending, &alice).await["items"], json!([]));
    let accepted = format!("{root}/invitations?status=accepted&q=bob");
    assert_eq!(
        h.json(&accepted, &alice).await["items"][0]["invitation"]["state"],
        "accepted"
    );

    let team = Uuid::now_v7();
    let commands = format!("{root}/teams/commands");
    h.write(Method::POST, &commands, &alice,
        json!({"request_id":team,"command":{"kind":"create","name":"Release","description":"","visibility":"secret"}}))
        .await.error_for_status().unwrap();
    let filtered = format!("{root}/members?role=member&team={team}&q=%40bob");
    assert_eq!(h.json(&filtered, &alice).await["items"], json!([]));
    assert_eq!(
        h.http
            .get(format!("{}{filtered}", h.origin))
            .header(header::COOKIE, &bob)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    h.write(Method::POST, &commands, &alice,
        json!({"request_id":Uuid::now_v7(),"command":{"kind":"member","team":team,"member":bob_actor,"version":0,"role":"member"}}))
        .await.error_for_status().unwrap();
    assert_eq!(
        h.json(&filtered, &bob).await["items"][0]["profile"]["handle"],
        "bob"
    );
    assert_eq!(
        h.json("/api/organizations", &bob).await["items"][0]["kind"],
        "member"
    );
    h.close().await;
}

#[tokio::test]
async fn invitations_require_consent_and_current_qualified_authority_without_repository_grants() {
    let h = Harness::new(false).await;
    let (id, alice_id, bob_id) = crate::tests::http::organizations::bootstrap(&h).await;
    let alice = h.login().await;
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    let root = format!("/api/organizations/{id}");
    let own = h.json(&root, &alice).await;
    assert_eq!(
        (own["actor"].clone(), own["role"].clone()),
        (json!(alice_id), json!("owner"))
    );
    assert_eq!(
        h.http
            .get(format!("{}{root}", h.origin))
            .header(header::COOKIE, &bob)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        h.write(
            Method::PUT,
            &format!("{root}/members/{bob_id}"),
            &alice,
            json!({"version":0,"role":"owner"})
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    let invite_path = format!("{root}/invitations/{bob_id}");
    let no_csrf = h
        .http
        .put(format!("{}{invite_path}", h.origin))
        .header(header::COOKIE, &alice)
        .json(&json!({"version":0,"role":"member"}))
        .send()
        .await
        .unwrap();
    assert_eq!(no_csrf.status(), StatusCode::FORBIDDEN);
    let offer = h
        .write(
            Method::PUT,
            &invite_path,
            &alice,
            json!({"version":0,"role":"member"}),
        )
        .await;
    assert_eq!(offer.status(), StatusCode::OK);
    let offer: Value = offer.json().await.unwrap();
    assert_eq!(offer["state"], "pending");
    assert_eq!(
        h.json(&format!("{root}/members"), &alice).await["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let recipient = h.json(&format!("{root}/invitation"), &bob).await;
    assert_eq!(recipient["invitation"], offer);
    assert_eq!(
        h.write(
            Method::POST,
            &format!("{root}/invitation"),
            &alice,
            json!({"version":1,"accept":true,"actor":bob_id})
        )
        .await
        .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let accepted = h
        .write(
            Method::POST,
            &format!("{root}/invitation"),
            &bob,
            json!({"version":1,"accept":true}),
        )
        .await;
    assert_eq!(accepted.status(), StatusCode::OK);
    assert_eq!(accepted.json::<Value>().await.unwrap()["state"], "accepted");
    let page = h.json(&format!("{root}/members?limit=1"), &alice).await;
    let cursor = page["next"].as_str().unwrap();
    assert_eq!(
        h.json(&format!("{root}/members?limit=1&after={cursor}"), &alice)
            .await["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let cross = h
        .http
        .get(format!(
            "{}{root}/invitations?limit=1&after={cursor}",
            h.origin
        ))
        .header(header::COOKIE, &alice)
        .send()
        .await
        .unwrap();
    assert_eq!(cross.status(), StatusCode::CONFLICT);
    assert_eq!(
        cross.json::<Value>().await.unwrap()["error"]["code"],
        "page_changed"
    );
    let members = h.json(&format!("{root}/members"), &bob).await;
    assert_eq!(
        (
            members["items"].as_array().unwrap().len(),
            members["can_manage"].clone()
        ),
        (2, json!(false))
    );
    assert!(
        members["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["profile"].is_null() && item.get("subject").is_none())
    );
    for recipient in [alice_id, Uuid::now_v7()] {
        assert_eq!(
            h.write(
                Method::PUT,
                &format!("{root}/invitations/{recipient}"),
                &bob,
                json!({"version":0,"role":"member"})
            )
            .await
            .status(),
            StatusCode::FORBIDDEN
        );
    }
    let existing_handle = h.json(&root, &alice).await["organization"]["handle"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        h.write(
            Method::PATCH,
            &root,
            &bob,
            json!({"version":3,"handle":existing_handle,"name":"Takeover","description":""})
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        h.write(
            Method::PUT,
            &format!("{root}/members/{bob_id}"),
            &alice,
            json!({"version":1,"role":"owner"})
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(h.json(&root, &bob).await["role"], "owner");
    // Organization ownership does not widen the catalog's repository authority.
    assert_eq!(
        h.write(
            Method::PUT,
            "/api/repos/team/private/members",
            &bob,
            json!({"expected_revision":1,"members":[]})
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        h.write(
            Method::DELETE,
            &format!("{root}/members/{bob_id}"),
            &alice,
            json!({"version":2})
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        h.http
            .get(format!("{}{root}/members", h.origin))
            .header(header::COOKIE, &bob)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let history = h.json(&format!("{root}/invitation"), &bob).await;
    assert!(history["organization"].is_null());
    assert_eq!(history["invitation"]["state"], "accepted");
    // Historical acceptance cannot regrant a removed membership.
    assert_eq!(
        h.write(
            Method::POST,
            &format!("{root}/invitation"),
            &bob,
            json!({"version":1,"accept":true})
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    h.close().await;
}

#[tokio::test]
async fn organization_accounts_are_issuer_qualified_and_git_tokens_cannot_manage_them() {
    let h = Harness::new(false).await;
    let (id, _, _) = crate::tests::http::organizations::bootstrap(&h).await;
    let alice = h.login().await;
    let root = format!("/api/organizations/{id}");
    assert_eq!(
        h.write(
            Method::PUT,
            &format!("{root}/invitations/{}", Uuid::now_v7()),
            &alice,
            json!({"version":0,"role":"member"})
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    let cells = h.server.cells().unwrap();
    let actors = cells
        .command::<RegisterAccounts>(
            Address::Directory,
            app::mutation_identity().unwrap(),
            vec![IdentityKey {
                issuer: "https://other-realm.invalid".into(),
                subject: "alice-id".into(),
            }],
        )
        .await
        .unwrap()
        .output;
    let other = Uuid::now_v7();
    cells
        .initialize(Address::Organization(other))
        .await
        .unwrap();
    cells
        .command::<Bootstrap>(
            Address::Organization(other),
            app::mutation_identity().unwrap(),
            BootstrapInput {
                actor: actors[0],
                handle: crate::catalog::derive_organization_handle("other-realm", other),
                name: "Other realm".into(),
                description: String::new(),
                website: String::new(),
                email: String::new(),
                location: String::new(),
                avatar: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        h.http
            .get(format!("{}/api/organizations/{other}", h.origin))
            .header(header::COOKIE, &alice)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let token = h
        .write(
            Method::POST,
            "/api/git-token",
            &alice,
            json!({"owner":"team","repository":"private","access":"write"}),
        )
        .await
        .json::<Value>()
        .await
        .unwrap();
    for path in [
        root.clone(),
        format!("{root}/invitation"),
        format!("{root}/members"),
    ] {
        let response = h
            .http
            .get(format!("{}{path}", h.origin))
            .basic_auth("crab", token["token"].as_str())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    let current = h.json(&root, &alice).await["organization"].clone();
    let revision = current["version"].clone();
    assert_eq!(
        h.write(
            Method::PATCH,
            &root,
            &alice,
            json!({
                "version": revision,
                "handle": current["handle"],
                "name": "Organization renamed",
                "description": "Native metadata",
                "website": "https://crab.build",
                "email": "hello@crab.build",
                "location": "San Francisco"
            })
        )
        .await
        .status(),
        StatusCode::OK
    );
    let updated = h.json(&root, &alice).await["organization"].clone();
    assert_eq!(updated["name"], "Organization renamed");
    assert_eq!(updated["website"], "https://crab.build");
    assert_eq!(updated["email"], "hello@crab.build");
    assert_eq!(updated["location"], "San Francisco");
    h.close().await;
}

#[cfg(unix)]
mod browser;

mod rulesets;
