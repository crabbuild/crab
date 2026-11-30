use super::{Harness, management};
use axum::http::{StatusCode, header};
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) struct TenantSso {
    pub tenant: Uuid,
    pub connection: Uuid,
    pub alice: Uuid,
    pub bob: Uuid,
    pub binding: Uuid,
}

impl Harness {
    pub(crate) async fn complete_tenant_sso(
        &self,
        tenant: Uuid,
        parent: &str,
        binding: Uuid,
        subject: &str,
    ) -> Uuid {
        let request = Uuid::now_v7();
        let response = self
            .write(
                Method::POST,
                &format!("/api/tenants/{tenant}/sso/requests"),
                parent,
                json!({"request_id":request,"binding":binding}),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let flow_cookie = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .find_map(|v| {
                v.to_str()
                    .ok()
                    .filter(|v| v.starts_with("crab_login="))
                    .map(|v| v.split(';').next().unwrap().to_owned())
            })
            .unwrap();
        let body: Value = response.json().await.unwrap();
        let destination = self
            .http
            .get(body["authorization_url"].as_str().unwrap())
            .send()
            .await
            .unwrap();
        assert_eq!(destination.status(), StatusCode::SEE_OTHER);
        let callback = destination.headers()[header::LOCATION].to_str().unwrap();
        let old = self.provider.claims.lock().await.clone();
        self.provider.claims.lock().await.insert(
            "auth_time".into(),
            json!(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs()
            ),
        );
        self.provider
            .claims
            .lock()
            .await
            .insert("sub".into(), json!(subject));
        let response = self
            .http
            .get(callback)
            .header(header::COOKIE, format!("{parent}; {flow_cookie}"))
            .send()
            .await
            .unwrap();
        *self.provider.claims.lock().await = old;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let current = self
            .json(&format!("/api/tenants/{tenant}/sso/session"), parent)
            .await;
        serde_json::from_value(current["authorization"]["authorization"].clone()).unwrap()
    }

    pub(crate) async fn configure_tenant_sso(&self) -> TenantSso {
        let h = self;
        let alice = h.account_id("alice-id").await;
        let bob = h.account_id("bob-id").await;
        let initial = h.initial_connection().await;
        let tenant = Uuid::now_v7();
        let (status, _) = management::request(&h.server, "POST", &format!("/internal/tenants/{tenant}"),
            json!({"owner":{"issuer":h.provider.issuer,"subject":"alice-id"},"name":"Explicit SSO tenant"})).await;
        assert_eq!(status, StatusCode::OK);
        let connection = Uuid::now_v7();
        let mut client = initial.evidence.client;
        let crate::auth::connections::ClientConfig::Oidc { client_id, .. } = &mut client else {
            panic!("Tenant fixture requires OIDC")
        };
        *client_id = format!("tenant-{tenant}-{connection}");
        let base = format!("/internal/tenants/{tenant}/connections/{connection}");
        let (status, _) = management::request(
            &h.server,
            "PUT",
            &base,
            json!({"actor":alice,"expected_version":0,"name":"Work identity","client":client}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, candidate) = management::request(
            &h.server,
            "GET",
            &format!("{base}/qualification?actor={alice}"),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, test) = management::request(&h.server, "POST", &format!("{base}/test"), json!({
            "actor":alice,"expected_version":candidate["version"],"expected_draft_version":candidate["draft_version"],
            "reason":"Earn Tenant registration evidence through actual OIDC"
        })).await;
        assert_eq!(status, StatusCode::OK);
        let (callback, test_cookie) = h
            .begin_connection_test(test["authorization_url"].as_str().unwrap())
            .await;
        let response = h
            .http
            .get(callback)
            .header(header::COOKIE, test_cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let (status, tested) = management::request(
            &h.server,
            "GET",
            &format!("{base}/qualification?actor={alice}"),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = management::request(&h.server, "POST", &format!("{base}/approve-sso"), json!({
            "actor":alice,"connection":connection,"expected_version":tested["version"],"expected_draft_version":tested["draft_version"],
            "expected_operator_version":1,"expected_operator_incarnation":1,"test":test["test"],"reason":"Approve the actual earned Tenant OIDC receipt"
        })).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = management::request(&h.server, "PUT", &format!("/internal/tenants/{tenant}/sso-policy"), json!({
            "actor":alice,"expected_version":0,"expected_operator_version":1,"expected_operator_incarnation":1,"max_auth_age_secs":600,
            "connections":[{"connection":connection,"test":test["test"],"requirement":{"kind":"signed_authentication"}}],
            "reason":"Explicit age-window SSO policy for the earned receipt"
        })).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = management::request(
            &h.server,
            "PUT",
            &format!("/internal/tenants/{tenant}/accounts/{bob}"),
            json!({"actor":alice,"expected_version":0,"active":true,"administrator":false}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let binding = h
            .bind_tenant_identity(connection, alice, alice, "alice-id")
            .await;
        TenantSso {
            tenant,
            connection,
            alice,
            bob,
            binding,
        }
    }

    pub(crate) async fn bind_tenant_identity(
        &self,
        connection: Uuid,
        operator: Uuid,
        account: Uuid,
        subject: &str,
    ) -> Uuid {
        let (status, binding) = management::request(&self.server, "POST", "/internal/directory/identity-bindings", json!({
            "actor":operator,"connection_version":1,"account":account,"identity":{"connection":connection,
                "identity":{"issuer":self.provider.issuer,"subject":subject}},"expected_version":0,"active":true,
            "reason":"Explicit audited Tenant identity mapping to an existing account"
        })).await;
        assert_eq!(status, StatusCode::OK);
        serde_json::from_value(binding["id"].clone()).unwrap()
    }
}
