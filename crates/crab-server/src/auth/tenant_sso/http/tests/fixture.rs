use crate::{
    auth::tenant_sso,
    cells::{
        Address,
        directory::GetDirectoryRevision,
        tenant::sso::{
            ParentSession,
            authorizations::{self, AuthorizationReference},
        },
    },
    tests::http::{Harness, management},
};
use axum::http::{HeaderMap, StatusCode, header};
use reqwest::Method;
use serde_json::{Value, json};
use std::{
    sync::atomic::Ordering,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

pub(super) struct Fixture {
    pub h: Harness,
    pub tenant: Uuid,
    pub connection: Uuid,
    pub alice: Uuid,
    pub bob: Uuid,
    pub binding: Uuid,
    pub parent: String,
}

pub(super) struct Handoff {
    pub request: Uuid,
    pub binding: Uuid,
    pub authorization: String,
    pub cookie: String,
    pub expires_at: u64,
}

pub(super) fn cookie(response: &reqwest::Response) -> String {
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with("crab_login="))
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

impl Fixture {
    pub async fn new() -> Self {
        Self::with_unrelated_bindings(0).await
    }

    pub async fn with_unrelated_bindings(count: usize) -> Self {
        let h = Harness::new(false).await;
        let parent = h.login().await;
        let alice = h.account_id("alice-id").await;
        let bob = h.account_id("bob-id").await;
        let initial = h.initial_connection().await;
        // These are explicit audited existing-account mappings, not provider
        // enrollment. They exercise the real bounded Directory page/cursor.
        for number in 0..count {
            let (status, _) = management::request(&h.server, "POST", "/internal/directory/identity-bindings", json!({
                "actor":alice,"connection_version":initial.draft_version,"account":alice,
                "identity":{"connection":initial.connection,"identity":{"issuer":h.provider.issuer,"subject":format!("paging-alias-{number}")}},
                "expected_version":0,"active":true,"reason":"Audited mapping for bounded own-binding page qualification"
            })).await;
            assert_eq!(status, StatusCode::OK);
        }
        let shared = h.configure_tenant_sso().await;
        let tenant = shared.tenant;
        let connection = shared.connection;
        Self {
            h,
            tenant,
            connection,
            alice,
            bob,
            binding: shared.binding,
            parent,
        }
    }

    pub fn root(&self) -> String {
        format!("/api/tenants/{}/sso", self.tenant)
    }

    pub async fn bind(&self, account: Uuid, subject: &str) -> Uuid {
        self.h
            .bind_tenant_identity(self.connection, self.alice, account, subject)
            .await
    }

    pub async fn start(&self, parent: &str, binding: Uuid, request: Uuid) -> Handoff {
        let response = self
            .h
            .write(
                Method::POST,
                &format!("{}/requests", self.root()),
                parent,
                json!({"request_id":request,"binding":binding}),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let cookie = cookie(&response);
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["request_id"], json!(request));
        Handoff {
            request,
            binding,
            authorization: body["authorization_url"].as_str().unwrap().into(),
            cookie,
            expires_at: body["expires_at"].as_u64().unwrap(),
        }
    }

    pub async fn callback_url(&self, handoff: &Handoff) -> String {
        let url = url::Url::parse(&handoff.authorization).unwrap();
        assert!(
            url.query_pairs()
                .any(|(name, value)| name == "max_age" && value == "600")
        );
        assert!(
            url.query_pairs()
                .any(|(name, value)| name == "scope" && value == "openid")
        );
        let response = self
            .h
            .http
            .get(&handoff.authorization)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        response.headers()[header::LOCATION]
            .to_str()
            .unwrap()
            .into()
    }

    pub async fn callback(
        &self,
        parent: &str,
        handoff: &Handoff,
        callback: &str,
        subject: &str,
    ) -> reqwest::Response {
        // The controlled IdP signs these actual claims. No native evidence or
        // ready flags replace the code/token/ID-token verification path.
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let old = self.h.provider.claims.lock().await.clone();
        self.h.provider.claims.lock().await.extend(
            serde_json::from_value::<serde_json::Map<String, Value>>(
                json!({"auth_time":now,"sub":subject,"groups":["TenantOnly"]}),
            )
            .unwrap(),
        );
        let response = self
            .h
            .http
            .get(callback)
            .header(header::COOKIE, format!("{parent}; {}", handoff.cookie))
            .send()
            .await
            .unwrap();
        *self.h.provider.claims.lock().await = old;
        response
    }

    pub async fn finish(
        &self,
        parent: &str,
        handoff: &Handoff,
        subject: &str,
    ) -> reqwest::Response {
        let callback = self.callback_url(handoff).await;
        self.callback(parent, handoff, &callback, subject).await
    }

    pub async fn status(&self, parent: &str, request: Uuid) -> Value {
        self.h
            .json(&format!("{}/requests/{request}", self.root()), parent)
            .await
    }

    pub async fn parent(&self, cookie: &str) -> ParentSession {
        let auth = self.h.server.auth.as_ref().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, cookie.parse().unwrap());
        let principal = auth.principal(&headers).await.unwrap();
        tenant_sso::capture(&self.h.server, &principal, self.tenant)
            .await
            .unwrap()
    }

    pub async fn current(&self, cookie: &str) -> Option<AuthorizationReference> {
        let parent = self.parent(cookie).await;
        tenant_sso::current_authorization(
            self.h.server.auth.as_ref().unwrap(),
            self.tenant,
            &parent,
        )
        .await
        .unwrap()
        .map(|current| current.authorization)
    }

    pub async fn checked(&self, cookie: &str, reference: &AuthorizationReference) -> bool {
        let parent = self.parent(cookie).await;
        tenant_sso::check_authorization(
            self.h.server.auth.as_ref().unwrap(),
            self.tenant,
            &parent,
            reference,
        )
        .await
        .unwrap()
    }

    pub async fn native_result(
        &self,
        account: Uuid,
        request: Uuid,
    ) -> Option<authorizations::AuthorizationSummary> {
        self.h
            .server
            .cells()
            .unwrap()
            .query::<authorizations::GetAuthorizationResult>(
                Address::Tenant(self.tenant),
                None,
                authorizations::ResultQuery {
                    actor: account,
                    account,
                    request,
                },
            )
            .await
            .unwrap()
            .output
    }

    pub async fn directory_revision(&self) -> u64 {
        self.h
            .server
            .cells()
            .unwrap()
            .query::<GetDirectoryRevision>(Address::Directory, None, ())
            .await
            .unwrap()
            .output
    }

    pub fn provider_requests(&self) -> (usize, usize, usize) {
        (
            self.h.provider.exchanges.load(Ordering::SeqCst),
            self.h.provider.metadata_requests.load(Ordering::SeqCst),
            self.h.provider.jwks_requests.load(Ordering::SeqCst),
        )
    }

    pub async fn disable(&self) {
        let base = format!(
            "/internal/tenants/{}/connections/{}",
            self.tenant, self.connection
        );
        let (status, current) = management::request(
            &self.h.server,
            "GET",
            &format!("{base}/sso?actor={}", self.alice),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = management::request(&self.h.server, "POST", &format!("{base}/disable-sso"),
            json!({"actor":self.alice,"connection":self.connection,"expected_version":current["version"],
                "expected_operator_version":1,"expected_operator_incarnation":1,"reason":"Stop current Tenant SSO authority"})).await;
        assert_eq!(status, StatusCode::OK);
    }
}
