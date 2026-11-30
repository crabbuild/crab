use super::*;
use crate::{
    auth::ActorAuthority,
    cells::{
        directory::IdentityKey,
        repository::{RepositoryActor, RepositoryAuthor, SqlValue},
    },
};
use serde_json::Value;

mod conversion;
use conversion::{actor_key, convert, inspect, mapping_key, old_hash};

const KEY: &str = "collaboration/v3/watches/preparation";
const FRAME: usize = 8;
const ORIGINAL: &str = "collaboration/v2/watches/";
const CURRENT: &str = "collaboration/v3/watches/";

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Preferences,
    Active,
    Discussions,
    Chronology,
    Releases,
    FollowOutbox,
    MentionOutbox,
    Namespace,
}
const KINDS: [Kind; 8] = [
    Kind::Preferences,
    Kind::Active,
    Kind::Discussions,
    Kind::Chronology,
    Kind::Releases,
    Kind::FollowOutbox,
    Kind::MentionOutbox,
    Kind::Namespace,
];
impl Kind {
    fn prefix(self) -> &'static str {
        match self {
            Self::Preferences => "collaboration/v2/watches/preferences/",
            Self::Active => "collaboration/v2/watches/active/",
            Self::Discussions => "collaboration/v2/watches/discussions/",
            Self::Chronology => "collaboration/v2/watches/order/",
            Self::Releases => "collaboration/v2/watches/releases/",
            Self::FollowOutbox => "collaboration/v2/watches/follow-outbox/",
            Self::MentionOutbox => "collaboration/v1/mentions/outbox/",
            Self::Namespace => ORIGINAL,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Query {
    pub kind: Kind,
    pub after: Option<String>,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Summary {
    pub records: u64,
    pub digest: String,
}
impl Summary {
    fn new(source: &str, kind: Kind) -> Result<Self> {
        Ok(Self {
            records: 0,
            digest: blake3::hash(&serde_json::to_vec(&(
                "crab retained watch partition v1",
                source,
                kind,
            ))?)
            .to_hex()
            .to_string(),
        })
    }
    fn absorb(&mut self, key: &str, original: &Value, target: &str, value: &Value) -> Result<()> {
        self.digest = blake3::hash(&serde_json::to_vec(&(
            &self.digest,
            key,
            original,
            target,
            value,
        ))?)
        .to_hex()
        .to_string();
        self.records = self
            .records
            .checked_add(1)
            .filter(|v| *v <= crate::cells::repository::MAX_NUMBER)
            .ok_or(Error::Invalid("Watch preparation count limit reached"))?;
        Ok(())
    }
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Progress {
    pub kind: Kind,
    pub captured: Summary,
    pub verified: Summary,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct State {
    pub source: Option<String>,
    pub revision: u64,
    pub fresh: bool,
    pub complete: bool,
    pub verifying: bool,
    pub query: Option<Query>,
    pub phases: Vec<Progress>,
}
fn fresh() -> State {
    State {
        source: None,
        revision: 0,
        fresh: true,
        complete: true,
        verifying: false,
        query: None,
        phases: Vec::new(),
    }
}
fn empty() -> State {
    State {
        fresh: false,
        complete: false,
        ..fresh()
    }
}
fn state(context: &Transaction<'_>) -> Result<State> {
    let state = context.document::<State>(KEY)?.unwrap_or_else(empty);
    if state.fresh {
        if state != fresh() {
            return Err(Error::SchemaUnavailable);
        }
    } else if let Some(source) = &state.source {
        if !hash_valid(source)
            || state.phases.len() != KINDS.len()
            || state.phases.iter().zip(KINDS).any(|(progress, kind)| {
                progress.kind != kind
                    || !hash_valid(&progress.captured.digest)
                    || !hash_valid(&progress.verified.digest)
                    || progress.captured.records > crate::cells::repository::MAX_NUMBER
                    || progress.verified.records > crate::cells::repository::MAX_NUMBER
            })
            || state.revision == 0
            || state.revision > crate::cells::repository::MAX_NUMBER
            || state.complete != state.query.is_none()
            || state.query.as_ref().is_some_and(|q| {
                q.after
                    .as_ref()
                    .is_some_and(|after| !after.starts_with(q.kind.prefix()))
            })
        {
            return Err(Error::SchemaUnavailable);
        }
    } else if state != empty() {
        return Err(Error::SchemaUnavailable);
    }
    Ok(state)
}

pub(in crate::cells::repository) fn initialize(context: &Transaction<'_>) -> Result<()> {
    context.put_document(KEY, &fresh())
}
pub(in crate::cells::repository) fn ensure_ready(context: &Transaction<'_>) -> Result<()> {
    if !state(context)?.complete {
        return Err(Error::SchemaUnavailable);
    }
    Ok(())
}
pub(crate) struct GetState;
impl Read for GetState {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 580;
    type Input = ();
    type Output = State;
    fn execute(context: &mut Transaction<'_>, _: ()) -> Result<State> {
        state(context)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct AccountMapping {
    pub identity: IdentityKey,
    pub account: Uuid,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Mapping {
    pub key: String,
    pub accounts: Vec<AccountMapping>,
    pub actor: Option<RepositoryActor>,
}
#[derive(Deserialize, Serialize)]
pub(crate) struct Entry {
    pub key: String,
    pub digest: String,
    pub identities: Vec<IdentityKey>,
    pub opaque: Vec<String>,
    pub attribution: Option<RepositoryAuthor>,
}
#[derive(Deserialize, Serialize)]
pub(crate) struct Page {
    pub repository: Uuid,
    pub query: Query,
    pub digest: String,
    pub entries: Vec<Entry>,
    pub next: Option<String>,
}
pub(crate) struct Inspect;
impl Read for Inspect {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 581;
    type Input = Query;
    type Output = Page;
    fn execute(context: &mut Transaction<'_>, query: Query) -> Result<Page> {
        Ok(page(context, query)?.0)
    }
}
fn page(context: &Transaction<'_>, query: Query) -> Result<(Page, Vec<(String, Value)>)> {
    if query
        .after
        .as_ref()
        .is_some_and(|after| !after.starts_with(query.kind.prefix()))
    {
        return Err(Error::Invalid("Watch preparation cursor is invalid"));
    }
    let mut rows =
        context.documents_after::<Value>(query.kind.prefix(), query.after.as_deref(), FRAME + 1)?;
    let next = if rows.len() > FRAME {
        rows.pop();
        rows.last().map(|(key, _)| key.clone())
    } else {
        None
    };
    let repository = repository(context)?;
    let digest = blake3::hash(&serde_json::to_vec(&(
        "crab retained watch frame v1",
        repository,
        &query,
        &rows,
    ))?)
    .to_hex()
    .to_string();
    let entries = rows
        .iter()
        .map(|(key, value)| inspect(query.kind, key, value))
        .collect::<Result<_>>()?;
    Ok((
        Page {
            repository,
            query,
            digest,
            entries,
            next,
        },
        rows,
    ))
}
fn repository(context: &Transaction<'_>) -> Result<Uuid> {
    let rows = context.query(
        "SELECT repository_uuid FROM repository_identity WHERE singleton=1",
        &[],
    )?;
    match rows.rows.as_slice() {
        [row] => match row.as_slice() {
            [SqlValue::Blob(id)] => Uuid::from_slice(id).map_err(Error::sdk),
            _ => Err(Error::SchemaUnavailable),
        },
        _ => Err(Error::SchemaUnavailable),
    }
}
fn hash_valid(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Input {
    pub source: String,
    pub actor: Uuid,
    pub reason: String,
    pub writers_drained: bool,
    pub expected_revision: u64,
    pub expected: String,
    pub query: Query,
    pub mappings: Vec<Mapping>,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Applied(State),
    Conflict,
}
#[derive(Deserialize, Serialize)]
struct Receipt {
    digest: String,
    state: State,
}
pub(crate) struct Prepare;
impl Mutation for Prepare {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 580;
    type Input = Input;
    type Output = Outcome;
    fn execute(context: &mut Transaction<'_>, input: Input) -> Result<MutationResult<Outcome>> {
        if !hash_valid(&input.source)
            || input.actor.is_nil()
            || !input.writers_drained
            || !crate::catalog::identity::valid_reason(&input.reason)
        {
            return Err(Error::Invalid(
                "Watch preparation requires a reviewed source, operator, reason and drained original writers",
            ));
        }
        let digest = blake3::hash(&serde_json::to_vec(&input)?)
            .to_hex()
            .to_string();
        let receipt_key = format!(
            "{CURRENT}preparation-receipts/{:016x}",
            input.expected_revision
        );
        if let Some(receipt) = context.document::<Receipt>(&receipt_key)? {
            return Ok(if receipt.digest == digest {
                MutationResult::Success(Outcome::Applied(receipt.state))
            } else {
                MutationResult::Rejected(Outcome::Conflict)
            });
        }
        let mut current = state(context)?;
        if current.fresh
            || current.complete
            || current.revision != input.expected_revision
            || current
                .source
                .as_ref()
                .is_some_and(|source| *source != input.source)
        {
            return Ok(MutationResult::Rejected(Outcome::Conflict));
        }
        if current.source.is_none() {
            if input.query
                != (Query {
                    kind: KINDS[0],
                    after: None,
                })
            {
                return Ok(MutationResult::Rejected(Outcome::Conflict));
            }
            current.source = Some(input.source.clone());
            current.query = Some(input.query.clone());
            current.phases = KINDS
                .into_iter()
                .map(|kind| {
                    Ok(Progress {
                        kind,
                        captured: Summary::new(&input.source, kind)?,
                        verified: Summary::new(&input.source, kind)?,
                    })
                })
                .collect::<Result<_>>()?;
        }
        if current.query.as_ref() != Some(&input.query) {
            return Ok(MutationResult::Rejected(Outcome::Conflict));
        }
        let (page, rows) = page(context, input.query.clone())?;
        if page.digest != input.expected
            || input.mappings.len() > FRAME
            || input
                .mappings
                .iter()
                .map(|mapping| &mapping.key)
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                != input.mappings.len()
            || input
                .mappings
                .iter()
                .any(|mapping| !rows.iter().any(|(key, _)| *key == mapping.key))
        {
            return Ok(MutationResult::Rejected(Outcome::Conflict));
        }
        for mapping in input.mappings {
            if mapping.accounts.len() > 32 {
                return Err(Error::Invalid("Watch mapping account count is invalid"));
            }
            for account in mapping.accounts {
                let hash = old_hash(&account.identity)?;
                account_key(account.account)?;
                exact(
                    context,
                    &mapping_key(&hash),
                    &serde_json::to_value(account)?,
                    current.verifying,
                )?;
            }
            if let Some(actor) = mapping.actor {
                exact(
                    context,
                    &actor_key(&mapping.key),
                    &serde_json::to_value(actor)?,
                    current.verifying,
                )?;
            }
        }
        let phase = current
            .phases
            .iter_mut()
            .find(|phase| phase.kind == input.query.kind)
            .ok_or(Error::SchemaUnavailable)?;
        for (key, value) in rows {
            let (target, converted) = convert(context, input.query.kind, &key, &value)?;
            exact(context, &target, &converted, current.verifying)?;
            let summary = if current.verifying {
                &mut phase.verified
            } else {
                &mut phase.captured
            };
            summary.absorb(&key, &value, &target, &converted)?;
        }
        if let Some(after) = page.next {
            current.query = Some(Query {
                kind: input.query.kind,
                after: Some(after),
            });
        } else {
            if current.verifying && phase.captured != phase.verified {
                return Ok(MutationResult::Rejected(Outcome::Conflict));
            }
            let index = KINDS
                .iter()
                .position(|kind| *kind == input.query.kind)
                .ok_or(Error::SchemaUnavailable)?;
            if index + 1 < KINDS.len() {
                current.query = Some(Query {
                    kind: KINDS[index + 1],
                    after: None,
                });
            } else if current.verifying {
                current.query = None;
                current.complete = true;
            } else {
                current.verifying = true;
                current.query = Some(Query {
                    kind: KINDS[0],
                    after: None,
                });
            }
        }
        current.revision = current
            .revision
            .checked_add(1)
            .filter(|revision| *revision <= crate::cells::repository::MAX_NUMBER)
            .ok_or(Error::SchemaUnavailable)?;
        context.put_document(KEY, &current)?;
        context.put_document(
            &receipt_key,
            &Receipt {
                digest,
                state: current.clone(),
            },
        )?;
        Ok(MutationResult::Success(Outcome::Applied(current)))
    }
}
fn exact(context: &Transaction<'_>, key: &str, value: &Value, verify: bool) -> Result<()> {
    match context.document::<Value>(key)? {
        Some(existing) if existing == *value => Ok(()),
        None if !verify => context.put_document(key, value),
        _ => Err(Error::Invalid(
            "Watch preparation destination conflicts with its reviewed source",
        )),
    }
}

#[cfg(test)]
pub(crate) mod tests;
