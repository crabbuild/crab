use super::{Client, Harness, Method, StatusCode, Value, alice, file, header, serve};
use serde_json::json;

#[tokio::test]
async fn hub_ignores_root_patterns_with_request_rules_taking_precedence() {
    let h = Harness::with_ci_key("hub-ignore").await;
    let token = alice(&h).await;
    let listener = serve(&h).await;
    let hub = Client {
        h: &h,
        endpoint: &listener.endpoint,
        token: &token,
    };
    let (status, _) = hub
        .json(Method::POST, "/api/repos/create", json!({"name": "ignore"}))
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = hub
        .commit(
            "alice/ignore",
            &[
                header("Set upload rules"),
                file(
                    ".gitignore",
                    b"*.tmp\n!keep.tmp\nprivate/\n!private/keep.tmp\n",
                ),
                file("nested/.gitignore", b"*.txt\n"),
            ],
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let files = [
        "large.tmp",
        "keep.tmp",
        "private/keep.tmp",
        "nested/keep.txt",
    ]
    .map(|path| json!({"path": path, "size": 2 * 1024 * 1024, "sample": ""}));
    let mut upload = json!({"files": files});
    let route = "/api/models/alice/ignore/preupload/main";
    let (status, modes) = hub.json(Method::POST, route, upload.clone()).await;
    assert_eq!(status, StatusCode::OK, "{modes}");
    let flags = |modes: &Value| {
        modes["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|file| file["shouldIgnore"].as_bool().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(flags(&modes), [true, false, true, false]);
    upload["gitIgnore"] = json!("nested/*.txt");
    let (status, modes) = hub.json(Method::POST, route, upload).await;
    assert_eq!(status, StatusCode::OK, "{modes}");
    assert_eq!(flags(&modes), [false, false, false, true]);
    h.close().await;
}

#[tokio::test]
async fn hub_management_uses_native_visibility_rename_and_branch_policy() {
    let h = Harness::with_ci_key("hub-management").await;
    let token = alice(&h).await;
    let listener = serve(&h).await;
    let hub = Client {
        h: &h,
        endpoint: &listener.endpoint,
        token: &token,
    };
    let (status, _) = hub
        .json(
            Method::POST,
            "/api/repos/create",
            json!({"name": "managed"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let branch = "/api/models/alice/managed/branch/topic%2Fone";
    let (status, result) = hub.json(Method::POST, branch, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let (status, result) = hub.json(Method::DELETE, branch, Value::Null).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{result}");
    let (status, _) = hub
        .json(
            Method::DELETE,
            "/api/models/alice/managed/branch/main",
            Value::Null,
        )
        .await;
    assert!(status.is_client_error());

    let settings = "/api/models/alice/managed/settings";
    let anonymous = Client {
        h: &h,
        endpoint: &listener.endpoint,
        token: "",
    };
    let (status, _) = anonymous
        .json(Method::PUT, settings, json!({"visibility": "public"}))
        .await;
    assert!(status.is_client_error());
    let (status, result) = hub
        .json(Method::PUT, settings, json!({"visibility": "public"}))
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{result}");
    let (status, result) = hub
        .json(
            Method::POST,
            "/api/repos/move",
            json!({
                "type": "model", "fromRepo": "alice/managed", "toRepo": "alice/renamed"
            }),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{result}");
    let status = h
        .http
        .get(format!("{}/api/models/alice/renamed", listener.endpoint))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(status, StatusCode::OK);
    h.close().await;
}

#[tokio::test]
async fn hub_backfills_a_native_file_published_outside_the_hub() {
    use sha2::{Digest as _, Sha256};

    let h = Harness::with_ci_key("hub-backfill").await;
    let token = alice(&h).await;
    let listener = serve(&h).await;
    let hub = Client {
        h: &h,
        endpoint: &listener.endpoint,
        token: &token,
    };
    for name in ["old-source", "copy-target"] {
        let (status, _) = hub
            .json(Method::POST, "/api/repos/create", json!({"name": name}))
            .await;
        assert_eq!(status, StatusCode::OK);
    }
    let source = h
        .server
        .repositories
        .get(&("alice".to_owned(), "old-source".to_owned()))
        .unwrap();
    let fixture = &crate::tests::xet::SOURCE_FILE;
    let mut catalog = crab_metadata::capsule_protocol::PointerCatalog::new();
    fixture.stage(&source.layout, &mut catalog).await;
    let pointer = fixture.pointer(fixture.content.len(), fixture.shard_hash);
    let git =
        crate::tests::git::history_with_entries(&[("model.bin", 0o100644, pointer.as_bytes())]);
    let revision =
        crate::tests::xet::publish_history(&source.layout, "refs/heads/legacy", git, catalog).await;

    let response = hub
        .request(
            Method::POST,
            &format!("/api/models/alice/old-source/paths-info/{revision}"),
        )
        .form(&[("paths", "model.bin")])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let info: Value = response.json().await.unwrap();
    let sha = crate::huggingface::hub::hex(&Sha256::digest(fixture.content));
    assert_eq!(info[0]["lfs"]["oid"], sha);
    assert_eq!(info[0]["xetHash"], fixture.file_key);
    let (status, response) = hub
        .json(
            Method::POST,
            "/api/models/alice/old-source/lfs-files/duplicate",
            json!({"target": {"type": "model", "name": "alice/copy-target"},
               "files": [{"xetHash": fixture.file_key, "sha256": sha, "filename": "model.bin"}]}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let (status, result) = hub.commit("alice/copy-target", &[
        header("Copy an existing native file"),
        json!({"key": "lfsFile", "value": {"path": "model.bin", "algo": "sha256", "oid": sha}}),
    ]).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let content = hub
        .request(Method::GET, "/alice/copy-target/resolve/main/model.bin")
        .send()
        .await
        .unwrap();
    assert_eq!(content.status(), StatusCode::OK);
    assert_eq!(content.bytes().await.unwrap().as_ref(), fixture.content);
    h.close().await;
}

#[tokio::test]
async fn hub_pull_upload_leaves_the_base_branch_unchanged() {
    let h = Harness::with_ci_key("hub-pull-upload").await;
    let token = alice(&h).await;
    let listener = serve(&h).await;
    let hub = Client {
        h: &h,
        endpoint: &listener.endpoint,
        token: &token,
    };
    let (status, _) = hub
        .json(Method::POST, "/api/repos/create", json!({"name": "review"}))
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, base) = hub
        .json(Method::GET, "/api/models/alice/review", Value::Null)
        .await;
    let lines = [header("Review a new file"), file("review.txt", b"one")];
    let response = hub
        .request(
            Method::POST,
            "/api/models/alice/review/commit/main?create_pr=1",
        )
        .header(header::CONTENT_TYPE, "application/x-ndjson")
        .body(
            lines
                .iter()
                .map(|line| format!("{line}\n"))
                .collect::<String>(),
        )
        .send()
        .await
        .unwrap();
    let status = response.status();
    let info: Value = response.json().await.unwrap();
    assert_eq!(status, StatusCode::OK, "{info}");
    let number = info["pullRequestUrl"]
        .as_str()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap();
    let route = format!("/alice/review/resolve/refs%2Fpr%2F{number}/review.txt");
    let content = hub.request(Method::GET, &route).send().await.unwrap();
    assert_eq!(content.status(), StatusCode::OK);
    assert_eq!(content.bytes().await.unwrap().as_ref(), b"one");
    let (_, current) = hub
        .json(Method::GET, "/api/models/alice/review", Value::Null)
        .await;
    assert_eq!(base["sha"], current["sha"]);
    h.close().await;
}
