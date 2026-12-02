use std::{fs::OpenOptions, io::Write as _, process::Stdio, time::Duration};

use futures_util::FutureExt;
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
};

use super::process::{ProcessFixture, provision, run, stop};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires a matching crab-server/UI, Chromium and an isolated RustFS bucket"]
async fn rustfs_pending_inventory_recovers_lost_checkpoint_and_fences_late_issuance() {
    let binary = std::path::PathBuf::from(std::env::var("CRAB_HTTP_CELL_TEST_BINARY").unwrap());
    let local = tempfile::tempdir_in(binary.parent().unwrap()).unwrap();
    let log = local.path().join("pending-browser.log");
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/ui/tests/qualification/pending-credentials.mjs");
    let mut browser = Command::new("node")
        .arg(script)
        .arg(std::env::var("AWS_ENDPOINT_URL_S3").unwrap())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(std::fs::File::create(&log).unwrap())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut server = None;
    let mut fixture = None;
    let outcome = std::panic::AssertUnwindSafe(async {
        let mut lines = BufReader::new(browser.stdout.take().unwrap()).lines();
        let ready = tokio::time::timeout(Duration::from_secs(30), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let ready: Value = serde_json::from_str(&ready).unwrap();
        assert_eq!(ready["phase"], "proxy-ready");
        fixture = Some(
            ProcessFixture::with_endpoint(
                "pending-credentials",
                ready["endpoint"].as_str().unwrap(),
            )
            .await,
        );
        let fixture = fixture.as_ref().unwrap();
        let config = crate::Config::read(&fixture.first.config).unwrap();
        // The test process keeps the original endpoint; only fixture children
        // use the proxy. These independent reads prove its forwarded PUT landed.
        let root = crate::storage_root::StorageRoot::build(&config.storage).unwrap();
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = port.local_addr().unwrap();
        writeln!(
            OpenOptions::new()
                .append(true)
                .open(&fixture.first.config)
                .unwrap(),
            "\n[s3]\nlisten = \"{address}\"\nurl = \"http://{address}\""
        )
        .unwrap();
        drop(port);
        server = Some(fixture.start(&fixture.first).await);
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
        browser.stdin.as_mut().unwrap().write_all(format!("{}\n", serde_json::json!({
            "origin":fixture.first.origin,"prefix":root.prefix,"bucket":root.bucket_label
        })).as_bytes()).await.unwrap();
        for family in ["personal-access-tokens", "s3-access-keys"] {
            let mut previous = None;
            for phase in ["pending", "cancelled"] {
                let line = tokio::time::timeout(Duration::from_secs(90), lines.next_line())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap_or_else(|| {
                        panic!(
                            "pending browser ended: {}",
                            std::fs::read_to_string(&log).unwrap()
                        )
                    });
                let event: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(event["phase"], phase);
                assert_eq!(event["family"], family);
                let cid = event["credential_id"]
                    .as_str()
                    .unwrap()
                    .parse::<uuid::Uuid>()
                    .unwrap();
                assert!(!cid.is_nil());
                assert!(
                    !event["request_id"]
                        .as_str()
                        .unwrap()
                        .parse::<uuid::Uuid>()
                        .unwrap()
                        .is_nil()
                );
                let record = if family == "personal-access-tokens" {
                    "personal-tokens"
                } else {
                    "s3-keys"
                };
                let auth_path = format!(".crab/http-server/v1/auth/{record}/{}.json", cid.simple());
                let primary_path = format!(
                    ".crab/http-server/v1/auth/credential-authorities/{record}/{}.json",
                    cid.simple()
                );
                let (body, _) = root
                    .store
                    .get_with_etag_bounded(&root.path(&primary_path), 128 * 1024)
                    .await
                    .unwrap();
                let authority: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(authority["phase"], phase);
                assert!(authority["outbox"].as_array().unwrap().is_empty());
                if phase == "pending" {
                    assert!(
                        root.store
                            .get_with_etag_bounded(&root.path(&auth_path), 8192)
                            .await
                            .is_ok()
                    );
                    previous = Some((cid, event["request_id"].clone()));
                } else {
                    assert_eq!(previous.take(), Some((cid, event["request_id"].clone())));
                    assert!(matches!(
                        root.store
                            .get_with_etag_bounded(&root.path(&auth_path), 8192)
                            .await,
                        Err(crab_storage::StorageError::NotFound { .. })
                    ));
                    stop(server.take().unwrap()).await;
                    server = Some(fixture.start(&fixture.first).await);
                }
                browser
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
        // Never-issued cancellations have no credential audit facts, even after
        // real bounded delivery and reopen. Browser/session facts remain valid.
        for _ in 0..4 {
            run(fixture
                .command(&fixture.first)
                .args(["accounts", "reconcile-security-audit"]))
            .await;
        }
        let export: Value = serde_json::from_str(
            &run(fixture
                .command(&fixture.first)
                .args(["cells", "export-security-audit"]))
            .await,
        )
        .unwrap();
        assert!(export.as_array().unwrap().iter().all(|entry| !matches!(
            entry["event"]["delta"]["change"]["kind"].as_str(),
            Some("credential_issued" | "credential_revoked")
        )));
    })
    .catch_unwind()
    .await;
    // The proxy waits for controller EOF so storage survives server shutdown.
    if let Some(child) = server {
        stop(child).await;
    }
    drop(fixture);
    drop(browser.stdin.take());
    let exit = match tokio::time::timeout(Duration::from_secs(20), browser.wait()).await {
        Ok(exit) => exit.unwrap(),
        Err(_) => {
            browser.kill().await.unwrap();
            browser.wait().await.unwrap()
        }
    };
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
    assert!(exit.success(), "{}", std::fs::read_to_string(&log).unwrap());
}
