use axum::http::header;
use futures_util::FutureExt;
use serde_json::{Value, json};
use std::time::Duration;

use super::process::{ProcessFixture, get_session, login, provision, run, stop};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires a built crab-server and an isolated RustFS bucket"]
async fn rustfs_deploy_token_events_survive_restart_with_sign_in_disabled() {
    let fixture = ProcessFixture::new("deploy-audit").await;
    let replica = &fixture.first;
    let catalog: crate::catalog::CatalogDocument =
        serde_json::from_str(&run(fixture.command(replica).args(["repository", "list"])).await)
            .unwrap();
    let repository = catalog
        .repositories
        .iter()
        .find(|repository| repository.owner == "team" && repository.name == "private")
        .unwrap()
        .id
        .to_string();
    let origin = replica.origin.as_str();
    let mut server = Some(fixture.start(replica).await);
    let outcome = std::panic::AssertUnwindSafe(async {
        run(fixture.command(replica).args(["cells", "initialize-directory"])).await;
        fixture.prepare_account_audit(replica).await;
        provision(&fixture.client, origin, "alice-id").await;
        let cookie = login(&fixture.client, origin, "/team/private/settings/deploy-tokens").await;
        let session = get_session(&fixture.client, origin, &cookie).await;
        let path = format!("{origin}/api/repos/team/private/settings/deploy-tokens");
        let issue = fixture.client.post(&path)
            .header(header::COOKIE, &cookie).header(header::ORIGIN, origin)
            .header("x-csrf-token", session["csrf"].as_str().unwrap())
            .header("x-crab-repository-id", &repository)
            .json(&json!({"expected_version":0,"edit":{"kind":"create","name":"Audit checkout","days":7}}))
            .send().await.unwrap();
        let status=issue.status();
        let issue: Value = issue.json().await.unwrap();
        assert_eq!(status, reqwest::StatusCode::OK, "error code: {}", issue["error"]["code"]);
        // The original secret remains only in memory; neither export nor any
        // test output retains it. Inventory identifies the actual native CID.
        let secret = issue["token"].as_str().unwrap();
        let list: Value = fixture.client.get(&path).header(header::COOKIE, &cookie).send().await.unwrap().json().await.unwrap();
        let cid = list["tokens"][0]["id"].as_str().unwrap().to_owned();
        assert!(!list.to_string().contains(secret));
        let revoke = fixture.client.post(&path)
            .header(header::COOKIE, &cookie).header(header::ORIGIN, origin)
            .header("x-csrf-token", session["csrf"].as_str().unwrap())
            .header("x-crab-repository-id", &repository)
            .json(&json!({"expected_version":1,"edit":{"kind":"revoke","id":cid}}))
            .send().await.unwrap();
        let status=revoke.status();
        let revoke:Value=revoke.json().await.unwrap();
        assert_eq!(status, reqwest::StatusCode::OK, "error code: {}", revoke["error"]["code"]);
        stop(server.take().unwrap()).await;
        let mut config: toml::Value = toml::from_str(&std::fs::read_to_string(&replica.config).unwrap()).unwrap();
        config.as_table_mut().unwrap().remove("auth");
        std::fs::write(&replica.config, toml::to_string(&config).unwrap()).unwrap();
        server = Some(fixture.start(replica).await);
        for command in ["deploy-audit-status", "prepare-deploy-audit"] {
            let status: Value = serde_json::from_str(&run(fixture.command(replica).args(["cells",command,"--repository",repository.as_str()])).await).unwrap();
            assert_eq!(status["state"], "ready");
        }
        let current = get_session(&fixture.client, origin, "").await;
        assert_eq!(current["mode"], "local");
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                run(fixture.command(replica).args(["accounts", "reconcile-security-audit"])).await;
                let bytes = run(fixture.command(replica).args(["cells", "export-security-audit"])).await;
                assert!(!bytes.contains(secret));
                let export: Value = serde_json::from_str(&bytes).unwrap();
                let entries: Vec<_> = export.as_array().unwrap().iter()
                    .filter(|entry| entry["event"]["source"]=="deploy_token" && entry["event"]["delta"]["change"]["credential_id"]==cid).collect();
                assert!(entries.len() <= 2);
                if entries.len() == 2 {
                    for (entry, kind) in entries.iter().zip(["deploy_token_issued", "deploy_token_revoked"]) {
                        assert!(entry["event"]["target"].is_null());
                        assert_eq!(entry["event"]["delta"]["change"]["kind"], kind);
                        assert_eq!(entry["event"]["delta"]["initiator"]["sign_in_id"],session["sign_in_id"]);
                    }
                    break;
                }
                tokio::task::yield_now().await;
            }
        }).await.expect("deploy audit did not reach its native sink");
    }).catch_unwind().await;
    if let Some(child) = server {
        stop(child).await;
    }
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}
