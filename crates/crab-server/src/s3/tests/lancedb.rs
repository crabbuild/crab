use std::process::Stdio;

use tokio::io::AsyncWriteExt;

use super::*;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Python with LanceDB, pyarrow and requests"]
async fn lancedb_on_private_account_listener() {
    qualify("qualify_lancedb_s3.py").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Python with pylance, lance-namespace, pyarrow and requests"]
async fn private_lance_catalog_pins_the_declared_version() {
    qualify("qualify_lance_catalog.py").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the Lance reader, Python with LanceDB, pylance, pyarrow, requests and Playwright Chromium"]
async fn lancedb_transaction_publishes_one_commit() {
    qualify("qualify_lance_commit.py").await;
}

async fn qualify(script: &str) {
    // Verified LFS ranges require the same stable target identity during
    // staging and publication, including with the in-memory test transport.
    let store =
        crab_storage::Store::new(std::sync::Arc::new(object_store::memory::InMemory::new()))
            .with_target_identity(*blake3::hash(uuid::Uuid::now_v7().as_bytes()).as_bytes());
    let h = Harness::with_ci_key_store("s3-lance", store).await;
    let organization = organization_repository(&h).await;
    let cookie = h.login().await;
    let writer = create_key(&h, &cookie, "write").await;
    let reader = create_key(&h, &cookie, "read").await;
    let s3 = serve(&h).await;
    // Required reviews apply after the initial branch creation.
    let main = format!("{}/team/private/main/README.md", s3.endpoint);
    let response = signed(&h, Method::PUT, &main, b"protected", &writer)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let scratch = tempfile::tempdir().unwrap();
    let mut python = tokio::process::Command::new("python");
    python.env_clear();
    // The temporary HOME cannot resolve Playwright's preinstalled browser cache.
    if let Some(path) = std::env::var_os("PLAYWRIGHT_BROWSERS_PATH") {
        python.env("PLAYWRIGHT_BROWSERS_PATH", path);
    }
    let mut client = python
        .arg("-B")
        .arg(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../crab/scripts/e2e")
                .join(script),
        )
        .current_dir(scratch.path())
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", scratch.path())
        .env("TMPDIR", scratch.path())
        .env("AWS_EC2_METADATA_DISABLED", "true")
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    // Secrets only travel through the pipe. The report contains aggregate counts.
    let config = json!({
        "origin": h.origin, "endpoint": s3.endpoint, "organization": organization,
        "repository": h.server.repositories.values()[0].id, "cookie": cookie, "write": [writer.id, writer.secret], "read": [reader.id, reader.secret],
    });
    let mut input = client.stdin.take().unwrap();
    input
        .write_all(config.to_string().as_bytes())
        .await
        .unwrap();
    drop(input);
    let status = client.wait().await.unwrap();
    h.close().await;
    assert!(status.success());
}
