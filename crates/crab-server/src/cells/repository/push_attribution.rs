use std::collections::BTreeMap;

use super::actors::{self, ActorAddress};
use crate::auth::ActorAuthority;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::cells::{
    Result,
    application::{Mutation, MutationResult, Read, Transaction},
};

const MAX_TRANSITIONS: usize = 128;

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

type Actor = [u8; 32];

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Authority {
    pub repository: Uuid,
    pub ownership_epoch: u32,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Attribution {
    pub publication: RefVersion,
    pub authority: Option<Authority>,
    pub actor: ActorAuthority,
    pub predecessors: BTreeMap<String, Option<String>>,
}

#[derive(Deserialize, Serialize)]
struct Transition {
    transaction: String,
    previous: Option<String>,
    authority: Option<Authority>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    actor: Option<Actor>,
}

#[derive(Deserialize, Serialize)]
struct Journal {
    epoch: String,
    transitions: Vec<Transition>,
}

fn key(reference: &str) -> String {
    format!(
        "collaboration/v1/push-attribution/{}",
        blake3::hash(reference.as_bytes())
    )
}

pub(crate) struct Record;

impl Mutation for Record {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 477;
    type Input = Attribution;
    type Output = ();

    fn execute(context: &mut Transaction<'_>, input: Attribution) -> Result<MutationResult<()>> {
        actors::ensure_ready(context)?;
        input
            .actor
            .validate()
            .map_err(crate::cells::Error::Invalid)?;
        let marker = actors::identity(input.actor)?;
        for (reference, previous) in input.predecessors {
            let key = key(&reference);
            let saved = context.document::<Journal>(&key)?;
            let mut journal = match saved {
                Some(journal) if journal.epoch == input.publication.epoch => journal,
                previous => {
                    if let Some(previous) = previous {
                        for link in previous.transitions {
                            actors::collect(
                                context,
                                &ActorAddress::Push {
                                    reference_key: key.clone(),
                                    epoch: previous.epoch.clone(),
                                    transaction: link.transaction,
                                },
                            )?;
                        }
                    }
                    Journal {
                        epoch: input.publication.epoch.clone(),
                        transitions: Vec::new(),
                    }
                }
            };
            // A repeated Cell command cannot rebind this Git attempt to a
            // different predecessor or authorization.
            let address = ActorAddress::Push {
                reference_key: key.clone(),
                epoch: input.publication.epoch.clone(),
                transaction: input.publication.transaction.clone(),
            };
            if let Some(link) = journal
                .transitions
                .iter()
                .find(|link| link.transaction == input.publication.transaction)
            {
                let saved = link.actor.ok_or(crate::cells::Error::SchemaUnavailable)?;
                if actors::marker_authority(context, &address, saved)? != input.actor
                    || link.previous != previous
                    || link.authority != input.authority
                {
                    return Err(crate::cells::Error::Invalid(
                        "Publication attempt cannot change its captured actor or predecessor",
                    ));
                }
                continue;
            }
            actors::bind_marker(context, &address, input.actor, marker)?;
            journal.transitions.push(Transition {
                transaction: input.publication.transaction.clone(),
                previous,
                authority: input.authority,
                actor: Some(marker),
            });
            if journal.transitions.len() > MAX_TRANSITIONS {
                let previous = journal
                    .transitions
                    .last()
                    .and_then(|link| link.previous.as_ref());
                let first = &journal.transitions[0].transaction;
                // Failed attempts must not evict the last proven publication.
                let removed = journal
                    .transitions
                    .remove(usize::from(previous == Some(first)));
                // Every attempt has a fresh transaction UUID. Once the bounded
                // journal drops it no owner consumer can address it again.
                actors::collect(
                    context,
                    &ActorAddress::Push {
                        reference_key: key.clone(),
                        epoch: journal.epoch.clone(),
                        transaction: removed.transaction,
                    },
                )?;
            }
            context.put_document(&key, &journal)?;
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
    type Output = Option<ActorAuthority>;

    fn execute(context: &mut Transaction<'_>, input: LatestInput) -> Result<Self::Output> {
        actors::ensure_ready(context)?;
        let reference_key = key(&input.reference);
        let Some(link) = context
            .document::<Journal>(&reference_key)?
            .filter(|journal| journal.epoch == input.visible.epoch)
            .and_then(|journal| {
                journal
                    .transitions
                    .into_iter()
                    .find(|link| link.transaction == input.visible.transaction)
            })
        else {
            return Ok(None);
        };
        let Some(marker) = link.actor else {
            return Ok(None);
        };
        let address = ActorAddress::Push {
            reference_key,
            epoch: input.visible.epoch,
            transaction: input.visible.transaction,
        };
        Ok(Some(actors::marker_authority(context, &address, marker)?))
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
        actors::ensure_ready(context)?;
        let Some(journal) =
            context
                .document::<Journal>(&key(&input.reference))?
                .filter(|journal| {
                    journal.epoch == input.visible.epoch && journal.epoch == input.previous.epoch
                })
        else {
            return Ok(false);
        };
        let links: BTreeMap<_, _> = journal
            .transitions
            .iter()
            .map(|link| (link.transaction.as_str(), link))
            .collect();
        let mut visible = input.visible.transaction.as_str();
        // The live Git head proves the last transaction; each link captured
        // its committed predecessor under the same ref lease as publication.
        for _ in 0..links.len() {
            let Some(link) = links
                .get(visible)
                .filter(|link| link.authority == Some(input.authority))
                .and_then(|link| link.previous.as_deref())
            else {
                return Ok(false);
            };
            visible = link;
            if visible == input.previous.transaction {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cells::{Address, runtime};

    #[tokio::test(flavor = "multi_thread")]
    async fn native_publication_attempt_keeps_its_canonical_account_across_retries() {
        let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
        let target = Address::Repository(Uuid::now_v7());
        runtime.client.initialize(target).await.unwrap();
        let actor = ActorAuthority::Account {
            account: Uuid::now_v7(),
        };
        let publication = RefVersion {
            epoch: "epoch".into(),
            transaction: "visible".into(),
        };
        let input = || Attribution {
            publication: publication.clone(),
            authority: None,
            actor,
            predecessors: BTreeMap::from([("refs/heads/main".into(), None)]),
        };
        runtime
            .client
            .command::<Record>(target, crate::app::mutation_identity().unwrap(), input())
            .await
            .unwrap()
            .output;
        runtime
            .client
            .command::<Record>(target, crate::app::mutation_identity().unwrap(), input())
            .await
            .unwrap()
            .output;
        let mut collision = input();
        collision.actor = ActorAuthority::Account {
            account: Uuid::now_v7(),
        };
        assert!(
            runtime
                .client
                .command::<Record>(target, crate::app::mutation_identity().unwrap(), collision)
                .await
                .is_err()
        );
        let actual = runtime
            .client
            .query::<Latest>(
                target,
                None,
                LatestInput {
                    reference: "refs/heads/main".into(),
                    visible: publication,
                },
            )
            .await
            .unwrap()
            .output;
        assert_eq!(actual, Some(actor));
        runtime.shutdown().await.unwrap();
    }
}
