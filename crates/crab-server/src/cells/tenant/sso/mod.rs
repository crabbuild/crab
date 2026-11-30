use super::*;
use crate::{
    auth::{IdentityContext, connections::RuntimeSnapshot},
    cells::directory::{IdentityKey, connections::Owner, identities::Binding},
};

pub(crate) mod authorizations;
pub(crate) mod policy;
pub(crate) mod source;
pub(crate) use policy::{AssurancePolicy, AssuranceRequirement, SsoEvidence};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ParentSession {
    pub account: Uuid,
    pub key: [u8; 32],
    pub digest: [u8; 32],
    pub identity: IdentityContext,
    pub expires_at: u64,
    pub account_revision: u64,
    pub provisioning_revision: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct SsoCandidate {
    pub tenant: Uuid,
    pub request: Uuid,
    pub authorization: Uuid,
    pub member: Account,
    pub availability_revision: u64,
    pub policy_revision: u64,
    pub policy_digest: [u8; 32],
    pub policy: AssurancePolicy,
    pub runtime: RuntimeSnapshot,
    pub parent: ParentSession,
    pub binding: Binding,
    pub source_revision: u64,
    pub authorization_revision: u64,
    pub requested_at: u64,
}

impl SsoCandidate {
    pub(crate) fn digest(&self) -> std::result::Result<[u8; 32], serde_json::Error> {
        Ok(blake3::derive_key(
            "crab tenant SSO candidate v1",
            &serde_json::to_vec(self)?,
        ))
    }
    pub(crate) fn validate_shape(&self) -> Result<()> {
        let parent = &self.parent;
        let identity = &parent.identity;
        if self.tenant.is_nil()
            || self.request.is_nil()
            || self.authorization.is_nil()
            || self.requested_at == 0
            || self.member.actor.is_nil()
            || !self.member.active
            || self.member.version == 0
            || self.member.incarnation == 0
            || self.availability_revision == 0
            || self.policy_revision == 0
            || parent.account != self.member.actor
            || parent.account != self.binding.account
            || parent.key == [0; 32]
            || parent.digest == [0; 32]
            || identity.connection.owner != Owner::Platform
            || identity.connection.connection.is_nil()
            || identity.connection.generation == 0
            || identity.connection.draft_version == 0
            || identity.binding.id.is_nil()
            || identity.binding.version == 0
            || identity.binding.incarnation == 0
            || !self.binding.active
            || self.binding.id.is_nil()
            || self.binding.version == 0
            || self.binding.incarnation == 0
            || self.binding.owner
                != (Owner::Tenant {
                    tenant: self.tenant,
                })
            || self.binding.identity.connection != self.runtime.connection
            || self.runtime.owner != self.binding.owner
            || self.binding.identity.identity.issuer != self.runtime.evidence.client.issuer()
        {
            return Err(Error::Invalid(
                "Tenant SSO candidate authority is malformed",
            ));
        }
        self.runtime.validate().map_err(Error::Invalid)?;
        if !matches!(
            self.runtime.evidence.client,
            crate::auth::connections::ClientConfig::Oidc { .. }
        ) {
            return Err(Error::Invalid("Tenant SSO requires OIDC"));
        }
        self.binding.identity.identity.validate()?;
        self.policy
            .validate()
            .map_err(|_| Error::Invalid("Tenant SSO assurance policy is invalid"))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct CandidateInput {
    pub actor: Uuid,
    pub request: Uuid,
    pub authorization: Uuid,
    pub connection: Uuid,
    pub parent: ParentSession,
    pub binding: Binding,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct CandidateCheck {
    pub actor: Uuid,
    pub candidate: SsoCandidate,
}

pub(super) fn tenant_id(context: &Transaction<'_>) -> Result<Uuid> {
    Ok(record(context)?.ok_or(Error::NotInitialized)?.id)
}
pub(super) fn now(context: &Transaction<'_>) -> Result<u64> {
    u64::try_from(context.now_ms())
        .map(|time| time / 1000)
        .map_err(|_| Error::Invalid("Tenant clock is negative"))
}
pub(super) fn reason(value: &str) -> Result<()> {
    if !crate::catalog::identity::valid_reason(value) {
        return Err(Error::Invalid("Tenant SSO operator reason is invalid"));
    }
    Ok(())
}
pub(super) fn admin_pins(
    context: &Transaction<'_>,
    actor: Uuid,
    version: u64,
    incarnation: u64,
) -> Result<()> {
    if !account(context, actor)?.is_some_and(|row| {
        row.active && row.administrator && row.version == version && row.incarnation == incarnation
    }) {
        return Err(Error::AccessDenied);
    }
    Ok(())
}
pub(super) fn member(context: &Transaction<'_>, actor: Uuid) -> Result<Account> {
    if !availability::required(context)?.enabled {
        return Err(Error::AccessDenied);
    }
    account(context, actor)?
        .filter(|row| row.active)
        .ok_or(Error::AccessDenied)
}

pub(super) fn current_authority(
    context: &Transaction<'_>,
    captured: &SsoCandidate,
) -> Result<bool> {
    captured.validate_shape()?;
    if captured.tenant != tenant_id(context)?
        || captured.requested_at > now(context)?.saturating_add(60)
        || captured.parent.expires_at <= now(context)?
        || account(context, captured.member.actor)?.as_ref() != Some(&captured.member)
    {
        return Ok(false);
    }
    let availability = availability::required(context)?;
    let Some(policy) = policy::load(context)? else {
        return Ok(false);
    };
    let Some(runtime) = connections::runtime::snapshot(context, captured.runtime.connection)?
    else {
        return Ok(false);
    };
    Ok(availability.enabled
        && availability.revision == captured.availability_revision
        && policy.revision == captured.policy_revision
        && policy.digest()? == captured.policy_digest
        && runtime == captured.runtime
        && policy.connections.iter().any(|rule| {
            rule.connection == runtime.connection
                && rule.test == runtime.test
                && rule.requirement == captured.policy.requirement
        })
        && policy.max_auth_age_secs == captured.policy.max_auth_age_secs
        && source::revision(
            context,
            runtime.connection,
            &captured.binding.identity.identity,
        )? == captured.source_revision)
}

pub(crate) struct GetSsoCandidate;
impl Read for GetSsoCandidate {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 13;
    type Input = CandidateInput;
    type Output = Option<SsoCandidate>;
    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        if input.actor != input.parent.account || input.actor != input.binding.account {
            return Err(Error::AccessDenied);
        }
        let member = member(context, input.actor)?;
        let Some(policy) = policy::load(context)? else {
            return Ok(None);
        };
        let Some(runtime) = connections::runtime::snapshot(context, input.connection)? else {
            return Ok(None);
        };
        let Some(rule) = policy
            .connections
            .iter()
            .find(|rule| rule.connection == runtime.connection && rule.test == runtime.test)
        else {
            return Ok(None);
        };
        let candidate = SsoCandidate {
            tenant: tenant_id(context)?,
            request: input.request,
            authorization: input.authorization,
            member,
            availability_revision: availability::required(context)?.revision,
            policy_revision: policy.revision,
            policy_digest: policy.digest()?,
            policy: AssurancePolicy {
                max_auth_age_secs: policy.max_auth_age_secs,
                requirement: rule.requirement.clone(),
            },
            runtime,
            source_revision: source::revision(
                context,
                input.connection,
                &input.binding.identity.identity,
            )?,
            authorization_revision: authorizations::pointer_revision(
                context,
                input.actor,
                &input.parent.key,
            )?,
            parent: input.parent,
            binding: input.binding,
            requested_at: now(context)?,
        };
        candidate.validate_shape()?;
        if candidate.authorization_revision >= MAX_VERSION {
            return Err(Error::Invalid(
                "Tenant authorization revision limit reached",
            ));
        }
        if candidate.parent.expires_at <= candidate.requested_at {
            return Err(Error::AccessDenied);
        }
        Ok(Some(candidate))
    }
}

pub(crate) struct ValidateCandidate;
impl Read for ValidateCandidate {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 16;
    type Input = CandidateCheck;
    type Output = bool;
    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<bool> {
        Ok(input.actor == input.candidate.parent.account
            && current_authority(context, &input.candidate)?
            && authorizations::candidate_pointer(context, &input.candidate)?)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct SsoConnection {
    pub connection: Uuid,
    pub name: String,
    pub protocol: crate::AuthProvider,
}
pub(crate) struct ListSsoConnections;
impl Read for ListSsoConnections {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 18;
    type Input = Caller;
    type Output = Vec<SsoConnection>;
    fn execute(context: &mut Transaction<'_>, input: Caller) -> Result<Self::Output> {
        member(context, input.actor)?;
        let Some(policy) = policy::load(context)? else {
            return Ok(Vec::new());
        };
        let mut choices = Vec::new();
        for rule in policy.connections {
            if let Some(runtime) = connections::runtime::snapshot(context, rule.connection)?
                && runtime.test == rule.test
            {
                let draft = connections::draft(context, rule.connection)?
                    .ok_or(Error::Invalid("Approved Tenant draft is missing"))?;
                choices.push(SsoConnection {
                    connection: rule.connection,
                    name: draft.name,
                    protocol: crate::AuthProvider::Oidc,
                });
            }
        }
        Ok(choices)
    }
}

#[cfg(test)]
mod tests;
