use std::{process::Stdio, time::Duration};

use axum::http::header;
use futures_util::FutureExt;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
};

use super::{
    process::{ProcessFixture, get_session, git_authenticated, issue_git_token, login, run, stop},
    release_recovery::seed_release_target,
};
use crate::tests::git::success as local_git;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires a built crab-server, Chromium and an isolated RustFS bucket"]
async fn rustfs_file_commands_recover_exact_commits_after_reply_loss_restart_and_branch_advance() {
    let fixture = ProcessFixture::new("file-command-recovery").await;
    let replica = &fixture.first;
    let origin = replica.origin.as_str();
    let mut server = Some(fixture.start(replica).await);
    let mut browser = None;
    let result = std::panic::AssertUnwindSafe(async {
        let head = seed_release_target(&fixture).await;
        let log = fixture.local.path().join("file-browser.log");
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../packages/ui/tests/qualification/file-recovery.mjs");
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
        let mut receipts = Vec::new();
        for kind in ["text", "upload"] {
            let line = tokio::time::timeout(Duration::from_secs(90), lines.next_line())
                .await
                .unwrap()
                .unwrap()
                .unwrap_or_else(|| {
                    panic!("browser ended: {}", std::fs::read_to_string(&log).unwrap())
                });
            let phase: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(phase["phase"], "reply-lost");
            assert_eq!(phase["kind"], kind);
            assert_ne!(phase["commit"], phase["advanced"]);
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
        let line = tokio::time::timeout(Duration::from_secs(60), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap_or_else(|| panic!("browser ended: {}", std::fs::read_to_string(&log).unwrap()));
        let complete: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(complete["phase"], "complete");
        assert_eq!(complete["receipts"].as_array().unwrap().len(), 2);
        for (result, expected) in complete["receipts"]
            .as_array()
            .unwrap()
            .iter()
            .zip(&receipts)
        {
            for field in ["kind", "commit", "advanced", "request_id"] {
                assert_eq!(result[field], expected[field]);
            }
        }
        assert!(
            tokio::time::timeout(Duration::from_secs(20), child.wait())
                .await
                .unwrap()
                .unwrap()
                .success(),
            "{}",
            std::fs::read_to_string(&log).unwrap()
        );
        // Refresh the synthetic sign-in only after Chromium completes, so its
        // original session and recovery journal are never invalidated mid-test.
        let cookie = login(&fixture.client, origin, "/team/private").await;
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
        let checkout = fixture.local.path().join("readback");
        run(git_authenticated(token["token"].as_str().unwrap())
            .args(["clone", &format!("{origin}/git/team/private.git")])
            .arg(&checkout))
        .await;
        assert_eq!(
            local_git(&checkout, &["rev-list", "--count", "HEAD"]).await,
            "5",
            "seed plus two originals and two advances, never a replay commit"
        );
        let mut parent = head;
        for phase in &receipts {
            let original = phase["commit"].as_str().unwrap();
            let advanced = phase["advanced"].as_str().unwrap();
            assert_eq!(
                local_git(&checkout, &["rev-parse", &format!("{original}^")]).await,
                parent
            );
            assert_eq!(
                local_git(&checkout, &["rev-parse", &format!("{advanced}^")]).await,
                original
            );
            parent = advanced.into();
        }
        assert_eq!(local_git(&checkout, &["rev-parse", "HEAD"]).await, parent);
        assert_eq!(
            std::fs::read(checkout.join("recovered.txt")).unwrap(),
            b"Exact file recovery\n"
        );
        assert_eq!(
            std::fs::read(checkout.join("recovered.bin")).unwrap(),
            [0, 255, 10, 128]
        );
    })
    .catch_unwind()
    .await;
    if let Some(mut child) = browser {
        drop(child.stdin.take());
        if tokio::time::timeout(Duration::from_secs(20), child.wait())
            .await
            .is_err()
        {
            child.kill().await.unwrap();
            child.wait().await.unwrap();
        }
    }
    if let Some(server) = server {
        stop(server).await;
    }
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
