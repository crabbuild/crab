use crab_coordination::write_coordinator::CoordinatedCapsulePublication;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::cells::{
    Error, Result,
    application::{Mutation, MutationResult, Read, Transaction},
};

const PENDING: &str = "git/publication/pending";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Decision {
    pub(crate) attempt: Uuid,
    pub(crate) epoch: u64,
    pub(crate) placement: u64,
    pub(crate) update: Update,
    pub(crate) materialized: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Update {
    Capsule(CoordinatedCapsulePublication),
    Head(Head),
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Head {
    pub(crate) expected: String,
    pub(crate) branch: String,
    pub(crate) oid: String,
}

pub(crate) struct Decide;

impl Mutation for Decide {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 490;
    type Input = Decision;
    type Output = bool;

    fn execute(context: &mut Transaction<'_>, decision: Decision) -> Result<MutationResult<bool>> {
        if decision.attempt.is_nil()
            || decision.placement == 0
            || decision.materialized
            || matches!(&decision.update, Update::Capsule(capsule) if capsule.run_size == 0)
        {
            return Err(Error::Invalid("invalid Git publication decision"));
        }
        if context.owner_epoch()? != decision.epoch {
            return Ok(MutationResult::Rejected(false));
        }
        if let Some(pending) = context.document::<Decision>(PENDING)? {
            return Ok(if pending == decision {
                MutationResult::Success(true)
            } else {
                MutationResult::Rejected(false)
            });
        }
        // The native output gate must acknowledge this decision before the
        // publisher can issue any provider request that makes refs visible.
        context.put_document(PENDING, &decision)?;
        Ok(MutationResult::Success(true))
    }
}

pub(crate) struct Finish;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Completion {
    Materialized(Uuid),
    PinsRetired(Uuid),
}

impl Mutation for Finish {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 491;
    type Input = Completion;
    type Output = ();

    fn execute(context: &mut Transaction<'_>, input: Completion) -> Result<MutationResult<()>> {
        if let Some(mut pending) = context.document::<Decision>(PENDING)? {
            // Persist visibility proof before touching retention. Recovery can
            // then finish cleaning pins even if the committed run was compacted.
            match input {
                Completion::Materialized(id) if pending.attempt == id && !pending.materialized => {
                    pending.materialized = true;
                    context.put_document(PENDING, &pending)?;
                }
                Completion::PinsRetired(id) if pending.attempt == id && pending.materialized => {
                    context.delete_document(PENDING)?;
                }
                _ => {}
            }
        }
        Ok(MutationResult::Success(()))
    }
}

pub(crate) struct Get;

impl Read for Get {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 492;
    type Input = ();
    type Output = Option<Decision>;

    fn execute(context: &mut Transaction<'_>, (): ()) -> Result<Option<Decision>> {
        context.document(PENDING)
    }
}
