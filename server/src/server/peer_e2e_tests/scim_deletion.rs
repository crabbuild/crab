use axum::http::{StatusCode, header};
use futures_util::FutureExt;
use serde_json::{Value, json};
use std::time::Duration;

use super::process::{
    ProcessFixture, provision, run, scim_response, scim_response_with_retry, stop,
};
use crate::tests::http::TEST_SCIM_TOKEN;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires a built crab-server and an isolated RustFS bucket"]
async fn rustfs_scim_user_deletion_survives_restart_and_exports_once() {
    let fixture = ProcessFixture::new("scim-deletion").await;
    let replica = &fixture.first;
    let origin = &replica.origin;
    let client = &fixture.client;
    let mut server = Some(fixture.start(replica).await);
    let outcome=std::panic::AssertUnwindSafe(async {
        run(fixture.command(replica).args(["cells","initialize-directory"])).await;
        fixture.prepare_account_audit(replica).await;
        run(fixture.command(replica).args(["accounts","prepare-credentials"])).await;
        // A configured but never-written issuer is canonically Ready; the
        // preflight must not require initializing a source merely to inspect it.
        run(fixture.command(replica).arg("team-preflight")).await;
        let active=provision(client,origin,"delete-active").await;
        let inactive=provision(client,origin,"delete-inactive").await;
        scim_response(client.patch(format!("{origin}/scim/v2/Users/{inactive}"))
            .bearer_auth(TEST_SCIM_TOKEN).header(header::CONTENT_TYPE,"application/scim+json")
            .json(&json!({"schemas":["urn:ietf:params:scim:api:messages:2.0:PatchOp"],"Operations":[{"op":"replace","path":"active","value":false}]})))
            .await.error_for_status().unwrap();
        let mut captured = Vec::new();
        for (id, subject, was_active) in [(&active, "delete-active", true), (&inactive, "delete-inactive", false)] {
            let url = format!("{origin}/scim/v2/Users/{id}");
            let before = client.get(&url).bearer_auth(TEST_SCIM_TOKEN)
                .send().await.unwrap().error_for_status().unwrap();
            let tag = before.headers()[header::ETAG].clone();
            let version = tag.to_str().unwrap().strip_prefix("W/\"").unwrap()
                .strip_suffix('"').unwrap().parse::<u64>().unwrap();
            let before: Value = before.json().await.unwrap();
            assert_eq!(before["id"], *id);
            assert_eq!(before["active"], was_active);
            let (deleted, retried) = scim_response_with_retry(client.delete(&url)
                .bearer_auth(TEST_SCIM_TOKEN).header(header::IF_MATCH, tag)).await;
            // The first DELETE can commit before its response is available.
            // A retry's 404 still requires exact proof from the durable audit.
            assert!(deleted.status() == StatusCode::NO_CONTENT
                || (retried && deleted.status() == StatusCode::NOT_FOUND),
                "unexpected delete status for {subject}: {}", deleted.status());
            assert_eq!(client.get(&url).bearer_auth(TEST_SCIM_TOKEN)
                .send().await.unwrap().status(), StatusCode::NOT_FOUND);
            captured.push((id, subject, version));
        }
        stop(server.take().unwrap()).await;
        server=Some(fixture.start(replica).await);
        let export=tokio::time::timeout(Duration::from_secs(30),async {
            let mut boundary=false;
            let mut acknowledged=0;
            loop {
                let progress:Value=serde_json::from_str(&run(fixture.command(replica).args(["accounts","reconcile-security-audit"])).await).unwrap();
                let progress=&progress["progress"];
                assert_eq!(progress["failed"],0);
                acknowledged+=progress["acknowledged"].as_u64().unwrap();
                let idle=boundary && progress["sweep_complete"]==true && acknowledged==0;
                if progress["sweep_complete"]==true {boundary=true;acknowledged=0;}
                let bytes=run(fixture.command(replica).args(["cells","export-security-audit"])).await;
                let export:Value=serde_json::from_str(&bytes).unwrap();
                let count=export.as_array().unwrap().iter().filter(|entry|entry["event"]["source"]=="scim_user").count();
                assert!(count<=2);
                if count==2 && idle {break export;}
                tokio::task::yield_now().await;
            }
        }).await.expect("SCIM deletion audit did not reach its sink");
        for (id, subject, version) in captured {
            let rows:Vec<_>=export.as_array().unwrap().iter().filter(|entry|entry["event"]["source"]=="scim_user" && entry["event"]["delta"]["change"]["resource_id"]==*id).collect();
            assert_eq!(rows.len(),1);
            let event=&rows[0]["event"];
            assert_eq!(event["target"]["subject"],subject);
            assert_eq!(event["delta"]["initiator"]["kind"],"provisioning");
            assert_eq!(event["delta"]["change"]["kind"],"scim_user_deleted");
            assert_eq!(event["delta"]["revision"],version+1);
            assert_eq!(event["delta"]["previous_revision"],version);
        }
        assert_eq!(provision(client,origin,"delete-inactive").await,inactive);
        run(fixture.command(replica).args(["accounts","reconcile-security-audit"])).await;
        let final_export:Value=serde_json::from_str(&run(fixture.command(replica).args(["cells","export-security-audit"])).await).unwrap();
        let old:Vec<_>=export.as_array().unwrap().iter().filter(|entry|entry["event"]["source"]=="scim_user").collect();
        let current:Vec<_>=final_export.as_array().unwrap().iter().filter(|entry|entry["event"]["source"]=="scim_user").collect();
        assert_eq!(current,old);
    }).catch_unwind().await;
    if let Some(child) = server {
        stop(child).await;
    }
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}
