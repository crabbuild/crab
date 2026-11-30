use super::*;

pub(crate) mod linking;
pub(crate) mod login;
pub(crate) mod preparation;
mod provisioned;
pub(crate) use provisioned::{ProvisioningInput, ProvisioningOutcome, RegisterProvisioned};

const IDENTITIES: &str = "directory/v1/external-identities/";
const BINDINGS: &str = "directory/v1/identity-bindings/";
const ACCOUNTS: &str = "directory/v1/account-bindings/";
const AUDIT: &str = "directory/v1/identity-audit/";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Identity {
    pub connection: Uuid,
    pub identity: IdentityKey,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    pub id: Uuid,
    pub account: Uuid,
    pub owner: connections::Owner,
    pub identity: Identity,
    pub active: bool,
    pub version: u64,
    pub incarnation: u64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OperatorChange {
    pub actor: Uuid,
    pub connection_version: u64,
    pub account: Uuid,
    pub identity: Identity,
    pub expected_version: u64,
    pub active: bool,
    pub reason: String,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Applied(Binding),
    Conflict,
    UnknownAccount,
    UnknownConnection,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Event {
    pub revision: u64,
    pub connection_version: u64,
    pub operator_actor: Uuid,
    pub binding: Binding,
    pub operator_reason: String,
    pub created_at_ms: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AccountQuery {
    pub account: Uuid,
    pub after: Option<Uuid>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AccountPage {
    pub items: Vec<Binding>,
    pub next: Option<Uuid>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuditQuery {
    pub binding: Uuid,
    pub after: Option<u64>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuditPage {
    pub items: Vec<Event>,
    pub next: Option<u64>,
}

fn valid_id(id: Uuid) -> Result<()> {
    if id.is_nil() {
        return Err(Error::Invalid("Identity binding IDs must not be nil"));
    }
    Ok(())
}

fn identity_key(identity: &Identity) -> Result<String> {
    valid_id(identity.connection)?;
    identity.identity.validate()?;
    let digest = blake3::derive_key(
        "crab qualified external identity v1",
        &serde_json::to_vec(identity)?,
    );
    Ok(format!(
        "{IDENTITIES}{}",
        blake3::Hash::from_bytes(digest).to_hex()
    ))
}

fn record(context: &Transaction<'_>, id: Uuid) -> Result<Option<Binding>> {
    valid_id(id)?;
    let binding: Option<Binding> = context.document(&format!("{BINDINGS}{id}"))?;
    if let Some(binding) = &binding {
        if binding.id != id
            || binding.version == 0
            || binding.version > MAX_VERSION
            || binding.incarnation == 0
            || binding.incarnation > MAX_VERSION
        {
            return Err(Error::Invalid("Identity binding record is invalid"));
        }
        valid_id(binding.account)?;
        binding.owner.validate()?;
        valid_id(binding.identity.connection)?;
        binding.identity.identity.validate()?;
    }
    Ok(binding)
}

// Both enrollment sources resolve the same fixed platform binding. Provider
// verification and connector qualification stay with their respective callers.
fn resolve_platform_binding(
    context: &mut Transaction<'_>,
    identity: Identity,
) -> Result<(Binding, bool)> {
    let key = identity_key(&identity)?;
    if let Some(binding) = LookupIdentity::execute(context, identity.clone())? {
        if binding.owner != connections::Owner::Platform {
            return Err(Error::Invalid(
                "Identity binding owner differs from its connection",
            ));
        }
        accounts::require(context, binding.account)?;
        return Ok((binding, false));
    }
    let account = Uuid::now_v7();
    context.query(
        "INSERT INTO accounts(id, created_at_ms) VALUES (?, ?)",
        &[
            SqlValue::Blob(account.as_bytes().to_vec()),
            SqlValue::Integer(context.now_ms()),
        ],
    )?;
    let binding = Binding {
        id: Uuid::now_v7(),
        account,
        owner: connections::Owner::Platform,
        identity,
        active: true,
        version: 1,
        incarnation: 1,
    };
    // Origin rows belong to the retained source. Qualified enrollment cannot
    // add one or select an account by raw issuer/subject from another connection.
    context.put_document(&key, &binding.id)?;
    context.put_document(&format!("{BINDINGS}{}", binding.id), &binding)?;
    context.put_document(
        &format!("{ACCOUNTS}{}/{}", account, binding.id),
        &binding.id,
    )?;
    Ok((binding, true))
}

pub(crate) struct GetBinding;
impl Read for GetBinding {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 41;
    type Input = Uuid;
    type Output = Option<Binding>;
    fn execute(context: &mut Transaction<'_>, id: Uuid) -> Result<Self::Output> {
        record(context, id)
    }
}

pub(crate) struct LookupIdentity;
impl Read for LookupIdentity {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 42;
    type Input = Identity;
    type Output = Option<Binding>;
    fn execute(context: &mut Transaction<'_>, identity: Identity) -> Result<Self::Output> {
        let key = identity_key(&identity)?;
        let Some(id) = context.document::<Uuid>(&key)? else {
            return Ok(None);
        };
        let binding = record(context, id)?.ok_or(Error::Invalid(
            "External identity points to a missing binding",
        ))?;
        if binding.identity != identity {
            return Err(Error::Invalid(
                "External identity index disagrees with its binding",
            ));
        }
        Ok(Some(binding))
    }
}

pub(crate) struct ListAccountBindings;
impl Read for ListAccountBindings {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 43;
    type Input = AccountQuery;
    type Output = AccountPage;
    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        valid_id(input.account)?;
        if let Some(after) = input.after {
            valid_id(after)?;
        }
        let prefix = format!("{ACCOUNTS}{}/", input.account);
        let after = input.after.map(|id| format!("{prefix}{id}"));
        let mut entries = context.documents_after::<Uuid>(&prefix, after.as_deref(), 51)?;
        let more = entries.len() > 50;
        entries.truncate(50);
        let mut items = Vec::with_capacity(entries.len());
        for (key, id) in entries {
            let binding = record(context, id)?.ok_or(Error::Invalid(
                "Account identity index points to a missing binding",
            ))?;
            if binding.account != input.account || key != format!("{prefix}{id}") {
                return Err(Error::Invalid(
                    "Account identity index disagrees with its binding",
                ));
            }
            items.push(binding);
        }
        let next = more
            .then(|| items.last().map(|binding| binding.id))
            .flatten();
        Ok(AccountPage { items, next })
    }
}

pub(crate) struct ReadAudit;
impl Read for ReadAudit {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 44;
    type Input = AuditQuery;
    type Output = AuditPage;
    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        valid_id(input.binding)?;
        if input.after.is_some_and(|revision| revision > MAX_VERSION) {
            return Err(Error::Invalid("Identity audit cursor is invalid"));
        }
        let prefix = format!("{AUDIT}{}/", input.binding);
        let after = input
            .after
            .map(|revision| format!("{prefix}{revision:016x}"));
        let mut entries = context.documents_after::<Event>(&prefix, after.as_deref(), 51)?;
        let more = entries.len() > 50;
        entries.truncate(50);
        let items = entries
            .into_iter()
            .map(|(key, event)| {
                if event.binding.id != input.binding
                    || key != format!("{prefix}{:016x}", event.revision)
                {
                    return Err(Error::Invalid(
                        "Identity audit index disagrees with its event",
                    ));
                }
                Ok(event)
            })
            .collect::<Result<Vec<_>>>()?;
        let next = more
            .then(|| items.last().map(|event| event.revision))
            .flatten();
        Ok(AuditPage { items, next })
    }
}

pub(crate) struct OperatorSetBinding;
impl Mutation for OperatorSetBinding {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 41;
    type Input = OperatorChange;
    type Output = Outcome;
    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        valid_id(input.account)?;
        validate_operator_attribution(context, input.actor, &input.reason)?;
        let key = identity_key(&input.identity)?;
        if input.expected_version > MAX_VERSION
            || input.connection_version == 0
            || input.connection_version > MAX_VERSION
        {
            return Err(Error::Invalid(
                "Identity binding needs a valid version and a 1–1000 character operator reason",
            ));
        }
        let account = context.query(
            "SELECT 1 FROM accounts WHERE id = ?",
            &[SqlValue::Blob(input.account.as_bytes().to_vec())],
        )?;
        if account.rows.is_empty() {
            return Ok(MutationResult::Rejected(Outcome::UnknownAccount));
        }
        let Some(owner) =
            connections::GetConnectionOwner::execute(context, input.identity.connection)?
        else {
            return Ok(MutationResult::Rejected(Outcome::UnknownConnection));
        };
        let previous = LookupIdentity::execute(context, input.identity.clone())?;
        let version = previous.as_ref().map_or(0, |binding| binding.version);
        if input.expected_version != version
            || previous
                .as_ref()
                .is_some_and(|binding| binding.account != input.account || binding.owner != owner)
        {
            return Ok(MutationResult::Rejected(Outcome::Conflict));
        }
        if let Some(binding) = &previous {
            if binding.active == input.active {
                return Ok(MutationResult::Success(Outcome::Applied(binding.clone())));
            }
        } else if !input.active {
            return Err(Error::Invalid("A new identity binding must be active"));
        }
        let incarnation = previous.as_ref().map_or(1, |binding| {
            binding.incarnation + u64::from(!binding.active && input.active)
        });
        if version == MAX_VERSION || incarnation > MAX_VERSION {
            return Err(Error::Invalid("Identity binding revision limit reached"));
        }
        let binding = Binding {
            id: previous
                .as_ref()
                .map_or_else(Uuid::now_v7, |binding| binding.id),
            account: input.account,
            owner,
            identity: input.identity,
            active: input.active,
            version: version + 1,
            incarnation,
        };
        // Retired mappings remain reserved to their original account. Provider
        // proof cannot retarget a queued action or revive an old authorization.
        context.put_document(&key, &binding.id)?;
        context.put_document(&format!("{BINDINGS}{}", binding.id), &binding)?;
        context.put_document(
            &format!("{ACCOUNTS}{}/{}", binding.account, binding.id),
            &binding.id,
        )?;
        advance(context)?;
        let revision = GetDirectoryRevision::execute(context, ())?;
        context.put_document(
            &format!("{AUDIT}{}/{revision:016x}", binding.id),
            &Event {
                revision,
                connection_version: input.connection_version,
                operator_actor: input.actor,
                binding: binding.clone(),
                operator_reason: input.reason,
                created_at_ms: u64::try_from(context.now_ms())
                    .map_err(|_| Error::Invalid("Directory clock is negative"))?,
            },
        )?;
        Ok(MutationResult::Success(Outcome::Applied(binding)))
    }
}

#[cfg(test)]
mod tests;
