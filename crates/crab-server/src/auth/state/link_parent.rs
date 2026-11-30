use super::*;
use crate::auth::identity_links::context::{ParentCapture, session_digest};
impl AuthState {
    pub(in crate::auth) async fn verify_link_parent(
        &self,
        parent: &ParentCapture,
        initiator: &crate::cells::directory::identities::linking::ExistingIdentity,
    ) -> Result<(), AuthError> {
        let Some(current) = self
            .session_check(parent.session, None)
            .await
            .await
            .map_err(|source| AuthError::SessionVerification { source })?
        else {
            return Err(AuthError::Invalid);
        };
        if current.context.identity.binding.id != initiator.binding.id
            || current.context.identity.binding.version != initiator.binding.version
            || current.context.identity.binding.incarnation != initiator.binding.incarnation
            || current.context.identity.connection.snapshot_digest != initiator.connection
            || current.identity.issuer != initiator.binding.identity.identity.issuer
            || current.identity.subject != initiator.binding.identity.identity.subject
            || initiator.binding.account != parent.account
            || current.account != parent.account
            || current.account_revision != parent.account_revision
            || current.provisioning_revision != parent.provisioning_revision
            || current.expires_at <= now_epoch()?
            || current.context.identity.connection.owner
                != crate::cells::directory::connections::Owner::Platform
            || session_digest(
                current.account,
                &current.context,
                &current.identity,
                &current.groups,
                &current.csrf,
                current.expires_at,
            )? != parent.digest
        {
            return Err(AuthError::Invalid);
        }
        Ok(())
    }
}
