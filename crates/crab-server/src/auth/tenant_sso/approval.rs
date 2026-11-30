use super::*;
use crate::{
    auth::connections::provider::ProviderSnapshot,
    cells::tenant::connections::{DraftKey, qualification},
};

impl Authentication {
    pub(crate) async fn approve_tenant_sso_connection(
        &self,
        tenant: Uuid,
        input: runtime::ApproveInput,
    ) -> Result<runtime::Outcome, AuthError> {
        let _permit = self.admission.try_acquire().map_err(|_| AuthError::Busy)?;
        if tenant.is_nil()
            || input.connection.is_nil()
            || input.actor.is_nil()
            || input.test.is_nil()
            || !crate::catalog::identity::valid_reason(&input.reason)
        {
            return Err(AuthError::Invalid);
        }
        // All administration and captured operator fences precede provider IO.
        // The native mutation repeats them before transport receipt replay.
        let candidate = self
            .state
            .cells
            .query::<qualification::GetTestCandidate>(
                Address::Tenant(tenant),
                None,
                DraftKey {
                    actor: input.actor,
                    connection: input.connection,
                },
            )
            .await?
            .output;
        let Some(candidate) = candidate else {
            return Ok(runtime::Outcome::UnknownConnection);
        };
        if candidate.tenant != tenant
            || candidate.qualification_version != input.expected_version
            || candidate.draft.version != input.expected_draft_version
        {
            return Ok(runtime::Outcome::Conflict);
        }
        if candidate.operator_version != input.expected_operator_version
            || candidate.operator_incarnation != input.expected_operator_incarnation
        {
            return Err(AuthError::Forbidden);
        }
        let (owner, state, receipt) = tokio::try_join!(
            self.state.cells.query::<GetConnectionOwner>(
                Address::Directory,
                None,
                input.connection
            ),
            self.state.cells.query::<runtime::GetConnectionLifecycle>(
                Address::Tenant(tenant),
                None,
                DraftKey {
                    actor: input.actor,
                    connection: input.connection
                }
            ),
            self.state.cells.query::<qualification::GetTestReceipt>(
                Address::Tenant(tenant),
                None,
                qualification::TestKey {
                    actor: input.actor,
                    connection: input.connection,
                    test: input.test
                }
            ),
        )?;
        if owner.output != Some(Owner::Tenant { tenant }) {
            return Err(AuthError::Invalid);
        }
        let Some(state) = state.output else {
            return Ok(runtime::Outcome::UnknownConnection);
        };
        let Some(receipt) = receipt.output else {
            return Ok(runtime::Outcome::TestRequired);
        };
        if state.version != input.expected_version {
            return Ok(runtime::Outcome::Conflict);
        }
        if state.tested != Some(input.test) || receipt.draft.client != candidate.draft.client {
            return Ok(runtime::Outcome::TestRequired);
        }
        let snapshot = ProviderSnapshot {
            connection: input.connection,
            owner: Owner::Tenant { tenant },
            client: receipt.evidence.client,
            callback: receipt.evidence.callback,
            secret_version: receipt.evidence.secret_version,
            endpoints: receipt.evidence.endpoints,
            capabilities: receipt.evidence.capabilities,
            metadata_witness: receipt.evidence.network_evidence,
        };
        provider::resume_connection_test(
            &snapshot,
            Owner::Tenant { tenant },
            &self.config.public_url,
            &self.cursor_key(),
        )
        .await?;
        let application = Application::from_client(&snapshot.client)?.ok_or(AuthError::Invalid)?;
        let reserved = self
            .state
            .cells
            .command::<crate::cells::directory::connections::oidc_applications::Reserve>(
                Address::Directory,
                crate::app::mutation_identity()
                    .map_err(|error| AuthError::Authority(Box::new(error)))?,
                crate::cells::directory::connections::oidc_applications::Input {
                    actor: input.actor,
                    connection: input.connection,
                    owner: Owner::Tenant { tenant },
                    application,
                    reason: input.reason.clone(),
                },
            )
            .await?
            .output;
        if matches!(
            reserved,
            crate::cells::directory::connections::oidc_applications::Outcome::Conflict
        ) {
            return Ok(runtime::Outcome::Conflict);
        }
        // Reservation is permanent even if the later Tenant CAS loses. Retry
        // this UUID; a new connection cannot adopt the earned app registration.
        Ok(self
            .state
            .cells
            .command::<runtime::ApproveConnection>(
                Address::Tenant(tenant),
                crate::app::mutation_identity()
                    .map_err(|error| AuthError::Authority(Box::new(error)))?,
                input,
            )
            .await?
            .output)
    }
}
