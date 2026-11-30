use super::{AuthError, Authentication, IdentityContext, IdentitySource, Session};
use crate::cells::{
    Address,
    directory::{
        IdentityKey,
        connections::platform::lifecycle::GetRuntime,
        identities::{GetBinding, preparation::Status},
        notifications::email::{Consent, ConsentSource, client_fingerprint},
    },
};

impl Authentication {
    pub(crate) async fn notification_consent(
        &self,
        session: &Session,
    ) -> Result<Consent, AuthError> {
        let (account_revision, provisioning_revision) = self
            .state
            .session_issuance(session)
            .await?
            .ok_or(AuthError::AccountChanged)?;
        let binding = self
            .state
            .cells
            .query::<GetBinding>(
                Address::Directory,
                None,
                session.context.identity.binding.id,
            )
            .await?
            .output
            .ok_or(AuthError::Invalid)?;
        let key = IdentityKey {
            issuer: session.identity.issuer.clone(),
            subject: session.identity.subject.clone(),
        };
        session
            .context
            .identity
            .validate_binding(session.account, &key, &binding)?;
        Ok(Consent::connection(
            binding,
            session.context.identity.connection.generation,
            account_revision,
            provisioning_revision,
        )?)
    }

    pub(crate) async fn notification_consent_active(
        &self,
        consent: &Consent,
    ) -> Result<bool, AuthError> {
        let binding = &consent.binding;
        if !binding.active {
            return Ok(false);
        }
        let Some(runtime) = self
            .state
            .cells
            .query::<GetRuntime>(Address::Directory, None, binding.identity.connection)
            .await?
            .output
        else {
            return Ok(false);
        };
        if let ConsentSource::Connection { generation } = &consent.source
            && *generation != runtime.generation
        {
            return Ok(false);
        }
        let progress = self
            .state
            .cells
            .query::<Status>(Address::Directory, None, ())
            .await?
            .output
            .ok_or(AuthError::PreparationRequired)?;
        if let ConsentSource::Original {
            client,
            preparation,
        } = &consent.source
        {
            self.state.original_namespace(&progress).await?;
            if binding.identity.connection != progress.connection
                || *preparation != progress.completed_digest()?
                || *client != client_fingerprint(&progress.client)?
            {
                return Ok(false);
            }
        }
        let context = IdentityContext::new(
            &runtime,
            IdentitySource::for_connection(&runtime, &progress)?,
            binding,
        )?;
        let (account, provisioning) = tokio::try_join!(
            self.account_state(binding.account),
            self.state.validate_identity_context(
                &context,
                binding.account,
                &binding.identity.identity
            ),
        )?;
        let Some(provisioning) = provisioning else {
            return Ok(false);
        };
        // Revocation pins come from the consent capture. Current facts can deny
        // delivery, but can never promote an old consent to a newer revision.
        Ok(!account.suspended
            && account.revision == consent.account_revision
            && !provisioning.state.suspended(provisioning.required)
            && provisioning.state.revision() == consent.provisioning_revision)
    }
}
