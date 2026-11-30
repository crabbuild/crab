use super::*;
use crate::cells::directory::connections::oidc_applications::{Application, ApplicationKey};

const RECORDS: &str = "tenant/v1/sso-authorizations/";
const REQUESTS: &str = "tenant/v1/sso-authorization-requests/";
const POINTERS: &str = "tenant/v1/sso-current-sessions/";
const REVOCATIONS: &str = "tenant/v1/sso-authorization-revocations/";
const CHANGES: &str = "tenant/v1/sso-authorization-revocation-changes/";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuthorizeSessionInput {
    pub actor: Uuid,
    pub candidate: SsoCandidate,
    pub evidence: SsoEvidence,
    pub proof: [u8; 32],
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuthorizationSummary {
    pub id: Uuid,
    pub request: Uuid,
    pub tenant: Uuid,
    pub account: Uuid,
    pub revision: u64,
    pub revocation_revision: u64,
    pub policy_revision: u64,
    pub connection: Uuid,
    pub current: bool,
    pub revoked: bool,
    pub expires_at: u64,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Applied(AuthorizationSummary),
    Conflict,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Authorization {
    format: u32,
    input: AuthorizeSessionInput,
    revision: u64,
    expires_at: u64,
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
    output: AuthorizationSummary,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Pointer {
    format: u32,
    tenant: Uuid,
    account: Uuid,
    parent: [u8; 32],
    revision: u64,
    current: Uuid,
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
fn request_key(account: Uuid, request: Uuid) -> String {
    format!("{REQUESTS}{account}/{request}")
}
fn pointer_key(account: Uuid, parent: &[u8; 32]) -> String {
    format!(
        "{POINTERS}{account}/{}",
        blake3::Hash::from_bytes(*parent).to_hex()
    )
}
fn input_digest(input: &AuthorizeSessionInput) -> Result<[u8; 32]> {
    Ok(blake3::derive_key(
        "crab tenant SSO authorization intent v1",
        &serde_json::to_vec(input)?,
    ))
}
fn expiry(input: &AuthorizeSessionInput) -> Result<u64> {
    let age = input
        .evidence
        .auth_time
        .checked_add(input.candidate.policy.max_auth_age_secs)
        .ok_or(Error::Invalid("Tenant SSO authentication expiry overflow"))?;
    Ok(age
        .min(input.evidence.expires_at)
        .min(input.candidate.parent.expires_at))
}
fn pointer(context: &Transaction<'_>, account: Uuid, parent: &[u8; 32]) -> Result<Option<Pointer>> {
    let value: Option<Pointer> = context.document(&pointer_key(account, parent))?;
    if let Some(value) = &value
        && (value.format != 1
            || value.tenant != tenant_id(context)?
            || value.account != account
            || value.parent != *parent
            || value.current.is_nil()
            || !(1..=MAX_VERSION).contains(&value.revision))
    {
        return Err(Error::Invalid("Tenant SSO current session is malformed"));
    }
    if let Some(pointer) = &value {
        let current = record(context, pointer.current)?
            .ok_or(Error::Invalid("Tenant current authorization is missing"))?;
        let retired = revocation(context, pointer.current)?.revoked;
        let fenced = retired && current.revision.checked_add(1) == Some(pointer.revision);
        if current.input.actor != account
            || current.input.candidate.parent.key != *parent
            || current.revision != pointer.revision && !fenced
        {
            return Err(Error::Invalid("Tenant current authorization differs"));
        }
    }
    Ok(value)
}
pub(super) fn pointer_revision(
    context: &Transaction<'_>,
    account: Uuid,
    parent: &[u8; 32],
) -> Result<u64> {
    Ok(pointer(context, account, parent)?.map_or(0, |value| value.revision))
}
fn revocation(context: &Transaction<'_>, authorization: Uuid) -> Result<Revocation> {
    let saved: Revocation = context
        .document(&format!("{REVOCATIONS}{authorization}"))?
        .ok_or(Error::Invalid("Tenant authorization revocation is missing"))?;
    if saved.tenant != tenant_id(context)?
        || saved.authorization != authorization
        || saved.actor.is_nil()
        || !(1..=MAX_VERSION).contains(&saved.revision)
        || saved.revoked && !crate::catalog::identity::valid_reason(&saved.reason)
    {
        return Err(Error::Invalid(
            "Tenant authorization revocation is malformed",
        ));
    }
    Ok(saved)
}
fn receipt(context: &Transaction<'_>, account: Uuid, request: Uuid) -> Result<Option<Receipt>> {
    let value: Option<Receipt> = context.document(&request_key(account, request))?;
    if let Some(value) = &value
        && (value.format != 1
            || value.tenant != tenant_id(context)?
            || value.account != account
            || value.request != request
            || value.authorization.is_nil()
            || value.output.id != value.authorization
            || value.output.request != request
            || value.output.account != account
            || value.output.tenant != value.tenant)
    {
        return Err(Error::Invalid("Tenant authorization request is malformed"));
    }
    Ok(value)
}
fn record(context: &Transaction<'_>, id: Uuid) -> Result<Option<Authorization>> {
    valid_actor(id)?;
    let Some(saved) = context.document::<Authorization>(&format!("{RECORDS}{id}"))? else {
        return Ok(None);
    };
    saved.input.candidate.validate_shape()?;
    let candidate = &saved.input.candidate;
    if saved.format != 1
        || candidate.tenant != tenant_id(context)?
        || candidate.authorization != id
        || candidate.parent.account != saved.input.actor
        || saved.input.proof == [0; 32]
        || candidate.authorization_revision.checked_add(1) != Some(saved.revision)
        || saved.revision > MAX_VERSION
        || saved.expires_at != expiry(&saved.input)?
    {
        return Err(Error::Invalid("Tenant authorization is malformed"));
    }
    let request = receipt(context, saved.input.actor, candidate.request)?
        .ok_or(Error::Invalid("Tenant authorization request is missing"))?;
    let original = AuthorizationSummary {
        id,
        request: candidate.request,
        tenant: candidate.tenant,
        account: saved.input.actor,
        revision: saved.revision,
        revocation_revision: 1,
        policy_revision: candidate.policy_revision,
        connection: candidate.runtime.connection,
        current: true,
        revoked: false,
        expires_at: saved.expires_at,
    };
    if request.authorization != id
        || request.digest != input_digest(&saved.input)?
        || request.output != original
    {
        return Err(Error::Invalid("Tenant authorization request differs"));
    }
    revocation(context, id)?;
    Ok(Some(saved))
}
pub(super) fn candidate_pointer(
    context: &Transaction<'_>,
    candidate: &SsoCandidate,
) -> Result<bool> {
    let pointer = pointer(context, candidate.parent.account, &candidate.parent.key)?;
    if let Some(request) = receipt(context, candidate.parent.account, candidate.request)? {
        if request.authorization != candidate.authorization {
            return Ok(false);
        }
        let saved = record(context, request.authorization)?
            .ok_or(Error::Invalid("Tenant requested authorization is missing"))?;
        return Ok(saved.input.candidate == *candidate
            && pointer.as_ref().is_some_and(|pointer| {
                pointer.current == candidate.authorization
                    && Some(pointer.revision) == candidate.authorization_revision.checked_add(1)
            })
            && !revocation(context, candidate.authorization)?.revoked
            && saved.expires_at > now(context)?
            && !source::sid_retired(context, candidate, &saved.input.evidence)?);
    }
    Ok(candidate.authorization_revision < MAX_VERSION
        && pointer.map_or(0, |pointer| pointer.revision) == candidate.authorization_revision)
}
pub(in crate::cells::tenant) fn admit(
    context: &Transaction<'_>,
    input: &AuthorizeSessionInput,
) -> Result<()> {
    if input.actor != input.candidate.parent.account
        || input.proof == [0; 32]
        || !current_authority(context, &input.candidate)?
        || !candidate_pointer(context, &input.candidate)?
        || input
            .candidate
            .policy
            .validate_evidence(&input.evidence, input.candidate.requested_at, now(context)?)
            .is_err()
        || expiry(input)? <= now(context)?
        || source::sid_retired(context, &input.candidate, &input.evidence)?
    {
        return Err(Error::AccessDenied);
    }
    if let Some(saved) = record(context, input.candidate.authorization)?
        && saved.input != *input
    {
        return Err(Error::RequestConflict);
    }
    Ok(())
}
fn summary(context: &Transaction<'_>, saved: &Authorization) -> Result<AuthorizationSummary> {
    let candidate = &saved.input.candidate;
    let revocation = revocation(context, candidate.authorization)?;
    let pointer = pointer(context, saved.input.actor, &candidate.parent.key)?;
    Ok(AuthorizationSummary {
        id: candidate.authorization,
        request: candidate.request,
        tenant: candidate.tenant,
        account: saved.input.actor,
        revision: saved.revision,
        revocation_revision: revocation.revision,
        policy_revision: candidate.policy_revision,
        connection: candidate.runtime.connection,
        current: pointer.is_some_and(|pointer| {
            pointer.current == candidate.authorization && pointer.revision == saved.revision
        }),
        revoked: revocation.revoked,
        expires_at: saved.expires_at,
    })
}
pub(crate) struct AuthorizeSession;
impl Mutation for AuthorizeSession {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 9;
    type Input = AuthorizeSessionInput;
    type Output = Outcome;
    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Outcome>> {
        admit(context, &input)?;
        let candidate = &input.candidate;
        if let Some(request) = receipt(context, input.actor, candidate.request)? {
            return Ok(if request.digest == input_digest(&input)? {
                MutationResult::Success(Outcome::Applied(request.output))
            } else {
                MutationResult::Rejected(Outcome::Conflict)
            });
        }
        if record(context, candidate.authorization)?.is_some() {
            return Ok(MutationResult::Rejected(Outcome::Conflict));
        }
        let revision = candidate
            .authorization_revision
            .checked_add(1)
            .filter(|revision| *revision <= MAX_VERSION)
            .ok_or(Error::Invalid(
                "Tenant authorization revision limit reached",
            ))?;
        let expires_at = expiry(&input)?;
        let now_ms = u64::try_from(context.now_ms())
            .map_err(|_| Error::Invalid("Tenant clock is negative"))?;
        let pointer = Pointer {
            format: 1,
            tenant: candidate.tenant,
            account: input.actor,
            parent: candidate.parent.key,
            revision,
            current: candidate.authorization,
        };
        let revocation = Revocation {
            tenant: candidate.tenant,
            authorization: candidate.authorization,
            revision: 1,
            revoked: false,
            actor: input.actor,
            reason: String::new(),
            created_at_ms: now_ms,
        };
        context.put_document(&pointer_key(input.actor, &candidate.parent.key), &pointer)?;
        context.put_document(
            &format!("{REVOCATIONS}{}", candidate.authorization),
            &revocation,
        )?;
        let output = AuthorizationSummary {
            id: candidate.authorization,
            request: candidate.request,
            tenant: candidate.tenant,
            account: input.actor,
            revision,
            revocation_revision: 1,
            policy_revision: candidate.policy_revision,
            connection: candidate.runtime.connection,
            current: true,
            revoked: false,
            expires_at,
        };
        let request = Receipt {
            format: 1,
            tenant: candidate.tenant,
            account: input.actor,
            request: candidate.request,
            authorization: candidate.authorization,
            digest: input_digest(&input)?,
            output: output.clone(),
        };
        context.put_document(&request_key(input.actor, candidate.request), &request)?;
        advance(
            context,
            input.actor,
            Action::SsoAuthorized {
                authorization: candidate.authorization,
                connection: candidate.runtime.connection,
                policy_revision: candidate.policy_revision,
                expires_at,
            },
        )?;
        context.put_document(
            &format!("{RECORDS}{}", candidate.authorization),
            &Authorization {
                format: 1,
                input,
                revision,
                expires_at,
                created_at_ms: now_ms,
            },
        )?;
        Ok(MutationResult::Success(Outcome::Applied(output)))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RevokeAuthorizationInput {
    pub actor: Uuid,
    pub authorization: Uuid,
    pub expected_version: u64,
    pub reason: String,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RevocationReceipt {
    input: RevokeAuthorizationInput,
    output: Revocation,
}
pub(in crate::cells::tenant) fn admit_revoke(
    context: &Transaction<'_>,
    input: &RevokeAuthorizationInput,
) -> Result<()> {
    let saved = record(context, input.authorization)?.ok_or(Error::AccessDenied)?;
    let actor = account(context, input.actor)?.ok_or(Error::AccessDenied)?;
    if input.actor != saved.input.actor && !(actor.active && actor.administrator) {
        return Err(Error::AccessDenied);
    }
    Ok(())
}
pub(crate) struct RevokeAuthorization;
impl Mutation for RevokeAuthorization {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 10;
    type Input = RevokeAuthorizationInput;
    type Output = Change<Revocation>;
    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        admit_revoke(context, &input)?;
        reason(&input.reason)?;
        let key = format!(
            "{CHANGES}{}/{:016x}",
            input.authorization, input.expected_version
        );
        if let Some(saved) = context.document::<RevocationReceipt>(&key)? {
            return Ok(if saved.input == input {
                MutationResult::Success(Change::Applied(saved.output))
            } else {
                MutationResult::Rejected(Change::Conflict)
            });
        }
        let mut revoked = revocation(context, input.authorization)?;
        if revoked.revision != input.expected_version {
            return Ok(MutationResult::Rejected(Change::Conflict));
        }
        if revoked.revoked {
            return Ok(MutationResult::Success(Change::Applied(revoked)));
        }
        if revoked.revision == MAX_VERSION {
            return Err(Error::Invalid(
                "Tenant authorization revocation limit reached",
            ));
        }
        let saved = record(context, input.authorization)?
            .ok_or(Error::Invalid("Tenant revoked authorization is missing"))?;
        let current = pointer(
            context,
            saved.input.actor,
            &saved.input.candidate.parent.key,
        )?;
        if let Some(mut current) = current
            && current.current == input.authorization
        {
            // Fence captured successors as well as the current proof. At the
            // limit no successor can issue, so revocation must still succeed.
            if current.revision < MAX_VERSION {
                current.revision += 1;
                context.put_document(
                    &pointer_key(saved.input.actor, &saved.input.candidate.parent.key),
                    &current,
                )?;
            }
        }
        revoked.revision += 1;
        revoked.revoked = true;
        revoked.actor = input.actor;
        revoked.reason = input.reason.clone();
        revoked.created_at_ms = u64::try_from(context.now_ms())
            .map_err(|_| Error::Invalid("Tenant clock is negative"))?;
        context.put_document(&format!("{REVOCATIONS}{}", input.authorization), &revoked)?;
        context.put_document(
            &key,
            &RevocationReceipt {
                input: input.clone(),
                output: revoked.clone(),
            },
        )?;
        advance(
            context,
            input.actor,
            Action::SsoAuthorizationRevoked {
                authorization: input.authorization,
                reason: input.reason,
            },
        )?;
        Ok(MutationResult::Success(Change::Applied(revoked)))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct SessionAuthorization {
    pub actor: Uuid,
    pub parent: ParentSession,
    pub authorization: Uuid,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Decision {
    Authorized {
        authorization: Uuid,
        revision: u64,
        expires_at: u64,
        application: ApplicationKey,
    },
    SsoRequired,
    Ineligible,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct SessionKey {
    pub actor: Uuid,
    pub parent: ParentSession,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuthorizationReference {
    pub application: ApplicationKey,
    pub authorization: Uuid,
    pub revision: u64,
    pub expires_at: u64,
    pub binding: Binding,
}

fn eligible(context: &Transaction<'_>, actor: Uuid, parent: &ParentSession) -> Result<bool> {
    if actor != parent.account {
        return Err(Error::AccessDenied);
    }
    Ok(availability::required(context)?.enabled
        && account(context, actor)?.is_some_and(|account| account.active))
}

pub(in crate::cells::tenant) fn usable(
    context: &Transaction<'_>,
    actor: Uuid,
    parent: &ParentSession,
    authorization: Uuid,
) -> Result<Option<AuthorizationReference>> {
    let Some(saved) = record(context, authorization)? else {
        return Ok(None);
    };
    let candidate = &saved.input.candidate;
    if saved.input.actor != actor
        || candidate.parent != *parent
        || saved.expires_at <= now(context)?
        || revocation(context, candidate.authorization)?.revoked
        || !current_authority(context, candidate)?
        || source::sid_retired(context, candidate, &saved.input.evidence)?
    {
        return Ok(None);
    }
    let pointer = pointer(context, actor, &parent.key)?;
    if !pointer.is_some_and(|pointer| {
        pointer.current == candidate.authorization && pointer.revision == saved.revision
    }) {
        return Ok(None);
    }
    Ok(Some(AuthorizationReference {
        application: Application::from_client(&candidate.runtime.evidence.client)?
            .ok_or(Error::Invalid("Tenant SSO requires an OIDC application"))?
            .key()?,
        authorization: candidate.authorization,
        revision: saved.revision,
        expires_at: saved.expires_at,
        binding: candidate.binding.clone(),
    }))
}

pub(crate) struct CheckSessionAuthorization;
impl Read for CheckSessionAuthorization {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 14;
    type Input = SessionAuthorization;
    type Output = Decision;
    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Decision> {
        if !eligible(context, input.actor, &input.parent)? {
            return Ok(Decision::Ineligible);
        }
        Ok(
            match usable(context, input.actor, &input.parent, input.authorization)? {
                Some(reference) => Decision::Authorized {
                    authorization: reference.authorization,
                    revision: reference.revision,
                    expires_at: reference.expires_at,
                    application: reference.application,
                },
                None => Decision::SsoRequired,
            },
        )
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct CurrentAuthorization {
    pub authorization: AuthorizationReference,
    pub request_id: Uuid,
    pub revocation_revision: u64,
}

pub(crate) struct GetSessionAuthorization;
impl Read for GetSessionAuthorization {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 19;
    type Input = SessionKey;
    type Output = Option<CurrentAuthorization>;
    fn execute(context: &mut Transaction<'_>, input: SessionKey) -> Result<Self::Output> {
        if !eligible(context, input.actor, &input.parent)? {
            return Ok(None);
        }
        let Some(pointer) = pointer(context, input.actor, &input.parent.key)? else {
            return Ok(None);
        };
        // Initial lookup selects once. Admitted operations retain this exact
        // reference and check it explicitly; refreshing here would adopt a successor.
        let Some(authorization) = usable(context, input.actor, &input.parent, pointer.current)?
        else {
            return Ok(None);
        };
        // Metadata belongs to the same selected record and transaction. Keep it
        // outside the reference captured by immutable personal approval intents.
        let saved =
            record(context, authorization.authorization)?.ok_or(Error::SchemaUnavailable)?;
        let revocation = revocation(context, authorization.authorization)?;
        Ok(Some(CurrentAuthorization {
            authorization,
            request_id: saved.input.candidate.request,
            revocation_revision: revocation.revision,
        }))
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResultQuery {
    pub actor: Uuid,
    pub account: Uuid,
    pub request: Uuid,
}
pub(in crate::cells::tenant) fn admit_result(
    context: &Transaction<'_>,
    input: &ResultQuery,
) -> Result<()> {
    let actor = account(context, input.actor)?.ok_or(Error::AccessDenied)?;
    if input.actor != input.account && !(actor.active && actor.administrator) {
        return Err(Error::AccessDenied);
    }
    Ok(())
}
pub(crate) struct GetAuthorizationResult;
impl Read for GetAuthorizationResult {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 15;
    type Input = ResultQuery;
    type Output = Option<AuthorizationSummary>;
    fn execute(context: &mut Transaction<'_>, input: ResultQuery) -> Result<Self::Output> {
        admit_result(context, &input)?;
        let Some(request) = receipt(context, input.account, input.request)? else {
            return Ok(None);
        };
        let saved = record(context, request.authorization)?
            .ok_or(Error::Invalid("Tenant authorization result is missing"))?;
        summary(context, &saved).map(Some)
    }
}
