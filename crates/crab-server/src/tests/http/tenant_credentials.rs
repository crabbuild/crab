use super::{Harness, management, organizations, tenant_sso::TenantSso};
use crate::{RepositoryAccess, auth::PersonalCredential};
use axum::http::StatusCode;
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) struct TenantResource {
    pub tenant: TenantSso,
    pub organization: Uuid,
    pub repository: Uuid,
    pub owner: String,
    pub name: String,
}

impl Harness {
    pub(crate) async fn configure_tenant_resource(
        &self,
        parent: &str,
        name: &str,
        visibility: crate::catalog::visibility::Visibility,
    ) -> TenantResource {
        let (organization, alice, _) = organizations::bootstrap(self).await;
        let tenant = self.configure_tenant_sso().await;
        assert_eq!(alice, tenant.alice);
        let (status, body) = management::request(
            &self.server,
            "POST",
            &format!(
                "/internal/tenants/{}/organizations/{organization}",
                tenant.tenant
            ),
            json!({"actor":alice}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let response=self.write(Method::POST,&format!("/api/organizations/{organization}/repositories/creation"),parent,
            json!({"request_id":Uuid::now_v7(),"name":name,"description":"Explicit personal credential resource","visibility":visibility})).await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let body: Value = response.json().await.unwrap();
        TenantResource {
            tenant,
            organization,
            repository: serde_json::from_value(body["id"].clone()).unwrap(),
            owner: body["owner"].as_str().unwrap().into(),
            name: body["name"].as_str().unwrap().into(),
        }
    }

    pub(crate) async fn allow_tenant_personal_policy(&self, tenant: &TenantSso) {
        let (status,body)=management::request(&self.server,"PUT",
            &format!("/internal/tenants/{}/personal-credential-policy",tenant.tenant),json!({
                "actor":tenant.alice,"expected_version":0,"expected_operator_version":1,"expected_operator_incarnation":1,
                "personal_tokens":{"max_lifetime_secs":7776000,"ceiling":"admin"},
                "s3_keys":{"max_lifetime_secs":7776000,"ceiling":"admin"},
                "reason":"Explicit policy for personal resource-use qualification"})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    pub(crate) async fn approve_tenant_personal(
        &self,
        tenant: Uuid,
        parent: &str,
        credential: PersonalCredential,
        ceiling: RepositoryAccess,
    ) -> Value {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let response=self.write(Method::POST,&format!("/api/tenants/{tenant}/credentials/requests"),parent,json!({
            "request_id":Uuid::now_v7(),"credential":credential,"ceiling":ceiling,"expires_at":now+86400,
            "reason":"Explicit own credential approval for resource effects"})).await;
        assert_eq!(response.status(), StatusCode::OK);
        response.json::<Value>().await.unwrap()["authorization"].clone()
    }
}
