use super::collaboration::lifecycle::{
    LifecycleStatus, PrepareLifecycleInput, PrepareLifecycleOutcome,
};
use super::*;
use crate::cells::directory::IdentityKey;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const STATE: &str = "file-commands/v1/state";

pub(super) fn key(id: Uuid) -> String {
    format!("file-commands/v1/requests/{id}")
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct State {
    format: u8,
}

pub(in crate::cells::repository) fn initialize(
    context: &Transaction<'_>,
) -> crate::cells::Result<()> {
    context.put_document(STATE, &State { format: 1 })
}

fn ready(context: &Transaction<'_>) -> crate::cells::Result<bool> {
    match context.document::<State>(STATE)? {
        None => Ok(false),
        Some(State { format: 1 }) => Ok(true),
        Some(_) => Err(crate::cells::Error::Invalid(
            "Unsupported file-command format",
        )),
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Create,
    Update,
    Delete,
    Upload,
    Iceberg,
    Lance,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Target {
    pub ownership_epoch: u32,
    pub placement_generation: u64,
    pub prefix: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    pub id: Uuid,
    pub repository: Uuid,
    pub reference: String,
    pub actor: IdentityKey,
    pub digest: [u8; 32],
    pub kind: Kind,
    pub target: Target,
}

impl Binding {
    fn validate(&self, context: &Transaction<'_>) -> crate::cells::Result<()> {
        self.actor.validate()?;
        let rows = context.query(
            "SELECT repository_uuid FROM repository_identity WHERE singleton=1",
            &[],
        )?;
        if self.id.is_nil()
            || self.repository.is_nil()
            || !self.reference.starts_with("refs/heads/")
            || crab_git::validate_push_refname(&self.reference).is_err()
            || self.target.placement_generation == 0
            || self.target.prefix.is_empty()
            || self.target.prefix.len() > 1024
            || rows.rows.as_slice() != [vec![SqlValue::Blob(self.repository.as_bytes().to_vec())]]
        {
            return Err(crate::cells::Error::Invalid("Invalid file-command binding"));
        }
        Ok(())
    }

    pub(crate) fn plan(&self) -> crate::cells::Result<String> {
        Ok(blake3::Hash::from(blake3::derive_key(
            "crab browser file command v1",
            &serde_json::to_vec(self)?,
        ))
        .to_hex()
        .to_string())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Author {
    pub name: String,
    pub email: String,
}

impl Author {
    fn valid(&self) -> bool {
        !self.name.is_empty()
            && self.name.chars().count() <= 160
            && self.email.len() <= 256
            && !self.email.is_empty()
            && [&self.name, &self.email].into_iter().all(|s| {
                !s.chars()
                    .any(|c| matches!(c, '<' | '>' | '\n' | '\r' | '\0'))
            })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Intended {
    pub reference: String,
    pub old: Option<String>,
    pub new: String,
    pub plan_id: String,
}

impl Intended {
    fn valid(&self) -> bool {
        let oid = |s: &str| {
            s.len() == 40
                && gix_hash::ObjectId::from_hex(s.as_bytes())
                    .is_ok_and(|id| !id.is_null() && id.to_string() == s)
        };
        self.reference.starts_with("refs/heads/")
            && crab_git::validate_push_refname(&self.reference).is_ok()
            && self.old.as_deref().is_none_or(oid)
            && oid(&self.new)
            && self.old.as_ref() != Some(&self.new)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    format: u8,
    pub binding: Binding,
    pub author: Author,
    pub seconds: u64,
    pub intended: Option<Intended>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iceberg_artifact: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_bucket: Option<iceberg_replay::Bucket>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iceberg_rejection: Option<String>,
}

impl Record {
    fn validate(&self, context: &Transaction<'_>) -> crate::cells::Result<()> {
        self.binding.validate(context)?;
        let plan = self.binding.plan()?;
        if self.format != 1
            || !self.author.valid()
            || self.seconds > i64::MAX as u64
            || self.intended.as_ref().is_some_and(|i| {
                !i.valid() || plan != i.plan_id || i.reference != self.binding.reference
            })
            || self.iceberg_artifact.as_ref().is_some_and(|artifact| {
                self.binding.kind != Kind::Iceberg || blake3::Hash::from_hex(artifact).is_err()
            })
            || self.iceberg_rejection.as_ref().is_some_and(|rejection| {
                self.iceberg_artifact.is_none()
                    || self.intended.is_none()
                    || blake3::Hash::from_hex(rejection).is_err()
            })
        {
            return Err(crate::cells::Error::Invalid("Invalid file-command record"));
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reservation {
    pub binding: Binding,
    pub author: Author,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FreezeInput {
    pub binding: Binding,
    pub intended: Intended,
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Outcome {
    Saved(Box<Record>),
    Conflict,
    PreparationRequired,
}

pub(crate) struct GetState;

impl Read for GetState {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 487;
    type Input = ();
    type Output = LifecycleStatus;

    fn execute(context: &mut Transaction<'_>, _: ()) -> crate::cells::Result<Self::Output> {
        Ok(if ready(context)? {
            LifecycleStatus::Ready
        } else {
            LifecycleStatus::Outdated
        })
    }
}

pub(crate) struct Prepare;

impl Mutation for Prepare {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 487;
    type Input = PrepareLifecycleInput;
    type Output = PrepareLifecycleOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> crate::cells::Result<MutationResult<Self::Output>> {
        if !ready(context)? {
            if input.version != 0 {
                return Ok(MutationResult::Rejected(PrepareLifecycleOutcome::Conflict(
                    LifecycleStatus::Outdated,
                )));
            }
            // Tagged requests had no UUID. Preparation admits only new commands;
            // it cannot invent publication evidence for those historical writes.
            initialize(context)?;
        }
        Ok(MutationResult::Success(PrepareLifecycleOutcome::Applied(
            LifecycleStatus::Ready,
        )))
    }
}

// The original prefix is part of the plan hash. It is evidence only,
// never a storage address for the new placement.
pub(super) fn lance_command(
    context: &Transaction<'_>,
    entry: &lance::Entry,
) -> crate::cells::Result<Option<(Binding, Intended)>> {
    let Some(record) = context.document::<Record>(&key(entry.plan.request_id))? else {
        return Ok(None);
    };
    record.validate(context)?;
    let Some(intent) = record.intended else {
        return Ok(None);
    };
    let binding = record.binding;
    if binding != entry.binding(binding.target.prefix.clone())
        || intent.old.as_ref() != Some(&entry.plan.parent)
        || entry.commit.as_ref().is_some_and(|oid| oid != &intent.new)
    {
        return Ok(None);
    }
    Ok(Some((binding, intent)))
}

pub(crate) struct Get;

impl Read for Get {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 488;
    type Input = Binding;
    type Output = Outcome;

    fn execute(context: &mut Transaction<'_>, binding: Binding) -> crate::cells::Result<Outcome> {
        binding.validate(context)?;
        if !ready(context)? {
            return Ok(Outcome::PreparationRequired);
        }
        let Some(record) = context.document::<Record>(&key(binding.id))? else {
            return Ok(Outcome::Conflict);
        };
        record.validate(context)?;
        Ok(if record.binding == binding {
            Outcome::Saved(Box::new(record))
        } else {
            Outcome::Conflict
        })
    }
}

pub(crate) struct Reserve;

impl Mutation for Reserve {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 488;
    type Input = Reservation;
    type Output = Outcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: Reservation,
    ) -> crate::cells::Result<MutationResult<Outcome>> {
        reserve(context, input, None)
    }
}

pub(super) fn reserve(
    context: &mut Transaction<'_>,
    input: Reservation,
    replay_bucket: Option<iceberg_replay::Bucket>,
) -> crate::cells::Result<MutationResult<Outcome>> {
    input.binding.validate(context)?;
    if !ready(context)? {
        return Ok(MutationResult::Rejected(Outcome::PreparationRequired));
    }
    if context
        .document::<Record>(&key(input.binding.id))?
        .is_some()
    {
        return Ok(MutationResult::Rejected(Get::execute(
            context,
            input.binding,
        )?));
    }
    let record = Record {
        format: 1,
        binding: input.binding,
        author: input.author,
        seconds: u64::try_from(context.now_ms())
            .map_err(|_| crate::cells::Error::Invalid("Invalid file-command clock"))?
            / 1000,
        intended: None,
        iceberg_artifact: None,
        replay_bucket,
        iceberg_rejection: None,
    };
    record.validate(context)?;
    let mut maximum = record.clone();
    maximum.intended = Some(Intended {
        reference: record.binding.reference.clone(),
        old: Some("f".repeat(40)),
        new: "e".repeat(40),
        plan_id: record.binding.plan()?,
    });
    maximum.validate(context)?;
    if serde_json::to_vec(&maximum)?.len() > crate::cells::application::MAX_DOCUMENT_BYTES {
        return Err(crate::cells::Error::Invalid(
            "File command exceeds its metadata byte limit",
        ));
    }
    context.put_document(&key(record.binding.id), &record)?;
    Ok(MutationResult::Success(Outcome::Saved(Box::new(record))))
}

pub(crate) struct Freeze;

impl Mutation for Freeze {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 489;
    type Input = FreezeInput;
    type Output = Outcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: FreezeInput,
    ) -> crate::cells::Result<MutationResult<Outcome>> {
        let mut record = match Get::execute(context, input.binding)? {
            Outcome::Saved(record) => record,
            outcome => return Ok(MutationResult::Rejected(outcome)),
        };
        if let Some(intended) = &record.intended {
            return Ok(MutationResult::Rejected(if intended == &input.intended {
                Outcome::Saved(record)
            } else {
                Outcome::Conflict
            }));
        }
        record.intended = Some(input.intended);
        record.validate(context)?;
        context.put_document(&key(record.binding.id), &record)?;
        Ok(MutationResult::Success(Outcome::Saved(record)))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct FreezeIcebergInput {
    pub binding: Binding,
    pub intended: Option<Intended>,
    pub artifact: String,
    pub rejects_publication: bool,
}

pub(crate) struct FreezeIceberg;

impl Mutation for FreezeIceberg {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 704;
    type Input = FreezeIcebergInput;
    type Output = Outcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> crate::cells::Result<MutationResult<Outcome>> {
        if input.binding.kind != Kind::Iceberg {
            return Err(crate::cells::Error::Invalid(
                "Expected an Iceberg catalog command",
            ));
        }
        let mut record = match Get::execute(context, input.binding)? {
            Outcome::Saved(record) => record,
            outcome => return Ok(MutationResult::Rejected(outcome)),
        };
        if input.rejects_publication {
            if record.intended.is_none()
                || record.iceberg_rejection.is_some()
                || input.intended != record.intended
            {
                return Ok(MutationResult::Rejected(Outcome::Saved(record)));
            }
            record.iceberg_rejection = Some(input.artifact);
        } else {
            if record.iceberg_artifact.is_some() {
                return Ok(MutationResult::Rejected(Outcome::Saved(record)));
            }
            record.intended = input.intended;
            record.iceberg_artifact = Some(input.artifact);
        }
        record.validate(context)?;
        context.put_document(&key(record.binding.id), &record)?;
        Ok(MutationResult::Success(Outcome::Saved(record)))
    }
}

#[cfg(test)]
#[path = "file_commands_tests.rs"]
mod tests;

#[cfg(test)]
pub(in crate::cells::repository) use tests::{ReclaimLater, Unprepare};
