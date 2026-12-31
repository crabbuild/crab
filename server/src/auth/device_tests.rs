use super::*;
use crate::tests::http::Harness;
use serde_json::Value;

async fn challenge(h: &Harness) -> Value {
    let response = h
        .http
        .post(format!("{}{START}", h.origin))
        .form(&[("client_id", CLIENT), ("scope", "repo read:org")])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let data: Value = response.json().await.unwrap();
    assert_eq!(
        data["verification_uri"],
        format!("{}/-/login/device", h.origin)
    );
    assert_eq!(data["expires_in"], 600);
    assert_eq!(data["interval"], 5);
    data
}

async fn decision(h: &Harness, cookie: &str, grant: &Value) -> Value {
    let preview: Value = h
        .write(
            Method::POST,
            "/api/cli/device/preview",
            cookie,
            json!({"user_code":grant["user_code"]}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(preview["scopes"], json!(SCOPES));
    json!({"user_code":grant["user_code"], "confirmation":preview["confirmation"], "approve":true})
}

#[tokio::test]
async fn approval_is_session_bound_and_needs_csrf_and_explicit_consent() {
    let h = Harness::with_ci_key("device-consent").await;
    let cookie = h.login().await;
    let other = h.login().await;
    let grant = challenge(&h).await;
    let mut body = decision(&h, &cookie, &grant).await;
    let path = "/api/cli/device/decision";
    let response = h
        .http
        .post(format!("{}{path}", h.origin))
        .header(header::COOKIE, &cookie)
        .header(header::ORIGIN, &h.origin)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(
        !h.write(Method::POST, path, &other, body.clone())
            .await
            .status()
            .is_success()
    );
    body["approve"] = json!(false);
    assert_eq!(
        h.write(Method::POST, path, &cookie, body.clone())
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    body["approve"] = json!(true);
    assert!(
        !h.write(Method::POST, path, &cookie, body)
            .await
            .status()
            .is_success()
    );
    let auth = h.server.auth.as_ref().unwrap();
    let (flow, _) = lookup(auth, grant["user_code"].as_str().unwrap())
        .await
        .unwrap();
    assert!(matches!(flow.phase, Phase::Denied));
    h.close().await;
}

#[tokio::test]
async fn device_requests_reject_extra_scopes_and_wrong_client() {
    let h = Harness::with_ci_key("device-client").await;
    for (client, scopes) in [(CLIENT, "repo delete_repo"), ("other", "repo read:org")] {
        let result = h
            .http
            .post(format!("{}{START}", h.origin))
            .form(&[("client_id", client), ("scope", scopes)])
            .send()
            .await
            .unwrap();
        assert_eq!(result.status(), StatusCode::BAD_REQUEST);
    }
    h.close().await;
}

#[tokio::test]
async fn expired_code_cannot_be_confirmed_or_redeemed() {
    let h = Harness::with_ci_key("device-expired").await;
    let cookie = h.login().await;
    let grant = challenge(&h).await;
    let body = decision(&h, &cookie, &grant).await;
    let auth = h.server.auth.as_ref().unwrap();
    let (mut flow, tag) = lookup(auth, grant["user_code"].as_str().unwrap())
        .await
        .unwrap();
    flow.expires = now_epoch().unwrap();
    auth.state
        .store
        .update(
            &path(auth, &flow.user),
            serde_json::to_vec(&flow).unwrap().into(),
            tag,
        )
        .await
        .unwrap();
    assert_eq!(
        h.write(Method::POST, "/api/cli/device/decision", &cookie, body)
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    let result = exchange(auth, grant["device_code"].as_str().unwrap())
        .await
        .unwrap();
    assert_eq!(result.status(), StatusCode::BAD_REQUEST);
    h.close().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn competing_peers_issue_once_and_cannot_replay_a_lost_reply() {
    let h = Harness::with_ci_key("device-race").await;
    let cookie = h.login().await;
    let grant = challenge(&h).await;
    let body = decision(&h, &cookie, &grant).await;
    assert_eq!(
        h.write(Method::POST, "/api/cli/device/decision", &cookie, body)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    let first = h.replica_auth();
    let second = h.replica_auth();
    let device = grant["device_code"].as_str().unwrap();
    tokio::time::sleep(std::time::Duration::from_secs(INTERVAL)).await;
    let (a, b) = tokio::join!(exchange(&first, device), exchange(&second, device));
    let mut statuses = [a.unwrap().status(), b.unwrap().status()];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::BAD_REQUEST]);
    let restarted = h.replica_auth();
    assert_eq!(
        exchange(&restarted, device).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    let inventory = h.json("/api/personal-access-tokens", &cookie).await;
    assert_eq!(inventory["items"].as_array().unwrap().len(), 1);
    h.close().await;
}

#[tokio::test]
async fn revoking_approving_session_blocks_redemption() {
    let h = Harness::with_ci_key("device-revoked").await;
    let cookie = h.login().await;
    let grant = challenge(&h).await;
    let body = decision(&h, &cookie, &grant).await;
    assert_eq!(
        h.write(Method::POST, "/api/cli/device/decision", &cookie, body)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert!(
        h.write(Method::POST, "/auth/logout", &cookie, json!({}))
            .await
            .status()
            .is_success()
    );
    tokio::time::sleep(std::time::Duration::from_secs(INTERVAL)).await;
    let result = exchange(
        h.server.auth.as_ref().unwrap(),
        grant["device_code"].as_str().unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(result.status(), StatusCode::BAD_REQUEST);
    let bytes = axum::body::to_bytes(result.into_body(), 2048)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["error"],
        "access_denied"
    );
    h.close().await;
}

#[test]
fn early_polls_increase_the_interval_and_attempts_are_bounded() {
    let flow = Flow {
        user: [0; 32],
        device: [1; 32],
        expires: 600,
        request: Uuid::now_v7(),
        phase: Phase::Pending,
    };
    let mut admission = Admission::default();
    assert!(admission.early(&flow, 1));
    assert!(admission.early(&flow, 7));
    assert!(!admission.early(&flow, 22));
    for _ in 0..60 {
        admission.admit(1, Operation::Start).unwrap();
    }
    assert!(admission.admit(1, Operation::Start).is_err());
    assert!(admission.admit(61, Operation::Start).is_ok());
}

#[cfg(unix)]
#[tokio::test]
async fn pending_poll_uses_one_keyed_get_and_no_writes() {
    use crab_storage::{StorageObservation, StorageObserver, StorageOperation};

    #[derive(Default)]
    struct Requests(std::sync::Mutex<Vec<StorageOperation>>);

    impl StorageObserver for Requests {
        fn started(&self, op: StorageOperation) {
            self.0.lock().unwrap().push(op);
        }

        fn finished(&self, _: StorageObservation) {}
    }

    let h = Harness::with_ci_key("device-budget").await;
    let grant = challenge(&h).await;
    let requests = Arc::new(Requests::default());
    let mut replica = h.replica_auth();
    replica.state.store = replica
        .state
        .store
        .clone()
        .with_storage_observer(requests.clone());
    tokio::time::sleep(std::time::Duration::from_secs(INTERVAL)).await;
    let response = exchange(&replica, grant["device_code"].as_str().unwrap())
        .await
        .unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), 2048)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["error"],
        "authorization_pending"
    );
    assert_eq!(*requests.0.lock().unwrap(), [StorageOperation::Get]);
    h.close().await;
}
