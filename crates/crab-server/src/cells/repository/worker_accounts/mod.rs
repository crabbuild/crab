use super::*;
use crate::cells::{Error, Result, directory::IdentityKey};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use uuid::Uuid;

const BATCH: usize = 8;
const PROGRESS: &str = "collaboration/v1/worker-account-preparation";
const AUDIT: &str = "collaboration/v1/worker-account-audit/";

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    ActiveMerge,
    StoppedMerge,
    PreparedCleanup,
    PendingCleanup,
}

impl Kind {
    fn prefix(self) -> &'static str {
        match self {
            Self::ActiveMerge => pull_auto_merge::ACTIVE,
            Self::StoppedMerge => pull_auto_merge::STOPPED,
            Self::PreparedCleanup => pull_branch::PREPARED,
            Self::PendingCleanup => pull_branch::PENDING,
        }
    }

    fn path(self) -> &'static str {
        match self {
            Self::ActiveMerge => "",
            Self::StoppedMerge => "/job",
            Self::PreparedCleanup | Self::PendingCleanup => "/plan",
        }
    }

    pub(crate) fn is_cleanup(self) -> bool {
        matches!(self, Self::PreparedCleanup | Self::PendingCleanup)
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Query {
    pub kind: Kind,
    pub after: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Authority {
    Unbound { identity: IdentityKey },
    Account { account: Uuid },
    Local,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Entry {
    pub pull: u64,
    pub authority: Authority,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Progress {
    pub source: String,
    pub version: u64,
    pub copied: u64,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Page {
    pub repository: Uuid,
    pub query: Query,
    pub digest: String,
    pub entries: Vec<Entry>,
    pub next: Option<u64>,
    pub progress: Option<Progress>,
}

pub(in crate::cells::repository) fn inspect(kind: Kind, key: &str, value: &Value) -> Result<Entry> {
    let owner = value
        .pointer(kind.path())
        .ok_or(Error::Invalid("Worker record owner is missing"))?;
    let pull = if kind.is_cleanup() {
        value.get("pull")
    } else {
        owner.get("pull")
    }
    .and_then(Value::as_u64)
    .ok_or(Error::Invalid("Worker record pull number is invalid"))?;
    validate_number(pull)?;
    if key != format!("{}{:016x}", kind.prefix(), pull) {
        return Err(Error::Invalid("Worker record does not match its key"));
    }
    let actor: RepositoryAuthor = serde_json::from_value(
        owner
            .get("actor")
            .cloned()
            .ok_or(Error::Invalid("Worker attribution is missing"))?,
    )?;
    validate_author(&actor)?;
    let authority = if kind.is_cleanup() {
        owner
            .get("authority")
            .map(|value| serde_json::from_value::<crate::auth::AccountAuthority>(value.clone()))
            .transpose()?
    } else {
        owner
            .get("account")
            .map(|value| {
                serde_json::from_value::<Uuid>(value.clone())
                    .map(|account| crate::auth::AccountAuthority::Account { account })
            })
            .transpose()?
    };
    let authority = match authority {
        Some(crate::auth::AccountAuthority::Account { account }) if account.is_nil() => {
            return Err(Error::Invalid("Worker account UUID is invalid"));
        }
        Some(crate::auth::AccountAuthority::Account { account }) => Authority::Account { account },
        Some(crate::auth::AccountAuthority::Local) => Authority::Local,
        None => Authority::Unbound {
            identity: IdentityKey {
                issuer: actor.issuer,
                subject: actor.subject,
            },
        },
    };
    if !matches!(authority, Authority::Unbound { .. }) {
        match kind {
            Kind::ActiveMerge => {
                let _: pull_auto_merge::Job = serde_json::from_value(value.clone())?;
            }
            Kind::StoppedMerge => {
                let _: pull_auto_merge::State = serde_json::from_value(value.clone())?;
            }
            Kind::PreparedCleanup | Kind::PendingCleanup => {
                let _: pull_branch::CleanupJob = serde_json::from_value(value.clone())?;
            }
        }
    }
    Ok(Entry { pull, authority })
}

fn load(context: &Transaction<'_>, query: Query) -> Result<(Page, Vec<(String, Value)>)> {
    if let Some(after) = query.after {
        validate_number(after)?;
    }
    let after = query
        .after
        .map(|pull| format!("{}{:016x}", query.kind.prefix(), pull));
    // Nine maximum-sized native documents fit under the shared two-MiB result
    // budget. A full-size legacy row must not make preparation unpageable.
    let mut rows =
        context.documents_after::<Value>(query.kind.prefix(), after.as_deref(), BATCH + 1)?;
    let identity = context.query(
        "SELECT repository_uuid FROM repository_identity WHERE singleton=1",
        &[],
    )?;
    let [row] = identity.rows.as_slice() else {
        return Err(Error::Invalid("Repository identity is missing"));
    };
    let [SqlValue::Blob(id)] = row.as_slice() else {
        return Err(Error::Invalid("Repository identity is invalid"));
    };
    let repository = Uuid::from_slice(id).map_err(Error::sdk)?;
    let digest = blake3::Hash::from_bytes(blake3::derive_key(
        "crab worker account frame v1",
        &serde_json::to_vec(&(repository, &query, &rows))?,
    ))
    .to_hex()
    .to_string();
    let more = rows.len() > BATCH;
    rows.truncate(BATCH);
    let entries = rows
        .iter()
        .map(|(key, value)| inspect(query.kind, key, value))
        .collect::<Result<Vec<_>>>()?;
    let next = if more {
        entries.last().map(|entry| entry.pull)
    } else {
        None
    };
    let progress = context.document(PROGRESS)?;
    Ok((
        Page {
            repository,
            query,
            digest,
            entries,
            next,
            progress,
        },
        rows,
    ))
}

pub(crate) struct Inspect;
impl Read for Inspect {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 650;
    type Input = Query;
    type Output = Page;
    fn execute(context: &mut Transaction<'_>, query: Query) -> Result<Page> {
        load(context, query).map(|(page, _)| page)
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Mapping {
    pub pull: u64,
    pub identity: IdentityKey,
    pub authority: crate::auth::AccountAuthority,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Input {
    pub query: Query,
    pub expected: String,
    pub source: String,
    pub actor: Uuid,
    pub reason: String,
    pub mappings: Vec<Mapping>,
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Outcome {
    Applied(Box<Page>),
    Conflict,
    SourceConflict,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Event {
    pub version: u64,
    pub actor: Uuid,
    pub source: String,
    pub kind: Kind,
    pub mappings: Vec<Mapping>,
    pub reason: String,
    pub created_at_ms: u64,
}

fn hash_valid(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(crate) struct Prepare;
impl Mutation for Prepare {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 650;
    type Input = Input;
    type Output = Outcome;
    fn execute(context: &mut Transaction<'_>, input: Input) -> Result<MutationResult<Outcome>> {
        if input.actor.is_nil()
            || !hash_valid(&input.source)
            || !hash_valid(&input.expected)
            || input.reason.trim().is_empty()
            || input.reason.len() > 1024
            || input.reason.chars().any(char::is_control)
            || input.mappings.len() > BATCH
        {
            return Err(Error::Invalid(
                "Worker preparation attribution or frame is invalid",
            ));
        }
        let (page, rows) = load(context, input.query.clone())?;
        if page
            .progress
            .as_ref()
            .is_some_and(|progress| progress.source != input.source)
        {
            return Ok(MutationResult::Rejected(Outcome::SourceConflict));
        }
        if page.digest != input.expected {
            return Ok(MutationResult::Rejected(Outcome::Conflict));
        }
        let mappings: BTreeMap<_, _> = input
            .mappings
            .iter()
            .map(|mapping| (mapping.pull, mapping))
            .collect();
        let count = page
            .entries
            .iter()
            .filter(|entry| matches!(entry.authority, Authority::Unbound { .. }))
            .count();
        if mappings.len() != input.mappings.len() || mappings.len() != count {
            return Err(Error::Invalid(
                "Worker mappings must match every unbound record in the frame",
            ));
        }
        let mut updates = Vec::with_capacity(count);
        for (entry, (key, raw)) in page.entries.iter().zip(rows) {
            let Authority::Unbound { identity } = &entry.authority else {
                continue;
            };
            let mapping = mappings
                .get(&entry.pull)
                .ok_or(Error::Invalid("Worker mapping is missing"))?;
            if &mapping.identity != identity {
                return Err(Error::Invalid(
                    "Worker mapping does not match its recorded identity",
                ));
            }
            match mapping.authority {
                crate::auth::AccountAuthority::Account { account } if account.is_nil() => {
                    return Err(Error::Invalid("Worker account UUID is invalid"));
                }
                crate::auth::AccountAuthority::Local if !input.query.kind.is_cleanup() => {
                    return Err(Error::Invalid(
                        "Auto-merge requires an authenticated account",
                    ));
                }
                _ => (),
            }
            let mut converted = raw;
            let owner = converted
                .pointer_mut(input.query.kind.path())
                .and_then(Value::as_object_mut)
                .ok_or(Error::Invalid("Worker record owner is invalid"))?;
            if input.query.kind.is_cleanup() {
                owner.insert("authority".into(), serde_json::to_value(mapping.authority)?);
            } else if let crate::auth::AccountAuthority::Account { account } = mapping.authority {
                owner.insert("account".into(), serde_json::to_value(account)?);
            }
            // Decode the complete current record before changing anything. The
            // preparation adds authority only; all publication bytes survive.
            inspect(input.query.kind, &key, &converted)?;
            updates.push((key, converted));
        }
        if updates.is_empty() {
            return Ok(MutationResult::Success(Outcome::Applied(Box::new(page))));
        }
        let mut progress = page.progress.unwrap_or(Progress {
            source: input.source.clone(),
            version: 0,
            copied: 0,
        });
        progress.version = progress
            .version
            .checked_add(1)
            .filter(|version| *version <= MAX_NUMBER)
            .ok_or(Error::Invalid("Worker preparation revision is exhausted"))?;
        progress.copied = progress
            .copied
            .checked_add(updates.len() as u64)
            .filter(|copied| *copied <= MAX_NUMBER)
            .ok_or(Error::Invalid("Worker preparation count is exhausted"))?;
        for (key, value) in updates {
            context.put_document(&key, &value)?;
        }
        context.put_document(PROGRESS, &progress)?;
        context.put_document(
            &format!("{AUDIT}{:016x}", progress.version),
            &Event {
                version: progress.version,
                actor: input.actor,
                source: input.source,
                kind: input.query.kind,
                mappings: input.mappings,
                reason: input.reason,
                created_at_ms: timestamp(context.now_ms())?,
            },
        )?;
        advance_revision(context)?;
        Ok(MutationResult::Success(Outcome::Applied(Box::new(
            load(context, input.query)?.0,
        ))))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct AuditPage {
    pub events: Vec<Event>,
    pub next: Option<u64>,
}

pub(crate) struct Audit;
impl Read for Audit {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 651;
    type Input = Option<u64>;
    type Output = AuditPage;
    fn execute(context: &mut Transaction<'_>, after: Option<u64>) -> Result<AuditPage> {
        if let Some(after) = after {
            validate_number(after)?;
        }
        let after = after.map(|version| format!("{AUDIT}{version:016x}"));
        let mut events = context
            .documents_after::<Event>(AUDIT, after.as_deref(), BATCH + 1)?
            .into_iter()
            .map(|(_, event)| event)
            .collect::<Vec<_>>();
        let more = events.len() > BATCH;
        events.truncate(BATCH);
        let next = if more {
            events.last().map(|event| event.version)
        } else {
            None
        };
        Ok(AuditPage { events, next })
    }
}

#[cfg(test)]
pub(crate) mod tests;
