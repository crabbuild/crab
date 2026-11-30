use super::*;

const SUBJECTS: &str = "tenant/v1/sso-source-revisions/";
const SIDS: &str = "tenant/v1/sso-retired-sessions/";
const REPLAYS: &str = "tenant/v1/sso-logout-replays/";
const AUDIT: &str = "tenant/v1/sso-source-events/";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum LogoutTarget {
    Subject {
        identity: IdentityKey,
    },
    Sid {
        sid: [u8; 32],
        identity: Option<IdentityKey>,
    },
}
impl LogoutTarget {
    fn identity(&self) -> Option<&IdentityKey> {
        match self {
            Self::Subject { identity } => Some(identity),
            Self::Sid { identity, .. } => identity.as_ref(),
        }
    }
    fn valid(&self, runtime: &RuntimeSnapshot) -> Result<()> {
        if let Some(identity) = self.identity() {
            identity.validate()?;
            if identity.issuer != runtime.evidence.client.issuer() {
                return Err(Error::Invalid("Tenant logout issuer differs"));
            }
        }
        if matches!(self, Self::Sid { sid, .. } if *sid == [0; 32]) {
            return Err(Error::Invalid(
                "Tenant logout session commitment is invalid",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RevokeSourceInput {
    pub connection: Uuid,
    pub expected_runtime: [u8; 32],
    pub replay: [u8; 32],
    pub token_digest: [u8; 32],
    pub issued_at: u64,
    pub expires_at: u64,
    pub target: LogoutTarget,
}
impl RevokeSourceInput {
    fn same_token(&self, other: &Self) -> bool {
        self.connection == other.connection
            && self.replay == other.replay
            && self.token_digest == other.token_digest
            && self.issued_at == other.issued_at
            && self.expires_at == other.expires_at
            && self.target == other.target
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct SourceEvent {
    pub revision: u64,
    pub connection: Uuid,
    pub target: LogoutTarget,
    pub replay: [u8; 32],
    pub issued_at: u64,
    pub expires_at: u64,
    pub created_at_ms: u64,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Replay {
    format: u32,
    tenant: Uuid,
    input: RevokeSourceInput,
    event: SourceEvent,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Subject {
    format: u32,
    tenant: Uuid,
    connection: Uuid,
    identity: IdentityKey,
    revision: u64,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Retired {
    format: u32,
    tenant: Uuid,
    connection: Uuid,
    target: LogoutTarget,
}
fn hash<T: Serialize>(domain: &str, value: &T) -> Result<String> {
    Ok(
        blake3::Hash::from_bytes(blake3::derive_key(domain, &serde_json::to_vec(value)?))
            .to_hex()
            .to_string(),
    )
}
fn subject_key(
    context: &Transaction<'_>,
    connection: Uuid,
    identity: &IdentityKey,
) -> Result<String> {
    valid_actor(connection)?;
    identity.validate()?;
    Ok(format!(
        "{SUBJECTS}{}",
        hash(
            "crab tenant SSO subject fence v1",
            &(tenant_id(context)?, connection, identity)
        )?
    ))
}
fn sid_key(context: &Transaction<'_>, connection: Uuid, target: &LogoutTarget) -> Result<String> {
    Ok(format!(
        "{SIDS}{}",
        hash(
            "crab tenant SSO retired session v1",
            &(tenant_id(context)?, connection, target)
        )?
    ))
}
pub(super) fn revision(
    context: &Transaction<'_>,
    connection: Uuid,
    identity: &IdentityKey,
) -> Result<u64> {
    let value: Option<Subject> = context.document(&subject_key(context, connection, identity)?)?;
    let Some(value) = value else {
        return Ok(0);
    };
    if value.format != 1
        || value.tenant != tenant_id(context)?
        || value.connection != connection
        || value.identity != *identity
        || !(1..=MAX_VERSION).contains(&value.revision)
    {
        return Err(Error::Invalid("Tenant subject fence is malformed"));
    }
    Ok(value.revision)
}
pub(super) fn sid_retired(
    context: &Transaction<'_>,
    candidate: &SsoCandidate,
    evidence: &SsoEvidence,
) -> Result<bool> {
    let Some(sid) = evidence.sid else {
        return Ok(false);
    };
    for identity in [None, Some(candidate.binding.identity.identity.clone())] {
        let target = LogoutTarget::Sid { sid, identity };
        if let Some(saved) = context.document::<Retired>(&sid_key(
            context,
            candidate.runtime.connection,
            &target,
        )?)? {
            if saved.format != 1
                || saved.tenant != candidate.tenant
                || saved.connection != candidate.runtime.connection
                || saved.target != target
            {
                return Err(Error::Invalid("Tenant session retirement is malformed"));
            }
            return Ok(true);
        }
    }
    Ok(false)
}

pub(in crate::cells::tenant) fn admit(
    context: &Transaction<'_>,
    input: &RevokeSourceInput,
) -> Result<()> {
    let runtime =
        connections::runtime::snapshot(context, input.connection)?.ok_or(Error::AccessDenied)?;
    if runtime.digest()? != input.expected_runtime
        || input.replay == [0; 32]
        || input.token_digest == [0; 32]
        || input.issued_at == 0
        || input.issued_at > now(context)?.saturating_add(60)
        || input.expires_at <= now(context)?
        || input.issued_at >= input.expires_at
    {
        return Err(Error::AccessDenied);
    }
    input.target.valid(&runtime)
}

pub(crate) struct RevokeSource;
impl Mutation for RevokeSource {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 11;
    type Input = RevokeSourceInput;
    type Output = SourceEvent;
    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<SourceEvent>> {
        admit(context, &input)?;
        let key = format!(
            "{REPLAYS}{}/{}",
            input.connection,
            blake3::Hash::from_bytes(input.replay).to_hex()
        );
        if let Some(saved) = context.document::<Replay>(&key)? {
            if saved.format != 1
                || saved.tenant != tenant_id(context)?
                || saved.event.connection != saved.input.connection
                || saved.event.target != saved.input.target
                || saved.event.replay != saved.input.replay
                || saved.event.issued_at != saved.input.issued_at
                || saved.event.expires_at != saved.input.expires_at
                || saved.event.revision == 0
                || saved.event.revision > MAX_VERSION
            {
                return Err(Error::Invalid("Tenant source replay is malformed"));
            }
            if !saved.input.same_token(&input) {
                return Err(Error::RequestConflict);
            }
            // Runtime was freshly checked before replay. A new approval may
            // change that fence, but cannot turn the same completed token into
            // a second revocation of a later authorization.
            return Ok(MutationResult::Success(saved.event));
        }
        match &input.target {
            LogoutTarget::Subject { identity } => {
                let revision = revision(context, input.connection, identity)?;
                if revision == MAX_VERSION {
                    return Err(Error::Invalid("Tenant source revision limit reached"));
                }
                context.put_document(
                    &subject_key(context, input.connection, identity)?,
                    &Subject {
                        format: 1,
                        tenant: tenant_id(context)?,
                        connection: input.connection,
                        identity: identity.clone(),
                        revision: revision + 1,
                    },
                )?;
            }
            LogoutTarget::Sid { .. } => {
                let key = sid_key(context, input.connection, &input.target)?;
                if let Some(saved) = context.document::<Retired>(&key)? {
                    if saved.format != 1
                        || saved.tenant != tenant_id(context)?
                        || saved.connection != input.connection
                        || saved.target != input.target
                    {
                        return Err(Error::Invalid("Tenant session retirement is malformed"));
                    }
                } else {
                    // Even an unseen session is retired permanently: an in-flight
                    // exchange must not adopt a newer fence after learning its sid.
                    context.put_document(
                        &key,
                        &Retired {
                            format: 1,
                            tenant: tenant_id(context)?,
                            connection: input.connection,
                            target: input.target.clone(),
                        },
                    )?;
                }
            }
        }
        let event = SourceEvent {
            revision: next_revision(context)?,
            connection: input.connection,
            target: input.target.clone(),
            replay: input.replay,
            issued_at: input.issued_at,
            expires_at: input.expires_at,
            created_at_ms: u64::try_from(context.now_ms())
                .map_err(|_| Error::Invalid("Tenant clock is negative"))?,
        };
        context.put_document(&format!("{AUDIT}{:016x}", event.revision), &event)?;
        context.put_document(
            &key,
            &Replay {
                format: 1,
                tenant: tenant_id(context)?,
                input,
                event: event.clone(),
            },
        )?;
        Ok(MutationResult::Success(event))
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuditQuery {
    pub actor: Uuid,
    pub after: Option<u64>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuditPage {
    pub items: Vec<SourceEvent>,
    pub next: Option<u64>,
}
pub(crate) struct ListSourceAudit;
impl Read for ListSourceAudit {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 17;
    type Input = AuditQuery;
    type Output = AuditPage;
    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<AuditPage> {
        if input.after.is_some_and(|revision| revision > MAX_VERSION) {
            return Err(Error::Invalid("Tenant source audit cursor is invalid"));
        }
        let after = input
            .after
            .map(|revision| format!("{AUDIT}{revision:016x}"));
        let mut items = context
            .documents_after::<SourceEvent>(AUDIT, after.as_deref(), 51)?
            .into_iter()
            .map(|(key, event)| {
                if key != format!("{AUDIT}{:016x}", event.revision)
                    || event.connection.is_nil()
                    || event.revision == 0
                    || event.revision > MAX_VERSION
                {
                    return Err(Error::Invalid("Tenant source event is malformed"));
                }
                Ok(event)
            })
            .collect::<Result<Vec<_>>>()?;
        let more = items.len() > 50;
        items.truncate(50);
        let next = if more {
            items.last().map(|event| event.revision)
        } else {
            None
        };
        Ok(AuditPage { items, next })
    }
}
