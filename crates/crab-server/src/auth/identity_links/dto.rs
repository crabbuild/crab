use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct LinkRequest {
    pub request_id: Uuid,
    pub source_binding: Uuid,
    pub target_connection: Uuid,
}
#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct LinkStarted {
    pub request_id: Uuid,
    pub authorization_url: String,
    pub expires_at: u64,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) enum LinkFailure {
    VerificationFailed,
    AccountChanged,
    OidcAuthenticationRequired,
}
#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) enum LinkStatus {
    AwaitingSource { expires_at: u64 },
    AwaitingTarget { expires_at: u64 },
    Verifying { expires_at: u64 },
    Committing { expires_at: u64 },
    Linked { identity: Uuid },
    IdentityUnavailable,
    Failed { reason: LinkFailure },
    Expired,
}
