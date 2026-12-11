use super::*;
use crate::iceberg::maintenance;

#[tokio::test(flavor = "multi_thread")]
async fn repository_browser_reads_pinned_table_files_after_rename_and_transfer() {
    assert_rename_and_transfer(Harness::with_ci_key("iceberg-browser").await).await;
}

async fn assert_rename_and_transfer(h: Harness) {
    let alice = h.login().await;
    let key = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    let prefix = catalog(&h, &s3, &key, "dev").await;
    let (status, _) = call(
        &h,
        &key,
        Method::POST,
        &format!("{prefix}/namespaces"),
        Some(json!({"namespace":["analytics"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, mut table) = call(
        &h,
        &key,
        Method::POST,
        &format!("{prefix}/namespaces/analytics/tables"),
        Some(create("events")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{table}");
    table["identifier"] = json!({"namespace":["analytics"],"name":"events"});
    // Java Iceberg snapshot IDs are wider than JavaScript's safe integer.
    let snapshot = 9_007_199_254_740_993_i64;
    let data = append(&table, snapshot, None);
    upload_manifests(&h, &s3, &key, &data).await;
    let snapshot_path = data["updates"][0]["snapshot"]["manifest-list"]
        .as_str()
        .unwrap()
        .replacen("s3://", &format!("{}/", s3.endpoint), 1);
    let (status, answer) = call(
        &h,
        &key,
        Method::POST,
        &format!("{prefix}/namespaces/analytics/tables/events"),
        Some(data),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let before = h
        .json(
            "/api/repos/team/private/tables?rev=dev&namespace=analytics&table=events",
            &alice,
        )
        .await;
    assert_eq!(before["table"]["current_snapshot"], snapshot.to_string());
    assert_eq!(before["table"]["schema"]["fields"][0]["name"], "id");
    assert_eq!(
        before["connection"]["warehouse"],
        "team/private/refs/heads/dev"
    );

    let persisted_list = signed(&h, Method::GET, &snapshot_path, b"", &key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let repository = h.server.repositories.values()[0].id;
    h.server
        .catalog()
        .unwrap()
        .mark_cell_ready(repository)
        .await
        .unwrap();
    h.write(
        Method::PUT,
        &format!("/api/repositories/{repository}/name"),
        &alice,
        json!({"name":"renamed","version":0,"request_id":Uuid::now_v7()}),
    )
    .await
    .error_for_status()
    .unwrap();
    let revision = before["commit"].as_str().unwrap();
    let after = h
        .json(
            &format!(
                "/api/repos/team/renamed/tables?rev={revision}&namespace=analytics&table=events"
            ),
            &alice,
        )
        .await;
    assert_eq!(after["table"], before["table"]);
    assert_eq!(
        after["connection"]["warehouse"],
        format!("team/renamed/{revision}")
    );
    let (status, bytes) = text(signed(&h, Method::HEAD, &snapshot_path, b"", &key)).await;
    assert_eq!(status, StatusCode::OK, "{bytes}");

    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    h.write(
        Method::POST,
        "/api/profile",
        &bob,
        json!({"request_id":Uuid::now_v7(), "handle":"bob", "name":"Bob"}),
    )
    .await
    .error_for_status()
    .unwrap();
    let offered: Value = h.write(
        Method::POST, &format!("/api/repositories/{repository}/transfer"), &alice,
        json!({"request_id":Uuid::now_v7(),"recipient":{"kind":"account","handle":"bob"},"version":1,"name":"moved"}),
    ).await.error_for_status().unwrap().json().await.unwrap();
    assert_eq!(offered["state"], "pending");
    let transfer = offered["id"].as_str().unwrap();
    let accepted: Value = h
        .write(
            Method::PUT,
            &format!("/api/repository-transfers/{transfer}"),
            &bob,
            json!({"decision":"accept"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(accepted["state"], "accepted");
    let moved = h
        .json(
            &format!("/api/repos/bob/moved/tables?rev={revision}&namespace=analytics&table=events"),
            &bob,
        )
        .await;
    assert_eq!(moved["table"], before["table"]);
    let bob_key = create_key(&h, &bob, "read").await;
    let moved_list = signed(&h, Method::GET, &snapshot_path, b"", &bob_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(moved_list, persisted_list);

    let mut mode = h.provider.mode.lock().await;
    *mode = "outsider".into();
    drop(mode);
    let outsider = h.login().await;
    let response = h
        .http
        .get(format!(
            "{}/api/repos/bob/moved/tables?rev={revision}",
            h.origin
        ))
        .header("cookie", outsider)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn scheduled_expiration_keeps_iceberg_refs_and_prior_git_snapshots() {
    assert_scheduled_expiration(Harness::with_ci_key("iceberg-expiration").await).await;
}

async fn assert_scheduled_expiration(h: Harness) {
    let alice = h.login().await;
    let key = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    catalog(&h, &s3, &key, "main").await;
    let prefix = catalog(&h, &s3, &key, "dev").await;
    let namespace = format!("{prefix}/namespaces/analytics");
    let (status, namespace_result) = call(
        &h,
        &key,
        Method::POST,
        &format!("{prefix}/namespaces"),
        Some(json!({"namespace":["analytics"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{namespace_result}");
    let tables = format!("{namespace}/tables");
    let (status, mut table) = call(&h, &key, Method::POST, &tables, Some(create("events"))).await;
    assert_eq!(status, StatusCode::OK, "{table}");
    table["identifier"] = json!({"namespace":["analytics"],"name":"events"});
    let table_path = format!("{tables}/events");
    for (id, parent) in [(1, None), (2, Some(1)), (3, Some(2))] {
        let mut data = append(&table, id, parent);
        let now = data["updates"][0]["snapshot"]["timestamp-ms"]
            .as_i64()
            .unwrap();
        data["updates"][0]["snapshot"]["timestamp-ms"] = json!(now - 3 * 60 * 60 * 1000 + id);
        if id == 2 {
            data["updates"].as_array_mut().unwrap().push(json!({
                "action":"set-snapshot-ref", "ref-name":"regulatory", "type":"tag", "snapshot-id":2
            }));
        }
        upload_manifests(&h, &s3, &key, &data).await;
        let (status, answer) = call(&h, &key, Method::POST, &table_path, Some(data)).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }
    let repo = h.server.repositories.values()[0].clone();
    let before = repo.ref_oid("refs/heads/dev").await.unwrap().unwrap();
    // Keep the fixture's protected main branch. Admins can select an ordinary
    // branch as default through the same operation used by repository settings.
    h.write(
        Method::PATCH,
        "/api/repos/team/private/settings/default-branch",
        &alice,
        json!({"name":"dev","expected_head":"refs/heads/main","expected_oid":before}),
    )
    .await
    .error_for_status()
    .unwrap();
    let token: Value = h
        .write(
            Method::POST,
            "/api/git-token",
            &alice,
            json!({"owner":"team","repository":"private","access":"write"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut remote = url::Url::parse(&format!("{}/git/team/private.git", h.origin)).unwrap();
    remote.set_username("crab").unwrap();
    remote.set_password(token["token"].as_str()).unwrap();
    let checkout = tempfile::tempdir().unwrap();
    crate::tests::git::success(checkout.path(), &["init", "-q"]).await;
    crate::tests::git::success(
        checkout.path(),
        &["fetch", remote.as_str(), "refs/heads/dev"],
    )
    .await;
    crate::tests::git::success(
        checkout.path(),
        &["push", remote.as_str(), "FETCH_HEAD:refs/tags/keep"],
    )
    .await;
    assert_eq!(repo.ref_oid("refs/tags/keep").await.unwrap(), Some(before));
    let path = "/api/repos/team/private/tables/maintenance";
    h.write(
        Method::PUT,
        path,
        &alice,
        json!({"retention":{"min_snapshots":1,"max_snapshot_age_hours":1}}),
    )
    .await
    .error_for_status()
    .unwrap();
    maintenance::run_repository(&h.server, &repo).await.unwrap();
    let view = h.json(path, &alice).await;
    assert_eq!(view["history"][0]["expired_snapshots"], 1, "{view}");
    assert_eq!(view["history"][0]["reference"], "refs/heads/dev");
    let now = h
        .json(
            "/api/repos/team/private/tables?rev=dev&namespace=analytics&table=events",
            &alice,
        )
        .await;
    let old = h
        .json(
            "/api/repos/team/private/tables?rev=refs/tags/keep&namespace=analytics&table=events",
            &alice,
        )
        .await;
    assert_eq!(now["table"]["snapshot_count"], 2);
    assert_eq!(old["table"]["snapshot_count"], 3);
    assert_eq!(now["table"]["snapshots"][1]["id"], "2");
    assert_eq!(
        history(&h, &alice, "dev").await[0],
        "Expire Iceberg snapshots"
    );
    let after = repo.ref_oid("refs/heads/dev").await.unwrap();
    maintenance::run_repository(&h.server, &repo).await.unwrap();
    assert_eq!(repo.ref_oid("refs/heads/dev").await.unwrap(), after);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires an isolated RustFS bucket"]
async fn rustfs_table_lifecycle_preserves_file_access() {
    let fixture = crate::tests::http::rustfs_store;
    assert_rename_and_transfer(
        Harness::with_ci_key_store("iceberg-lifecycle", None, fixture("iceberg-lifecycle")).await,
    )
    .await;
    assert_scheduled_expiration(
        Harness::with_ci_key_store("iceberg-expiration", None, fixture("iceberg-expiration")).await,
    )
    .await;
}
