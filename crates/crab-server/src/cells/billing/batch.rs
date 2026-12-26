//! Coalesce pending decisions, never the dependent steps of one upload.

use super::*;
use crate::cells::{
    Address, CellClient, CommandTiming, Committed, MutationIdentity, Receipt,
    application::{Reply, Request},
};
use futures_util::stream::{FuturesUnordered, StreamExt};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
};

pub(in crate::cells) const SUBMIT: u32 = 7;
const LIMIT: usize = 32;
const FOLLOW_UP_BUDGET: Duration = Duration::from_micros(40);

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Item {
    operation: u32,
    identity: MutationIdentity,
    input: Value,
}

#[derive(Deserialize, Serialize)]
enum Decision {
    Applied(Reply),
    Conflict,
    Expired,
}

fn is_reservation(operation: u32) -> bool {
    matches!(
        operation,
        ReserveEgress::ID | Reserve::ID | Resize::ID | Release::ID
    )
}

pub(in crate::cells) fn apply(
    context: &mut Transaction<'_>,
    request: &Request,
    execute: impl Fn(&mut Transaction<'_>, &Request, bool) -> Result<Reply>,
) -> Result<Reply> {
    let items: Vec<Item> = serde_json::from_value(request.input.clone())?;
    if items.is_empty() || items.len() > LIMIT || request.mutation.is_none() {
        return Err(Error::Invalid("invalid reservation batch"));
    }
    let mut replies = Vec::with_capacity(items.len());
    for item in items {
        // Only leaf reservations may be grouped. Never dispatch a nested batch
        // or let an item choose a different Cell authority.
        if !is_reservation(item.operation) {
            return Err(Error::Invalid("invalid reservation command"));
        }
        let member = Request {
            target: Address::Billing,
            operation: item.operation,
            mutation: Some(item.identity),
            input: item.input,
            minimum: None,
        };
        let decision = match execute(context, &member, replies.is_empty()) {
            Ok(reply) => Decision::Applied(reply),
            Err(Error::RequestConflict) => Decision::Conflict,
            Err(Error::Expired) => Decision::Expired,
            // A storage or receipt error must roll back the entire transaction.
            Err(error) => return Err(error),
        };
        replies.push(decision);
    }
    // The envelope has no independent revision. Only member receipts are
    // returned to callers, including the original revision on a replay.
    Ok(Reply {
        revision: 0,
        rejected: false,
        output: serde_json::to_value(replies)?,
    })
}

struct Pending {
    item: Item,
    response: oneshot::Sender<std::result::Result<Decision, Arc<Error>>>,
}

#[derive(Default)]
pub(super) struct Stats {
    pub requests: usize,
    pub commits: usize,
    pub peak_in_flight: usize,
    pub ingress: Duration,
    pub transaction: Duration,
    pub gate: Duration,
}

impl Stats {
    fn record(&mut self, count: usize, timing: CommandTiming) {
        self.requests += count;
        self.commits += 1;
        self.ingress += timing.ingress;
        self.transaction += timing.transaction;
        self.gate += timing.gate;
    }
}

pub(super) struct Reservations {
    queue: mpsc::Sender<Pending>,
    worker: JoinHandle<Stats>,
}

async fn commit(client: &CellClient, group: Vec<Pending>) -> Option<(usize, CommandTiming)> {
    let (items, responses): (Vec<_>, Vec<_>) = group
        .into_iter()
        .map(|entry| (entry.item, entry.response))
        .unzip();
    let outcome = client
        .billing_batch(items[0].identity, &items)
        .await
        .and_then(|(reply, timing)| {
            let replies: Vec<Decision> = serde_json::from_value(reply.output)?;
            if replies.len() != items.len() {
                return Err(Error::Invalid("incomplete reservation batch"));
            }
            Ok((replies, timing))
        });
    // Each group owns its waiters. Out-of-order completion or cancellation
    // cannot publish a different commit's decisions or skip its output gate.
    match outcome {
        Ok((replies, timing)) => {
            for (send, reply) in responses.into_iter().zip(replies) {
                let _ = send.send(Ok(reply));
            }
            Some((items.len(), timing))
        }
        Err(error) => {
            let source = Arc::new(error);
            for send in responses {
                let _ = send.send(Err(source.clone()));
            }
            None
        }
    }
}

impl Reservations {
    pub(super) fn new(client: Arc<CellClient>) -> Self {
        Self::with_depth(client, 2)
    }

    pub(super) fn with_depth(client: Arc<CellClient>, depth: usize) -> Self {
        assert!((1..=2).contains(&depth));
        let (queue, mut receiver) = mpsc::channel::<Pending>(LIMIT * depth);
        let worker = tokio::spawn(async move {
            let mut stats = Stats::default();
            let mut commits = FuturesUnordered::new();
            let mut closed = false;
            let mut just_released = 0;
            // Cellar serializes the actual SQL turns. Let the next independent
            // turn enter while the prior one waits for its replica proof.
            while !closed || !commits.is_empty() {
                tokio::select! {
                    biased;
                    result = commits.next(), if !commits.is_empty() => {
                        if let Some(Some((count, timing))) = result {
                            stats.record(count, timing);
                            just_released = (just_released + count).min(LIMIT);
                        }
                    }
                    first = receiver.recv(), if !closed && commits.len() < depth => {
                        let Some(first) = first else {
                            closed = true;
                            continue;
                        };
                        // One completion wakes several independent uploads. Give their
                        // follow-up commands a bounded chance to join this turn before
                        // sending a second, often tiny, group through the durability gate.
                        let expected = std::mem::take(&mut just_released);
                        let mut group = Vec::with_capacity(expected.max(1));
                        let upload = first.item.operation != ReserveEgress::ID;
                        group.push(first);
                        let start = Instant::now();
                        loop {
                            tokio::task::yield_now().await;
                            while group.len() < LIMIT {
                                let Ok(next) = receiver.try_recv() else { break };
                                group.push(next);
                            }
                            if !upload || group.len() >= expected || start.elapsed() >= FOLLOW_UP_BUDGET {
                                break;
                            }
                        }
                        commits.push(commit(&client, group));
                        stats.peak_in_flight = stats.peak_in_flight.max(commits.len());
                    }
                }
            }
            stats
        });
        Self { queue, worker }
    }

    pub(super) async fn finish(self) -> Result<Stats> {
        drop(self.queue);
        self.worker.await.map_err(Error::sdk)
    }

    pub(super) async fn command<C: Mutation>(
        &self,
        identity: MutationIdentity,
        input: C::Input,
    ) -> Result<Committed<C::Output>> {
        if C::CLASS != CLASS || !is_reservation(C::ID) {
            return Err(Error::Invalid("wrong reservation authority"));
        }
        let item = Item {
            operation: C::ID,
            identity,
            input: serde_json::to_value(input)?,
        };
        let (response, receive) = oneshot::channel();
        self.queue
            .try_send(Pending { item, response })
            .map_err(|_| Error::Unavailable)?;
        let result = tokio::time::timeout(crate::cells::client::REQUEST_BUDGET, receive)
            .await
            .map_err(pending)?
            .map_err(pending)?
            .map_err(pending)?;
        let reply = match result {
            Decision::Applied(reply) => reply,
            Decision::Conflict => return Err(Error::RequestConflict),
            Decision::Expired => return Err(Error::Expired),
        };
        Ok(Committed {
            output: serde_json::from_value(reply.output)?,
            receipt: Receipt {
                target: Address::Billing,
                revision: reply.revision,
            },
        })
    }
}

fn pending(source: impl std::error::Error + Send + Sync + 'static) -> Error {
    Error::Pending {
        source: Box::new(source),
    }
}
