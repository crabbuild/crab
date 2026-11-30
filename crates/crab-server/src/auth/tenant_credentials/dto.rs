use crate::{
    RepositoryAccess, auth::PersonalCredential, cells::tenant::credentials::personal::Summary,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "TenantCredentialRequest"))]
pub(crate) struct ApprovalRequest {
    pub request_id: Uuid,
    pub credential: PersonalCredential,
    pub ceiling: RepositoryAccess,
    pub expires_at: u64,
    pub reason: String,
}
#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "TenantCredentialStatus"))]
pub(crate) enum Status {
    NotFound,
    Committing { expires_at: u64 },
    Expired,
    // Historical pointer facts are not fresh credential-use authority.
    Recorded { authorization: Summary },
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "TenantCredentialRevoke"))]
pub(crate) struct RevokeRequest {
    pub request_id: Uuid,
    pub revocation_revision: u64,
    pub reason: String,
}
#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "TenantCredentialRevoked"))]
pub(crate) struct Revoked {
    pub authorization: Uuid,
    pub revocation_revision: u64,
    pub revoked: bool,
}
