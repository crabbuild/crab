use crate::{
    auth::{Authentication, PersonalCredential, Principal},
    cells::{
        Address,
        tenant::credentials::{personal, policy},
    },
    tests::http::{Harness, tenant_sso::TenantSso},
};
use axum::http::StatusCode;
use reqwest::Method;
use serde_json::{Value, json};
use std::{
    sync::atomic::Ordering,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

pub(super) struct Fixture {
    pub h: Harness,
    pub tenant: TenantSso,
    pub parent: String,
}
impl Fixture {
    pub async fn new() -> Self {
        let h = Harness::with_ci_key("personal-tenant-approval").await;
        let parent = h.login().await;
        let tenant = h.configure_tenant_sso().await;
        let result = h
            .server
            .cells()
            .unwrap()
            .command::<policy::SetPersonalPolicy>(
                Address::Tenant(tenant.tenant),
                crate::app::mutation_identity().unwrap(),
                policy::SetPolicyInput {
                    actor: tenant.alice,
                    expected_version: 0,
                    expected_operator_version: 1,
                    expected_operator_incarnation: 1,
                    personal_tokens: Some(policy::Rule {
                        max_lifetime_secs: 90 * 86400,
                        ceiling: crate::RepositoryAccess::Write,
                    }),
                    s3_keys: Some(policy::Rule {
                        max_lifetime_secs: 90 * 86400,
                        ceiling: crate::RepositoryAccess::Write,
                    }),
                    reason: "Explicit native administrator personal credential policy".into(),
                },
            )
            .await
            .unwrap()
            .output;
        assert!(matches!(result, crate::cells::tenant::Change::Applied(_)));
        Self { h, tenant, parent }
    }
    pub fn root(&self) -> String {
        format!("/api/tenants/{}/credentials", self.tenant.tenant)
    }
    pub fn auth(&self) -> &Authentication {
        self.h.server.auth.as_ref().unwrap()
    }
    pub fn now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }
    pub fn exchanges(&self) -> usize {
        self.h.provider.exchanges.load(Ordering::SeqCst)
    }
    pub async fn sso(&self, parent: &str, binding: Uuid, subject: &str) -> Uuid {
        self.h
            .complete_tenant_sso(self.tenant.tenant, parent, binding, subject)
            .await
    }
    pub async fn pat(&self, parent: &str) -> (PersonalCredential, String) {
        let response=self.h.write(Method::POST,"/api/personal-access-tokens",parent,json!({"name":"Tenant-scoped approval target","scopes":["repo","read:org"],"expires_in_days":90})).await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let body: Value = response.json().await.unwrap();
        (
            PersonalCredential::PersonalToken {
                id: serde_json::from_value(body["id"].clone()).unwrap(),
            },
            body["token"].as_str().unwrap().into(),
        )
    }
    pub async fn s3(&self, parent: &str) -> (PersonalCredential, String) {
        let response = self
            .h
            .write(
                Method::POST,
                "/api/s3-access-keys",
                parent,
                json!({"name":"Tenant key approval target","scope":"write","expires_in_days":90}),
            )
            .await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let body: Value = response.json().await.unwrap();
        let access = body["access_key_id"].as_str().unwrap();
        let (_, principal) = self.auth().s3_credential(access).await.unwrap().unwrap();
        (principal.personal_credential().unwrap(), access.into())
    }
    pub async fn principal(&self, token: &str) -> Principal {
        self.auth()
            .verify_personal_token(token)
            .await
            .unwrap()
            .unwrap()
    }
    pub fn input(&self, credential: PersonalCredential) -> Value {
        json!({"request_id":Uuid::now_v7(),"credential":credential,"ceiling":"write","expires_at":Self::now()+7*86400,"reason":"Approve this exact personal record for current Tenant grants"})
    }
    pub async fn facts(&self, parent: &str, request: Uuid) -> Value {
        self.h
            .json(&format!("{}/requests/{request}", self.root()), parent)
            .await
    }
    pub async fn native_result(&self, request: Uuid) -> Option<personal::Summary> {
        self.h
            .server
            .cells()
            .unwrap()
            .query::<personal::GetCredentialAuthorizationResult>(
                Address::Tenant(self.tenant.tenant),
                None,
                personal::ResultQuery {
                    actor: self.tenant.alice,
                    account: self.tenant.alice,
                    request,
                },
            )
            .await
            .unwrap()
            .output
    }
}
