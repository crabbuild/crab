use serde::{Deserialize, Serialize};

use super::{CLASS, MAX_NUMBER, collaboration::next_version};
use crate::{
    auth::AccountAuthority,
    cells::{
        Error, Result,
        application::{Mutation, MutationResult, Read, Transaction},
    },
};

// The unshipped provider-hash prototype has no invertible owner proof. Its
// v1 count and choices stay inert together; no runtime adoption is permitted.
const COUNT: &str = "stars/v2/count";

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

fn key(actor: AccountAuthority) -> Result<String> {
    match actor {
        AccountAuthority::Local => Ok("stars/v2/local".into()),
        AccountAuthority::Account { account } if !account.is_nil() => {
            Ok(format!("stars/v2/accounts/{}", account.simple()))
        }
        AccountAuthority::Account { .. } => Err(Error::Invalid("Star account is invalid")),
    }
}

pub(crate) struct Get;
impl Read for Get {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 482;
    type Input = Option<AccountAuthority>;
    type Output = Summary;

    fn execute(context: &mut Transaction<'_>, actor: Self::Input) -> Result<Summary> {
        let preference: Preference = match actor {
            Some(actor) => context.document(&key(actor)?)?.unwrap_or_default(),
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
    pub actor: AccountAuthority,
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
        let key = key(input.actor)?;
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

#[cfg(test)]
mod tests;
