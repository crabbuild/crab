use super::fixture::Fixture;
use crate::tests::http::browser::Browser;
use serde_json::json;
use std::{
    sync::atomic::Ordering,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires agent-browser and the current built embedded UI with Tenant SSO settings, qualified native authority and actual OIDC"]
async fn browser_confirms_tenant_identity_and_removes_the_exact_current_authorization() {
    let f = Fixture::new().await;
    let browser = Browser::new("tenant-sso-current-confirmation");
    browser
        .run(&["open", &format!("{}/-/sign-in", f.h.origin)])
        .await;
    browser.sign_in().await;
    browser
        .run(&["wait", "button[aria-label='Open user menu']"])
        .await;
    let path = format!("/-/settings/account?tenant={}", f.tenant);
    browser
        .run(&["open", &format!("{}{path}", f.h.origin)])
        .await;
    browser
        .run(&[
            "wait",
            "--text",
            "No current organization confirmation for this browser session.",
        ])
        .await;
    browser
        .choose_select("#tenant-sso-method", &f.binding.to_string())
        .await;
    let before = f.h.provider.exchanges.load(Ordering::SeqCst);
    let directory_revision = f.directory_revision().await;
    // The controlled IdP signs auth_time through its actual token endpoint.
    // No synthetic native evidence substitutes for the browser/code exchange.
    let claims = f.h.provider.claims.lock().await.clone();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    f.h.provider
        .claims
        .lock()
        .await
        .insert("auth_time".into(), json!(now));
    browser
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Confirm organization sign-in",
            "--exact",
        ])
        .await;
    browser
        .run(&[
            "wait",
            "--text",
            "Confirmation available for this browser session",
        ])
        .await;
    *f.h.provider.claims.lock().await = claims;
    assert_eq!(f.h.provider.exchanges.load(Ordering::SeqCst), before + 1);
    assert_eq!(f.directory_revision().await, directory_revision);

    let destination = browser.run(&["get", "url"]).await;
    let destination = url::Url::parse(destination.trim()).unwrap();
    assert_eq!(destination.path(), "/-/settings/account");
    assert_eq!(
        destination
            .query_pairs()
            .find(|(name, _)| name == "tenant")
            .unwrap()
            .1,
        f.tenant.to_string()
    );
    let request = Uuid::parse_str(
        &destination
            .query_pairs()
            .find(|(name, _)| name == "tenant_sso")
            .unwrap()
            .1,
    )
    .unwrap();
    let saved = f.native_result(f.alice, request).await.unwrap();
    assert!(!saved.revoked);
    browser
        .run(&["eval", &format!(
            "(async () => {{ const response = await fetch('{}/session'); if (!response.ok) throw new Error('current lookup failed'); const current = await response.json(); if (current.authorization?.authorization !== '{}' || current.authorization?.request_id !== '{}' || current.authorization?.revocation_revision !== {}) throw new Error('current projection differs from native record'); return true; }})()",
            f.root(), saved.id, request, saved.revocation_revision,
        )])
        .await;
    // Reload retains the same actual HttpOnly parent, not a separately logged-in
    // fixture client. The UI must re-read current authority before the badge.
    browser.run(&["reload"]).await;
    browser
        .run(&[
            "wait",
            "--text",
            "Confirmation available for this browser session",
        ])
        .await;
    browser
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Remove current confirmation",
            "--exact",
        ])
        .await;
    browser
        .run(&[
            "wait",
            "--text",
            "No current organization confirmation for this browser session.",
        ])
        .await;
    browser
        .run(&["wait", "--text", "Recorded confirmation removed."])
        .await;
    let removed = f.native_result(f.alice, request).await.unwrap();
    assert_eq!(removed.id, saved.id);
    assert!(removed.revoked);
    assert_eq!(removed.revocation_revision, saved.revocation_revision + 1);
    assert_eq!(f.h.provider.exchanges.load(Ordering::SeqCst), before + 1);
    assert_eq!(f.directory_revision().await, directory_revision);
    drop(browser);
    f.h.close().await;
}
