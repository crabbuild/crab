use super::*;
use crate::iceberg::maintenance;

#[tokio::test(flavor = "multi_thread")]
async fn archived_repository_withholds_a_frozen_no_op_until_write_access_returns() {
    use crate::{
        auth::{Identity, Principal},
        iceberg::{
            Catalog, CatalogError,
            commit::{Built, Outcome},
            replay,
        },
        repository::settings::{load_lifecycle, replace_lifecycle},
    };

    let h = Harness::with_ci_key("iceberg-replay-access").await;
    let alice = h.login().await;
    let key = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    let prefix = catalog(&h, &s3, &key, "dev").await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let actor = Identity {
        issuer: h.server.auth.as_ref().unwrap().issuer().to_owned(),
        subject: "alice-id".into(),
        name: "Alice".into(),
    };
    let principal = Principal::table_maintenance(repo.id, actor.clone());
    let catalog = Catalog::open(h.server.clone(), &principal, &prefix)
        .await
        .unwrap();
    // Reserve a real maintenance job. A completed job must never get
    // another reservation after its replay files have been reclaimed.
    use crate::cells::repository::iceberg_maintenance as jobs;
    let cell = crate::app::repository_cell(&h.server, &repo).unwrap();
    let scope = maintenance::scope(&repo);
    cell.client
        .command::<jobs::Configure>(
            &cell.target,
            crate::app::mutation_identity().unwrap(),
            jobs::ConfigureInput {
                scope,
                actor: actor.clone(),
                retention: None,
                compact: true,
                reference: Some(catalog.reference.clone()),
            },
        )
        .await
        .unwrap();
    let claim = cell
        .client
        .command::<jobs::Claim>(
            &cell.target,
            crate::app::mutation_identity().unwrap(),
            jobs::ClaimInput {
                scope,
                lease: Uuid::now_v7(),
                reference: catalog.reference.clone(),
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    let id = replay::Key::maintenance(claim.id);
    let branch = catalog.branch().unwrap();
    let lifecycle = load_lifecycle(&h.server, &repo).await.unwrap();
    let result = catalog
        .publish_replayable(id, branch, &actor, async {
            // A no-op never goes through Git receive's final permission check.
            replace_lifecycle(&h.server, &repo, lifecycle.version, true)
                .await
                .unwrap();
            Ok(Built {
                commit: None,
                outcome: Outcome::Done,
            })
        })
        .await;
    assert!(matches!(result, Err(CatalogError::Forbidden(_))));
    let archived = load_lifecycle(&h.server, &repo).await.unwrap();
    replace_lifecycle(&h.server, &repo, archived.version, false)
        .await
        .unwrap();
    let retry = catalog
        .publish_replayable(id, branch, &actor, async {
            panic!("the saved result must be recovered without rebuilding")
        })
        .await
        .unwrap();
    assert!(matches!(retry, Outcome::Done));
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn browser_table_commands_pin_the_branch_and_replay_the_original_write() {
    assert_browser_commands(Harness::with_ci_key("iceberg-browser-commands").await).await;
}

async fn assert_browser_commands(h: Harness) {
    let alice = h.login().await;
    let key = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    catalog(&h, &s3, &key, "dev").await;
    let path = "/api/repos/team/private/tables";
    let view = format!("{path}?rev=dev");
    let initial = h.json(&view, &alice).await;
    let reference = initial["connection"]["reference"].clone();
    let command = |head: &Value, change: Value| {
        json!({
            "request_id": Uuid::now_v7(), "reference": reference,
            "expected_head": head, "change": change
        })
    };
    let namespace = command(
        &initial["commit"],
        json!({"kind":"create_namespace","namespace":"analytics"}),
    );
    for _ in 0..2 {
        h.write(Method::POST, path, &alice, namespace.clone())
            .await
            .error_for_status()
            .unwrap();
    }
    assert_eq!(
        history(&h, &alice, "dev").await[..2],
        ["Create Iceberg namespace analytics", "Put README.md"]
    );
    let create = |head: &Value| {
        command(
            head,
            json!({
                "kind":"create_table","namespace":"analytics","name":"events",
                "schema": create("events")["schema"]
            }),
        )
    };
    let stale = h
        .write(Method::POST, path, &alice, create(&initial["commit"]))
        .await;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    let namespace_head = h.json(&view, &alice).await["commit"].clone();
    h.write(Method::POST, path, &alice, create(&namespace_head))
        .await
        .error_for_status()
        .unwrap();
    let table_head = h.json(&view, &alice).await["commit"].clone();
    let edit = command(
        &table_head,
        json!({"kind":"evolve_schema","namespace":"analytics","name":"events",
        "patches":[{"op":"rename","id":2,"name":"event_name"},{"op":"add","name":"region","data_type":"string","required":false}]}),
    );
    let mut preview = edit.clone();
    preview["preview"] = json!(true);
    let checked: Value = h
        .write(Method::POST, path, &alice, preview.clone())
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(checked, json!({"schema_id":1,"committed":false}));
    assert_eq!(h.json(&view, &alice).await["commit"], table_head);
    for _ in 0..2 {
        h.write(Method::POST, path, &alice, edit.clone())
            .await
            .error_for_status()
            .unwrap();
    }
    assert_eq!(
        h.write(Method::POST, path, &alice, preview).await.status(),
        StatusCode::CONFLICT
    );
    let evolved = h
        .json(&format!("{view}&namespace=analytics&table=events"), &alice)
        .await;
    assert_eq!(
        evolved["table"]["schema"]["fields"][1]["name"],
        "event_name"
    );
    assert_eq!(evolved["table"]["schema"]["fields"][2]["id"], 3);
    let rename = command(
        &evolved["commit"],
        json!({
            "kind":"rename_table","namespace":"analytics","name":"events","destination":"renamed"
        }),
    );
    h.write(Method::POST, path, &alice, rename)
        .await
        .error_for_status()
        .unwrap();
    let renamed = h.json(&view, &alice).await["commit"].clone();
    let drop = command(
        &renamed,
        json!({
            "kind":"drop_table","namespace":"analytics","name":"renamed"
        }),
    );
    h.write(Method::POST, path, &alice, drop)
        .await
        .error_for_status()
        .unwrap();
    let original = h
        .json(
            &format!(
                "{path}?rev={}&namespace=analytics&table=events",
                table_head.as_str().unwrap()
            ),
            &alice,
        )
        .await;
    assert_eq!(original["table"]["schema"]["fields"][0]["name"], "id");
    assert_eq!(
        h.json(&format!("{view}&namespace=analytics"), &alice).await["tables"],
        json!([])
    );
    h.close().await;
}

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
async fn maintenance_finishes_another_repository_while_one_branch_is_busy() {
    use std::time::Duration;

    let h = Harness::with_ci_key("").await;
    h.add_repository("second").await;
    let alice = h.login().await;
    let key = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    let session = h.json("/api/session", &alice).await;
    for repo in h.server.repositories.values() {
        let name = &repo.config.name;
        let url = format!("{}/team/{name}/dev/README.md", s3.endpoint);
        let (status, body) = text(signed(&h, Method::PUT, &url, b"tables", &key)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        h.http
            .put(format!(
                "{}/api/repos/team/{name}/tables/maintenance",
                h.origin
            ))
            .header("cookie", &alice)
            .header("origin", &h.origin)
            .header("x-csrf-token", session["csrf"].as_str().unwrap())
            .header("x-crab-repository-id", repo.id.to_string())
            .json(&json!({"compact":true, "reference":"refs/heads/dev"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
    }
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let turn = h
        .server
        .iceberg
        .turn(repo.id, "refs/heads/dev", false)
        .await
        .unwrap();
    let worker = tokio::spawn(maintenance::run(h.server.clone()));
    let wait_for_result = |path: &'static str| {
        let h = &h;
        let alice = &alice;
        async move {
            tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    let view = h.json(path, alice).await;
                    if let Some(run) = view["history"].get(0) {
                        assert_eq!(run["compacted_files"], 0, "{view}");
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            })
            .await
            .unwrap();
        }
    };
    wait_for_result("/api/repos/team/second/tables/maintenance").await;
    let first = "/api/repos/team/private/tables/maintenance";
    let view = h.json(first, &alice).await;
    assert!(view["running_since_ms"].is_number(), "{view}");
    drop(turn);
    wait_for_result(first).await;
    h.server.cancellation.cancel();
    worker.await.unwrap().unwrap();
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
    assert_eq!(repo.default_ref().await.unwrap(), "refs/heads/main");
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
        json!({
            "reference":"refs/heads/dev",
            "retention":{"min_snapshots":1,"max_snapshot_age_hours":1}
        }),
    )
    .await
    .error_for_status()
    .unwrap();
    maintenance::run_repository(&h.server, &repo).await.unwrap();
    let view = h.json(path, &alice).await;
    assert_eq!(view["reference"], "refs/heads/dev");
    assert_eq!(repo.default_ref().await.unwrap(), "refs/heads/main");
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
    let page = "/api/repos/team/private/tables?namespace=analytics&table=events&snapshot_offset=2";
    let pinned = old["commit"].as_str().unwrap();
    let last = h.json(&format!("{page}&rev={pinned}"), &alice).await;
    assert_eq!(last["table"]["snapshots"][0]["id"], "1");
    for revision in ["dev", now["commit"].as_str().unwrap()] {
        let response = h
            .http
            .get(format!("{}{page}&rev={revision}", h.origin))
            .header("cookie", &alice)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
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
        Harness::with_ci_key_store("iceberg-lifecycle", fixture("iceberg-lifecycle")).await,
    )
    .await;
    assert_scheduled_expiration(
        Harness::with_ci_key_store("iceberg-expiration", fixture("iceberg-expiration")).await,
    )
    .await;
    assert_browser_commands(
        Harness::with_ci_key_store(
            "iceberg-browser-commands",
            fixture("iceberg-browser-commands"),
        )
        .await,
    )
    .await;
}
