use super::process::{ProcessFixture, get_session, run, stop};
use crate::tests::http::cookie_pair;
use axum::http::{StatusCode, header};
use serde_json::Value;
use std::time::Duration;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires a built crab-server and an isolated RustFS bucket"]
async fn rustfs_known_callback_rejection_reaches_the_private_audit_once_without_an_identity() {
    let fixture = ProcessFixture::new("flow-audit").await;
    let process = fixture.start(&fixture.first).await;
    run(fixture
        .command(&fixture.first)
        .args(["cells", "initialize-directory"]))
    .await;
    fixture.prepare_account_audit(&fixture.first).await;
    let client = &fixture.client;
    let origin = &fixture.first.origin;
    *fixture.provider.mode.lock().await = "nonce".into();
    let flow = client
        .get(format!("{origin}/auth/login"))
        .send()
        .await
        .unwrap();
    assert_eq!(flow.status(), StatusCode::SEE_OTHER);
    let authorize = client
        .get(flow.headers()[header::LOCATION].to_str().unwrap())
        .send()
        .await
        .unwrap();
    let callback = authorize.headers()[header::LOCATION].to_str().unwrap();
    let response = client
        .get(callback)
        .header(header::COOKIE, cookie_pair(&flow, "crab_login"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.headers()[header::LOCATION],
        "/?auth_error=sign_in_failed"
    );
    assert!(!response.headers().contains_key(header::SET_COOKIE));
    assert_eq!(
        get_session(client, origin, "").await["authenticated"],
        false
    );
    let event = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            run(fixture
                .command(&fixture.first)
                .args(["accounts", "reconcile-security-audit"]))
            .await;
            let rows: Value = serde_json::from_str(
                &run(fixture
                    .command(&fixture.first)
                    .args(["cells", "export-security-audit"]))
                .await,
            )
            .unwrap();
            let rows: Vec<_> = rows
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| row["event"]["source"] == "flow")
                .collect();
            if !rows.is_empty() {
                assert_eq!(rows.len(), 1);
                break rows[0].clone();
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(event["event"]["target"].is_null());
    assert_eq!(event["event"]["delta"]["change"]["stage"], "verification");
    assert_eq!(event["event"]["delta"]["change"]["outcome"], "rejected");
    assert_eq!(
        event["event"]["delta"]["change"]["issuer"],
        fixture.provider.issuer
    );
    for forbidden in ["subject", "nonce", "verifier", "access_token", "code"] {
        assert!(!event.to_string().contains(&format!("\"{forbidden}\"")));
    }
    run(fixture
        .command(&fixture.first)
        .args(["accounts", "reconcile-security-audit"]))
    .await;
    let rows: Value = serde_json::from_str(
        &run(fixture
            .command(&fixture.first)
            .args(["cells", "export-security-audit"]))
        .await,
    )
    .unwrap();
    assert_eq!(rows.as_array().unwrap(), &vec![event]);
    stop(process).await;
}
