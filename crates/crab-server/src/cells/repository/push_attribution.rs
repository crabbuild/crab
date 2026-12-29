use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::cells::{
    Error, Result,
    application::{Mutation, MutationResult, Read, Transaction},
};

/// Pushes of one ref that stay attributable.
const MAX_TRANSITIONS: u64 = 128;
/// Largest page that a Cell transaction lists.
const PAGE: usize = 51;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct RefVersion {
    pub epoch: String,
    pub transaction: String,
}

impl RefVersion {
    pub(crate) fn visible(
        view: &crab_read::capsule_protocol::CapsuleRefView,
        reference: &str,
    ) -> Option<Self> {
        Some(Self {
            epoch: view.root_snapshot().record().root().ref_epoch().to_owned(),
            transaction: view.visible_ref_transactions().get(reference)?.clone(),
        })
    }
}

pub(crate) type Actor = [u8; 32];

pub(crate) fn actor(issuer: &str, subject: &str) -> Actor {
    let mut digest = blake3::Hasher::new_derive_key("crab repository push actor v1");
    super::hash_text(&mut digest, issuer);
    super::hash_text(&mut digest, subject);
    *digest.finalize().as_bytes()
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Authority {
    pub repository: Uuid,
    pub ownership_epoch: u32,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Attribution {
    pub publication: RefVersion,
    pub authority: Option<Authority>,
    pub actor: Actor,
    pub predecessors: BTreeMap<String, Option<String>>,
}

impl Attribution {
    /// What this push did to one of its refs.
    fn transition(&self, reference: &str) -> Option<Transition> {
        let RefVersion { epoch, transaction } = self.publication.clone();
        Some(Transition {
            epoch,
            transaction,
            previous: self.predecessors.get(reference)?.clone(),
            authority: self.authority,
            actor: blake3::Hash::from(self.actor).to_string(),
        })
    }
}

/// One push of one ref in a document of its own. A single list of them would
/// make every push rewrite all earlier ones.
#[derive(Deserialize, Serialize)]
struct Transition {
    epoch: String,
    transaction: String,
    previous: Option<String>,
    authority: Option<Authority>,
    /// Hexadecimal [`Actor`].
    actor: String,
}

fn prefix(reference: &str) -> String {
    format!(
        "collaboration/v1/push-attribution/{}/",
        blake3::hash(reference.as_bytes())
    )
}

fn sequence(prefix: &str, key: &str) -> Result<u64> {
    key.strip_prefix(prefix)
        .and_then(|sequence| sequence.parse().ok())
        .ok_or(Error::Invalid("invalid push attribution key"))
}

/// Visit the retained pushes of a ref, newest first, until one gives the answer.
fn find<T>(
    context: &Transaction<'_>,
    reference: &str,
    mut visit: impl FnMut(Transition) -> Option<T>,
) -> Result<Option<T>> {
    // The log holds the latest pushes before it files them here.
    for push in super::git_log::unfiled(context)? {
        let (_, hints) = push?;
        let link = hints
            .attribution
            .and_then(|push| push.transition(reference));
        if let Some(found) = link.and_then(&mut visit) {
            return Ok(Some(found));
        }
    }
    let prefix = prefix(reference);
    let mut before = None;
    loop {
        let page = context.documents::<Transition>(&prefix, before.as_deref(), PAGE)?;
        let more = page.len() == PAGE;
        before = page.last().map(|(key, _)| key.clone());
        if let Some(found) = page.into_iter().find_map(|(_, link)| visit(link)) {
            return Ok(Some(found));
        }
        if !more {
            return Ok(None);
        }
    }
}

pub(crate) struct Record;

impl Mutation for Record {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 477;
    type Input = Attribution;
    type Output = ();

    fn execute(context: &mut Transaction<'_>, input: Attribution) -> Result<MutationResult<()>> {
        for reference in input.predecessors.keys() {
            let Some(link) = input.transition(reference) else {
                continue;
            };
            let prefix = prefix(reference);
            let newest = context.documents::<Transition>(&prefix, None, 1)?.pop();
            let next = match newest {
                // Each attempt has its own transaction. A repeated command
                // must not record one twice.
                Some((_, newest)) if newest.transaction == link.transaction => continue,
                Some((key, _)) => sequence(&prefix, &key)?.saturating_add(1),
                None => 0,
            };
            context.put_document(&format!("{prefix}{next:020}"), &link)?;
            if next < MAX_TRANSITIONS {
                continue;
            }
            for (key, old) in context.documents_after::<Transition>(&prefix, None, 2)? {
                let expired = sequence(&prefix, &key)?.saturating_add(MAX_TRANSITIONS) <= next;
                // Failed attempts must not evict the last proven publication.
                if expired && link.previous.as_ref() != Some(&old.transaction) {
                    context.delete_document(&key)?;
                }
            }
        }
        Ok(MutationResult::Success(()))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct LatestInput {
    pub reference: String,
    pub visible: RefVersion,
}

pub(crate) struct Latest;

impl Read for Latest {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 478;
    type Input = LatestInput;
    type Output = Option<Actor>;

    fn execute(context: &mut Transaction<'_>, input: LatestInput) -> Result<Self::Output> {
        let RefVersion { epoch, transaction } = &input.visible;
        let actor = find(context, &input.reference, |link| {
            (link.transaction == *transaction && link.epoch == *epoch).then_some(link.actor)
        })?;
        actor
            .map(|actor| match blake3::Hash::from_hex(&actor) {
                Ok(actor) => Ok(*actor.as_bytes()),
                Err(_) => Err(Error::Invalid("invalid push actor")),
            })
            .transpose()
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct VerifyInput {
    pub reference: String,
    pub authority: Authority,
    pub previous: RefVersion,
    pub visible: RefVersion,
}

pub(crate) struct Verify;

impl Read for Verify {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 477;
    type Input = VerifyInput;
    type Output = bool;

    fn execute(context: &mut Transaction<'_>, input: VerifyInput) -> Result<bool> {
        if input.visible.epoch != input.previous.epoch {
            return Ok(false);
        }
        // The live Git head proves the last transaction; each link captured
        // its committed predecessor under the same ref lease as publication.
        // A predecessor is therefore always the older record.
        let mut visible = input.visible.transaction;
        let follows = find(context, &input.reference, |link| {
            if link.transaction != visible || link.epoch != input.visible.epoch {
                return None;
            }
            match link.previous {
                Some(previous) if link.authority == Some(input.authority) => {
                    let found = previous == input.previous.transaction;
                    visible = previous;
                    found.then_some(true)
                }
                _ => Some(false),
            }
        })?;
        Ok(follows.unwrap_or(false))
    }
}

#[cfg(test)]
#[path = "push_attribution_tests.rs"]
mod tests;
