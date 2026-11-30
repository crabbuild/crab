use super::dto::{LinkFailure, LinkRequest};
use crate::{
    auth::{
        AuthError, AuthState, ConnectionContext, Identity, IdentitySource, Key, Session,
        SessionContext, connections::provider::ProviderSnapshot,
    },
    cells::{MutationIdentity, directory::identities::linking},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in crate::auth) struct ParentCapture {
    pub account: Uuid,
    pub session: Key,
    pub digest: Key,
    pub account_revision: u64,
    pub provisioning_revision: u64,
}
pub(in crate::auth) fn session_digest(
    account: Uuid,
    context: &SessionContext,
    identity: &Identity,
    groups: &[String],
    csrf: &str,
    expires_at: u64,
) -> Result<Key, AuthError> {
    Ok(blake3::derive_key(
        "crab identity link initiating session v1",
        &serde_json::to_vec(&(account, context, identity, groups, csrf, expires_at))?,
    ))
}
impl ParentCapture {
    pub(super) fn new(session: &Session, pins: (u64, u64)) -> Result<Self, AuthError> {
        Ok(Self {
            account: session.account,
            session: session.session_key,
            digest: session_digest(
                session.account,
                &session.context,
                &session.identity,
                &session.groups,
                &session.csrf,
                session.expires_at,
            )?,
            account_revision: pins.0,
            provisioning_revision: pins.1,
        })
    }
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "stage", rename_all = "snake_case", deny_unknown_fields)]
pub(in crate::auth) enum Progress {
    Source {
        target_provider: Box<ProviderSnapshot>,
    },
    Target {
        auth_time: u64,
        verified_at: u64,
        source_proof: Key,
    },
    Committing {
        mutation: MutationIdentity,
        input: Box<linking::Input>,
        target_provisioning_revision: u64,
    },
    Completed,
    Failed {
        reason: LinkFailure,
    },
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct LinkContext {
    pub(in crate::auth) request: LinkRequest,
    pub(in crate::auth) parent: ParentCapture,
    pub(in crate::auth) initiator: linking::ExistingIdentity,
    pub(in crate::auth) source: linking::ExistingIdentity,
    pub(in crate::auth) source_fence: linking::SourceFence,
    pub(in crate::auth) source_connection: ConnectionContext,
    pub(in crate::auth) source_kind: IdentitySource,
    pub(in crate::auth) source_provisioning_revision: u64,
    pub(in crate::auth) target_connection: ConnectionContext,
    pub(in crate::auth) target_kind: IdentitySource,
    pub(in crate::auth) preparation: Key,
    pub(in crate::auth) requested_at: u64,
    pub(in crate::auth) progress: Progress,
}

pub(in crate::auth) async fn provisioning(
    state: &AuthState,
    kind: &IdentitySource,
    identity: &crate::cells::directory::identities::Identity,
) -> Result<u64, AuthError> {
    if !matches!(kind, IdentitySource::PreparedOriginal { .. }) {
        return Ok(0);
    }
    // The caller positively validated the current native source and physical
    // namespace first. Independent identities never read this policy namespace.
    let current = state
        .read_provisioning(
            &state.provisioning_path(&identity.identity.issuer, &identity.identity.subject),
        )
        .await?;
    if current.suspended(state.require_provisioning) {
        return Err(AuthError::Suspended);
    }
    Ok(current.revision())
}
