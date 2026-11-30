use super::*;
use crate::cells::directory::{
    connections::oidc_applications::ApplicationKey, identities::Binding,
};
mod reads;
mod revoke;
pub(in crate::cells::tenant) use reads::admit_account;
pub(crate) use reads::{
    CheckCredentialAuthorization, ExactCheck, GetCredentialAuthorization,
    GetCredentialAuthorizationResult, ListCredentialAuthorizations, ListQuery, Page, ResultQuery,
    UseInput,
};
pub(in crate::cells::tenant) use revoke::admit_revoke;
pub(crate) use revoke::{
    AdministratorRevokeInput, RevokeCredentialAuthorization,
    RevokeCredentialAuthorizationAsAdministrator, RevokeInput,
};

const RECORDS: &str = "tenant/v1/personal-credential-authorizations/";
const REQUESTS: &str = "tenant/v1/personal-credential-requests/";
const POINTERS: &str = "tenant/v1/personal-credential-current/";
const REVOCATIONS: &str = "tenant/v1/personal-credential-revocations/";
const ACCOUNTS: &str = "tenant/v1/personal-credential-account-index/";
const CHANGES: &str = "tenant/v1/personal-credential-revocation-changes/";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuthorizeInput {
    pub actor: Uuid,
    pub candidate: CredentialCandidate,
    pub reason: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "TenantCredentialAuthorization"))]
