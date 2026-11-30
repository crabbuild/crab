use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "TenantSsoConnection"))]
pub(crate) struct ConnectionChoice {
    pub id: Uuid,
    pub connection: Uuid,
    pub name: String,
    pub protocol: crate::AuthProvider,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "TenantSsoConnections"))]
pub(crate) struct ConnectionChoices {
    pub items: Vec<ConnectionChoice>,
    pub next: Option<Uuid>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "TenantSsoRequest"))]
pub(crate) struct BeginRequest {
    pub request_id: Uuid,
    pub binding: Uuid,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "TenantSsoStarted"))]
pub(crate) struct FlowStarted {
    pub request_id: Uuid,
    pub authorization_url: String,
    pub expires_at: u64,
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "TenantSsoStatus"))]
pub(crate) enum FlowStatus {
    NotFound,
    AwaitingProvider {
        expires_at: u64,
    },
    Verifying {
        expires_at: u64,
    },
    Committing {
        expires_at: u64,
    },
    Expired,
    Failed,
    // Pointer/current/revocation are recorded facts. This response must never
    // substitute for fresh parent, Directory and Tenant effect admission.
    Recorded {
        authorization: Uuid,
        revision: u64,
        revocation_revision: u64,
        expires_at: u64,
        revoked: bool,
        current: bool,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "TenantSsoRevoke"))]
pub(crate) struct RevokeRequest {
    pub request_id: Uuid,
    pub revocation_revision: u64,
    pub reason: String,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "TenantSsoRevoked"))]
pub(crate) struct Revoked {
    pub authorization: Uuid,
    pub revocation_revision: u64,
    pub revoked: bool,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "TenantSsoAuthorization"))]
pub(crate) struct SessionAuthorization {
    pub request_id: Uuid,
    pub revocation_revision: u64,
    pub authorization: Uuid,
    pub revision: u64,
    pub expires_at: u64,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "TenantSsoSession"))]
pub(crate) struct CurrentSession {
    pub authorization: Option<SessionAuthorization>,
}
