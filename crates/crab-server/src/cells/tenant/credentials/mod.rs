use super::*;
use crate::{
    RepositoryAccess,
    auth::{CredentialCapture, PersonalCredential, connections::RuntimeSnapshot},
    cells::tenant::sso::{self, ParentSession, authorizations::AuthorizationReference},
};
use policy::Policy;
use serde_json::Value;
use sso::{now, tenant_id};
pub(crate) mod personal;
pub(crate) mod policy;

fn reason(value: &str) -> Result<()> {
    if !crate::catalog::identity::valid_reason(value) {
        return Err(Error::Invalid("Tenant credential reason is invalid"));
    }
    Ok(())
}
fn capture_shape(value: &CredentialCapture) -> Result<()> {
    value
        .validate_shape()
        .map_err(|_| Error::Invalid("Personal credential capture is malformed"))
}
fn scope_permits(capture: &CredentialCapture, ceiling: RepositoryAccess) -> bool {
    match capture.repository_ceiling {
        Some(intrinsic) => ceiling <= intrinsic,
        None => capture.organization_read && ceiling == RepositoryAccess::Read,
    }
}
fn request_permitted(
    capture: &CredentialCapture,
    rule: &policy::Rule,
    requested_at: u64,
    ceiling: RepositoryAccess,
    expires_at: u64,
) -> bool {
    expires_at > requested_at
        && expires_at <= capture.expires_at
        && expires_at - requested_at <= rule.max_lifetime_secs
        && ceiling <= rule.ceiling
        && scope_permits(capture, ceiling)
}
fn id(credential: PersonalCredential) -> Uuid {
    match credential {
        PersonalCredential::PersonalToken { id } | PersonalCredential::S3Key { id } => id,
    }
}
fn family(credential: PersonalCredential) -> &'static str {
    match credential {
        PersonalCredential::PersonalToken { .. } => "personal-token",
        PersonalCredential::S3Key { .. } => "s3-key",
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct CandidateInput {
    pub actor: Uuid,
    pub request: Uuid,
    pub authorization: Uuid,
    pub parent: ParentSession,
    pub sso: AuthorizationReference,
    pub credential: CredentialCapture,
    pub ceiling: RepositoryAccess,
    pub expires_at: u64,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct CredentialCandidate {
    pub tenant: Uuid,
    pub request: Uuid,
    pub authorization: Uuid,
    pub parent: ParentSession,
    pub sso: AuthorizationReference,
    pub credential: CredentialCapture,
    pub member: Account,
    pub availability_revision: u64,
    pub personal_policy: Policy,
    pub sso_policy_revision: u64,
    pub sso_policy_digest: [u8; 32],
    pub runtime: RuntimeSnapshot,
    pub authorization_revision: u64,
    pub requested_at: u64,
    pub ceiling: RepositoryAccess,
    pub expires_at: u64,
}
impl CredentialCandidate {
    pub(crate) fn validate_shape(&self) -> Result<()> {
        let application =
            crate::cells::directory::connections::oidc_applications::Application::from_client(
                &self.runtime.evidence.client,
            )?
            .ok_or(Error::Invalid(
                "Personal approval requires a Tenant OIDC application",
            ))?
            .key()?;
        capture_shape(&self.credential)?;
        self.runtime.validate().map_err(Error::Invalid)?;
        let Some(rule) = self.personal_policy.rule(self.credential.credential) else {
            return Err(Error::Invalid(
                "Personal credential family is not permitted",
            ));
        };
        if self.tenant.is_nil()
            || self.request.is_nil()
            || self.authorization.is_nil()
            || self.parent.account != self.credential.account
            || self.member.actor != self.credential.account
            || !self.member.active
            || self.member.version == 0
            || self.member.incarnation == 0
            || self.parent.key == [0; 32]
            || self.parent.digest == [0; 32]
            || self.parent.identity.connection.owner
                != crate::cells::directory::connections::Owner::Platform
            || self.sso.application != application
            || self.sso.authorization.is_nil()
            || self.sso.revision == 0
            || !self.sso.binding.active
            || self.sso.binding.account != self.credential.account
            || self.sso.binding.owner
                != (crate::cells::directory::connections::Owner::Tenant {
                    tenant: self.tenant,
                })
            || self.sso.binding.identity.connection != self.runtime.connection
            || self.runtime.owner != self.sso.binding.owner
            || self.runtime.evidence.client.issuer() != self.sso.binding.identity.identity.issuer
            || self.availability_revision == 0
            || !self.personal_policy.valid(self.tenant)
            || self.sso_policy_revision == 0
            || self.sso_policy_digest == [0; 32]
            || self.requested_at == 0
            || self.authorization_revision >= MAX_VERSION
            || !request_permitted(
                &self.credential,
                rule,
                self.requested_at,
                self.ceiling,
                self.expires_at,
            )
        {
            return Err(Error::Invalid("Tenant credential candidate is malformed"));
        }
        self.sso.binding.identity.identity.validate()?;
        Ok(())
    }
}

fn usable(context: &Transaction<'_>, captured: &CredentialCandidate) -> Result<bool> {
    captured.validate_shape()?;
    let current = availability::required(context)?;
    let Some(policy) = policy::load(context)? else {
        return Ok(false);
    };
    let Some(sso_policy) = sso::policy::load(context)? else {
        return Ok(false);
    };
    let runtime = connections::runtime::snapshot(context, captured.runtime.connection)?;
    Ok(captured.tenant == tenant_id(context)?
        && captured.expires_at > now(context)?
        && captured.requested_at <= now(context)?.saturating_add(60)
        && account(context, captured.member.actor)?.as_ref() == Some(&captured.member)
        && current.enabled
        && current.revision == captured.availability_revision
        && policy == captured.personal_policy
        && sso_policy.revision == captured.sso_policy_revision
        && sso_policy.digest()? == captured.sso_policy_digest
        && runtime.as_ref() == Some(&captured.runtime))
}
fn creation_authority(context: &Transaction<'_>, captured: &CredentialCandidate) -> Result<bool> {
    if !usable(context, captured)? {
        return Ok(false);
    }
    Ok(sso::authorizations::usable(
        context,
        captured.parent.account,
        &captured.parent,
        captured.sso.authorization,
    )?
    .as_ref()
        == Some(&captured.sso))
}

pub(crate) struct GetCredentialCandidate;
impl Read for GetCredentialCandidate {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 21;
    type Input = CandidateInput;
    type Output = Option<CredentialCandidate>;
    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        capture_shape(&input.credential)?;
        if input.actor != input.parent.account || input.actor != input.credential.account {
            return Err(Error::AccessDenied);
        }
        valid_actor(input.request)?;
        valid_actor(input.authorization)?;
        let member = sso::member(context, input.actor)?;
        let Some(policy) = policy::load(context)? else {
            return Ok(None);
        };
        let Some(rule) = policy.rule(input.credential.credential) else {
            return Ok(None);
        };
        let requested_at = now(context)?;
        if !request_permitted(
            &input.credential,
            rule,
            requested_at,
            input.ceiling,
            input.expires_at,
        ) {
            return Ok(None);
        }
        if sso::authorizations::usable(
            context,
            input.actor,
            &input.parent,
            input.sso.authorization,
        )?
        .as_ref()
            != Some(&input.sso)
        {
            return Ok(None);
        }
        let sso_policy =
            sso::policy::load(context)?.ok_or(Error::Invalid("Usable SSO has no policy"))?;
        let runtime =
            connections::runtime::snapshot(context, input.sso.binding.identity.connection)?
                .ok_or(Error::Invalid("Usable SSO has no runtime"))?;
        let captured = CredentialCandidate {
            tenant: tenant_id(context)?,
            request: input.request,
            authorization: input.authorization,
            member,
            availability_revision: availability::required(context)?.revision,
            personal_policy: policy,
            sso_policy_revision: sso_policy.revision,
            sso_policy_digest: sso_policy.digest()?,
            runtime,
            authorization_revision: personal::pointer_revision(
                context,
                input.actor,
                input.credential.credential,
            )?,
            requested_at,
            parent: input.parent,
            sso: input.sso,
            credential: input.credential,
            ceiling: input.ceiling,
            expires_at: input.expires_at,
        };
        captured.validate_shape()?;
        Ok(Some(captured))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct CandidateCheck {
    pub actor: Uuid,
    pub candidate: CredentialCandidate,
}
pub(crate) struct ValidateCredentialCandidate;
impl Read for ValidateCredentialCandidate {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 26;
    type Input = CandidateCheck;
    type Output = bool;
    fn execute(context: &mut Transaction<'_>, input: CandidateCheck) -> Result<bool> {
        Ok(input.actor == input.candidate.credential.account
            && creation_authority(context, &input.candidate)?
            && personal::creation_pointer(context, &input.candidate)?)
    }
}
pub(in crate::cells::tenant) fn admit_validate(
    context: &Transaction<'_>,
    input: &Value,
) -> Result<()> {
    let input: CandidateCheck = serde_json::from_value(input.clone())?;
    if input.actor != input.candidate.credential.account
        || input.actor != input.candidate.parent.account
        || account(context, input.actor)?.is_none()
    {
        return Err(Error::AccessDenied);
    }
    Ok(())
}

pub(in crate::cells::tenant) fn admit_candidate(
    context: &Transaction<'_>,
    input: &Value,
) -> Result<()> {
    let input: CandidateInput = serde_json::from_value(input.clone())?;
    if input.actor != input.credential.account || input.actor != input.parent.account {
        return Err(Error::AccessDenied);
    }
    sso::member(context, input.actor).map(|_| ())
}

#[cfg(test)]
mod tests;