pub(crate) struct Summary {
    pub id: Uuid,
    pub request: Uuid,
    pub tenant: Uuid,
    pub account: Uuid,
    pub credential: PersonalCredential,
    pub revision: u64,
    pub revocation_revision: u64,
    pub ceiling: RepositoryAccess,
    pub expires_at: u64,
    // Pointer selection is a historical fact, not fresh record/policy authority.
    pub current: bool,
    pub revoked: bool,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Applied(Summary),
    Conflict,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reference {
    pub application: ApplicationKey,
    pub authorization: Uuid,
    pub revision: u64,
    pub expires_at: u64,
    pub repository_ceiling: Option<RepositoryAccess>,
    pub organization_read: bool,
    pub binding: Binding,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Revocation {
    pub tenant: Uuid,
    pub authorization: Uuid,
    pub revision: u64,
    pub revoked: bool,
    pub actor: Uuid,
    pub reason: String,
    pub created_at_ms: u64,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    format: u32,
    input: AuthorizeInput,
    revision: u64,
    created_at_ms: u64,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    format: u32,
    tenant: Uuid,
    account: Uuid,
    request: Uuid,
    authorization: Uuid,
    digest: [u8; 32],
    output: Summary,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Pointer {
    format: u32,
    tenant: Uuid,
    account: Uuid,
    credential: PersonalCredential,
    revision: u64,
    current: Uuid,
}
fn pointer_key(account: Uuid, credential: PersonalCredential) -> String {
    format!(
        "{POINTERS}{account}/{}/{}",
        family(credential),
        id(credential)
    )
}
fn request_key(account: Uuid, request: Uuid) -> String {
    format!("{REQUESTS}{account}/{request}")
}
fn digest(input: &AuthorizeInput) -> Result<[u8; 32]> {
    Ok(blake3::derive_key(
        "crab tenant personal credential approval intent v1",
        &serde_json::to_vec(input)?,
    ))
}
fn revocation(context: &Transaction<'_>, id: Uuid) -> Result<Revocation> {
    let value: Revocation = context
        .document(&format!("{REVOCATIONS}{id}"))?
        .ok_or(Error::Invalid("Personal credential revocation is missing"))?;
    if value.tenant != tenant_id(context)?
        || value.authorization != id
        || value.actor.is_nil()
        || !(1..=MAX_VERSION).contains(&value.revision)
        || value.revoked && !crate::catalog::identity::valid_reason(&value.reason)
    {
        return Err(Error::Invalid(
            "Personal credential revocation is malformed",
        ));
    }
    Ok(value)
}
fn receipt(context: &Transaction<'_>, account: Uuid, request: Uuid) -> Result<Option<Receipt>> {
    let value: Option<Receipt> = context.document(&request_key(account, request))?;
    if value.as_ref().is_some_and(|value| {
        value.format != 1
            || value.account != account
            || value.request != request
            || value.authorization.is_nil()
            || value.output.account != account
            || value.output.request != request
            || value.output.id != value.authorization
    }) {
        return Err(Error::Invalid("Personal credential request is malformed"));
    }
    if let Some(value) = &value
        && (value.tenant != tenant_id(context)? || value.output.tenant != value.tenant)
    {
        return Err(Error::Invalid(
            "Personal credential request belongs to another Tenant",
        ));
    }
    Ok(value)
}
fn original(saved: &Record) -> Summary {
    let candidate = &saved.input.candidate;
    Summary {
        id: candidate.authorization,
        request: candidate.request,
        tenant: candidate.tenant,
        account: saved.input.actor,
        credential: candidate.credential.credential,
        revision: saved.revision,
        revocation_revision: 1,
        ceiling: candidate.ceiling,
        expires_at: candidate.expires_at,
        current: true,
        revoked: false,
    }
}
fn record(context: &Transaction<'_>, authorization: Uuid) -> Result<Option<Record>> {
    valid_actor(authorization)?;
    let Some(value) = context.document::<Record>(&format!("{RECORDS}{authorization}"))? else {
        return Ok(None);
    };
    let candidate = &value.input.candidate;
    candidate.validate_shape()?;
    reason(&value.input.reason)?;
    if value.format != 1
        || candidate.tenant != tenant_id(context)?
        || candidate.authorization != authorization
        || value.input.actor != candidate.credential.account
        || candidate.authorization_revision.checked_add(1) != Some(value.revision)
        || value.revision > MAX_VERSION
    {
        return Err(Error::Invalid("Personal credential approval is malformed"));
    }
    let receipt = receipt(context, value.input.actor, candidate.request)?
        .ok_or(Error::Invalid("Personal credential request is missing"))?;
    if receipt.authorization != authorization
        || receipt.digest != digest(&value.input)?
        || receipt.output != original(&value)
    {
        return Err(Error::Invalid(
            "Personal credential approval differs from its receipt",
        ));
    }
    revocation(context, authorization)?;
    Ok(Some(value))
}
fn pointer(
    context: &Transaction<'_>,
    account: Uuid,
    credential: PersonalCredential,
) -> Result<Option<Pointer>> {
    let value: Option<Pointer> = context.document(&pointer_key(account, credential))?;
    if let Some(value) = &value {
        if value.format != 1
            || value.tenant != tenant_id(context)?
            || value.account != account
            || value.credential != credential
            || value.current.is_nil()
            || !(1..=MAX_VERSION).contains(&value.revision)
        {
            return Err(Error::Invalid(
                "Personal credential current pointer is malformed",
            ));
        }
        let record = record(context, value.current)?.ok_or(Error::Invalid(
            "Current personal credential approval is missing",
        ))?;
        let retired = revocation(context, value.current)?.revoked
            && record.revision.checked_add(1) == Some(value.revision);
        if record.input.actor != account
            || record.input.candidate.credential.credential != credential
            || record.revision != value.revision && !retired
        {
            return Err(Error::Invalid(
                "Personal credential current pointer differs",
            ));
        }
    }
    Ok(value)
}
pub(super) fn pointer_revision(
    context: &Transaction<'_>,
    account: Uuid,
    credential: PersonalCredential,
) -> Result<u64> {
    Ok(pointer(context, account, credential)?.map_or(0, |value| value.revision))
}
fn summary(context: &Transaction<'_>, saved: &Record) -> Result<Summary> {
    let mut summary = original(saved);
    let revoked = revocation(context, summary.id)?;
    summary.revocation_revision = revoked.revision;
    summary.revoked = revoked.revoked;
    summary.current = pointer(context, summary.account, summary.credential)?
        .is_some_and(|p| p.current == summary.id && p.revision == summary.revision);
    Ok(summary)
}
pub(super) fn creation_pointer(
    context: &Transaction<'_>,
    candidate: &CredentialCandidate,
) -> Result<bool> {
    let pointer = pointer(
        context,
        candidate.credential.account,
        candidate.credential.credential,
    )?;
    if let Some(receipt) = receipt(context, candidate.credential.account, candidate.request)? {
        let Some(saved) = record(context, receipt.authorization)? else {
            return Err(Error::Invalid(
                "Requested personal credential approval is missing",
            ));
        };
        return Ok(receipt.authorization == candidate.authorization
            && saved.input.candidate == *candidate
            && pointer.is_some_and(|p| {
                p.current == candidate.authorization && p.revision == saved.revision
            })
            && !revocation(context, candidate.authorization)?.revoked);
    }
    Ok(
        pointer.map_or(0, |p| p.revision) == candidate.authorization_revision
            && candidate.authorization_revision < MAX_VERSION,
    )
}
pub(in crate::cells::tenant) fn admit(
    context: &Transaction<'_>,
    input: &AuthorizeInput,
) -> Result<()> {
    if input.actor != input.candidate.credential.account
        || input.actor != input.candidate.parent.account
        || !creation_authority(context, &input.candidate)?
        || !creation_pointer(context, &input.candidate)?
    {
        return Err(Error::AccessDenied);
    }
    reason(&input.reason)
}

pub(crate) struct AuthorizeCredential;
impl Mutation for AuthorizeCredential {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 13;
    type Input = AuthorizeInput;
    type Output = Outcome;
    fn execute(
        context: &mut Transaction<'_>,
        input: AuthorizeInput,
    ) -> Result<MutationResult<Outcome>> {
        admit(context, &input)?;
        let candidate = &input.candidate;
        if let Some(receipt) = receipt(context, input.actor, candidate.request)? {
            if receipt.digest != digest(&input)? {
                return Err(Error::RequestConflict);
            }
            return Ok(MutationResult::Success(Outcome::Applied(receipt.output)));
        }
        if record(context, candidate.authorization)?.is_some() {
            return Ok(MutationResult::Rejected(Outcome::Conflict));
        }
        let revision = candidate
            .authorization_revision
            .checked_add(1)
            .filter(|v| *v <= MAX_VERSION)
            .ok_or(Error::Invalid(
                "Personal credential approval revision exhausted",
            ))?;
        let created_at_ms = u64::try_from(context.now_ms())
            .map_err(|_| Error::Invalid("Tenant clock is negative"))?;
        let saved = Record {
            format: 1,
            input: input.clone(),
            revision,
            created_at_ms,
        };
        let output = original(&saved);
        context.put_document(
            &pointer_key(input.actor, candidate.credential.credential),
            &Pointer {
                format: 1,
                tenant: candidate.tenant,
                account: input.actor,
                credential: candidate.credential.credential,
                revision,
                current: candidate.authorization,
            },
        )?;
        context.put_document(
            &format!("{REVOCATIONS}{}", candidate.authorization),
            &Revocation {
                tenant: candidate.tenant,
                authorization: candidate.authorization,
                revision: 1,
                revoked: false,
                actor: input.actor,
                reason: String::new(),
                created_at_ms,
            },
        )?;
        context.put_document(&format!("{RECORDS}{}", candidate.authorization), &saved)?;
        context.put_document(
            &request_key(input.actor, candidate.request),
            &Receipt {
                format: 1,
                tenant: candidate.tenant,
                account: input.actor,
                request: candidate.request,
                authorization: candidate.authorization,
                digest: digest(&input)?,
                output: output.clone(),
            },
        )?;
        context.put_document(
            &format!("{ACCOUNTS}{}/{}", input.actor, candidate.authorization),
            &candidate.authorization,
        )?;
        advance(
            context,
            input.actor,
            Action::PersonalCredentialAuthorized {
                authorization: candidate.authorization,
                credential: candidate.credential.credential,
                reason: input.reason,
            },
        )?;
        Ok(MutationResult::Success(Outcome::Applied(output)))
    }
}
