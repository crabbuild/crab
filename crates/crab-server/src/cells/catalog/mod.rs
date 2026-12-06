use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::catalog::CatalogRecord;
use crate::config::{reserved_owner, valid_repository_component};

use super::application::{MAX_DOCUMENT_BYTES, Mutation, MutationResult, Read, Transaction};
use super::{Error, Result};

pub(crate) mod snapshot;

pub(in crate::cells) const CLASS: &str = "CatalogPartition";
pub(in crate::cells) const NAMESPACE: &str = "CATALOG_PARTITIONS";
const PARTITIONS: u16 = 4096;
const IDENTITY: &str = "catalog/v1/partition";
const REVISION: &str = "catalog/v1/revision";
const RECORDS: &str = "catalog/v1/repositories/";
const NAME_WORK: &str = "catalog/v1/name-work/";
const NAME_CURSOR: &str = "catalog/v1/name-work-cursor";
const NAME_RETRY_MS: i64 = 1_000;
const MAX_PAGE: usize = 8;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Partition {
    Routes(u16),
    Metadata(u16),
    Manifest,
    Snapshot(u16),
}

impl Partition {
    fn index(domain: &str, key: &[u8]) -> u16 {
        let mut hash = blake3::Hasher::new_derive_key(domain);
        hash.update(key);
        let bytes = hash.finalize();
        u16::from_be_bytes([bytes.as_bytes()[0], bytes.as_bytes()[1]]) % PARTITIONS
    }

    pub(crate) fn metadata(repository: Uuid) -> Self {
        Self::Metadata(Self::index(
            "crab catalog metadata partition v1",
            repository.as_bytes(),
        ))
    }

    fn valid(self) -> bool {
        match self {
            Self::Routes(index) | Self::Metadata(index) | Self::Snapshot(index) => {
                index < PARTITIONS
            }
            Self::Manifest => true,
        }
    }

    pub(super) fn parse(name: &str) -> Result<Self> {
        if name == "manifest" {
            return Ok(Self::Manifest);
        }
        let Some((kind, index)) = name.split_once('-') else {
            return Err(Error::Invalid("catalog partition address is invalid"));
        };
        let index = index
            .parse::<u16>()
            .map_err(|_| Error::Invalid("catalog partition address is invalid"))?;
        let partition = match kind {
            "routes" => Self::Routes(index),
            "metadata" => Self::Metadata(index),
            "snapshot" => Self::Snapshot(index),
            _ => return Err(Error::Invalid("catalog partition address is invalid")),
        };
        if !partition.valid() || partition.to_string() != name {
            return Err(Error::Invalid("catalog partition address is invalid"));
        }
        Ok(partition)
    }
}

impl fmt::Display for Partition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Routes(index) => write!(f, "routes-{index:04}"),
            Self::Metadata(index) => write!(f, "metadata-{index:04}"),
            Self::Manifest => f.write_str("manifest"),
            Self::Snapshot(index) => write!(f, "snapshot-{index:04}"),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub(crate) struct RouteName(String);

impl RouteName {
    pub(crate) fn new(owner: &str, name: &str) -> Result<Self> {
        let owner = owner.to_ascii_lowercase();
        if reserved_owner(&owner)
            || !valid_repository_component(&owner)
            || !valid_repository_component(name)
        {
            return Err(Error::Invalid("catalog repository name is invalid"));
        }
        Ok(Self(format!("{owner}/{}", name.to_ascii_lowercase())))
    }

    pub(in crate::cells) fn partition(&self) -> Result<Partition> {
        let Some((owner, name)) = self.0.split_once('/') else {
            return Err(Error::Invalid("catalog repository name is invalid"));
        };
        if Self::new(owner, name)? != *self {
            return Err(Error::Invalid("catalog repository name must be normalized"));
        }
        Ok(Partition::Routes(Partition::index(
            "crab catalog route partition v1",
            self.0.as_bytes(),
        )))
    }

    fn key(&self) -> String {
        format!("catalog/v1/routes/{}", self.0)
    }

