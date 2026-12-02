use std::{fs::OpenOptions, io::Write as _, process::Stdio, time::Duration};

use futures_util::FutureExt;
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
};

use super::process::{ProcessFixture, provision, run, stop};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires a built crab-server with matching UI, Chromium and an isolated RustFS bucket"]
async fn rustfs_credential_reply_loss_recovers_on_peer_and_restart_without_secret_replay() {
    let fixture = ProcessFixture::new("credential-recovery").await;
    let ports = [
        std::net::TcpListener::bind("127.0.0.1:0").unwrap(),
        std::net::TcpListener::bind("127.0.0.1:0").unwrap(),
    ];
    for (replica, port) in [&fixture.first, &fixture.second].into_iter().zip(&ports) {
        let address = port.local_addr().unwrap();
        writeln!(
            OpenOptions::new()
                .append(true)
                .open(&replica.config)
                .unwrap(),
            "\n[s3]\nlisten = \"{address}\"\nurl = \"http://{address}\""
        )
        .unwrap();
    }
    drop(ports);
    let mut first = Some(fixture.start(&fixture.first).await);
    let mut second = None;
    let mut browser = None;
    let outcome = std::panic::AssertUnwindSafe(async {
        run(fixture
            .command(&fixture.first)
            .args(["cells", "initialize-directory"]))
        .await;
        fixture.prepare_account_audit(&fixture.first).await;
        run(fixture
            .command(&fixture.first)
            .args(["accounts", "prepare-credentials"]))
        .await;
        provision(&fixture.client, &fixture.first.origin, "alice-id").await;
        second = Some(fixture.start(&fixture.second).await);
        let log = fixture.local.path().join("credential-browser.log");
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../packages/ui/tests/qualification/credential-recovery.mjs");
        browser = Some(
            Command::new("node")
                .arg(script)
                .args([&fixture.first.origin, &fixture.second.origin])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(std::fs::File::create(&log).unwrap())
                .kill_on_drop(true)
                .spawn()
                .unwrap(),
        );
        let child = browser.as_mut().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut credentials = Vec::new();
        for family in ["personal-access-tokens", "s3-access-keys"] {
            for phase in ["reply-lost", "revoked"] {
                let line = tokio::time::timeout(Duration::from_secs(90), lines.next_line())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap_or_else(|| {
                        panic!(
                            "credential browser ended: {}",
                            std::fs::read_to_string(&log).unwrap()
                        )
                    });
                let event: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(event["phase"], phase);
                assert_eq!(event["family"], family);
                for field in ["request_id", "credential_id"] {
                    assert!(
                        !event[field]
                            .as_str()
                            .unwrap()
                            .parse::<uuid::Uuid>()
                            .unwrap()
                            .is_nil()
                    );
                }
                // Restart the issuer after reply loss and its peer after revoke;
                // Chromium stays alive with its original non-secret journal.
                if phase == "reply-lost" {
                    stop(first.take().unwrap()).await;
                    first = Some(fixture.start(&fixture.first).await);
                } else {
                    stop(second.take().unwrap()).await;
                    second = Some(fixture.start(&fixture.second).await);
                    credentials.push(event.clone());
                }
                child
                    .stdin
                    .as_mut()
                    .unwrap()
                    .write_all(format!("continue-{phase}\n").as_bytes())
                    .await
                    .unwrap();
            }
        }
        let line = tokio::time::timeout(Duration::from_secs(60), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&line).unwrap()["phase"],
            "complete"
        );
        assert!(
            tokio::time::timeout(Duration::from_secs(20), child.wait())
                .await
                .unwrap()
                .unwrap()
                .success(),
            "{}",
            std::fs::read_to_string(&log).unwrap()
        );
        // The private export is the real native sink. Reconciliation is bounded
        // and repeats exact IDs; it must not create duplicate issued/revoked facts.
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                run(fixture
                    .command(&fixture.second)
                    .args(["accounts", "reconcile-security-audit"]))
                .await;
                let entries: Value = serde_json::from_str(
                    &run(fixture
                        .command(&fixture.second)
                        .args(["cells", "export-security-audit"]))
                    .await,
                )
                .unwrap();
                let events = entries.as_array().unwrap();
                let mut complete = true;
                for credential in &credentials {
                    let matching = events
                        .iter()
                        .filter(|entry| {
                            entry["event"]["delta"]["change"]["credential_id"]
                                == credential["credential_id"]
                        })
                        .collect::<Vec<_>>();
                    for kind in ["credential_issued", "credential_revoked"] {
                        let count = matching
                            .iter()
                            .filter(|entry| entry["event"]["delta"]["change"]["kind"] == kind)
                            .count();
                        assert!(count <= 1, "duplicate native credential event");
                        complete &= count == 1;
                    }
                }
                if complete {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("credential audit did not reach the native sink");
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
    if let Some(child) = first {
        stop(child).await;
    }
    if let Some(child) = second {
        stop(child).await;
    }
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}
