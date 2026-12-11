//! The catalog and table storage through real listeners, signed as PyIceberg
//! signs: `execute-api` for catalog calls and `s3` for table files.

use std::time::{SystemTime, UNIX_EPOCH};

use axum::http::StatusCode;
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

mod lifecycle;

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

#[tokio::test(flavor = "multi_thread")]
async fn idempotency_replays_the_published_response_after_the_branch_advances() {
    let h = Harness::with_ci_key("iceberg").await;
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
    let first = text(request(body)).await;
    assert_eq!(first.0, StatusCode::OK, "{}", first.1);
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

    let (status, _) = call(&h, &key, Method::DELETE, &path, None).await;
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
    let changes = json!({"table-changes": [orders, stale_refunds]});
    let (status, refused) = call(&h, &key, Method::POST, &transaction, Some(changes)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    let (_, loaded) = call(&h, &key, Method::GET, &format!("{tables}/orders"), None).await;
    assert_eq!(loaded["metadata-location"], created[0]["metadata-location"]);

    let changes = json!({"table-changes": [orders, append(&created[1], 1, None)]});
    let (status, body) = call(&h, &key, Method::POST, &transaction, Some(changes)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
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
    let dir = std::path::PathBuf::from(std::env::var("CRAB_ICEBERG_DEMO_DIR").unwrap());
    let h = Harness::with_ci_key("iceberg").await;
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
    for branch in ["iceberg-demo", "main"] {
        println!("Commits on {branch}, newest first:");
        for message in history(&h, &alice, branch).await {
            println!("  {message}");
        }
    }
    h.close().await;
}
