use std::{process::Stdio, time::Duration};

use axum::http::header;
use futures_util::FutureExt;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
};

use super::process::{
    ProcessFixture, get_session, git, git_authenticated, issue_git_token, login, provision, run,
    stop,
};
use crate::tests::git::success as local_git;

const ROOT: &str = "/api/repos/team/private/releases";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires a built crab-server, Chromium and an isolated RustFS bucket"]
async fn rustfs_release_creation_recovers_exact_draft_and_publish_after_reply_loss_and_restart() {
    let fixture = ProcessFixture::new("release-recovery").await;
    let replica = &fixture.first;
    let origin = replica.origin.as_str();
    let mut server = Some(fixture.start(replica).await);
    let mut browser = None;
    // Keep cleanup outside assertions: a failed browser checkpoint must not
    // leave a server or a browser waiting forever for the restart controller.
    let result = std::panic::AssertUnwindSafe(async {
        let head = seed_release_target(&fixture).await;
        let remote = format!("{origin}/git/team/private.git");
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../packages/ui/tests/qualification/release-recovery.mjs");
        let stderr =
            std::fs::File::create(fixture.local.path().join("release-browser.log")).unwrap();
        browser = Some(
            Command::new("node")
                .arg(script)
                .args([origin, &head])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(stderr)
                .kill_on_drop(true)
                .spawn()
                .unwrap(),
        );
        let child = browser.as_mut().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut receipts = Vec::new();
        for kind in ["draft", "publish"] {
            let line = tokio::time::timeout(Duration::from_secs(90), lines.next_line())
                .await
                .unwrap()
                .unwrap()
                .unwrap_or_else(|| {
                    panic!(
                        "browser ended before real reply loss: {}",
                        std::fs::read_to_string(fixture.local.path().join("release-browser.log"))
                            .unwrap()
                    )
                });
            let phase: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(phase["phase"], "reply-lost");
            assert_eq!(phase["kind"], kind);
            let input: Value = serde_json::from_str(phase["raw"].as_str().unwrap()).unwrap();
            assert_eq!(input["target_oid"], head);
            assert_eq!(input["draft"], kind == "draft");
            // Chromium stays open, including its original sessionStorage. Only
            // this exact process restarts on the same origin/config/storage.
            stop(server.take().unwrap()).await;
            server = Some(fixture.start(replica).await);
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(format!("continue-{kind}\n").as_bytes())
                .await
                .unwrap();
            receipts.push(phase);
        }
        // PATCH has no permanent command receipt. After the committed reply is
        // lost, recovery must retain the original CAS proposal for comparison.
        let line = tokio::time::timeout(Duration::from_secs(90), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let edit: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(edit["phase"], "edit-reply-lost");
        assert_eq!(edit["number"], receipts[0]["number"]);
        let edited_input: Value = serde_json::from_str(edit["raw"].as_str().unwrap()).unwrap();
        assert_eq!(edited_input["version"], 1);
        assert_eq!(edited_input["draft"], true);
        stop(server.take().unwrap()).await;
        server = Some(fixture.start(replica).await);
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(b"continue-edit\n")
            .await
            .unwrap();
        let line = tokio::time::timeout(Duration::from_secs(60), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap_or_else(|| {
                panic!(
                    "browser ended before visible confirmation: {}",
                    std::fs::read_to_string(fixture.local.path().join("release-browser.log"))
                        .unwrap()
                )
            });
        let complete: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(complete["phase"], "complete");
        assert_eq!(complete["receipts"].as_array().unwrap().len(), 2);
        assert!(
            tokio::time::timeout(Duration::from_secs(20), child.wait())
                .await
                .unwrap()
                .unwrap()
                .success(),
            "{}",
            std::fs::read_to_string(fixture.local.path().join("release-browser.log")).unwrap()
        );

        // Reauthenticate only after the browser has finished; fixture SSO can
        // revoke credentials from an earlier sign-in. Read native API and Git.
        let cookie = login(&fixture.client, origin, "/team/private/releases").await;
        let page: Value = fixture
            .client
            .get(format!("{origin}{ROOT}"))
            .header(header::COOKIE, &cookie)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(page["next"].is_null());
        let releases = page["items"].as_array().unwrap();
        assert_eq!(releases.len(), 2);
        for receipt in &receipts {
            let input: Value = serde_json::from_str(receipt["raw"].as_str().unwrap()).unwrap();
            let matching = releases
                .iter()
                .filter(|release| release["tag_name"] == input["tag_name"])
                .collect::<Vec<_>>();
            assert_eq!(matching.len(), 1);
            let release = matching[0];
            assert_eq!(release["number"], receipt["number"]);
            for key in ["title", "body", "draft", "prerelease", "target_oid"] {
                let expected = if receipt["number"] == edit["number"] && key != "target_oid" {
                    &edited_input[key]
                } else {
                    &input[key]
                };
                assert_eq!(&release[key], expected, "{key}");
            }
            if receipt["number"] == edit["number"] {
                assert_eq!(release["version"], 2);
            }
            assert_eq!(
                release["tag_oid"],
                if input["draft"] == true {
                    Value::Null
                } else {
                    json!(head)
                }
            );
        }
        let session = get_session(&fixture.client, origin, &cookie).await;
        let token = issue_git_token(
            fixture
                .client
                .post(format!("{origin}/api/git-token"))
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, origin)
                .header("x-csrf-token", session["csrf"].as_str().unwrap())
                .json(&json!({"owner":"team","repository":"private","access":"read"})),
        )
        .await;
        let tags = run(git_authenticated(token["token"].as_str().unwrap()).args([
            "ls-remote",
            "--refs",
            "--tags",
            &remote,
        ]))
        .await;
        assert_eq!(tags, format!("{head}\trefs/tags/recovery-publish"));
    })
    .catch_unwind()
    .await;
    if let Some(mut browser) = browser {
        // EOF releases a paused Node controller and its finally closes Chromium.
        drop(browser.stdin.take());
        if tokio::time::timeout(Duration::from_secs(20), browser.wait())
            .await
            .is_err()
        {
            browser.kill().await.unwrap();
            browser.wait().await.unwrap();
        }
    }
    if let Some(server) = server {
        stop(server).await;
    }
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

pub(super) async fn seed_release_target(fixture: &ProcessFixture) -> String {
    let replica = &fixture.first;
    let origin = replica.origin.as_str();
    run(fixture
        .command(replica)
        .args(["cells", "initialize-directory"]))
    .await;
    fixture.prepare_account_audit(replica).await;
    provision(&fixture.client, origin, "alice-id").await;
    let cookie = login(&fixture.client, origin, "/team/private/releases").await;
    let session = get_session(&fixture.client, origin, &cookie).await;
    let token = issue_git_token(
        fixture
            .client
            .post(format!("{origin}/api/git-token"))
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, origin)
            .header("x-csrf-token", session["csrf"].as_str().unwrap())
            .json(&json!({"owner":"team","repository":"private","access":"write"})),
    )
    .await;
    let source = fixture.local.path().join("git");
    run(git()
        .args(["init", "--initial-branch=main", "--object-format=sha1"])
        .arg(&source))
    .await;
    std::fs::write(source.join("README.md"), "Release recovery fixture\n").unwrap();
    local_git(&source, &["add", "README.md"]).await;
    local_git(&source, &["commit", "-m", "Seed release target"]).await;
    let head = local_git(&source, &["rev-parse", "HEAD"]).await;
    let remote = format!("{origin}/git/team/private.git");
    run(git_authenticated(token["token"].as_str().unwrap())
        .current_dir(&source)
        .args(["push", &remote, "HEAD:refs/heads/main"]))
    .await;
    head
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires a built crab-server, Chromium and an isolated RustFS bucket"]
async fn rustfs_release_asset_recovers_exact_bytes_and_cancels_discovered_pending_after_restart() {
    let fixture = ProcessFixture::new("release-asset-recovery").await;
    let replica = &fixture.first;
    let origin = replica.origin.as_str();
    let mut server = Some(fixture.start(replica).await);
    let mut browser = None;
    let result = std::panic::AssertUnwindSafe(async {
        let head = seed_release_target(&fixture).await;
        let log = fixture.local.path().join("release-assets-browser.log");
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../packages/ui/tests/qualification/release-assets-recovery.mjs");
        browser = Some(
            Command::new("node")
                .arg(script)
                .args([origin, &head])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(std::fs::File::create(&log).unwrap())
                .kill_on_drop(true)
                .spawn()
                .unwrap(),
        );
        let child = browser.as_mut().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let first = tokio::time::timeout(Duration::from_secs(90), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap_or_else(|| panic!("{}", std::fs::read_to_string(&log).unwrap()));
        let first: Value = serde_json::from_str(&first).unwrap();
        assert_eq!(first["phase"], "reply-lost");
        stop(server.take().unwrap()).await;
        server = Some(fixture.start(replica).await);
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(b"continue-assets\n")
            .await
            .unwrap();
        let complete = tokio::time::timeout(Duration::from_secs(90), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap_or_else(|| panic!("{}", std::fs::read_to_string(&log).unwrap()));
        let complete: Value = serde_json::from_str(&complete).unwrap();
        assert_eq!(complete["phase"], "complete");
        assert_eq!(complete["id"], first["id"]);
        assert_eq!(complete["request_count"], 2);
        assert_eq!(complete["asset_count"], 1);
        assert!(
            tokio::time::timeout(Duration::from_secs(20), child.wait())
                .await
                .unwrap()
                .unwrap()
                .success(),
            "{}",
            std::fs::read_to_string(&log).unwrap()
        );
        // Reauthenticate only after Chromium exits: no fixture sign-in can
        // revoke the browser session while it is proving recovery.
        let cookie = login(&fixture.client, origin, "/team/private/releases").await;
        let release: Value = fixture
            .client
            .get(format!("{origin}{ROOT}/1"))
            .header(header::COOKIE, cookie)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(release["assets"].as_array().unwrap().len(), 1);
        assert_eq!(release["assets"][0]["id"], first["id"]);
        assert_eq!(
            release["assets"][0]["digest"],
            format!("sha256:{}", complete["sha256"].as_str().unwrap())
        );
        assert_eq!(release["pending_assets"], json!([]));
    })
    .catch_unwind()
    .await;
    if let Some(mut browser) = browser {
        drop(browser.stdin.take());
        if tokio::time::timeout(Duration::from_secs(20), browser.wait())
            .await
            .is_err()
        {
            browser.kill().await.unwrap();
            browser.wait().await.unwrap();
        }
    }
    if let Some(server) = server {
        stop(server).await;
    }
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
