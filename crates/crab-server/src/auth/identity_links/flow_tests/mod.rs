use super::*;
use crate::{
    auth::{Authentication, FlowPhase, OAuthState, now_epoch},
    cells::directory::{IdentityKey, LookupAccounts, identities::linking},
    tests::http::{Harness, KEY_ONE},
};
use axum::http::{StatusCode, header};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;

mod admission;
mod recovery;
mod security;

struct BrowserFlow {
    request: dto::LinkRequest,
    authorization: String,
    cookie: String,
}
fn flow_cookie(response: &reqwest::Response) -> String {
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|header| header.to_str().ok())
        .find_map(|value| {
            value
                .strip_prefix("crab_login=")
                .map(|_| value.split(';').next().unwrap().to_owned())
        })
        .unwrap()
}
fn state(flow: &BrowserFlow) -> OAuthState {
    OAuthState::parse(flow.cookie.strip_prefix("crab_login=").unwrap()).unwrap()
}
async fn own_source(h: &Harness, parent: &str) -> Uuid {
    serde_json::from_value(
        h.json("/api/account/identities", parent).await["items"][0]["id"].clone(),
    )
    .unwrap()
}
async fn request(h: &Harness, parent: &str, source: Uuid, target: Uuid) -> BrowserFlow {
    let request = dto::LinkRequest {
        request_id: Uuid::now_v7(),
        source_binding: source,
        target_connection: target,
    };
    start(h, parent, request).await
}
async fn start(h: &Harness, parent: &str, request: dto::LinkRequest) -> BrowserFlow {
    let response = post(h, parent, "/api/account/identities", json!(request)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = flow_cookie(&response);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["request_id"], json!(request.request_id));
    BrowserFlow {
        request,
        authorization: body["authorization_url"].as_str().unwrap().into(),
        cookie,
    }
}
async fn post(h: &Harness, parent: &str, path: &str, value: Value) -> reqwest::Response {
    let session = h.json("/api/session", parent).await;
    h.http
        .post(format!("{}{path}", h.origin))
        .header(header::COOKIE, parent)
        .header(header::ORIGIN, &h.origin)
        .header("x-csrf-token", session["csrf"].as_str().unwrap())
        .json(&value)
        .send()
        .await
        .unwrap()
}
async fn authorize(h: &Harness, destination: &str) -> String {
    let response = h.http.get(destination).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    response.headers()[header::LOCATION]
        .to_str()
        .unwrap()
        .into()
}
async fn callback(h: &Harness, parent: &str, flow_cookie: &str, url: &str) -> reqwest::Response {
    h.http
        .get(url)
        .header(header::COOKIE, format!("{parent}; {flow_cookie}"))
        .send()
        .await
        .unwrap()
}
async fn source(h: &Harness, parent: &str, flow: BrowserFlow) -> BrowserFlow {
    let parsed = url::Url::parse(&flow.authorization).unwrap();
    assert!(
        parsed
            .query_pairs()
            .any(|(name, value)| name == "max_age" && value == "0")
    );
    assert!(
        parsed
            .query_pairs()
            .any(|(name, value)| name == "scope" && value == "openid")
    );
    assert!(!parsed.query_pairs().any(|(name, _)| name == "claims"));
    let url = authorize(h, &flow.authorization).await;
    let response = callback(h, parent, &flow.cookie, &url).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let cookie = flow_cookie(&response);
    assert_ne!(cookie, flow.cookie);
    let authorization = response.headers()[header::LOCATION]
        .to_str()
        .unwrap()
        .into();
    BrowserFlow {
        request: flow.request,
        authorization,
        cookie,
    }
}
async fn finish(h: &Harness, parent: &str, flow: &BrowserFlow) -> reqwest::Response {
    let url = authorize(h, &flow.authorization).await;
    callback(h, parent, &flow.cookie, &url).await
}
async fn status(h: &Harness, parent: &str, request: Uuid) -> Value {
    h.json(
        &format!("/api/account/identities/requests/{request}"),
        parent,
    )
    .await
}
async fn audit(h: &Harness, account: Uuid) -> Vec<linking::Event> {
    h.server
        .cells()
        .unwrap()
        .query::<linking::ReadLinkAudit>(
            Address::Directory,
            None,
            linking::AuditQuery {
                account,
                after: None,
            },
        )
        .await
        .unwrap()
        .output
        .items
}
async fn binding_count(h: &Harness, account: Uuid) -> usize {
    h.server
        .cells()
        .unwrap()
        .query::<identities::ListAccountBindings>(
            Address::Directory,
            None,
            identities::AccountQuery {
                account,
                after: None,
            },
        )
        .await
        .unwrap()
        .output
        .items
        .len()
}
async fn target(h: &Harness) -> crate::auth::connections::RuntimeSnapshot {
    h.configure_connection(crate::tests::http::distinct_application(
        h.initial_connection().await.evidence.client,
    ))
    .await
}
fn logout_token_and_claims(h: &Harness) -> (String, Value) {
    use jsonwebtoken::{Algorithm, EncodingKey, Header};
    let mut header = Header::new(Algorithm::EdDSA);
    header.kid = Some("one".into());
    header.typ = Some("logout+jwt".into());
    let now = now_epoch().unwrap();
    let claims = json!({"iss":h.provider.issuer,"sub":"alice-id","aud":"crab-browser","iat":now,"exp":now+300,"jti":Uuid::now_v7(),"events":{"http://schemas.openid.net/event/backchannel-logout":{}}});
    let token = jsonwebtoken::encode(
        &header,
        &claims,
        &EncodingKey::from_ed_pem(KEY_ONE.as_bytes()).unwrap(),
    )
    .unwrap();
    (token, claims)
}
fn logout_token(h: &Harness) -> String {
    logout_token_and_claims(h).0
}

