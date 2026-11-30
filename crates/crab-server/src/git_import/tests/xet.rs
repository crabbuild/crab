use bytes::Bytes;
use crab_metadata::capsule_protocol::PointerCatalog;
use crab_storage::Store;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::wait_for_state;
use crate::tests::{
    git,
    http::Harness,
    xet::{SOURCE_FILE, UNRELATED_FILE, publish_history},
};

#[tokio::test(flavor = "multi_thread")]
async fn private_fork_publishes_only_verified_xet_dependencies_of_its_history() {
    let h = Harness::new_with_store_and_prefix(
        false,
        false,
        Store::new(Arc::new(object_store::memory::InMemory::new())),
        "fork-xet",
    )
    .await;
    h.initialize_directory().await;
    h.server
        .catalog()
        .unwrap()
        .mark_cell_ready(h.server.repositories.values()[0].id)
        .await
        .unwrap();
    let (organization, _, _) = crate::tests::http::organizations::bootstrap(&h).await;
    let alice = h.login().await;
    crate::tests::http::organizations::set_private_forks(&h, organization, &alice, true).await;
    let org = format!("/api/organizations/{organization}");
    let upstream: Value = h
        .write(
            Method::POST,
            &format!("{org}/repositories/creation"),
            &alice,
            json!({"request_id":Uuid::now_v7(),"name":"upstream","description":""}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let owner = upstream["owner"].as_str().unwrap();
    let source = h
        .server
        .repositories
        .get(&(owner.to_owned(), "upstream".into()))
        .unwrap();
    let layout = &source.layout;

    let pointer_text = SOURCE_FILE.pointer(SOURCE_FILE.content.len(), SOURCE_FILE.shard_hash);
    let mut catalog = PointerCatalog::new();
    SOURCE_FILE.stage(layout, &mut catalog).await;
    UNRELATED_FILE.stage(layout, &mut catalog).await;
    let xorb_path = layout.xorb_path(SOURCE_FILE.xorb_hash);
    let head = publish_history(
        layout,
        "refs/heads/main",
        git::history_with_blob(pointer_text.as_bytes()),
        catalog,
    )
    .await;
    layout.store().delete(&xorb_path).await.unwrap();

    let request = Uuid::now_v7();
    let session = h.json("/api/session", &alice).await;
    let response = h
        .http
        .post(format!("{}/api/repos/{owner}/upstream/forks", h.origin))
        .header("cookie", &alice)
        .header("origin", &h.origin)
        .header("x-csrf-token", session["csrf"].as_str().unwrap())
        .header("x-crab-repository-id", source.id.to_string())
        .json(&json!({"request_id":request,"name":"fork"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let status = format!("{org}/repositories/imports/git/{request}");
    wait_for_state(&h, &alice, &status, "failed").await;
    let (reserved, _) = h.server.catalog().unwrap().load().await.unwrap();
    assert!(reserved.repositories.iter().any(|record| {
        record.forked_from == Some(source.id)
            && record.application == crate::catalog::RepositoryApplicationState::GitImportPending
    }));
    assert!(
        h.server
            .repositories
            .get(&(owner.to_owned(), "fork".into()))
            .is_none()
    );
    layout
        .store()
        .put(&xorb_path, Bytes::from_static(SOURCE_FILE.xorb))
        .await
        .unwrap();
    h.write(Method::POST, &format!("{status}/resume"), &alice, json!({}))
        .await
        .error_for_status()
        .unwrap();
    wait_for_state(&h, &alice, &status, "succeeded").await;

    let fork = h
        .server
        .repositories
        .get(&(owner.to_owned(), "fork".into()))
        .unwrap();
    let view = fork.open_view().await.unwrap();
    assert_eq!(view.refs()["refs/heads/main"], head);
    let selected = view
        .pointer_catalog_lookup(
            &fork.layout,
            crab_metadata::capsule_protocol::MAX_CATALOG_BYTES,
        )
        .unwrap();
    let selected = selected
        .files(
            &fork.store,
            &[
                SOURCE_FILE.file_key.to_owned(),
                UNRELATED_FILE.file_key.to_owned(),
            ],
        )
        .await
        .unwrap();
    assert_eq!(selected.files().len(), 1);
    let crab_git::PointerKind::Crab(pointer) = crab_git::classify(pointer_text.as_bytes()) else {
        panic!("fixture must contain a native Crab pointer");
    };
    crab_read::verify_catalog_file_recipe(
        &fork.layout,
        &pointer,
        &selected.files()[SOURCE_FILE.file_key],
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    h.close().await;
}

const API: &str = "/api/repos/team/private";
const ASSET: &str = "61737365742e6d64";

async fn publish_browser_artifact(h: &Harness) -> String {
    let repository = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let layout = &repository.layout;
    let mut catalog = PointerCatalog::new();
    SOURCE_FILE.stage(layout, &mut catalog).await;
    UNRELATED_FILE
        .stage(layout, &mut PointerCatalog::new())
        .await;
    let asset = SOURCE_FILE.pointer(SOURCE_FILE.content.len(), UNRELATED_FILE.shard_hash);
    let wrong_size = SOURCE_FILE.pointer(SOURCE_FILE.content.len() + 1, SOURCE_FILE.shard_hash);
    let unlisted = UNRELATED_FILE.pointer(UNRELATED_FILE.content.len(), UNRELATED_FILE.shard_hash);
    let history = git::history_with_entries(&[
        ("asset.md", 0o100644, asset.as_bytes()),
        ("wrong-size", 0o100644, wrong_size.as_bytes()),
        ("unlisted", 0o100644, unlisted.as_bytes()),
    ]);
    publish_history(layout, "refs/heads/main", history, catalog).await
}

#[tokio::test(flavor = "multi_thread")]
async fn browser_crab_content_uses_the_committed_catalog_and_verifies_transfers() {
    use object_store::ObjectStoreExt;
    use reqwest::header;

    let h = Harness::new(false).await;
    let commit = publish_browser_artifact(&h).await;
    let alice = h.login().await;
    let get = |endpoint: &str, path: &str| {
        h.http
            .get(format!(
                "{}{API}/{endpoint}?rev={commit}&path_hex={path}",
                h.origin
            ))
            .header(header::COOKIE, &alice)
    };
    let preview: Value = get("file-preview", ASSET)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(preview["classification"], "CrabPointer");
    assert_eq!(preview["stored_size"], SOURCE_FILE.content.len());
    let url = format!(
        "{}{API}/crab-content?rev={commit}&path_hex={ASSET}",
        h.origin
    );
    let head = h
        .http
        .head(&url)
        .header(header::COOKIE, &alice)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(
        head.headers()[header::CONTENT_LENGTH],
        SOURCE_FILE.content.len().to_string()
    );
    assert_eq!(head.headers()[header::CACHE_CONTROL], "private, no-store");
    let etag = head.headers()[header::ETAG].clone();

    let partial = get("crab-content", ASSET)
        .header(header::RANGE, "bytes=3-8")
        .header(header::IF_RANGE, &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(partial.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        partial.headers()[header::CONTENT_RANGE],
        format!("bytes 3-8/{}", SOURCE_FILE.content.len())
    );
    assert_eq!(partial.bytes().await.unwrap(), &SOURCE_FILE.content[3..9]);
    let full = get("crab-content", ASSET)
        .header(header::RANGE, "bytes=3-8")
        .header(header::IF_RANGE, r#""stale""#)
        .send()
        .await
        .unwrap();
    assert_eq!(full.status(), StatusCode::OK);
    assert_eq!(
        full.headers()[header::CONTENT_DISPOSITION],
        "attachment; filename*=UTF-8''asset.md"
    );
    assert_eq!(full.bytes().await.unwrap(), SOURCE_FILE.content);
    assert_eq!(
        get("crab-content", ASSET)
            .header(header::RANGE, "bytes=10000-")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::RANGE_NOT_SATISFIABLE
    );
    assert_eq!(
        h.http.get(&url).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );

    // The unlisted artifact is present in physical storage. The Git pointer
    // and a hint cannot authorize it, and ranges cannot hide a size mismatch.
    for path in ["756e6c6973746564", "77726f6e672d73697a65"] {
        assert_eq!(
            get("crab-content", path)
                .header(header::RANGE, "bytes=3-8")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
    let repository = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    // Inject damage below Crab's immutable-object write path.
    repository
        .store
        .inner()
        .put(
            &repository.layout.xorb_path(SOURCE_FILE.xorb_hash),
            Bytes::from_static(b"invalid xorb").into(),
        )
        .await
        .unwrap();
    if let Ok(response) = get("crab-content", ASSET).send().await {
        assert!(response.bytes().await.is_err());
    }
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires agent-browser and the built embedded UI"]
async fn browser_previews_and_downloads_native_crab_artifacts() {
    let h = Harness::new(false).await;
    let commit = publish_browser_artifact(&h).await;
    let browser = crate::tests::http::browser::Browser::new("crab-content");
    browser
        .run(&[
            "open",
            &format!("{}/team/private/blob/main/asset.md", h.origin),
        ])
        .await;
    browser.sign_in().await;
    let download = "a[aria-label='Download Crab file']";
    browser.run(&["wait", download]).await;
    let href = browser.run(&["get", "attr", download, "href"]).await;
    assert_eq!(
        href.trim(),
        format!("{API}/crab-content?rev={commit}&path_hex={ASSET}&download=true")
    );
    browser.run(&["wait", "--text", "Raw pointer"]).await;
    browser
        .run(&[
            "find", "role", "button", "click", "--name", "Preview", "--exact",
        ])
        .await;
    browser
        .run(&[
            "wait",
            "--text",
            std::str::from_utf8(SOURCE_FILE.content).unwrap(),
        ])
        .await;
    let workspace = tempfile::tempdir().unwrap();
    let destination = workspace.path().join("received.md");
    browser
        .run(&["download", download, destination.to_str().unwrap()])
        .await;
    assert_eq!(std::fs::read(destination).unwrap(), SOURCE_FILE.content);
    drop(browser);
    h.close().await;
}
