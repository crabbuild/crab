use super::fixture::Fixture;
use axum::http::StatusCode;
use serde_json::json;
use uuid::Uuid;

#[tokio::test(flavor = "multi_thread")]
async fn current_projection_supplies_exact_own_removal_metadata_without_lending_authority_to_a_new_parent()
 {
    let f = Fixture::new().await;
    let handoff = f.start(&f.parent, f.binding, Uuid::now_v7()).await;
    assert_eq!(
        f.finish(&f.parent, &handoff, "alice-id").await.status(),
        StatusCode::SEE_OTHER
    );
    let reference = f.current(&f.parent).await.unwrap();
    let current_path = format!("{}/session", f.root());
    let current = f.h.json(&current_path, &f.parent).await;
    let fact = f.status(&f.parent, handoff.request).await;
    let owned = &current["authorization"];
    assert_eq!(owned["request_id"], json!(handoff.request));
    assert_eq!(owned["authorization"], fact["authorization"]);
    assert_eq!(owned["revocation_revision"], fact["revocation_revision"]);
    assert_ne!(owned["request_id"], owned["authorization"]);
    assert_eq!(owned.as_object().unwrap().len(), 5);
    let next_parent = f.h.login().await;
    assert_ne!(
        f.parent(&next_parent).await.key,
        f.parent(&f.parent).await.key
    );
    assert_eq!(
        f.h.json(&current_path, &next_parent).await,
        json!({"authorization":null})
    );
    assert_eq!(f.status(&next_parent, handoff.request).await, fact);
    let response = f.h.write(
        reqwest::Method::POST,
        &format!("{}/authorizations/{}/revoke", f.root(), reference.authorization),
        &next_parent,
        json!({"request_id":owned["request_id"],"revocation_revision":owned["revocation_revision"],
            "reason":"Remove my prior browser confirmation using its actual current metadata"}),
    ).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(!f.checked(&f.parent, &reference).await);
    assert_eq!(
        f.h.json(&current_path, &f.parent).await,
        json!({"authorization":null})
    );
    assert_eq!(
        f.status(&next_parent, handoff.request).await["revoked"],
        true
    );
    f.h.close().await;
}
