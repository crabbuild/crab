use serde::{Deserialize, Serialize};

use super::{CLASS, MAX_NUMBER, collaboration::next_version};
use crate::cells::{
    Error, Result,
    application::{Mutation, MutationResult, Read, Transaction},
    directory::IdentityKey,
};

const COUNT: &str = "stars/v1/count";

#[derive(Clone, Copy, Default, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Preference {
    pub starred: bool,
    pub version: u64,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Summary {
    pub count: u64,
    pub starred: bool,
    pub version: u64,
}

fn key(actor: &IdentityKey) -> Result<String> {
    actor.validate()?;
    // Keep private claims out of the ledger, while distinguishing equal
    // subjects from different identity providers.
    let digest = blake3::hash(&serde_json::to_vec(&(&actor.issuer, &actor.subject))?);
    Ok(format!("stars/v1/actors/{digest}"))
}

pub(crate) struct Get;

impl Read for Get {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 482;
    type Input = Option<IdentityKey>;
    type Output = Summary;

    fn execute(context: &mut Transaction<'_>, actor: Self::Input) -> Result<Summary> {
        let preference: Preference = match actor {
            Some(actor) => context.document(&key(&actor)?)?.unwrap_or_default(),
            None => Preference::default(),
        };
        Ok(Summary {
            count: context.document(COUNT)?.unwrap_or_default(),
            starred: preference.starred,
            version: preference.version,
        })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Change {
    pub actor: IdentityKey,
    pub desired: Preference,
}

pub(crate) struct Set;

impl Mutation for Set {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 482;
    type Input = Change;
    type Output = Option<Summary>;

    fn execute(
        context: &mut Transaction<'_>,
        input: Change,
    ) -> Result<MutationResult<Self::Output>> {
        let key = key(&input.actor)?;
        let mut current = Get::execute(context, Some(input.actor))?;
        // Desired state makes a lost response safe to retry; the version
        // tombstone prevents an old opposite choice from undoing a newer one.
        if current.starred == input.desired.starred {
            return Ok(MutationResult::Success(Some(current)));
        }
        if current.version != input.desired.version {
            return Ok(MutationResult::Rejected(None));
        }
        current.count = if input.desired.starred {
            current
                .count
                .checked_add(1)
                .filter(|count| *count <= MAX_NUMBER)
        } else {
            current.count.checked_sub(1)
        }
        .ok_or(Error::Invalid("Repository star count is invalid"))?;
        current.starred = input.desired.starred;
        current.version = next_version(current.version)?;
        context.put_document(
            &key,
            &Preference {
                starred: current.starred,
                version: current.version,
            },
        )?;
        context.put_document(COUNT, &current.count)?;
        Ok(MutationResult::Success(Some(current)))
    }
}
