use super::*;
use crate::cells::directory::IdentityKey;

const POLICY: &str = "tenant/v1/sso";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Link {
    pub identity: IdentityKey,
    pub client_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", tag = "kind", deny_unknown_fields)]
pub(crate) enum Operation {
    Require { enabled: bool },
    Provision { account: Uuid, link: Option<Link> },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChangeInput {
    pub actor: Uuid,
    pub expected_revision: u64,
    pub operation: Operation,
    pub reason: String,
}

#[derive(Serialize, Deserialize)]
struct Policy {
    enabled: bool,
    revision: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub link: Link,
    pub actor: Uuid,
    revision: u64,
    incarnation: u64,
    policy: u64,
}

#[derive(Serialize, Deserialize)]
struct Proof {
    sign_in: Uuid,
    expires_at: u64,
    revision: u64,
    policy: u64,
    incarnation: u64,
}

fn link_key(actor: Uuid) -> String {
    format!("tenant/v1/link/{actor}")
}

fn proof_key(actor: Uuid, sign_in: Uuid) -> String {
    format!("tenant/v1/proof/{actor}/{sign_in}")
}

fn reverse(identity: &IdentityKey) -> Result<String> {
    let digest = blake3::hash(&serde_json::to_vec(identity)?);
    Ok(format!("tenant/v1/linked/{}", digest.to_hex()))
}

pub(crate) struct Update;

impl Mutation for Update {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 30;
    type Input = ChangeInput;
    type Output = Change<u64>;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let current = record(context)?.ok_or(Error::NotInitialized)?;
        if input.expected_revision != current.revision {
            return Ok(MutationResult::Rejected(Change::Conflict));
        }
        let revision = current.revision + 1;
        if input.reason.trim() != input.reason
            || input.reason.is_empty()
            || input.reason.chars().count() > 512
            || input.reason.chars().any(char::is_control)
        {
            return Err(Error::Invalid("Invalid SSO change reason"));
        }
        match &input.operation {
            Operation::Require { enabled } => context.put_document(
                POLICY,
                &Policy {
                    enabled: *enabled,
                    revision,
                },
            )?,
            Operation::Provision {
                account: actor,
                link,
            } => {
                let member = account(context, *actor)?.ok_or(Error::AccessDenied)?;
                let key = link_key(*actor);
                if let Some(new) = link {
                    if !member.active {
                        return Err(Error::AccessDenied);
                    }
                    new.identity.validate()?;
                    if new.client_id.is_empty()
                        || new.client_id.len() > 512
                        || new.client_id.chars().any(char::is_control)
                    {
                        return Err(Error::Invalid("Invalid OIDC client"));
                    }
                    if context
                        .document::<Uuid>(&reverse(&new.identity)?)?
                        .is_some_and(|other| other != *actor)
                    {
                        return Ok(MutationResult::Rejected(Change::Conflict));
                    }
                }
                if let Some(old) = context.document::<Candidate>(&key)? {
                    context.delete_document(&reverse(&old.link.identity)?)?;
                    context.delete_document(&key)?;
                }
                if let Some(new) = link {
                    context.put_document(&reverse(&new.identity)?, actor)?;
                    context.put_document(
                        &key,
                        &Candidate {
                            actor: *actor,
                            link: new.clone(),
                            revision,
                            incarnation: member.incarnation,
                            policy: 0,
                        },
                    )?;
                }
            }
        }
        advance(
            context,
            input.actor,
            Action::SsoChanged {
                operation: input.operation,
                reason: input.reason,
            },
        )?;
        Ok(MutationResult::Success(Change::Applied(revision)))
    }
}

fn candidate(context: &Transaction<'_>, actor: Uuid) -> Result<Option<Candidate>> {
    let Some(member) = account(context, actor)? else {
        return Ok(None);
    };
    if !member.active || !availability::required(context)?.enabled {
        return Ok(None);
    }
    let Some(mut selected) = context.document::<Candidate>(&link_key(actor))? else {
        return Ok(None);
    };
    if selected.incarnation != member.incarnation
        || selected.actor != actor
        || context.document::<Uuid>(&reverse(&selected.link.identity)?)? != Some(actor)
    {
        return Ok(None);
    }
    selected.policy = context
        .document::<Policy>(POLICY)?
        .map_or(0, |p| p.revision);
    Ok(Some(selected))
}

pub(crate) struct Select;

impl Read for Select {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 30;
    type Input = Caller;
    type Output = Option<Candidate>;

    fn execute(context: &mut Transaction<'_>, input: Caller) -> Result<Self::Output> {
        candidate(context, input.actor)
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Verified {
    pub actor: Uuid,
    pub sign_in: Uuid,
    pub candidate: Candidate,
    pub expires_at: u64,
}

pub(crate) struct Authorize;

impl Mutation for Authorize {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 31;
    type Input = Verified;
    type Output = ();

    fn execute(context: &mut Transaction<'_>, input: Verified) -> Result<MutationResult<()>> {
        let selected = input.candidate;
        let now = u64::try_from(context.now_ms()).map_err(Error::sdk)? / 1000;
        if input.expires_at <= now
            || input.expires_at > now + 900
            || input.sign_in.is_nil()
            || candidate(context, input.actor)?.as_ref() != Some(&selected)
        {
            return Err(Error::AccessDenied);
        }
        let key = proof_key(input.actor, input.sign_in);
        context.put_document(
            &key,
            &Proof {
                sign_in: input.sign_in,
                expires_at: input.expires_at,
                revision: selected.revision,
                policy: selected.policy,
                incarnation: selected.incarnation,
            },
        )?;
        advance(
            context,
            input.actor,
            Action::SsoAuthorized {
                expires_at: input.expires_at,
            },
        )?;
        Ok(MutationResult::Success(()))
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Session {
    pub actor: Uuid,
    pub sign_in: Option<Uuid>,
}

pub(crate) struct Admit;

impl Read for Admit {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 31;
    type Input = Session;
    type Output = bool;

    fn execute(context: &mut Transaction<'_>, input: Session) -> Result<bool> {
        if !context
            .document::<Policy>(POLICY)?
            .is_some_and(|p| p.enabled)
        {
            return GetEligibility::execute(context, Caller { actor: input.actor });
        }
        let Some(sign_in) = input.sign_in else {
            return Ok(false);
        };
        let Some(current) = candidate(context, input.actor)? else {
            return Ok(false);
        };
        let now = u64::try_from(context.now_ms()).map_err(Error::sdk)? / 1000;
        Ok(context
            .document::<Proof>(&proof_key(input.actor, sign_in))?
            .is_some_and(|proof| {
                proof.sign_in == sign_in
                    && proof.expires_at > now
                    && proof.revision == current.revision
                    && proof.policy == current.policy
                    && proof.incarnation == current.incarnation
            }))
    }
}