    fn digest(&self) -> [u8; 32] {
        blake3::derive_key("crab catalog route binding v1", self.0.as_bytes())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RouteBinding {
    pub(crate) repository: Uuid,
    pub(crate) operation: Uuid,
    pub(crate) generation: u64,
    name_digest: [u8; 32],
}

#[derive(Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RouteSlot {
    pub(crate) generation: u64,
    pub(crate) active: Option<RouteBinding>,
    pub(crate) pending: Option<RouteBinding>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Metadata {
    pub(crate) revision: u64,
    pub(crate) route: RouteBinding,
    pub(crate) record: CatalogRecord,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Settlement {
    pub(super) name: RouteName,
    pub(super) binding: RouteBinding,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct NameIntent {
    pub(crate) operation: Uuid,
    pub(crate) record: CatalogRecord,
    pub(crate) expected_revision: u64,
    pub(crate) expected_generation: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum NameWork {
    Reserve(Box<NameIntent>),
    Settle(Settlement),
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NameDecision {
    Pending,
    Committed(u64),
    NameUnavailable,
}

#[derive(Debug, Deserialize, Serialize)]
struct Submission {
    digest: [u8; 32],
    decision: NameDecision,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Query {
    Route(RouteName),
    Resolve(RouteName),
    Repository(Uuid),
    BoundRepository(RouteBinding),
    NameDecision {
        repository: Uuid,
        operation: Uuid,
    },
    Repositories {
        partition: Partition,
        after: Option<Uuid>,
        limit: usize,
    },
}

impl Query {
    pub(crate) fn partition(&self) -> Result<Partition> {
        match self {
            Self::Route(name) | Self::Resolve(name) => name.partition(),
            Self::Repository(id) if !id.is_nil() => Ok(Partition::metadata(*id)),
            Self::BoundRepository(binding) if !binding.repository.is_nil() => {
                Ok(Partition::metadata(binding.repository))
            }
            Self::NameDecision {
                repository,
                operation,
            } if !repository.is_nil() && !operation.is_nil() => {
                Ok(Partition::metadata(*repository))
            }
            Self::Repositories { partition, .. }
                if matches!(partition, Partition::Metadata(_)) && partition.valid() =>
            {
                Ok(*partition)
            }
            _ => Err(Error::Invalid(
                "catalog query requires a repository or metadata partition",
            )),
        }
    }
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Observation {
    Route(RouteSlot),
    Resolved(Option<Box<Metadata>>),
    Repository(Option<Box<Metadata>>),
    NameDecision(Option<NameDecision>),
    Repositories(Vec<Metadata>),
}

pub(crate) struct Get;

impl Read for Get {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 1;
    type Input = Query;
    type Output = Observation;

    fn execute(context: &mut Transaction<'_>, input: Query) -> Result<Observation> {
        match input {
            Query::Route(name) => Ok(Observation::Route(route(context, &name)?)),
            Query::Resolve(_) => Err(Error::Invalid("catalog name resolution requires ingress")),
            Query::Repository(id) => {
                Ok(Observation::Repository(context.document(&record_key(id))?))
            }
            Query::BoundRepository(binding) => {
                let committed = context.document::<RouteBinding>(&binding_key(binding))?;
                let record = if committed == Some(binding) {
                    context.document(&record_key(binding.repository))?
                } else {
                    None
                };
                Ok(Observation::Repository(record))
            }
            Query::NameDecision {
                repository,
                operation,
            } => Ok(Observation::NameDecision(
                context
                    .document::<Submission>(&submission_key(repository, operation))?
                    .map(|entry| entry.decision),
            )),
            Query::Repositories { after, limit, .. } => {
                if !(1..=MAX_PAGE).contains(&limit) {
                    return Err(Error::Invalid("catalog page size is invalid"));
                }
                let records =
                    context.documents_after(RECORDS, after.map(record_key).as_deref(), limit)?;
                Ok(Observation::Repositories(
                    records.into_iter().map(|(_, record)| record).collect(),
                ))
            }
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Change {
    Reserve {
        name: RouteName,
        repository: Uuid,
        operation: Uuid,
        expected_generation: u64,
    },
    Settle {
        name: RouteName,
        binding: RouteBinding,
        commit: bool,
    },
    PublishName(Box<NameIntent>),
    Save {
        record: Box<CatalogRecord>,
        expected_revision: u64,
    },
}

impl Change {
    pub(crate) fn partition(&self) -> Result<Partition> {
        match self {
            Self::Reserve { name, .. } | Self::Settle { name, .. } => name.partition(),
            Self::PublishName(intent) if !intent.record.id.is_nil() => {
                Ok(Partition::metadata(intent.record.id))
            }
            Self::Save { record, .. } if !record.id.is_nil() => Ok(Partition::metadata(record.id)),
            Self::PublishName(_) | Self::Save { .. } => {
                Err(Error::Invalid("catalog repository UUID is invalid"))
            }
        }
    }
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Reserved(RouteBinding),
    Settled,
    Saved(u64),
    NameDecision(NameDecision),
    Conflict,
}

pub(crate) struct Apply;

impl Mutation for Apply {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 1;
    type Input = Change;
    type Output = Outcome;

    fn execute(context: &mut Transaction<'_>, input: Change) -> Result<MutationResult<Outcome>> {
        let outcome = match input {
            Change::Reserve {
                name,
                repository,
                operation,
                expected_generation,
            } => reserve(context, &name, repository, operation, expected_generation)?,
            Change::Settle {
                name,
                binding,
                commit,
            } => settle(context, &name, binding, commit)?,
            Change::PublishName(intent) => publish_name(context, intent)?,
            Change::Save {
                record,
                expected_revision,
            } => save(context, *record, expected_revision)?,
        };
        Ok(if outcome == Outcome::Conflict {
            MutationResult::Rejected(outcome)
        } else {
            MutationResult::Success(outcome)
        })
    }
}

fn record_key(id: Uuid) -> String {
    format!("{RECORDS}{id}")
}

fn route(context: &Transaction<'_>, name: &RouteName) -> Result<RouteSlot> {
    Ok(context.document(&name.key())?.unwrap_or_default())
}

fn reserve(
    context: &Transaction<'_>,
    name: &RouteName,
    repository: Uuid,
    operation: Uuid,
    expected_generation: u64,
) -> Result<Outcome> {
    if repository.is_nil() || operation.is_nil() {
        return Err(Error::Invalid(
            "catalog route reservation identity is invalid",
        ));
    }
    let mut slot = route(context, name)?;
    if let Some(binding) = slot.pending.or(slot.active)
        && binding.operation == operation
    {
        return Ok(
            if binding.repository == repository
                && expected_generation.checked_add(1) == Some(binding.generation)
            {
                Outcome::Reserved(binding)
            } else {
                Outcome::Conflict
            },
        );
    }
    if slot.generation != expected_generation
        || slot.pending.is_some()
        || slot
            .active
            .is_some_and(|binding| binding.repository != repository)
    {
        return Ok(Outcome::Conflict);
    }
    // Until metadata commits this reservation, readers can still resolve the
    // prior alias. Settling an old operation cannot overwrite a newer claim.
    let generation = advance(slot.generation)?;
    let binding = RouteBinding {
        repository,
        operation,
        generation,
        name_digest: name.digest(),
    };
    slot.generation = generation;
    slot.pending = Some(binding);
    context.put_document(&name.key(), &slot)?;
    bump_revision(context)?;
    Ok(Outcome::Reserved(binding))
}

fn settle(
    context: &Transaction<'_>,
    name: &RouteName,
    binding: RouteBinding,
    commit: bool,
) -> Result<Outcome> {
    let mut slot = route(context, name)?;
    if slot.pending != Some(binding) {
        return Ok(if commit && slot.active == Some(binding) {
            Outcome::Settled
        } else {
            Outcome::Conflict
        });
    }
    if commit {
        slot.active = Some(binding);
    }
    slot.pending = None;
    context.put_document(&name.key(), &slot)?;
    bump_revision(context)?;
    Ok(Outcome::Settled)
}

fn save(
    context: &Transaction<'_>,
    record: CatalogRecord,
    expected_revision: u64,
) -> Result<Outcome> {
    let key = record_key(record.id);
    let Some(current) = context.document::<Metadata>(&key)? else {
        return Ok(Outcome::Conflict);
    };
    if current.revision != expected_revision
        || context
            .document::<NameWork>(&work_key(record.id))?
            .is_some()
        || current.record.owner != record.owner
        || current.record.name != record.name
        || current.record.prefix != record.prefix
        || current.record.placement_generation != record.placement_generation
        || current.record.ownership_epoch != record.ownership_epoch
    {
        return Ok(Outcome::Conflict);
    }
    if current.record == record {
        return Ok(Outcome::Saved(expected_revision));
    }
    let revision = advance(expected_revision)?;
    context.put_document(
        &key,
        &Metadata {
            revision,
            route: current.route,
            record,
        },
    )?;
    bump_revision(context)?;
    Ok(Outcome::Saved(revision))
}

fn work_key(repository: Uuid) -> String {
    format!("{NAME_WORK}{repository}")
}

fn binding_key(binding: RouteBinding) -> String {
    format!(
        "catalog/v1/name-bindings/{}/{}",
        binding.repository, binding.operation
    )
}

fn submission_key(repository: Uuid, operation: Uuid) -> String {
    format!("catalog/v1/name-submissions/{repository}/{operation}")
}

fn publish_name(context: &Transaction<'_>, intent: Box<NameIntent>) -> Result<Outcome> {
    let repository = intent.record.id;
    if intent.operation.is_nil() {
        return Err(Error::Invalid("catalog name operation identity is invalid"));
    }
    let name = RouteName::new(&intent.record.owner, &intent.record.name)?;
    let revision = advance(intent.expected_revision)?;
    let generation = advance(intent.expected_generation)?;
    let proof = submission_key(repository, intent.operation);
    let digest = *blake3::hash(&serde_json::to_vec(&intent)?).as_bytes();
    if let Some(saved) = context.document::<Submission>(&proof)? {
        return Ok(if saved.digest == digest {
            Outcome::NameDecision(saved.decision)
        } else {
            Outcome::Conflict
        });
    }
    let key = work_key(repository);
    let current = context.document::<Metadata>(&record_key(repository))?;
    if current.as_ref().map_or(0, |entry| entry.revision) != intent.expected_revision
        || context.document::<NameWork>(&key)?.is_some()
    {
        return Ok(Outcome::Conflict);
    }
    if let Some(current) = current {
        let mut expected = current.record;
        expected.name.clone_from(&intent.record.name);
        if expected != intent.record {
            return Err(Error::Invalid(
                "catalog name intent must preserve repository placement and authority",
            ));
        }
    }
    // Check the final record's size before reserving the name. An oversized
    // publication must not leave a reservation that recovery can never finish.
    let proposed = Metadata {
        revision,
        route: RouteBinding {
            repository,
            operation: intent.operation,
            generation,
            name_digest: name.digest(),
        },
        record: intent.record.clone(),
    };
    if serde_json::to_vec(&proposed)?.len() > MAX_DOCUMENT_BYTES {
        return Err(Error::Invalid(
            "catalog repository record exceeds its byte limit",
        ));
    }
    if context
        .documents_after::<NameWork>(NAME_WORK, None, 1)?
        .is_empty()
    {
        context.set_alarm(Some(context.now_ms().saturating_add(NAME_RETRY_MS)))?;
    }
    context.put_document(
        &proof,
        &Submission {
            digest,
            decision: NameDecision::Pending,
        },
    )?;
    context.put_document(&key, &NameWork::Reserve(intent))?;
    bump_revision(context)?;
    Ok(Outcome::NameDecision(NameDecision::Pending))
}

pub(super) fn next_name_work(context: &Transaction<'_>) -> Result<Option<NameWork>> {
    let cursor = context.document::<String>(NAME_CURSOR)?;
    let mut page = context.documents_after::<NameWork>(NAME_WORK, cursor.as_deref(), 1)?;
    if page.is_empty() && cursor.is_some() {
        page = context.documents_after(NAME_WORK, None, 1)?;
    }
    let Some((key, settlement)) = page.pop() else {
        context.delete_document(NAME_CURSOR)?;
        context.set_alarm(None)?;
        return Ok(None);
    };
    // Re-arm before contacting another owner. Rotate the cursor so one stuck
    // route does not block independent repositories in this partition.
    context.put_document(NAME_CURSOR, &key)?;
    context.set_alarm(Some(context.now_ms().saturating_add(NAME_RETRY_MS)))?;
    Ok(Some(settlement))
}

pub(super) fn record_reservation(
    context: &Transaction<'_>,
    intent: Box<NameIntent>,
    name: RouteName,
    outcome: Outcome,
) -> Result<()> {
    let repository = intent.record.id;
    let proof = submission_key(repository, intent.operation);
    let mut saved = context
        .document::<Submission>(&proof)?
        .ok_or(Error::Invalid("catalog name submission is missing"))?;
    if saved.decision != NameDecision::Pending {
        return Ok(());
    }
    let key = work_key(repository);
    let current = context.document::<NameWork>(&key)?;
    let Some(NameWork::Reserve(current)) = current else {
        return Err(Error::Invalid("catalog name intent is missing"));
    };
    if current != intent {
        return Err(Error::Invalid(
            "catalog reservation is for a different name intent",
        ));
    }
    if context
        .document::<Metadata>(&record_key(repository))?
        .map_or(0, |entry| entry.revision)
        != intent.expected_revision
    {
        return Err(Error::Invalid(
            "catalog metadata changed while its name was reserved",
        ));
    }
    saved.decision = match outcome {
        Outcome::Reserved(binding)
            if binding.repository == repository
                && binding.operation == intent.operation
                && binding.name_digest == name.digest()
                && intent.expected_generation.checked_add(1) == Some(binding.generation) =>
        {
            let revision = advance(intent.expected_revision)?;
            // This transaction is the name commit point. Settlement can be
            // replayed from this same queue after either owner disappears.
            context.put_document(
                &record_key(repository),
                &Metadata {
                    revision,
                    route: binding,
                    record: intent.record,
                },
            )?;
            context.put_document(&binding_key(binding), &binding)?;
            context.put_document(&key, &NameWork::Settle(Settlement { name, binding }))?;
            NameDecision::Committed(revision)
        }
        Outcome::Conflict => {
            context.delete_document(&key)?;
            NameDecision::NameUnavailable
        }
        _ => {
            return Err(Error::Invalid(
                "catalog route returned an invalid reservation",
            ));
        }
    };
    context.put_document(&proof, &saved)?;
    bump_revision(context)
}

pub(super) fn acknowledge_settlement(
    context: &Transaction<'_>,
    settlement: &Settlement,
) -> Result<()> {
    let key = work_key(settlement.binding.repository);
    if matches!(context.document::<NameWork>(&key)?, Some(NameWork::Settle(saved)) if saved == *settlement)
    {
        context.delete_document(&key)?;
    }
    Ok(())
}

fn advance(version: u64) -> Result<u64> {
    version
        .checked_add(1)
        .filter(|value| *value <= crate::app::MAX_NUMBER)
        .ok_or(Error::Invalid("catalog revision is exhausted"))
}

pub(super) fn revision(context: &Transaction<'_>) -> Result<u64> {
    Ok(context.document(REVISION)?.unwrap_or(0))
}

fn bump_revision(context: &Transaction<'_>) -> Result<()> {
    context.put_document(REVISION, &advance(revision(context)?)?)
}

pub(super) fn initialize(
    context: &Transaction<'_>,
    partition: Partition,
    create: bool,
    mutation: bool,
) -> Result<()> {
    if !partition.valid() {
        return Err(Error::Invalid("catalog partition address is invalid"));
    }
    match context.document::<Partition>(IDENTITY)? {
        Some(actual) if actual == partition => Ok(()),
        Some(_) => Err(Error::Invalid(
            "catalog Cell identity disagrees with its address",
        )),
        None if create => {
            context.install_schema(include_str!("schema.sql"))?;
            context.put_document(IDENTITY, &partition)
        }
        None if mutation => Err(Error::NotInitialized),
        None => Ok(()),
    }
}

pub(super) fn dispatch_read(
    context: &mut Transaction<'_>,
    partition: Partition,
    operation: u32,
    input: Value,
) -> Result<Value> {
    if matches!(partition, Partition::Manifest | Partition::Snapshot(_)) {
        return snapshot::dispatch_read(context, partition, operation, input);
    }
    let request: Query = serde_json::from_value(input)?;
    if operation != <Get as Read>::ID || request.partition()? != partition {
        return Err(Error::Invalid("catalog read belongs to another partition"));
    }
    Ok(serde_json::to_value(Get::execute(context, request)?)?)
}

pub(super) fn dispatch_mutation(
    context: &mut Transaction<'_>,
    partition: Partition,
    operation: u32,
    input: Value,
) -> Result<MutationResult<Value>> {
    if matches!(partition, Partition::Manifest | Partition::Snapshot(_)) {
        return snapshot::dispatch_mutation(context, partition, operation, input);
    }
    let request: Change = serde_json::from_value(input)?;
    if operation != <Apply as Mutation>::ID || request.partition()? != partition {
        return Err(Error::Invalid("catalog write belongs to another partition"));
    }
    Ok(match Apply::execute(context, request)? {
        MutationResult::Success(outcome) => MutationResult::Success(serde_json::to_value(outcome)?),
        MutationResult::Rejected(outcome) => {
            MutationResult::Rejected(serde_json::to_value(outcome)?)
        }
    })
}
