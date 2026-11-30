use super::*;
use crate::{
    auth::connections::{ClientConfig, RuntimeSnapshot, provider::ProviderSnapshot},
    cells::{
        Address,
        directory::{
            AccountsExist,
            connections::{
                Owner,
                platform::lifecycle::{GetRuntime, GetTestCandidate, TestCandidate},
            },
            identities::{
                Binding, GetBinding,
                preparation::{Progress, Status},
            },
        },
    },
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConnectionContext {
    pub connection: Uuid,
    pub owner: Owner,
    pub generation: u64,
    pub draft_version: u64,
    pub provider: crate::AuthProvider,
    pub callback: String,
    pub snapshot_digest: Key,
}
impl ConnectionContext {
    pub(crate) fn new(snapshot: &RuntimeSnapshot) -> Result<Self, AuthError> {
        snapshot.validate().map_err(|_| AuthError::Invalid)?;
        if snapshot.owner != Owner::Platform {
            return Err(AuthError::Invalid);
        }
        Ok(Self {
            connection: snapshot.connection,
            owner: snapshot.owner,
            generation: snapshot.generation,
            draft_version: snapshot.draft_version,
            provider: provider(&snapshot.evidence.client),
            callback: snapshot.evidence.callback.clone(),
            snapshot_digest: snapshot.digest()?,
        })
    }
    fn matches(&self, snapshot: &RuntimeSnapshot) -> Result<bool, AuthError> {
        Ok(*self == Self::new(snapshot)?)
    }
}
fn provider(client: &ClientConfig) -> crate::AuthProvider {
    match client {
        ClientConfig::Oidc { .. } => crate::AuthProvider::Oidc,
        ClientConfig::GitHub { .. } => crate::AuthProvider::GitHub,
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum IdentitySource {
    PreparedOriginal {
        connection: Uuid,
        preparation_digest: Key,
    },
    Independent {
        original_connection: Uuid,
        preparation_digest: Key,
    },
}
impl IdentitySource {
    pub(crate) fn for_connection(
        snapshot: &RuntimeSnapshot,
        progress: &Progress,
    ) -> Result<Self, AuthError> {
        snapshot.validate().map_err(|_| AuthError::Invalid)?;
        if snapshot.owner != Owner::Platform {
            return Err(AuthError::Invalid);
        }
        if !progress.complete {
            return Err(AuthError::PreparationRequired);
        }
        let preparation_digest = progress.completed_digest()?;
        if snapshot.connection == progress.connection {
            if snapshot.evidence.client != progress.client {
                return Err(AuthError::Invalid);
            }
            Ok(Self::PreparedOriginal {
                connection: progress.connection,
                preparation_digest,
            })
        } else {
            Ok(Self::Independent {
                original_connection: progress.connection,
                preparation_digest,
            })
        }
    }
    fn matches(&self, progress: &Progress, snapshot: &RuntimeSnapshot) -> Result<bool, AuthError> {
        Ok(*self == Self::for_connection(snapshot, progress)?)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct SignInContext {
    pub connection: ConnectionContext,
    pub source: IdentitySource,
    pub return_to: String,
}
impl SignInContext {
    pub(crate) fn new(
        snapshot: &RuntimeSnapshot,
        progress: &Progress,
        return_to: String,
    ) -> Result<Self, AuthError> {
        let source = IdentitySource::for_connection(snapshot, progress)?;
        if !source.matches(progress, snapshot)? {
            return Err(AuthError::Invalid);
        }
        Ok(Self {
            connection: ConnectionContext::new(snapshot)?,
            source,
            return_to,
        })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct TestFlowContext {
    pub candidate: TestCandidate,
    pub test: Uuid,
    pub operator: Uuid,
    pub reason: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct TenantTestFlowContext {
    pub candidate: crate::cells::tenant::connections::qualification::TestCandidate,
    pub test: Uuid,
    pub operator: Uuid,
    pub reason: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "purpose", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum FlowPurpose {
    SignIn(SignInContext),
    TestConnection(TestFlowContext),
    TestTenantConnection(TenantTestFlowContext),
    LinkIdentity(Box<crate::auth::identity_links::context::LinkContext>),
    TenantSso(Box<crate::auth::tenant_sso::flow::Context>),
}

impl FlowPurpose {
    pub(in crate::auth) fn connection_test_owner(&self) -> Option<Owner> {
        match self {
            Self::TestConnection(_) => Some(Owner::Platform),
            Self::TestTenantConnection(test) => Some(Owner::Tenant {
                tenant: test.candidate.tenant,
            }),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct BindingContext {
    pub id: Uuid,
    pub version: u64,
    pub incarnation: u64,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuthenticationEvidence {
    pub verified_at: u64,
    pub auth_time: Option<u64>,
    pub acr: Option<String>,
    pub amr: Vec<String>,
}
impl AuthenticationEvidence {
    pub(crate) fn validate(
        &self,
        protocol: crate::AuthProvider,
        now: u64,
    ) -> Result<(), AuthError> {
        let bounded = |s: &str, max| {
            !s.is_empty() && s.chars().count() <= max && !s.chars().any(char::is_control)
        };
        if self.verified_at == 0
            || self.verified_at > now.saturating_add(60)
            || self
                .auth_time
                .is_some_and(|time| time == 0 || time > self.verified_at.saturating_add(60))
            || self.acr.as_ref().is_some_and(|s| !bounded(s, 512))
            || self.amr.len() > 16
            || self.amr.iter().any(|s| !bounded(s, 128))
            || protocol == crate::AuthProvider::GitHub
                && (self.auth_time.is_some() || self.acr.is_some() || !self.amr.is_empty())
        {
            return Err(AuthError::Invalid);
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct IdentityContext {
    pub connection: ConnectionContext,
    pub source: IdentitySource,
    pub binding: BindingContext,
}
impl IdentityContext {
    pub(crate) fn new(
        snapshot: &RuntimeSnapshot,
        source: IdentitySource,
        binding: &Binding,
    ) -> Result<Self, AuthError> {
        binding
            .identity
            .identity
            .validate()
            .map_err(|_| AuthError::Invalid)?;
        if binding.identity.identity.issuer != snapshot.evidence.client.issuer() {
            return Err(AuthError::Invalid);
        }
        let result = Self {
            connection: ConnectionContext::new(snapshot)?,
            source,
            binding: BindingContext {
                id: binding.id,
                version: binding.version,
                incarnation: binding.incarnation,
            },
        };
        result.validate_shape()?;
        result.validate_binding(binding.account, &binding.identity.identity, binding)?;
        Ok(result)
    }
    pub(in crate::auth) fn validate_shape(&self) -> Result<(), AuthError> {
        let source_matches = match &self.source {
            IdentitySource::PreparedOriginal { connection, .. } => {
                *connection == self.connection.connection
            }
            IdentitySource::Independent {
                original_connection,
                ..
            } => {
                !original_connection.is_nil() && *original_connection != self.connection.connection
            }
        };
        if self.connection.owner != Owner::Platform
            || self.connection.connection.is_nil()
            || self.connection.generation == 0
            || self.connection.draft_version == 0
            || self.binding.id.is_nil()
            || self.binding.version == 0
            || self.binding.incarnation == 0
            || !source_matches
        {
            return Err(AuthError::Invalid);
        }
        Ok(())
    }
    pub(in crate::auth) fn validate_binding(
        &self,
        account: Uuid,
        identity: &crate::cells::directory::IdentityKey,
        binding: &Binding,
    ) -> Result<(), AuthError> {
        if account.is_nil()
            || !binding.active
            || binding.id != self.binding.id
            || binding.account != account
            || binding.version != self.binding.version
            || binding.incarnation != self.binding.incarnation
            || binding.owner != self.connection.owner
            || binding.identity.connection != self.connection.connection
            || binding.identity.identity != *identity
        {
            return Err(AuthError::Invalid);
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct SessionContext {
    pub identity: IdentityContext,
    pub authentication: AuthenticationEvidence,
}
impl SessionContext {
    pub(crate) fn new(
        snapshot: &RuntimeSnapshot,
        source: IdentitySource,
        binding: &Binding,
        authentication: AuthenticationEvidence,
    ) -> Result<Self, AuthError> {
        let result = Self {
            identity: IdentityContext::new(snapshot, source, binding)?,
            authentication,
        };
        result
            .authentication
            .validate(result.identity.connection.provider, now_epoch()?)?;
        Ok(result)
    }
    pub(crate) fn expires_at_limit(&self, groups: &[String]) -> u64 {
        let lifetime = if groups.is_empty() {
            super::super::SESSION_LIFETIME
        } else {
            super::super::GROUP_SESSION_LIFETIME
        };
        self.authentication
            .verified_at
            .saturating_add(lifetime.as_secs())
    }
    pub(super) fn digest(&self) -> Result<Key, AuthError> {
        Ok(blake3::derive_key(
            "crab connection session context v1",
            &serde_json::to_vec(self)?,
        ))
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ProvisioningAuthority {
    pub(in crate::auth) state: crate::auth::accounts::ProvisioningState,
    pub(in crate::auth) required: bool,
}
impl AuthState {
    pub(in crate::auth) async fn verify_oidc_application(
        &self,
        application: crate::cells::directory::connections::oidc_applications::ApplicationKey,
        connection: Uuid,
        owner: Owner,
    ) -> Result<(), AuthError> {
        let saved = self
            .cells
            .query::<crate::cells::directory::connections::oidc_applications::GetOwner>(
                Address::Directory,
                None,
                application,
            )
            .await?
            .output
            .ok_or(AuthError::PreparationRequired)?;
        if saved.connection != connection || saved.owner != owner {
            return Err(AuthError::Disabled);
        }
        Ok(())
    }
    fn callback(&self, connection: Uuid) -> Result<String, AuthError> {
        Ok(self
            .public_url
            .join(&format!("/auth/connections/{connection}/callback"))
            .map_err(AuthError::provider)?
            .to_string())
    }
    async fn runtime(&self, context: &ConnectionContext) -> Result<RuntimeSnapshot, AuthError> {
        let current = self
            .cells
            .query::<GetRuntime>(Address::Directory, None, context.connection)
            .await?
            .output
            .ok_or(AuthError::Invalid)?;
        if !context.matches(&current)?
            || current.evidence.callback != self.callback(context.connection)?
        {
            return Err(AuthError::Invalid);
        }
        Ok(current)
    }
    async fn original_source(
        &self,
        source: &IdentitySource,
        snapshot: &RuntimeSnapshot,
    ) -> Result<(), AuthError> {
        let progress = self
            .cells
            .query::<Status>(Address::Directory, None, ())
            .await?
            .output
            .ok_or(AuthError::PreparationRequired)?;
        // Even an independent source must prove which physical namespace it
        // excludes; native account-origin preparation alone does not own SCIM.
        self.original_namespace(&progress).await?;
        if !source.matches(&progress, snapshot)? {
            return Err(AuthError::Invalid);
        }
        Ok(())
    }
    pub(in crate::auth) async fn validate_identity_context(
        &self,
        context: &IdentityContext,
        account: Uuid,
        key: &crate::cells::directory::IdentityKey,
    ) -> Result<Option<ProvisioningAuthority>, AuthError> {
        let validate = async {
            context.validate_shape()?;
            if account.is_nil() {
                return Err(AuthError::Invalid);
            }
            let snapshot = self.runtime(&context.connection).await?;
            key.validate().map_err(|_| AuthError::Invalid)?;
            if key.issuer != snapshot.evidence.client.issuer() {
                return Err(AuthError::Invalid);
            }
            let (binding, source, presence) = tokio::join!(
                self.cells
                    .query::<GetBinding>(Address::Directory, None, context.binding.id),
                self.original_source(&context.source, &snapshot),
                self.cells
                    .query::<AccountsExist>(Address::Directory, None, vec![account])
            );
            let binding = binding?.output.ok_or(AuthError::Invalid)?;
            source?;
            if presence?.output.as_slice() != [true] {
                return Err(AuthError::Invalid);
            }
            context.validate_binding(account, key, &binding)?;
            match &context.source {
                IdentitySource::PreparedOriginal { .. } => Ok(ProvisioningAuthority {
                    // The shared source pass above already verified this exact
                    // namespace; read its policy once without a second native pass.
                    state: self
                        .read_provisioning(&self.provisioning_path(&key.issuer, &key.subject))
                        .await?,
                    required: self.require_provisioning,
                }),
                // A different current connection plus the exact completed source
                // proof establishes independence. Equal claims cannot import its SCIM hold.
                IdentitySource::Independent { .. } => Ok(ProvisioningAuthority {
                    state: crate::auth::accounts::ProvisioningState::default(),
                    required: false,
                }),
            }
        }
        .await;
        match validate {
            Ok(authority) => Ok(Some(authority)),
            Err(AuthError::Invalid) => Ok(None),
            Err(error) => Err(error),
        }
    }
    pub(super) async fn validate_session_context(
        &self,
        context: &SessionContext,
        account: Uuid,
        identity: &Identity,
    ) -> Result<Option<ProvisioningAuthority>, AuthError> {
        if let Err(error) = context
            .authentication
            .validate(context.identity.connection.provider, now_epoch()?)
        {
            return match error {
                AuthError::Invalid => Ok(None),
                error => Err(error),
            };
        }
        let key = crate::cells::directory::IdentityKey {
            issuer: identity.issuer.clone(),
            subject: identity.subject.clone(),
        };
        self.validate_identity_context(&context.identity, account, &key)
            .await
    }
    pub(in crate::auth) async fn validate_flow_context(
        &self,
        purpose: &FlowPurpose,
        selected: &ProviderSnapshot,
    ) -> Result<(), AuthError> {
        if let FlowPurpose::TenantSso(context) = purpose {
            selected
                .validate_connection_test(Owner::Tenant {
                    tenant: context.candidate.tenant,
                })
                .map_err(|_| AuthError::Invalid)?;
        } else if let Some(owner) = purpose.connection_test_owner() {
            selected
                .validate_connection_test(owner)
                .map_err(|_| AuthError::Invalid)?;
        } else {
            selected.validate().map_err(|_| AuthError::Invalid)?;
        }
        if selected.callback != self.callback(selected.connection)? {
            return Err(AuthError::Invalid);
        }
        match purpose {
            FlowPurpose::TenantSso(context) => {
                crate::auth::tenant_sso::validate_context(self, &context.candidate, selected).await
            }
            FlowPurpose::SignIn(sign_in) => {
                let current = self.runtime(&sign_in.connection).await?;
                if selected.connection != current.connection
                    || selected.owner != current.owner
                    || selected.client != current.evidence.client
                    || selected.callback != current.evidence.callback
                    || selected.secret_version != current.evidence.secret_version
                    || selected.endpoints != current.evidence.endpoints
                    || selected.capabilities != current.evidence.capabilities
                {
                    return Err(AuthError::Invalid);
                }
                self.original_source(&sign_in.source, &current).await
            }
            FlowPurpose::LinkIdentity(link) => {
                crate::auth::identity_links::validation::validate_context(self, link, selected)
                    .await
            }
            FlowPurpose::TestConnection(test) => {
                if test.test.is_nil()
                    || test.operator.is_nil()
                    || !crate::catalog::identity::valid_reason(&test.reason)
                    || selected.connection != test.candidate.draft.id
                    || selected.client != test.candidate.draft.client
                {
                    return Err(AuthError::Invalid);
                }
                let (current, operator) = tokio::join!(
                    self.cells.query::<GetTestCandidate>(
                        Address::Directory,
                        None,
                        selected.connection
                    ),
                    self.cells.query::<AccountsExist>(
                        Address::Directory,
                        None,
                        vec![test.operator]
                    )
                );
                if current?.output.as_ref() != Some(&test.candidate)
                    || operator?.output.as_slice() != [true]
                {
                    return Err(AuthError::Invalid);
                }
                Ok(())
            }
            FlowPurpose::TestTenantConnection(test) => {
                use crate::cells::{
                    directory::connections::GetConnectionOwner, tenant::connections,
                };
                let candidate = &test.candidate;
                if test.test.is_nil()
                    || test.operator.is_nil()
                    || candidate.tenant.is_nil()
                    || candidate.operator_version == 0
                    || candidate.operator_incarnation == 0
                    || !crate::catalog::identity::valid_reason(&test.reason)
                    || selected.connection != candidate.draft.id
                    || selected.client != candidate.draft.client
                {
                    return Err(AuthError::Invalid);
                }
                let (current, owner, operator) = tokio::try_join!(
                    self.cells
                        .query::<connections::qualification::GetTestCandidate>(
                            Address::Tenant(candidate.tenant),
                            None,
                            connections::DraftKey {
                                actor: test.operator,
                                connection: selected.connection,
                            },
                        ),
                    self.cells.query::<GetConnectionOwner>(
                        Address::Directory,
                        None,
                        selected.connection,
                    ),
                    self.cells.query::<AccountsExist>(
                        Address::Directory,
                        None,
                        vec![test.operator],
                    ),
                )?;
                if current.output.as_ref() != Some(candidate)
                    || owner.output
                        != Some(Owner::Tenant {
                            tenant: candidate.tenant,
                        })
                    || operator.output.as_slice() != [true]
                {
                    return Err(AuthError::Invalid);
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests;
