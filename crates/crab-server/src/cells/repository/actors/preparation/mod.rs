use super::{ActorAddress, repository};
use crate::{
    auth::ActorAuthority,
    cells::{
        Error, Result,
        application::{Mutation, MutationResult, Read, SqlValue, Transaction},
    },
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

mod coverage;
mod mapping;
mod source;
mod types;
pub(crate) use types::*;

const STATE: &str = "repository/actors/v1/preparation";
const AUDIT: &str = "repository/actors/v1/audit/";
const FRAMES: &str = "repository/actors/v1/frames/";
const RESERVATIONS: &str = "repository/actors/v1/reservations/";
const MAX: u64 = 9_007_199_254_740_991;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct State {
    source: Option<String>,
    version: u64,
    copied: u64,
    next: Option<Query>,
    verify: Option<Query>,
    ready: bool,
}

fn state(context: &Transaction<'_>) -> Result<Option<State>> {
    let state = context.document::<State>(STATE)?;
    if state.as_ref().is_some_and(|v| {
        v.version > MAX || v.copied > MAX || v.ready && (v.next.is_some() || v.verify.is_some())
    }) {
        return Err(Error::Invalid("Actor preparation state is invalid"));
    }
    Ok(state)
}
fn status(context: &Transaction<'_>) -> Result<PreparationStatus> {
    Ok(match state(context)? {
        None => PreparationStatus::Outdated,
        Some(value) if value.ready => PreparationStatus::Ready {
            source: value.source,
            copied: value.copied,
        },
        Some(value) => PreparationStatus::Preparing {
            source: value
                .source
                .ok_or(Error::Invalid("Actor preparation source is missing"))?,
            version: value.version,
            copied: value.copied,
            after: value.next.or(value.verify),
        },
    })
}
pub(super) fn initialize(context: &Transaction<'_>) -> Result<()> {
    context.put_document(
        STATE,
        &State {
            source: None,
            version: 0,
            copied: 0,
            next: None,
            verify: None,
            ready: true,
        },
    )
}
pub(super) fn ensure_ready(context: &Transaction<'_>) -> Result<()> {
    if !matches!(status(context)?, PreparationStatus::Ready { .. }) {
        return Err(Error::SchemaUnavailable);
    }
    Ok(())
}
fn first() -> Query {
    Query {
        kind: source::KINDS[0],
        after: None,
    }
}
fn valid_attribution(source: &str, actor: Uuid, reason: &str) -> Result<()> {
    if actor.is_nil()
        || source.len() != 64
        || !source.bytes().all(|v| v.is_ascii_hexdigit())
        || reason.trim() != reason
        || reason.is_empty()
        || reason.len() > 1024
        || reason.chars().any(char::is_control)
    {
        return Err(Error::Invalid("Actor preparation attribution is invalid"));
    }
    Ok(())
}
fn increment(value: u64) -> Result<u64> {
    value
        .checked_add(1)
        .filter(|v| *v <= MAX)
        .ok_or(Error::Invalid("Actor preparation revision is exhausted"))
}

pub(crate) struct GetStatus;
impl Read for GetStatus {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 660;
    type Input = ();
    type Output = PreparationStatus;
    fn execute(context: &mut Transaction<'_>, _: ()) -> Result<Self::Output> {
        status(context)
    }
}
pub(crate) struct Inspect;
impl Read for Inspect {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 661;
    type Input = Query;
    type Output = Frame;
    fn execute(context: &mut Transaction<'_>, query: Query) -> Result<Frame> {
        source::frame(context, query)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Event {
    pub version: u64,
    pub actor: Uuid,
    pub reason: String,
    pub source: String,
    pub mappings: Vec<Mapping>,
    pub query: Option<Query>,
    pub certification: bool,
    pub created_at_ms: u64,
}
fn audit(
    context: &Transaction<'_>,
    state: &State,
    actor: Uuid,
    reason: String,
    mappings: Vec<Mapping>,
    query: Option<Query>,
    certification: bool,
) -> Result<()> {
    let event = Event {
        version: state.version,
        actor,
        reason,
        source: state
            .source
            .clone()
            .ok_or(Error::Invalid("Actor preparation source is missing"))?,
        mappings,
        query,
        certification,
        created_at_ms: super::super::timestamp(context.now_ms())?,
    };
    context.put_document(&format!("{AUDIT}{:016x}", state.version), &event)
}
fn frame_key(query: &Query) -> Result<String> {
    Ok(format!(
        "{FRAMES}{}",
        blake3::hash(&serde_json::to_vec(query)?)
    ))
}
fn reservation_key(address: &SourceAddress) -> Result<String> {
    Ok(format!(
        "{RESERVATIONS}{}",
        blake3::hash(&serde_json::to_vec(address)?)
    ))
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Reservation {
    address: SourceAddress,
    digest: String,
}
fn reserved(context: &Transaction<'_>, entry: &Entry) -> Result<bool> {
    let Evidence::OpaqueReceipt { digest } = &entry.evidence else {
        return Ok(false);
    };
    let value = context.document::<Reservation>(&reservation_key(&entry.address)?)?;
    Ok(value.is_some_and(|value| value.address == entry.address && value.digest == *digest))
}

pub(crate) struct Prepare;
impl Mutation for Prepare {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 660;
    type Input = Input;
    type Output = Prepared;
    fn execute(context: &mut Transaction<'_>, input: Input) -> Result<MutationResult<Prepared>> {
        valid_attribution(&input.source, input.actor, &input.reason)?;
        if input.mappings.len() > 8 {
            return Err(Error::Invalid(
                "Actor preparation accepts at most eight mappings",
            ));
        }
        let mut state = match state(context)? {
            Some(value) if value.ready => return Ok(MutationResult::Rejected(Prepared::Conflict)),
            Some(value) => value,
            None => {
                if input.query != first() {
                    return Ok(MutationResult::Rejected(Prepared::Conflict));
                }
                let exists=context.query("SELECT 1 FROM sqlite_master WHERE type='table' AND name='repository_actor_authorities'",&[])?;
                if exists.rows.is_empty() {
                    context.install_schema(include_str!("../schema.sql"))?;
                    crate::cells::repository::pulls::storage::initialize_decisions(context)?;
                }
                State {
                    source: Some(input.source.clone()),
                    version: 0,
                    copied: 0,
                    next: Some(first()),
                    verify: None,
                    ready: false,
                }
            }
        };
        if state.source.as_deref() != Some(&input.source) {
            return Ok(MutationResult::Rejected(Prepared::SourceConflict));
        }
        if state.next.as_ref() != Some(&input.query) {
            return Ok(MutationResult::Rejected(Prepared::Conflict));
        }
        let frame = source::frame(context, input.query.clone())?;
        if frame.digest != input.expected_digest {
            return Ok(MutationResult::Rejected(Prepared::Conflict));
        }
        let mut required = std::collections::BTreeMap::new();
        for entry in &frame.entries {
            if entry.authority.is_none() && !reserved(context, entry)? {
                required.insert(serde_json::to_string(&entry.address)?, entry);
            }
        }
        if required.len() != input.mappings.len() {
            return Err(Error::Invalid(
                "Actor mappings must cover every unbound source in the frame",
            ));
        }
        let mut seen = std::collections::BTreeSet::new();
        for value in &input.mappings {
            let address = match value {
                Mapping::Bind { address, .. } | Mapping::Reserve { address } => address,
            };
            let key = serde_json::to_string(address)?;
            if !seen.insert(key.clone()) {
                return Err(Error::Invalid(
                    "Actor preparation contains duplicate mappings",
                ));
            }
            let entry = required
                .get(&key)
                .ok_or(Error::Invalid("Actor preparation mapping has no source"))?;
            match value {
                Mapping::Bind {
                    identity,
                    authority,
                    ..
                } => mapping::apply(context, entry, identity, *authority)?,
                Mapping::Reserve { .. } => {
                    let Evidence::OpaqueReceipt { digest } = &entry.evidence else {
                        return Err(Error::Invalid("Only opaque decisions can be reserved"));
                    };
                    context.put_document(
                        &reservation_key(address)?,
                        &Reservation {
                            address: address.clone(),
                            digest: digest.clone(),
                        },
                    )?;
                }
            }
            state.copied = increment(state.copied)?;
        }
        if matches!(
            input.query.kind,
            SourceKind::ReviewDecision | SourceKind::ReviewDismissal
        ) {
            for entry in source::frame(context, input.query.clone())?.entries {
                let (
                    SourceAddress::Actor {
                        address:
                            ActorAddress::Resource {
                                target:
                                    crate::cells::repository::collaboration::Target::PullReview {
                                        pull,
                                        number,
                                    },
                            },
                    },
                    Evidence::Recorded { attribution },
                    Some(authority),
                ) = (entry.address, entry.evidence, entry.authority)
                else {
                    continue;
                };
                crate::cells::repository::pulls::storage::prepare_decision(
                    context,
                    pull,
                    number,
                    &crate::cells::repository::RepositoryActor {
                        authority,
                        attribution,
                    },
                )?;
            }
        }
        if input.query.kind == SourceKind::RoutingState {
            for entry in source::frame(context, input.query.clone())?.entries {
                if let (
                    SourceAddress::Actor {
                        address:
                            ActorAddress::Rotation {
                                team,
                                reviewer_hash,
                            },
                    },
                    Some(authority),
                ) = (entry.address, entry.authority)
                {
                    crate::cells::repository::review_requests::routing::prepare_rotation(
                        context,
                        team,
                        &reviewer_hash,
                        authority,
                    )?;
                }
            }
        }
        coverage::record(
            context,
            &source::frame(context, input.query.clone())?.entries,
        )?;
        context.put_document(&frame_key(&input.query)?, &frame.digest)?;
        state.version = increment(state.version)?;
        state.next = source::following(&input.query, frame.next.clone());
        if state.next.is_none() {
            state.verify = Some(first());
        }
        context.put_document(STATE, &state)?;
        audit(
            context,
            &state,
            input.actor,
            input.reason,
            input.mappings,
            Some(input.query.clone()),
            false,
        )?;
        super::super::advance_revision(context)?;
        Ok(MutationResult::Success(Prepared::Applied(source::frame(
            context,
            input.query,
        )?)))
    }
}

pub(crate) struct Certify;
impl Mutation for Certify {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 661;
    type Input = Certification;
    type Output = Certified;
    fn execute(
        context: &mut Transaction<'_>,
        input: Certification,
    ) -> Result<MutationResult<Certified>> {
        valid_attribution(&input.source, input.actor, &input.reason)?;
        let Some(mut state) = state(context)? else {
            return Ok(MutationResult::Rejected(Certified::Incomplete));
        };
        if state.source.as_deref() != Some(&input.source) || state.version != input.expected_version
        {
            return Ok(MutationResult::Rejected(Certified::Conflict));
        }
        if state.ready {
            return Ok(MutationResult::Success(Certified::Ready));
        }
        if state.next.is_some() {
            return Ok(MutationResult::Rejected(Certified::Incomplete));
        }
        let query = state
            .verify
            .clone()
            .ok_or(Error::Invalid("Actor certification cursor is missing"))?;
        let frame = source::frame(context, query.clone())?;
        if context.document::<String>(&frame_key(&query)?)?.as_deref()
            != Some(frame.digest.as_str())
        {
            return Ok(MutationResult::Rejected(Certified::Conflict));
        }

        for entry in &frame.entries {
            if entry.authority.is_none() && !reserved(context, entry)? {
                return Ok(MutationResult::Rejected(Certified::Incomplete));
            }
            if let (
                SourceAddress::Actor {
                    address: ActorAddress::CheckRun { number },
                },
                Some(authority),
            ) = (&entry.address, entry.authority)
            {
                if !crate::cells::repository::checks::scans::owner_ready(
                    context, *number, authority,
                )? {
                    return Ok(MutationResult::Rejected(Certified::Incomplete));
                }
            }
        }
        if matches!(
            query.kind,
            SourceKind::ReviewDecision | SourceKind::ReviewDismissal
        ) {
            for entry in &frame.entries {
                let (
                    SourceAddress::Actor {
                        address:
                            ActorAddress::Resource {
                                target:
                                    crate::cells::repository::collaboration::Target::PullReview {
                                        pull,
                                        number,
                                    },
                            },
                    },
                    Some(authority),
                ) = (&entry.address, entry.authority)
                else {
                    continue;
                };
                if !crate::cells::repository::pulls::storage::decision_ready(
                    context, *pull, *number, authority,
                )? {
                    return Ok(MutationResult::Rejected(Certified::Incomplete));
                }
            }
        }
        if query.kind == SourceKind::RoutingState {
            for entry in &frame.entries {
                if let (
                    SourceAddress::Actor {
                        address:
                            ActorAddress::Rotation {
                                team,
                                reviewer_hash,
                            },
                    },
                    Some(authority),
                ) = (&entry.address, entry.authority)
                {
                    if !crate::cells::repository::review_requests::routing::rotation_ready(
                        context,
                        *team,
                        reviewer_hash,
                        authority,
                    )? {
                        return Ok(MutationResult::Rejected(Certified::Incomplete));
                    }
                }
            }
        }
        state.verify = source::following(&query, frame.next);
        state.ready = state.verify.is_none();
        state.version = increment(state.version)?;
        context.put_document(STATE, &state)?;
        audit(
            context,
            &state,
            input.actor,
            input.reason,
            Vec::new(),
            Some(query),
            true,
        )?;
        super::super::advance_revision(context)?;
        Ok(MutationResult::Success(if state.ready {
            Certified::Ready
        } else {
            Certified::Incomplete
        }))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct AuditPage {
    pub items: Vec<Event>,
    pub next: Option<u64>,
}
pub(crate) struct Audit;
impl Read for Audit {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 662;
    type Input = Option<u64>;
    type Output = AuditPage;
    fn execute(context: &mut Transaction<'_>, after: Self::Input) -> Result<AuditPage> {
        if after.is_some_and(|v| v > MAX) {
            return Err(Error::Invalid("Actor audit cursor is invalid"));
        }
        let start = after.map(|v| format!("{AUDIT}{v:016x}"));
        let mut items = context
            .documents_after::<Event>(AUDIT, start.as_deref(), 9)?
            .into_iter()
            .map(|(_, value)| value)
            .collect::<Vec<_>>();
        let more = items.len() > 8;
        items.truncate(8);
        let next = if more {
            items.last().map(|v| v.version)
        } else {
            None
        };
        Ok(AuditPage { items, next })
    }
}

#[cfg(test)]
mod tests;
