//! The catalog and table storage through real listeners, signed as PyIceberg
//! signs: `execute-api` for catalog calls and `s3` for table files.

use std::time::{SystemTime, UNIX_EPOCH};

use axum::http::StatusCode;
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

mod lifecycle;
pub(super) mod preview;

use crate::tests::{
    http::Harness,
    s3::{Key, Listener, create_key, serve, signed, signed_for, text, xml_value},
};

/// A signed catalog request and its JSON answer, `Null` when empty.
async fn call(
    h: &Harness,
    key: &Key,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let url = format!("{}/api/iceberg/v1/{path}", h.origin);
    let body = body.map_or_else(Vec::new, |body| serde_json::to_vec(&body).unwrap());
    let (status, answer) = text(signed_for(h, "execute-api", method, &url, &body, key)).await;
    if answer.is_empty() {
        return (status, Value::Null);
    }
    let answer = serde_json::from_str(&answer).unwrap_or_else(|_| panic!("{status}: {answer}"));
    (status, answer)
}

/// Creates `branch` with an S3 write and binds a catalog to it.
async fn catalog(h: &Harness, s3: &Listener, key: &Key, branch: &str) -> String {
    let readme = format!("{}/team/private/{branch}/README.md", s3.endpoint);
    let (status, body) = text(signed(h, Method::PUT, &readme, b"tables\n", key)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let config = format!("config?warehouse=team/private/{branch}");
    let (status, config) = call(h, key, Method::GET, &config, None).await;
    assert_eq!(status, StatusCode::OK, "{config}");
    config["overrides"]["prefix"].as_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn catalog_pages_keep_the_first_commit_and_reject_other_scopes() {
    let h = Harness::with_ci_key("iceberg").await;
    let alice = h.login().await;
    let key = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    let prefix = catalog(&h, &s3, &key, "dev").await;
    let path = format!("{prefix}/namespaces");
    for name in ["a", "c"] {
        let (status, answer) = call(
            &h,
            &key,
            Method::POST,
            &path,
            Some(json!({"namespace": [name]})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }
    let (status, first) = call(
        &h,
        &key,
        Method::GET,
        &format!("{path}?pageToken=&pageSize=1"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["namespaces"], json!([["a"]]));
    let token = first["next-page-token"].as_str().unwrap();
    let (status, answer) = call(
        &h,
        &key,
        Method::POST,
        &path,
        Some(json!({"namespace": ["b"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (status, answer) = call(
        &h,
        &key,
        Method::GET,
        &format!("{path}/a/tables?pageToken={token}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    let (status, last) = call(
        &h,
        &key,
        Method::GET,
        &format!("{path}?pageToken={token}&pageSize=1"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{last}");
    assert_eq!(
        last,
        json!({"namespaces": [["c"]], "next-page-token": null})
    );
    let (status, all) = call(&h, &key, Method::GET, &format!("{path}?pageSize=1"), None).await;
    assert_eq!(status, StatusCode::OK, "{all}");
    assert_eq!(
        all,
        json!({"namespaces": [["a"], ["b"], ["c"]], "next-page-token": null})
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn browser_pages_stay_pinned_when_a_namespace_changes() {
    let h = Harness::with_ci_key("iceberg-browser-pages").await;
    let alice = h.login().await;
    let key = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    let prefix = catalog(&h, &s3, &key, "dev").await;
    let namespaces = format!("{prefix}/namespaces");
    for levels in [&["analytics"][..], &["analytics", "archive"], &["other"]] {
        let (status, answer) = call(
            &h,
            &key,
            Method::POST,
            &namespaces,
            Some(json!({"namespace": levels})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }
    let tables = format!("{namespaces}/analytics/tables");
    let (status, answer) = call(&h, &key, Method::POST, &tables, Some(create("events"))).await;
    assert_eq!(status, StatusCode::OK, "{answer}");

    let path = "/api/repos/team/private/tables?rev=dev";
    let browse = format!("{path}&namespace=analytics&limit=1");
    let first = h.json(&browse, &alice).await;
    assert_eq!(first["namespaces"], json!(["analytics.archive"]));
    assert_eq!(first["tables"], json!([]));
    let cursor = first["next_cursor"].as_str().unwrap();

    let (status, answer) = call(&h, &key, Method::POST, &tables, Some(create("backfill"))).await;
    assert_eq!(status, StatusCode::OK, "{answer}");

    let scoped = h
        .http
        .get(format!(
            "{}{path}&namespace=other&cursor={cursor}",
            h.origin
        ))
        .header(reqwest::header::COOKIE, &alice)
        .send()
        .await
        .unwrap();
    assert_eq!(scoped.status(), StatusCode::BAD_REQUEST);

    let last = h.json(&format!("{browse}&cursor={cursor}"), &alice).await;
    assert_eq!(last["commit"], first["commit"]);
    assert_eq!(last["tables"], json!(["events"]));
    assert!(last["next_cursor"].is_null());

    let detail = h
        .json(&format!("{path}&namespace=analytics&table=events"), &alice)
        .await;
    assert_ne!(detail["commit"], first["commit"]);
    assert_eq!(detail["table"]["name"], "analytics.events");
    assert_eq!(detail["namespaces"], json!([]));
    assert_eq!(detail["tables"], json!([]));
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn catalog_search_reuses_pinned_names_and_scopes_continuations() {
    use std::sync::Arc;

    use crab_storage::{Store, test_support::CountingObjectStore};

    let store = Arc::new(CountingObjectStore::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    let h = Harness::with_ci_key_store("iceberg-find", Store::new(store.clone())).await;
    let alice = h.login().await;
    let key = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    let prefix = catalog(&h, &s3, &key, "dev").await;
    let namespaces = format!("{prefix}/namespaces");
    for levels in [vec!["analytics"], vec!["analytics", "archive"]] {
        let folder = levels.join("%1F");
        let (status, answer) = call(
            &h,
            &key,
            Method::POST,
            &namespaces,
            Some(json!({"namespace": levels})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let tables = format!("{namespaces}/{folder}/tables");
        let (status, answer) = call(&h, &key, Method::POST, &tables, Some(create("events"))).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }
    let path = "/api/repos/team/private/tables";
    let head = h.json(&format!("{path}?rev=dev"), &alice).await;
    let commit = head["commit"].as_str().unwrap();
    let search = format!("{path}?rev={commit}&find=EVENT&limit=1");
    store.reset();
    let first = h.json(&search, &alice).await;
    assert_eq!(first["tables"], json!(["analytics.events"]));
    let repeat = h.json(&search, &alice).await;
    assert_eq!(repeat, first);
    // Search indexes Git names. Even a cold index must skip table metadata,
    // manifests and data files.
    assert!(
        store
            .requests()
            .iter()
            .all(|r| !r.location.contains("/tables/"))
    );
    let cursor = first["next_cursor"].as_str().unwrap();
    let tables = format!("{namespaces}/analytics/tables");
    let (status, answer) = call(&h, &key, Method::POST, &tables, Some(create("event_log"))).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let last = h.json(&format!("{search}&cursor={cursor}"), &alice).await;
    assert_eq!(last["tables"], json!(["analytics.archive.events"]));
    assert!(last["next_cursor"].is_null());
    let new_head = h.json(&format!("{path}?rev=dev"), &alice).await;
    let next = new_head["commit"].as_str().unwrap();
    let latest = h
        .json(&format!("{path}?rev={next}&find=event"), &alice)
        .await;
    assert_eq!(latest["tables"].as_array().unwrap().len(), 3);
    for params in [
        format!("rev={commit}&find=log&cursor={cursor}"),
        format!("rev={next}&find=event&cursor={cursor}"),
        format!("rev={commit}&find=event&namespace=analytics"),
        "rev=dev&find=event".into(),
    ] {
        let response = h
            .http
            .get(format!("{}{path}?{params}", h.origin))
            .header(reqwest::header::COOKIE, &alice)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn registration_adopts_only_verified_managed_metadata() {
    let h = Harness::with_ci_key("iceberg").await;
    let alice = h.login().await;
    let key = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    let prefix = catalog(&h, &s3, &key, "dev").await;
    let namespaces = format!("{prefix}/namespaces");
    let (status, answer) = call(
        &h,
        &key,
        Method::POST,
        &namespaces,
        Some(json!({"namespace": ["data"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let tables = format!("{namespaces}/data/tables");
    let mut request = create("imported");
    request["stage-create"] = json!(true);
    let (status, staged) = call(&h, &key, Method::POST, &tables, Some(request)).await;
    assert_eq!(status, StatusCode::OK, "{staged}");
    let root = staged["metadata"]["location"].as_str().unwrap();
    let register = format!("{namespaces}/data/register");
    let location = format!("{root}/metadata/00000-{}.metadata.json", Uuid::now_v7());
    let input = json!({"name": "imported", "metadata-location": location});
    let foreign = json!({
        "name": "imported",
        "metadata-location": format!("s3://external/{}/metadata/00000-{}.metadata.json", Uuid::now_v7(), Uuid::now_v7()),
    });
    let (status, answer) = call(&h, &key, Method::POST, &register, Some(foreign)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    // Registration bypasses the update builder. A forged retained
    // schema must not change the projection of historical files.
    let mut forged = staged["metadata"].clone();
    let mut next = forged["schemas"][0].clone();
    next["schema-id"] = json!(1);
    next["fields"][1]["initial-default"] = json!("retroactive");
    forged["schemas"].as_array_mut().unwrap().push(next);
    forged["current-schema-id"] = json!(1);
    forged["format-version"] = json!(3);
    forged["next-row-id"] = json!(0);
    let bad_location = format!("{root}/metadata/00000-{}.metadata.json", Uuid::now_v7());
    let url = bad_location.replacen("s3://", &format!("{}/", s3.endpoint), 1);
    let bytes = serde_json::to_vec(&forged).unwrap();
    let (status, answer) = text(signed(&h, Method::PUT, &url, &bytes, &key)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let browse = "/api/repos/team/private/tables?rev=dev&namespace=data";
    let before = h.json(browse, &alice).await;
    let (status, answer) = call(
        &h,
        &key,
        Method::POST,
        &register,
        Some(json!({
            "name":"imported","metadata-location":bad_location
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert!(
        answer["error"]["message"]
            .as_str()
            .unwrap()
            .contains("initial-default"),
        "{answer}"
    );
    assert!(before["commit"].is_string());
    assert_eq!(h.json(browse, &alice).await["commit"], before["commit"]);
    let url = location.replacen("s3://", &format!("{}/", s3.endpoint), 1);
    let bytes = serde_json::to_vec(&staged["metadata"]).unwrap();
    let (status, answer) = text(signed(&h, Method::PUT, &url, &bytes, &key)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (status, answer) = call(&h, &key, Method::POST, &register, Some(input.clone())).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["metadata-location"], location);
    let (status, loaded) = call(&h, &key, Method::GET, &format!("{tables}/imported"), None).await;
    assert_eq!(status, StatusCode::OK, "{loaded}");
    assert_eq!(loaded, answer);
    let (status, answer) = call(&h, &key, Method::POST, &register, Some(input)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
}

#[tokio::test(flavor = "multi_thread")]
async fn vended_credentials_scope_reads_and_writes_to_one_table() {
    use crate::tests::s3::signed_with;

    let h = Harness::with_ci_key("iceberg").await;
    let alice = h.login().await;
    let parent = create_key(&h, &alice, "write").await;
    let reader = create_key(&h, &alice, "read").await;
    let s3 = serve(&h).await;
    let prefix = catalog(&h, &s3, &parent, "dev").await;
    let namespaces = format!("{prefix}/namespaces");
    let (status, body) = call(
        &h,
        &parent,
        Method::POST,
        &namespaces,
        Some(json!({"namespace": ["data"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let tables = format!("{namespaces}/data/tables");
    let mut files = Vec::new();
    for name in ["events", "other"] {
        let (status, created) = call(&h, &parent, Method::POST, &tables, Some(create(name))).await;
        assert_eq!(status, StatusCode::OK, "{created}");
        let location = created["metadata"]["location"].as_str().unwrap();
        let root = location.replacen("s3://", &format!("{}/", s3.endpoint), 1);
        files.push(format!("{root}/data/part.parquet"));
    }
    let credential_path = format!("{tables}/events/credentials");
    for (parent_key, write_status) in [(&reader, StatusCode::FORBIDDEN), (&parent, StatusCode::OK)]
    {
        let (status, answer) = call(&h, parent_key, Method::GET, &credential_path, None).await;
        assert_eq!(status, StatusCode::OK);
        let config = &answer["storage-credentials"][0]["config"];
        let vended = Key {
            id: config["s3.access-key-id"].as_str().unwrap().to_owned(),
            secret: config["s3.secret-access-key"].as_str().unwrap().to_owned(),
        };
        let token = config["s3.session-token"].as_str().unwrap();
        let headers = [("x-amz-security-token", token)];
        let (status, _) = text(signed_with(
            &h,
            Method::PUT,
            &files[0],
            b"data",
            &vended,
            &headers,
        ))
        .await;
        assert_eq!(status, write_status);
        let (status, _) = text(signed_with(
            &h,
            Method::GET,
            &files[1],
            b"",
            &vended,
            &headers,
        ))
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = text(signed(&h, Method::GET, &files[0], b"", &vended)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = call(&h, &vended, Method::GET, &format!("{tables}/events"), None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        if parent_key.id == parent.id {
            let (status, body) = text(signed_with(
                &h,
                Method::GET,
                &files[0],
                b"",
                &vended,
                &headers,
            ))
            .await;
            assert_eq!((status, body.as_str()), (StatusCode::OK, "data"));
            let revoked = h
                .write(
                    Method::DELETE,
                    &format!("/api/s3-access-keys/{}", parent.id),
                    &alice,
                    Value::Null,
                )
                .await;
            assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
            let (status, _) = text(signed_with(
                &h,
                Method::GET,
                &files[0],
                b"",
                &vended,
                &headers,
            ))
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn views_keep_version_history_and_share_the_table_name_slot() {
    let h = Harness::with_ci_key("iceberg").await;
    let alice = h.login().await;
    let key = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    let prefix = catalog(&h, &s3, &key, "dev").await;
    let namespaces = format!("{prefix}/namespaces");
    let (status, body) = call(
        &h,
        &key,
        Method::POST,
        &namespaces,
        Some(json!({"namespace": ["data"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let views = format!("{namespaces}/data/views");
    let version = |sql| {
        json!({
            "version-id": 1, "timestamp-ms": 1000, "schema-id": -1, "summary": {},
            "representations": [{"type": "sql", "sql": sql, "dialect": "spark"}],
            "default-namespace": ["data"],
        })
    };
    let request = json!({
        "name": "events", "schema": create("events")["schema"], "properties": {},
        "view-version": version("SELECT 1 AS id"),
    });
    let (status, created) = call(&h, &key, Method::POST, &views, Some(request)).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let tables = format!("{namespaces}/data/tables");
    let (status, body) = call(&h, &key, Method::POST, &tables, Some(create("events"))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (status, listed) = call(
        &h,
        &key,
        Method::GET,
        &format!("{views}?pageToken=&pageSize=1"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(
        listed["identifiers"],
        json!([{"namespace": ["data"], "name": "events"}])
    );
    let (status, updated) = call(
        &h, &key, Method::POST, &format!("{views}/events"),
        Some(json!({
            "requirements": [{"type": "assert-view-uuid", "uuid": created["metadata"]["view-uuid"]}],
            "updates": [
                {"action": "add-schema", "schema": create("events")["schema"]},
                {"action": "add-view-version", "view-version": version("SELECT 2 AS id")},
                {"action": "set-current-view-version", "view-version-id": -1}
            ]
        })),
    ).await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["metadata"]["current-version-id"], 2);
    assert_eq!(updated["metadata"]["versions"].as_array().unwrap().len(), 2);
    assert_ne!(updated["metadata-location"], created["metadata-location"]);
    let (status, loaded) = call(&h, &key, Method::GET, &format!("{views}/events"), None).await;
    assert_eq!(status, StatusCode::OK, "{loaded}");
    assert_eq!(loaded, updated);
}

fn create(name: &str) -> Value {
    json!({
        "name": name,
        "schema": {"type": "struct", "schema-id": 0, "fields": [
            {"id": 1, "name": "id", "type": "long", "required": true},
            {"id": 2, "name": "event", "type": "string", "required": false}
        ]},
        "partition-spec": {"spec-id": 0, "fields": []},
        "write-order": {"order-id": 0, "fields": []},
        "properties": {"format-version": "2"}
    })
}

/// A table's commit adding snapshot `id` to `main`, which must be at
/// `expected`.
fn append(table: &Value, id: i64, expected: Option<i64>) -> Value {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let metadata = &table["metadata"];
    json!({
        "identifier": table["identifier"],
        "requirements": [
            {"type": "assert-table-uuid", "uuid": metadata["table-uuid"]},
            {"type": "assert-ref-snapshot-id", "ref": "main", "snapshot-id": expected}
        ],
        "updates": [
            {"action": "add-snapshot", "snapshot": {
                "snapshot-id": id,
                "parent-snapshot-id": expected,
                "sequence-number": id,
                "timestamp-ms": i64::try_from(now.as_millis()).unwrap(),
                "manifest-list": format!("{}/metadata/snap-{id}.avro", metadata["location"].as_str().unwrap()),
                "summary": {"operation": "append"},
                "schema-id": 0
            }},
            {"action": "set-snapshot-ref", "ref-name": "main", "type": "branch", "snapshot-id": id}
        ]
    })
}

/// Uploads a commit's manifest lists to table storage, as an engine does
/// before it commits.
async fn upload_manifests(h: &Harness, s3: &Listener, key: &Key, commit: &Value) {
    for update in commit["updates"].as_array().unwrap() {
        let Some(list) = update["snapshot"]["manifest-list"].as_str() else {
            continue;
        };
        let url = list.replacen("s3://", &format!("{}/", s3.endpoint), 1);
        let schema = apache_avro::Schema::parse_str(
            r#"{
            "type": "record", "name": "manifest_file", "fields": [
                {"name": "manifest_path", "type": "string"},
                {"name": "manifest_length", "type": "long"}
            ]
        }"#,
        )
        .unwrap();
        let mut writer = apache_avro::Writer::new(&schema, Vec::new());
        // An empty snapshot has a valid Avro list with no referenced manifests.
        writer.flush().unwrap();
        let content = writer.into_inner().unwrap();
        let (status, body) = text(signed(h, Method::PUT, &url, &content, key)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
}

/// The branch's newest commit messages.
async fn history(h: &Harness, cookie: &str, branch: &str) -> Vec<String> {
    let url = format!(
        "{}/api/repos/team/private/commits?rev=refs/heads/{branch}&limit=10",
        h.origin
    );
    let response = h.http.get(url).header("cookie", cookie).send().await;
    let history: Value = response.unwrap().json().await.unwrap();
    history["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["message"].as_str().unwrap().trim_end().to_owned())
        .collect()
}

#[tokio::test(start_paused = true)]
async fn timed_out_replays_never_report_a_definite_commit_conflict() {
    use axum::response::IntoResponse;

    let state = super::State::new(
        std::path::Path::new("."),
        &crate::server::capacity::for_test(),
    );
    let id = Uuid::now_v7();
    let branch = "refs/heads/dev";
    let _active = state.turn(id, branch, true).await.unwrap();
    let retry = state
        .turn(id, branch, true)
        .await
        .unwrap_err()
        .into_response();
    assert_eq!(retry.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(retry.headers()["retry-after"], "1");
    let new = state
        .turn(id, branch, false)
        .await
        .unwrap_err()
        .into_response();
    assert_eq!(new.status(), StatusCode::CONFLICT);
}

#[tokio::test(flavor = "multi_thread")]
async fn queued_appends_publish_once_and_later_requests_revalidate_the_snapshot() {
    use crab_storage::{Store, test_support::CountingObjectStore};
    use std::sync::Arc;

    let counter = Arc::new(CountingObjectStore::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    let h = Harness::with_ci_key_store("iceberg-queue", Store::new(counter.clone())).await;
    let alice = h.login().await;
    let key = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    let prefix = catalog(&h, &s3, &key, "dev").await;
    let namespaces = format!("{prefix}/namespaces");
    let tables = format!("{namespaces}/analytics/tables");
    let path = format!("{tables}/events");
    let (status, _) = call(
        &h,
        &key,
        Method::POST,
        &namespaces,
        Some(json!({"namespace":["analytics"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, mut table) = call(&h, &key, Method::POST, &tables, Some(create("events"))).await;
    assert_eq!(status, StatusCode::OK);
    table["identifier"] = json!({"namespace":["analytics"],"name":"events"});
    let first = append(&table, 1, None);
    upload_manifests(&h, &s3, &key, &first).await;
    let id = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap()
        .id;
    let state = &h.server.iceberg;
    let branch = "refs/heads/dev";
    let gate = state.turn(id, branch, false).await.unwrap();
    // Keep the queue alive for the later request as well.
    let queue = state.turns.lock().unwrap()[&(id, branch.to_owned())].clone();
    let baseline = Arc::strong_count(&queue);
    let release = async {
        // Queue both signed requests before either can publish.
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while Arc::strong_count(&queue) < baseline + 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        drop(gate);
    };
    let submit = || call(&h, &key, Method::POST, &path, Some(first.clone()));
    let (a, b, ()) = tokio::join!(submit(), submit(), release);
    let (ok, conflict) = if a.0 == StatusCode::OK {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(ok.0, StatusCode::OK, "{ok:?}");
    assert_eq!(conflict.0, StatusCode::CONFLICT, "{conflict:?}");
    assert!(
        conflict.1["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Concurrent commit"),
        "{conflict:?}"
    );
    let file = ok.1["metadata-location"]
        .as_str()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap();
    let reads = || {
        counter
            .requests()
            .iter()
            .filter(|r| r.location.ends_with(file))
            .count()
    };
    let before = reads();
    let (status, _) = submit().await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        reads() > before,
        "a later request must revalidate the current head"
    );
    assert_eq!(
        history(&h, &alice, "dev")
            .await
            .iter()
            .filter(|m| m.starts_with("Append to"))
            .count(),
        1
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn idempotency_replays_the_published_response_after_the_branch_advances() {
    use crab_storage::{
        Store,
        test_support::{CountingObjectStore, ObjectReadKind},
    };
    use object_store::ObjectStoreExt;
    use std::sync::Arc;

    let raw = Arc::new(object_store::memory::InMemory::new());
    let counter = Arc::new(CountingObjectStore::new(raw.clone()));
    let h = Harness::with_ci_key_store("iceberg", Store::new(counter.clone())).await;
    let alice = h.login().await;
    let key = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    let prefix = catalog(&h, &s3, &key, "dev").await;
    let url = format!("{}/api/iceberg/v1/{prefix}/namespaces", h.origin);
    let request_id = Uuid::now_v7().to_string();
    let request = |body: &[u8]| {
        crate::tests::s3::signed_client(
            &h.http,
            "execute-api",
            Method::POST,
            &url,
            body,
            &key,
            &[("idempotency-key", &request_id)],
        )
    };
    let body = br#"{"namespace":["initial"]}"#;
    let (a, b) = tokio::join!(text(request(body)), text(request(body)));
    let (first, concurrent) = if a.0 == StatusCode::OK {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(first.0, StatusCode::OK, "{}", first.1);
    let artifacts = counter
        .requests()
        .into_iter()
        .filter(|r| r.location.contains("/table-catalog-replay/") && r.kind != ObjectReadKind::Head)
        .collect::<Vec<_>>();
    // One verified PUT readback and at most one GET by the duplicate request.
    assert!((1..=2).contains(&artifacts.len()), "{artifacts:?}");
    if concurrent.0.is_success() {
        assert_eq!(first, concurrent);
    } else {
        assert_eq!(
            concurrent.0,
            StatusCode::SERVICE_UNAVAILABLE,
            "{concurrent:?}"
        );
    }
    let (status, next) = call(
        &h,
        &key,
        Method::POST,
        &format!("{prefix}/namespaces"),
        Some(json!({"namespace":["next"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{next}");
    assert_eq!(text(request(body)).await, first);
    assert_eq!(
        text(request(br#"{"namespace":["changed"]}"#)).await.0,
        StatusCode::BAD_REQUEST
    );
    // A replacement owner cannot trust a damaged replay file or rebuild
    // the original mutation against the new head.
    let path = object_store::path::Path::from(artifacts[0].location.as_str());
    raw.put(&path, "corrupt".into()).await.unwrap();
    assert_eq!(
        text(request(body)).await.0,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(
        history(&h, &alice, "dev").await[..3],
        [
            "Create Iceberg namespace next",
            "Create Iceberg namespace initial",
            "Put README.md",
        ]
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn catalog_changes_publish_commits_on_the_warehouse_branch() {
    let h = Harness::with_ci_key("iceberg").await;
    let alice = h.login().await;
    let key = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    let prefix = catalog(&h, &s3, &key, "dev").await;
    let id = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap()
        .id;
    assert!(prefix.starts_with(&id.simple().to_string()), "{prefix}");

    let namespaces = format!("{prefix}/namespaces");
    let analytics = json!({"namespace": ["analytics"], "properties": {"owner": "data"}});
    let (status, created) =
        call(&h, &key, Method::POST, &namespaces, Some(analytics.clone())).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["properties"]["owner"], "data");
    let (status, again) = call(&h, &key, Method::POST, &namespaces, Some(analytics)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{again}");
    assert_eq!(again["error"]["type"], "AlreadyExistsException");
    let (_, listed) = call(&h, &key, Method::GET, &namespaces, None).await;
    assert_eq!(listed["namespaces"], json!([["analytics"]]));

    let tables = format!("{prefix}/namespaces/analytics/tables");
    let (status, mut table) = call(&h, &key, Method::POST, &tables, Some(create("events"))).await;
    assert_eq!(status, StatusCode::OK, "{table}");
    let uuid = table["metadata"]["table-uuid"].as_str().unwrap().to_owned();
    let location = format!("s3://{}--tables/{uuid}", id.simple());
    assert_eq!(table["metadata"]["location"], location.as_str());
    let created_at = table["metadata-location"].as_str().unwrap().to_owned();
    assert!(created_at.starts_with(&format!("{location}/metadata/00000-")));
    table["identifier"] = json!({"namespace": ["analytics"], "name": "events"});

    // The pointer is a file on the branch, and the metadata it names is in
    // table storage.
    let pointer = format!(
        "{}/team/private/dev/.iceberg/analytics/events.json",
        s3.endpoint
    );
    let (status, body) = text(signed(&h, Method::GET, &pointer, b"", &key)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let pointer: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(pointer["metadata-location"], created_at.as_str());
    let stored = created_at.replacen("s3://", &format!("{}/", s3.endpoint), 1);
    let (status, body) = text(signed(&h, Method::GET, &stored, b"", &key)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains(&uuid), "{body}");

    // A snapshot commits only after its manifest list is in table storage.
    let path = format!("{tables}/events");
    let first = append(&table, 1, None);
    let (status, refused) = call(&h, &key, Method::POST, &path, Some(first.clone())).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("upload it first")
    );
    upload_manifests(&h, &s3, &key, &first).await;
    let (status, committed) = call(&h, &key, Method::POST, &path, Some(first)).await;
    assert_eq!(status, StatusCode::OK, "{committed}");
    assert_eq!(committed["metadata"]["current-snapshot-id"], 1);
    let appended_at = committed["metadata-location"].as_str().unwrap();
    assert!(appended_at.starts_with(&format!("{location}/metadata/00001-")));
    assert!(committed.get("config").is_none(), "{committed}");

    // A writer that read the table before the append fails and reloads.
    let stale = append(&table, 2, None);
    upload_manifests(&h, &s3, &key, &stale).await;
    // A writer can omit the parent without dropping its optimistic
    // requirement. It must still advance the sequence for the whole table.
    let mut rewind = append(&table, 2, Some(1));
    let snapshot = &mut rewind["updates"][0]["snapshot"];
    snapshot
        .as_object_mut()
        .unwrap()
        .remove("parent-snapshot-id");
    snapshot["sequence-number"] = json!(1);
    let (status, refused) = call(&h, &key, Method::POST, &path, Some(rewind)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("sequence number")
    );
    let (status, stale) = call(&h, &key, Method::POST, &path, Some(stale)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    assert_eq!(stale["error"]["type"], "CommitFailedException");

    let (status, loaded) = call(&h, &key, Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::OK, "{loaded}");
    assert_eq!(loaded["metadata-location"], appended_at);
    assert_eq!(
        loaded["metadata"]["metadata-log"][0]["metadata-file"],
        created_at.as_str()
    );
    assert_eq!(loaded["config"], json!({}));
    let (status, _) = call(&h, &key, Method::HEAD, &path, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let head = repo.ref_oid("refs/heads/dev").await.unwrap().unwrap();
    for query in [
        "purgeRequested=true",
        "purgeRequested=True",
        "purgeRequested=bad",
        "purgeRequested=false&purgeRequested=true",
    ] {
        let (status, error) =
            call(&h, &key, Method::DELETE, &format!("{path}?{query}"), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {error}");
        assert_eq!(error["error"]["type"], "BadRequestException");
    }
    let (_, retained) = call(&h, &key, Method::GET, &path, None).await;
    assert_eq!(retained["metadata-location"], appended_at);
    assert_eq!(repo.ref_oid("refs/heads/dev").await.unwrap(), Some(head));

    let (status, _) = call(
        &h,
        &key,
        Method::DELETE,
        &format!("{path}?purgeRequested=False"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, missing) = call(&h, &key, Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
    assert_eq!(missing["error"]["type"], "NoSuchTableException");
    // Dropping a table keeps its files for history and other refs.
    let (status, _) = text(signed(&h, Method::HEAD, &stored, b"", &key)).await;
    assert_eq!(status, StatusCode::OK);

    assert_eq!(
        history(&h, &alice, "dev").await[..5],
        [
            "Drop Iceberg table analytics.events",
            "Append to Iceberg table analytics.events",
            "Create Iceberg table analytics.events",
            "Create Iceberg namespace analytics",
            "Put README.md",
        ]
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn transactions_land_every_table_or_none() {
    let h = Harness::with_ci_key("iceberg").await;
    let alice = h.login().await;
    let key = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    let prefix = catalog(&h, &s3, &key, "dev").await;
    let namespace = json!({"namespace": ["sales"]});
    let namespaces = format!("{prefix}/namespaces");
    let (status, body) = call(&h, &key, Method::POST, &namespaces, Some(namespace)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let tables = format!("{prefix}/namespaces/sales/tables");
    let mut created = Vec::new();
    for name in ["orders", "refunds"] {
        let (status, mut table) = call(&h, &key, Method::POST, &tables, Some(create(name))).await;
        assert_eq!(status, StatusCode::OK, "{table}");
        table["identifier"] = json!({"namespace": ["sales"], "name": name});
        created.push(table);
    }

    let transaction = format!("{prefix}/transactions/commit");
    let orders = append(&created[0], 1, None);
    let stale_refunds = append(&created[1], 1, Some(7));
    upload_manifests(&h, &s3, &key, &orders).await;
    upload_manifests(&h, &s3, &key, &stale_refunds).await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let settings = "/api/repos/team/private/tables/maintenance";
    h.write(
        Method::PUT,
        settings,
        &alice,
        json!({"reference":"refs/heads/dev", "compact":true}),
    )
    .await
    .error_for_status()
    .unwrap();
    super::maintenance::run_repository(&h.server, &repo)
        .await
        .unwrap();
    let daily = h.json(settings, &alice).await["due_ms"].as_i64().unwrap();
    let uuid = created[0]["metadata"]["table-uuid"].as_str().unwrap();
    let metadata = repo.layout.table_path(&format!("{uuid}/metadata"));
    let head = repo.ref_oid("refs/heads/dev").await.unwrap().unwrap();
    let before = repo.store.list_prefix(&metadata).await.unwrap().len();
    assert!(before > 0);
    let changes = json!({"table-changes": [orders, stale_refunds]});
    let (status, refused) = call(&h, &key, Method::POST, &transaction, Some(changes)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(h.json(settings, &alice).await["due_ms"], daily);
    let (_, loaded) = call(&h, &key, Method::GET, &format!("{tables}/orders"), None).await;
    assert_eq!(loaded["metadata-location"], created[0]["metadata-location"]);
    assert_eq!(repo.ref_oid("refs/heads/dev").await.unwrap(), Some(head));
    assert_eq!(
        repo.store.list_prefix(&metadata).await.unwrap().len(),
        before
    );

    let changes = json!({"table-changes": [orders, append(&created[1], 1, None)]});
    let (status, body) = call(&h, &key, Method::POST, &transaction, Some(changes)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let scheduled = h.json(settings, &alice).await;
    assert!(scheduled["due_ms"].as_i64().unwrap() < daily, "{scheduled}");
    for name in ["orders", "refunds"] {
        let (_, loaded) = call(&h, &key, Method::GET, &format!("{tables}/{name}"), None).await;
        assert_eq!(loaded["metadata"]["current-snapshot-id"], 1, "{name}");
    }

    let rename = json!({
        "source": {"namespace": ["sales"], "name": "refunds"},
        "destination": {"namespace": ["sales"], "name": "returns"}
    });
    let renames = format!("{prefix}/tables/rename");
    let (status, body) = call(&h, &key, Method::POST, &renames, Some(rename)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (_, listed) = call(&h, &key, Method::GET, &tables, None).await;
    assert_eq!(
        listed["identifiers"],
        json!([
            {"namespace": ["sales"], "name": "orders"},
            {"namespace": ["sales"], "name": "returns"}
        ])
    );
    assert_eq!(
        history(&h, &alice, "dev").await[..2],
        [
            "Rename Iceberg table sales.refunds to sales.returns",
            "Commit 2 Iceberg tables",
        ]
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn catalog_requests_need_a_signature_and_write_access() {
    let h = Harness::with_ci_key("iceberg").await;
    let alice = h.login().await;
    let writer = create_key(&h, &alice, "write").await;
    let reader = create_key(&h, &alice, "read").await;
    let s3 = serve(&h).await;
    let config = format!(
        "{}/api/iceberg/v1/config?warehouse=team/private/dev",
        h.origin
    );
    let (status, body) = text(h.http.get(&config)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert!(body.contains("NotAuthorizedException"), "{body}");
    let forged = Key {
        id: writer.id.clone(),
        secret: "0".repeat(40),
    };
    let (status, body) = text(signed_for(
        &h,
        "execute-api",
        Method::GET,
        &config,
        b"",
        &forged,
    ))
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert!(body.contains("does not match"), "{body}");
    let (status, body) = call(
        &h,
        &writer,
        Method::GET,
        "config?warehouse=team/none/dev",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // The fixture protects main: only the repository's first branch may
    // create it, and catalog changes afterwards need a pull request.
    let main = catalog(&h, &s3, &writer, "main").await;
    let prefix = catalog(&h, &s3, &writer, "dev").await;
    let namespaces = format!("{prefix}/namespaces");
    let namespace = json!({"namespace": ["analytics"]});
    let (status, body) = call(
        &h,
        &reader,
        Method::POST,
        &namespaces,
        Some(namespace.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["type"], "ForbiddenException");
    let (status, body) = call(&h, &reader, Method::GET, &namespaces, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let namespaces = format!("{main}/namespaces");
    let (status, body) = call(&h, &writer, Method::POST, &namespaces, Some(namespace)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("protected"),
        "{body}"
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn table_storage_files_are_immutable() {
    let h = Harness::with_ci_key("iceberg").await;
    let alice = h.login().await;
    let writer = create_key(&h, &alice, "write").await;
    let reader = create_key(&h, &alice, "read").await;
    let s3 = serve(&h).await;
    let id = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap()
        .id;
    let bucket = format!("{}/{}--tables", s3.endpoint, id.simple());
    let table = uuid::Uuid::now_v7();
    let file = format!("{bucket}/{table}/data/part-0.parquet");

    let (status, body) = text(signed(&h, Method::PUT, &file, b"parquet bytes", &writer)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let response = signed(&h, Method::GET, &file, b"", &reader)
        .header("range", "bytes=0-6")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.bytes().await.unwrap().as_ref(), b"parquet");
    let (status, _) = text(signed(&h, Method::HEAD, &bucket, b"", &reader)).await;
    assert_eq!(status, StatusCode::OK);

    // A retried upload of the same bytes succeeds; nothing replaces or
    // deletes a table file.
    let (status, body) = text(signed(&h, Method::PUT, &file, b"parquet bytes", &writer)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = text(signed(&h, Method::PUT, &file, b"other bytes", &writer)).await;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED, "{body}");
    let (status, body) = text(signed(&h, Method::DELETE, &file, b"", &writer)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = text(signed(&h, Method::PUT, &file, b"parquet bytes", &reader)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let loose = format!("{bucket}/data/part-0.parquet");
    let (status, body) = text(signed(&h, Method::PUT, &loose, b"loose", &writer)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    // PyArrow uploads every file in parts; completing an upload writes the
    // file once, as a single request does.
    let parted = format!("{bucket}/{table}/metadata/snap-1.avro");
    for (content, expected) in [
        (&b"manifest list"[..], StatusCode::OK),
        (&b"other content"[..], StatusCode::PRECONDITION_FAILED),
    ] {
        let url = format!("{parted}?uploads");
        let (status, body) = text(signed(&h, Method::POST, &url, b"", &writer)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let upload = xml_value(&body, "UploadId");
        let url = format!("{parted}?partNumber=1&uploadId={upload}");
        let response = signed(&h, Method::PUT, &url, content, &writer)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let etag = response.headers()["etag"].to_str().unwrap().to_owned();
        let complete = format!(
            "<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>{etag}</ETag></Part></CompleteMultipartUpload>"
        );
        let url = format!("{parted}?uploadId={upload}");
        let (status, body) =
            text(signed(&h, Method::POST, &url, complete.as_bytes(), &writer)).await;
        assert_eq!(status, expected, "{body}");
    }
    let (status, body) = text(signed(&h, Method::GET, &parted, b"", &reader)).await;
    assert_eq!((status, body.as_str()), (StatusCode::OK, "manifest list"));

    for (query, expected) in [
        (
            format!("prefix={table}/"),
            format!("<Key>{table}/data/part-0.parquet</Key>"),
        ),
        (
            format!("prefix={table}/&delimiter=/"),
            format!("<Prefix>{table}/data/</Prefix>"),
        ),
        (
            format!("prefix={table}/data/"),
            "<Size>13</Size>".to_owned(),
        ),
    ] {
        let url = format!("{bucket}?list-type=2&{query}");
        let (status, body) = text(signed(&h, Method::GET, &url, b"", &reader)).await;
        assert_eq!(status, StatusCode::OK, "{query}: {body}");
        assert!(body.contains(&expected), "{query}: {body}");
    }
    let first = format!("{bucket}?list-type=2&max-keys=1&prefix={table}/&delimiter=/");
    let (status, body) = text(signed(&h, Method::GET, &first, b"", &reader)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains(&format!("<Prefix>{table}/data/</Prefix>")));
    let token = xml_value(&body, "NextContinuationToken");
    let next = format!("{first}&continuation-token={token}");
    let (status, body) = text(signed(&h, Method::GET, &next, b"", &reader)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains(&format!("<Prefix>{table}/metadata/</Prefix>")));
    assert!(!body.contains("NextContinuationToken"));
    for changed in [
        next.replace("&delimiter=/", ""),
        next.replace("prefix=", "prefix=other/"),
        format!("{next}x"),
    ] {
        let (status, body) = text(signed(&h, Method::GET, &changed, b"", &reader)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    let v1 = format!("{bucket}?max-keys=1&prefix={table}/&delimiter=/");
    let (status, body) = text(signed(&h, Method::GET, &v1, b"", &reader)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(xml_value(&body, "NextMarker"), format!("{table}/data/"));
    h.close().await;
}

/// Serves `tests/demo_iceberg.py` from memory until interrupted, then lists
/// the commits it made. Creates `main` before the `iceberg-demo` warehouse
/// branch, since only a repository's first branch may create its protected
/// `main`, and writes both endpoints and a write key to
/// `$CRAB_ICEBERG_DEMO_DIR/server.env`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "manual Iceberg demo server; never part of the production binary"]
async fn demo_server() {
    demo(Harness::with_ci_key("iceberg").await).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "disposable multi-replica Spark and DataFusion qualification"]
async fn fleet_demo_server() {
    let hosts = std::env::var("CRAB_ICEBERG_HOSTS")
        .map(|s| s.parse::<usize>().unwrap())
        .unwrap_or(3);
    assert!((2..=16).contains(&hosts));
    crate::server::peer_e2e_tests::query_cluster(&vec![4 << 30; hosts - 1], async |h, _| {
        demo(h).await
    })
    .await;
}

async fn demo(h: Harness) {
    let dir = std::path::PathBuf::from(std::env::var("CRAB_ICEBERG_DEMO_DIR").unwrap());
    let alice = h.login().await;
    let key = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    for branch in ["main", "iceberg-demo"] {
        catalog(&h, &s3, &key, branch).await;
    }
    let settings = dir.join("server.env");
    let env = format!(
        "SERVER={}\nS3={}\nAWS_ACCESS_KEY_ID={}\nAWS_SECRET_ACCESS_KEY={}\n",
        h.origin, s3.endpoint, key.id, key.secret
    );
    std::fs::write(&settings, env).unwrap();
    println!("Demo settings: {}", settings.display());
    tokio::signal::ctrl_c().await.unwrap();
    if h.server.iceberg.fleet.is_some() {
        let repo = h
            .server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
        let objects = repo
            .store
            .list_prefix(&repo.layout.read_retention_prefix())
            .await
            .unwrap();
        let active = crab_remote::repository_gc::reader_claims(&repo.layout, &objects, None)
            .await
            .unwrap();
        let bytes = objects.iter().map(|o| o.size).sum::<u64>();
        println!(
            "Fleet retention objects={} bytes={} active={}",
            objects.len(),
            bytes,
            active.len()
        );
        assert!(active.is_empty());
        let prefix = repo.layout.table_upload_prefix().join("shuffle-v1");
        let spills = repo.store.list_prefix(&prefix).await.unwrap();
        assert!(spills.is_empty(), "Unreclaimed external shuffle");
    }
    for branch in ["iceberg-demo", "main"] {
        println!("Commits on {branch}, newest first:");
        for message in history(&h, &alice, branch).await {
            println!("  {message}");
        }
    }
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn append_turns_require_write_access_and_isolate_branches_and_tables() {
    let h = Harness::with_ci_key("iceberg").await;
    let alice = h.login().await;
    let key = create_key(&h, &alice, "write").await;
    let reader = create_key(&h, &alice, "read").await;
    let s3 = serve(&h).await;
    let dev = catalog(&h, &s3, &key, "dev").await;
    let staging = catalog(&h, &s3, &key, "staging").await;
    let path = |prefix: &str, table: &str| {
        format!("{prefix}/namespaces/analytics/tables/{table}/append-turns")
    };
    let events = path(&dev, "events");
    assert_eq!(
        call(&h, &reader, Method::POST, &events, None).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, result) = call(&h, &key, Method::POST, &events, None).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let id = result["turn"].as_str().unwrap();
    let release = format!("{events}/{id}");
    let operations = "/api/repos/team/private/tables/operations";
    let activity = h.json(operations, &alice).await;
    assert_eq!(activity["append_turns"], 1);
    assert_eq!(activity["running_queries"], 0);
    assert_eq!(activity["queued_queries"], 0);
    assert_eq!(activity["awaiting_recovery"], 0);
    {
        use std::time::Duration;
        let blocked = call(&h, &key, Method::POST, &events, None);
        tokio::pin!(blocked);
        let verify = async {
            for other in [path(&staging, "events"), path(&dev, "visits")] {
                assert_eq!(
                    call(&h, &key, Method::POST, &other, None).await.0,
                    StatusCode::OK
                );
                assert_eq!(
                    call(&h, &key, Method::DELETE, &format!("{other}/{id}"), None)
                        .await
                        .0,
                    StatusCode::NO_CONTENT
                );
            }
        };
        tokio::select! {
            reply = &mut blocked => panic!("another scope released the turn: {reply:?}"),
            result = tokio::time::timeout(Duration::from_secs(10), verify) => result.unwrap(),
        }
        assert_eq!(
            call(&h, &key, Method::DELETE, &release, None).await.0,
            StatusCode::NO_CONTENT
        );
        let (status, next) = tokio::time::timeout(Duration::from_secs(5), blocked)
            .await
            .unwrap();
        assert_eq!(status, StatusCode::OK);
        assert_ne!(next["turn"], id);
        // Both unrelated grants survived the mismatched release. The
        // released grant itself was replaced by one waiting producer.
        assert_eq!(h.json(operations, &alice).await["append_turns"], 3);
    }
    drop(s3);
    h.close().await;
}
