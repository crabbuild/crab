use super::*;
use crate::{
    auth::connections::ClientConfig, cells::directory::connections::platform::lifecycle::GetRuntime,
};

const LINKS: &str = "directory/v1/verified-identity-links/";
const AUDIT: &str = "directory/v1/account-identity-link-audit/";
pub(crate) const MAX_AUTH_AGE: u64 = 300;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExistingIdentity {
    pub binding: Binding,
    pub connection: [u8; 32],
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct SourceFence {
    pub account: Uuid,
    pub connection: Uuid,
    pub binding: Uuid,
    pub generation: Uuid,
    pub revision: u64,
}

/// Verified facts captured by the trusted browser driver, not public caller assertions.
///
/// The driver must verify both OAuth responses and the exact initiating session,
/// global/provisioning revision pins and CSRF before every native request/replay.
/// Native admission checks current binding/runtime/source facts, not external
/// session storage or cryptographic provider verification.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Input {
    pub request: Uuid,
    pub initiator: ExistingIdentity,
    pub step_up: ExistingIdentity,
    pub target: Identity,
    pub target_connection: [u8; 32],
    pub preparation: [u8; 32],
    pub auth_time: u64,
    pub source_requested_at: u64,
    pub source_fence: SourceFence,
    pub source_verified_at: u64,
    pub target_verified_at: u64,
    pub proof: [u8; 32],
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Applied { binding: Binding, created: bool },
    IdentityUnavailable,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Event {
    pub revision: u64,
    pub input: Input,
    pub binding: Binding,
    pub created_at_ms: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    input: Input,
    output: Outcome,
}

fn request_key(account: Uuid, request: Uuid) -> String {
    format!("{LINKS}{account}/{request}")
}

fn existing(
    context: &mut Transaction<'_>,
    proof: &ExistingIdentity,
) -> Result<crate::auth::connections::RuntimeSnapshot> {
    let binding = record(context, proof.binding.id)?.ok_or(Error::AccessDenied)?;
    if binding != proof.binding || !binding.active || binding.owner != connections::Owner::Platform
    {
        return Err(Error::AccessDenied);
    }
    accounts::require(context, binding.account)?;
    if LookupIdentity::execute(context, binding.identity.clone())?.as_ref() != Some(&binding) {
        return Err(Error::AccessDenied);
    }
    let runtime =
        GetRuntime::execute(context, binding.identity.connection)?.ok_or(Error::AccessDenied)?;
    if runtime.owner != connections::Owner::Platform
        || runtime.digest()? != proof.connection
        || runtime.evidence.client.issuer() != binding.identity.identity.issuer
    {
        return Err(Error::AccessDenied);
    }
    Ok(runtime)
}

pub(in crate::cells) fn authorize(context: &mut Transaction<'_>, input: &Input) -> Result<()> {
    valid_id(input.request)?;
    input.target.identity.validate()?;
    let now = u64::try_from(context.now_ms())
        .map_err(|_| Error::Invalid("Directory clock is negative"))?
        / 1000;
    if input.auth_time == 0
        || input.source_requested_at == 0
        || input.auth_time < input.source_requested_at.saturating_sub(60)
        || input.source_requested_at > input.source_verified_at.saturating_add(60)
        || input.auth_time > input.source_verified_at.saturating_add(60)
        || input.auth_time > now.saturating_add(60)
        || now.saturating_sub(input.auth_time) > MAX_AUTH_AGE
        || [
            input.source_requested_at,
            input.source_verified_at,
            input.target_verified_at,
        ]
        .iter()
        .any(|time| *time == 0 || *time > now.saturating_add(60) || now.saturating_sub(*time) > 600)
        || input.proof == [0; 32]
    {
        return Err(Error::AccessDenied);
    }
    // The driver checks this exact durable Store fence immediately before each
    // request/replay. Native admission validates its scope, not Store freshness.
    if input.source_fence.account != input.step_up.binding.account
        || input.source_fence.connection != input.step_up.binding.identity.connection
        || input.source_fence.binding != input.step_up.binding.id
        || input.source_fence.generation.is_nil()
    {
        return Err(Error::AccessDenied);
    }
    existing(context, &input.initiator)?;
    let step_up = existing(context, &input.step_up)?;
    if input.step_up.binding.account != input.initiator.binding.account
        || !matches!(step_up.evidence.client, ClientConfig::Oidc { .. })
    {
        return Err(Error::AccessDenied);
    }
    let target =
        GetRuntime::execute(context, input.target.connection)?.ok_or(Error::AccessDenied)?;
    if target.owner != connections::Owner::Platform
        || target.digest()? != input.target_connection
        || target.evidence.client.issuer() != input.target.identity.issuer
    {
        return Err(Error::AccessDenied);
    }
    let source = preparation::Status::execute(context, ())?.ok_or(Error::SchemaUnavailable)?;
    if !source.complete || source.completed_digest()? != input.preparation {
        return Err(Error::AccessDenied);
    }
    let draft = connections::platform::GetDraft::execute(context, source.connection)?
        .ok_or(Error::AccessDenied)?;
    if draft.client != source.client {
        return Err(Error::AccessDenied);
    }
    if let Some(receipt) =
        context.document::<Receipt>(&request_key(input.initiator.binding.account, input.request))?
    {
        if receipt.input != *input {
            return Err(Error::RequestConflict);
        }
        if let Outcome::Applied { binding, .. } = receipt.output
            && (!binding.active
                || LookupIdentity::execute(context, input.target.clone())?.as_ref()
                    != Some(&binding))
        {
            return Err(Error::AccessDenied);
        }
    }
    Ok(())
}

/// Bind a driver-verified identity to the initiating existing account without enrollment.
pub(crate) struct LinkVerified;
impl Mutation for LinkVerified {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 49;
    type Input = Input;
    type Output = Outcome;
    fn execute(context: &mut Transaction<'_>, input: Input) -> Result<MutationResult<Outcome>> {
        // Directory admission checks current proof before transport receipt replay.
        let receipt_key = request_key(input.initiator.binding.account, input.request);
        if let Some(receipt) = context.document::<Receipt>(&receipt_key)? {
            if receipt.input != input {
                return Err(Error::RequestConflict);
            }
            return Ok(MutationResult::Success(receipt.output));
        }
        let account = input.initiator.binding.account;
        let (binding, created) = match LookupIdentity::execute(context, input.target.clone())? {
            Some(binding)
                if binding.account == account
                    && binding.active
                    && binding.owner == connections::Owner::Platform =>
            {
                (binding, false)
            }
            Some(_) => {
                // A refused identity is still this request's immutable intent.
                // Retrying another transport ID cannot retarget the link request.
                advance(context)?;
                context.put_document(
                    &receipt_key,
                    &Receipt {
                        input,
                        output: Outcome::IdentityUnavailable,
                    },
                )?;
                return Ok(MutationResult::Success(Outcome::IdentityUnavailable));
            }
            None => {
                let binding = Binding {
                    id: Uuid::now_v7(),
                    account,
                    owner: connections::Owner::Platform,
                    identity: input.target.clone(),
                    active: true,
                    version: 1,
                    incarnation: 1,
                };
                context.put_document(&identity_key(&binding.identity)?, &binding.id)?;
                context.put_document(&format!("{BINDINGS}{}", binding.id), &binding)?;
                context
                    .put_document(&format!("{ACCOUNTS}{account}/{}", binding.id), &binding.id)?;
                (binding, true)
            }
        };
        advance(context)?;
        let revision = GetDirectoryRevision::execute(context, ())?;
        context.put_document(
            &format!("{AUDIT}{account}/{revision:016x}"),
            &Event {
                revision,
                input: input.clone(),
                binding: binding.clone(),
                created_at_ms: u64::try_from(context.now_ms())
                    .map_err(|_| Error::Invalid("Directory clock is negative"))?,
            },
        )?;
        let output = Outcome::Applied { binding, created };
        context.put_document(
            &receipt_key,
            &Receipt {
                input,
                output: output.clone(),
            },
        )?;
        Ok(MutationResult::Success(output))
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuditQuery {
    pub account: Uuid,
    pub after: Option<u64>,
}
#[derive(Deserialize, Serialize)]
pub(crate) struct AuditPage {
    pub items: Vec<Event>,
    pub next: Option<u64>,
}
pub(crate) struct ReadLinkAudit;
impl Read for ReadLinkAudit {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 54;
    type Input = AuditQuery;
    type Output = AuditPage;
    fn execute(context: &mut Transaction<'_>, input: AuditQuery) -> Result<AuditPage> {
        accounts::require(context, input.account)?;
        if input.after.is_some_and(|after| after > MAX_VERSION) {
            return Err(Error::Invalid("Identity audit cursor is invalid"));
        }
        let prefix = format!("{AUDIT}{}/", input.account);
        let after = input.after.map(|after| format!("{prefix}{after:016x}"));
        let mut entries = context.documents_after::<Event>(&prefix, after.as_deref(), 17)?;
        let more = entries.len() > 16;
        entries.truncate(16);
        let mut items = Vec::with_capacity(entries.len());
        for (key, event) in entries {
            if event.input.initiator.binding.account != input.account
                || event.binding.account != input.account
                || key != format!("{prefix}{:016x}", event.revision)
            {
                return Err(Error::Invalid("Identity link audit record is invalid"));
            }
            items.push(event);
        }
        let next = if more {
            items.last().map(|event| event.revision)
        } else {
            None
        };
        Ok(AuditPage { items, next })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResultQuery {
    pub account: Uuid,
    pub request: Uuid,
}

/// Read the immutable outcome without reviving expired linking proof.
pub(crate) struct ReadLinkResult;
impl Read for ReadLinkResult {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 55;
    type Input = ResultQuery;
    type Output = Option<Outcome>;
    fn execute(context: &mut Transaction<'_>, input: ResultQuery) -> Result<Option<Outcome>> {
        accounts::require(context, input.account)?;
        valid_id(input.request)?;
        let Some(receipt) =
            context.document::<Receipt>(&request_key(input.account, input.request))?
        else {
            return Ok(None);
        };
        if receipt.input.initiator.binding.account != input.account
            || receipt.input.request != input.request
        {
            return Err(Error::Invalid(
                "Identity link receipt differs from its address",
            ));
        }
        if matches!(&receipt.output,Outcome::Applied{binding,..} if binding.account!=input.account || binding.identity!=receipt.input.target)
        {
            return Err(Error::Invalid(
                "Identity link result differs from its initiating account",
            ));
        }
        Ok(Some(receipt.output))
    }
}

#[cfg(test)]
mod tests;
