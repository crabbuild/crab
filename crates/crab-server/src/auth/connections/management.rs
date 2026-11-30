use super::provider::{self, ProviderSnapshot};
use crate::{
    app,
    auth::{
        AuthError, Authentication, FLOW_LIFETIME, Flow, FlowPurpose, OAuthState, TestFlowContext,
        now_epoch,
    },
    cells::{
        Address,
        directory::connections::{Owner, platform::lifecycle},
    },
};
use openidconnect::{Nonce, PkceCodeChallenge};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StartTest {
    pub actor: Uuid,
    pub expected_version: u64,
    pub expected_draft_version: u64,
    pub reason: String,
}
#[derive(Serialize)]
pub(crate) struct StartedTest {
    pub test: Uuid,
    pub authorization_url: String,
}

impl Authentication {
    pub(crate) async fn start_connection_test(
        &self,
        connection: Uuid,
        input: StartTest,
    ) -> Result<StartedTest, AuthError> {
        let _permit = self.admission.try_acquire().map_err(|_| AuthError::Busy)?;
        if connection.is_nil()
            || input.actor.is_nil()
            || !crate::catalog::identity::valid_reason(&input.reason)
        {
            return Err(AuthError::Invalid);
        }
        let candidate = self
            .state
            .cells
            .query::<lifecycle::GetTestCandidate>(Address::Directory, None, connection)
            .await?
            .output
            .ok_or(AuthError::Disabled)?;
        if candidate.lifecycle_version != input.expected_version
            || candidate.draft.version != input.expected_draft_version
        {
            return Err(AuthError::AccountChanged);
        }
        let selected = provider::resolve_candidate(
            connection,
            Owner::Platform,
            &candidate.draft.client,
            &self.config.public_url,
            &self.cursor_key(),
        )
        .await?;
        let state = OAuthState::new();
        let nonce = Nonce::new_random();
        let (_, verifier) = PkceCodeChallenge::new_random_sha256();
        let test = Uuid::now_v7();
        let flow = Flow {
            provider: selected.snapshot().clone(),
            purpose: FlowPurpose::TestConnection(TestFlowContext {
                candidate,
                test,
                operator: input.actor,
                reason: input.reason,
            }),
            nonce,
            verifier,
            expires_at: now_epoch()?
                .checked_add(FLOW_LIFETIME.as_secs())
                .ok_or(AuthError::Invalid)?,
        };
        self.store_flow(&state, flow).await?;
        let mut destination = self
            .config
            .public_url
            .join(&format!("auth/connections/{connection}/test"))
            .map_err(AuthError::provider)?;
        destination
            .query_pairs_mut()
            .append_pair("state", state.secret());
        Ok(StartedTest {
            test,
            authorization_url: destination.to_string(),
        })
    }

    pub(crate) async fn activate_connection(
        &self,
        input: lifecycle::ActivateInput,
    ) -> Result<lifecycle::State, AuthError> {
        let _permit = self.admission.try_acquire().map_err(|_| AuthError::Busy)?;
        let receipt = self
            .state
            .cells
            .query::<lifecycle::GetTestReceipt>(
                Address::Directory,
                None,
                lifecycle::TestKey {
                    connection: input.connection,
                    test: input.test,
                },
            )
            .await?
            .output;
        let candidate = self
            .state
            .cells
            .query::<lifecycle::GetTestCandidate>(Address::Directory, None, input.connection)
            .await?
            .output
            .ok_or(AuthError::Disabled)?;
        if candidate.lifecycle_version != input.expected_version || candidate.draft != receipt.draft
        {
            return Err(AuthError::AccountChanged);
        }
        let snapshot = ProviderSnapshot {
            connection: input.connection,
            owner: Owner::Platform,
            client: receipt.evidence.client,
            callback: receipt.evidence.callback,
            secret_version: receipt.evidence.secret_version,
            endpoints: receipt.evidence.endpoints,
            capabilities: receipt.evidence.capabilities,
            metadata_witness: receipt.evidence.network_evidence,
        };
        // The native receipt cannot read a mounted secret or the provider. Check
        // those exact tested references before the final native activation CAS.
        provider::resume_test(&snapshot, &self.config.public_url, &self.cursor_key()).await?;
        let mutation =
            app::mutation_identity().map_err(|error| AuthError::Authority(Box::new(error)))?;
        let outcome = self
            .state
            .cells
            .command::<lifecycle::Activate>(Address::Directory, mutation, input)
            .await?
            .output;
        match outcome {
            lifecycle::Outcome::Applied(state) => Ok(state),
            _ => Err(AuthError::AccountChanged),
        }
    }
}
