//! Viewer routes through a real Hub listener.
use axum::http::StatusCode;
use reqwest::Method;
use serde_json::{Value, json};

use super::{Client, file, header, serve};
use crate::tests::http::Harness;

struct Reply {
    status: StatusCode,
    code: Option<String>,
    commit: Option<String>,
    body: bytes::Bytes,
}

async fn get(request: reqwest::RequestBuilder) -> Reply {
    let response = request.send().await.unwrap();
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .map(|value| value.to_str().unwrap().to_owned())
    };
    let (status, code, commit) = (
        response.status(),
        header("x-error-code"),
        header("x-crab-commit"),
    );
    Reply {
        status,
        code,
        commit,
        body: response.bytes().await.unwrap(),
    }
}

/// Alice with a token and its credential ID, and her private dataset
/// `alice/secret` holding one CSV file.
async fn secret(h: &Harness, endpoint: &str) -> (String, String, String) {
    let cookie = h.login().await;
    h.choose_username(&cookie, "alice").await;
    let session = h.json("/api/session", &cookie).await;
    let issued: Value = h
        .write(
            Method::POST,
            "/api/personal-access-tokens",
            &cookie,
            json!({"name": "Viewer client", "scopes": ["repo"], "expires_in_days": 7, "request_id": uuid::Uuid::now_v7(), "expected_sign_in_id": session["sign_in_id"]}),
        )
        .await
        .json()
        .await
        .unwrap();
    let token = issued["credential"]["token"].as_str().unwrap().to_owned();
    let id = issued["credential"]["id"].as_str().unwrap().to_owned();
    let hub = Client {
        h,
        endpoint,
        token: &token,
    };
    let (status, created) = hub
        .json(
            Method::POST,
            "/api/repos/create",
            json!({"name": "secret", "visibility": "private", "type": "dataset"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let (status, committed) = hub
        .commit(
            "alice/secret",
            &[header("Add data"), file("train.csv", b"id\n1\n")],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{committed}");
    (cookie, token, id)
}

#[tokio::test]
async fn viewer_answers_unreadable_and_missing_datasets_alike() {
    let h = Harness::with_ci_key("huggingface-viewer").await;
    let listener = serve(&h).await;
    secret(&h, &listener.endpoint).await;
    let anonymous = |query: &str| h.http.get(format!("{}/splits?{query}", listener.endpoint));
    let unreadable = get(anonymous("dataset=alice/secret")).await;
    let missing = get(anonymous("dataset=alice/missing&ignored=1")).await;
    let view = |reply: Reply| (reply.status, reply.code, reply.commit, reply.body);
    assert_eq!(
        view(unreadable),
        (
            StatusCode::NOT_FOUND,
            Some("ResponseNotFound".into()),
            None,
            view(missing).3
        )
    );
}

#[tokio::test]
async fn viewer_requires_the_dataset_parameter() {
    let h = Harness::with_ci_key("huggingface-viewer").await;
    let listener = serve(&h).await;
    let reply = get(h
        .http
        .get(format!("{}/rows?split=train", listener.endpoint)))
    .await;
    assert_eq!(
        (reply.status, reply.code.as_deref()),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Some("MissingRequiredParameter")
        )
    );
}

#[tokio::test]
async fn viewer_rejects_a_revoked_token_on_its_next_request() {
    let h = Harness::with_ci_key("huggingface-viewer").await;
    let listener = serve(&h).await;
    let (cookie, token, id) = secret(&h, &listener.endpoint).await;
    let request = || {
        h.http
            .get(format!(
                "{}/is-valid?dataset=alice/secret",
                listener.endpoint
            ))
            .bearer_auth(&token)
    };
    let admitted = get(request()).await;
    let revoked = h
        .write(
            Method::DELETE,
            &format!("/api/personal-access-tokens/{id}"),
            &cookie,
            json!({}),
        )
        .await;
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
    let rejected = get(request()).await;
    assert_eq!(
        (
            admitted.commit.map(|commit| commit.len()),
            rejected.status,
            rejected.code.as_deref()
        ),
        (
            Some(40),
            StatusCode::UNAUTHORIZED,
            Some("ExternalUnauthenticatedError")
        )
    );
}