async fn logout_source(h: &Harness) -> reqwest::Response {
    h.http
        .post(format!(
            "{}/auth/connections/{}/backchannel-logout",
            h.origin,
            h.initial_connection().await.connection
        ))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(
            url::form_urlencoded::Serializer::new(String::new())
                .append_pair("logout_token", &logout_token(h))
                .finish(),
        )
        .send()
        .await
        .unwrap()
}
async fn github_runtime(
    h: &Harness,
) -> (
    crate::auth::connections::RuntimeSnapshot,
    tempfile::NamedTempFile,
) {
    use crate::auth::connections::ClientConfig;
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), "fixture-only-secret").unwrap();
    let runtime = h
        .configure_connection(ClientConfig::GitHub {
            issuer: h.provider.issuer.clone(),
            client_id: "crab-browser".into(),
            client_secret_file: file.path().into(),
            endpoints: crate::GitHubConfig {
                authorize_url: format!("{}/github/authorize", h.provider.issuer),
                token_url: format!("{}/github/token", h.provider.issuer),
                api_url: format!("{}/github/", h.provider.issuer),
            },
        })
        .await;
    (runtime, file)
}
async fn github_parent(h: &Harness, account: Uuid) -> (String, tempfile::NamedTempFile) {
    let (runtime, file) = github_runtime(h).await;
    let outcome = h
        .server
        .cells()
        .unwrap()
        .command::<identities::OperatorSetBinding>(
            Address::Directory,
            crate::app::mutation_identity().unwrap(),
            identities::OperatorChange {
                actor: account,
                connection_version: runtime.draft_version,
                account,
                identity: identities::Identity {
                    connection: runtime.connection,
                    identity: IdentityKey {
                        issuer: h.provider.issuer.clone(),
                        subject: "4242".into(),
                    },
                },
                expected_version: 0,
                active: true,
                reason: "Model an existing audited same-account GitHub method".into(),
            },
        )
        .await
        .unwrap()
        .output;
    assert!(matches!(outcome, identities::Outcome::Applied(_)));
    let cookie = h.login_connection(runtime.connection).await;
    assert_eq!(
        h.json("/api/session", &cookie).await["account"],
        json!(account)
    );
    (cookie, file)
}

async fn parent_facts(h: &Harness, cookie: &str) -> (crate::auth::SessionContext, Vec<String>) {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(header::COOKIE, cookie.parse().unwrap());
    let principal = h
        .server
        .auth
        .as_ref()
        .unwrap()
        .principal(&headers)
        .await
        .unwrap();
    let session = principal.user_session().unwrap();
    (session.context.clone(), session.groups.clone())
}
