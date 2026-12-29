use std::collections::{BTreeMap, BTreeSet};

use super::{
    collaboration::{Subject, next_version, state::State},
    *,
};
use crate::config::MAX_OUTBOUND_WEBHOOKS;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub(crate) mod catalog;
mod events;
mod producers;
pub(crate) mod sync;
pub(crate) use events::*;
use producers::pull_event;
pub(in crate::cells::repository) use producers::{
    activity, check, comment, issue, label, metadata, milestone, pull, release, release_asset,
    review, review_comment, review_thread, status,
};

const ACTIVE: &str = "hooks/v1/active";
const TASKS: &str = "hooks/v1/deliveries/";
const DUE: &str = "hooks/v1/due/";
const COMPLETED: &str = "hooks/v1/completed/";
const FAILED: &str = "hooks/v1/failed/";
pub(crate) const MAX_ATTEMPTS: u32 = 9;
const RETRY_DELAYS_MS: [u64; 8] = [
    10_000, 30_000, 120_000, 300_000, 900_000, 1_800_000, 3_600_000, 7_200_000,
];
const MIN_RETRY_AFTER_MS: u64 = 1_000;
const MAX_RETRY_AFTER_MS: u64 = 7_200_000;
const PAGE_SIZE: usize = 50;
const MAX_HISTORY: usize = 50;
const MAX_DEAD_LETTER_HISTORY: usize = 500;
const DEAD_LETTER_RETENTION_MS: u64 = 7 * 24 * 3_600_000;
const MAX_CLAIM_BATCH: usize = 8;
const CLAIM_SCAN_LIMIT: usize = 50;

fn default_active() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Subscription {
    pub id: Uuid,
    pub destination: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default = "default_active", skip_serializing_if = "is_true")]
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_id: Option<Uuid>,
    pub push: bool,
    pub pull_request: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub create: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub delete: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub issues: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub issue_comment: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pull_request_review: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub release: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub release_asset: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub label: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub milestone: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub status: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub check_run: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pull_request_review_comment: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pull_request_review_thread: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub operations: BTreeMap<String, BTreeSet<String>>,
}

impl Subscription {
    pub(crate) fn has_events(&self) -> bool {
        catalog::TYPES.iter().any(|kind| (kind.subscribed)(self))
    }

    pub(crate) fn accepts(&self, event: &str, operation: Option<&str>) -> bool {
        let Some(kind) = catalog::TYPES.iter().find(|kind| kind.id == event) else {
            return false;
        };
        self.active
            && (kind.subscribed)(self)
            && self.operations.get(event).is_none_or(|selected| {
                operation.is_some_and(|operation| selected.contains(operation))
            })
    }

    pub(crate) fn valid_operations(&self) -> bool {
        self.operations.iter().all(|(event, selected)| {
            catalog::TYPES.iter().any(|kind| {
                kind.id == event
                    && (kind.subscribed)(self)
                    && !selected.is_empty()
                    && selected
                        .iter()
                        .all(|operation| kind.operations.contains(&operation.as_str()))
            })
        })
    }

    pub(crate) fn is_managed(&self) -> bool {
        self.url.is_some()
    }

    pub(crate) fn signing_id(&self) -> Uuid {
        self.secret_id.unwrap_or(self.id)
    }
}

fn subscriptions(context: &Transaction<'_>) -> crate::cells::Result<Vec<(String, Subscription)>> {
    // The original singleton document is itself a member of this prefix.
    // Keeping its key and shape preserves pending deliveries and signing IDs.
    let rows = context.documents_after(ACTIVE, None, MAX_OUTBOUND_WEBHOOKS + 1)?;
    if rows.len() > MAX_OUTBOUND_WEBHOOKS {
        return Err(crate::cells::Error::Invalid("Too many active webhooks"));
    }
    Ok(rows)
}

fn is_active(context: &Transaction<'_>, subscription: &Subscription) -> crate::cells::Result<bool> {
    Ok(subscriptions(context)?
        .iter()
        .any(|(_, current)| current.active && current == subscription))
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HeadChange {
    pub before: Option<String>,
    pub after: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RefChange {
    #[serde(rename = "ref")]
    pub name: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Queued,
    Sending,
    Delivered,
    Failed,
    Cancelled,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Attempt {
    pub at: u64,
    pub http_status: Option<u16>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Delivery {
    pub id: Uuid,
    pub subscription: Subscription,
    pub event: Event,
    pub queued_at: u64,
    pub status: Status,
    pub attempts: u32,
    pub http_status: Option<u16>,
    pub recent_attempts: Vec<Attempt>,
    pub version: u64,
    failures: u32,
    due: u64,
}

fn key(id: Uuid) -> String {
    format!("{TASKS}{id}")
}

fn due(at: u64, id: Uuid) -> String {
    format!("{DUE}{at:020}/{id}")
}

fn revoked(id: Uuid) -> String {
    format!("hooks/v1/revoked/{id}")
}

fn failed(id: Uuid) -> String {
    format!("{FAILED}{id}")
}

#[derive(Clone, Deserialize, Serialize)]
struct DeadLetter {
    id: Uuid,
    destination: String,
    failed_at: u64,
}

fn list_all<T: serde::de::DeserializeOwned>(
    context: &Transaction<'_>,
    prefix: &str,
    limit: usize,
) -> crate::cells::Result<Vec<(String, T)>> {
    let mut rows = Vec::new();
    let mut before: Option<String> = None;
    while rows.len() < limit {
        let take = (limit - rows.len()).min(PAGE_SIZE);
        let page = context.documents::<T>(prefix, before.as_deref(), take)?;
        if page.is_empty() {
            break;
        }
        before = page.last().map(|(key, _)| key.clone());
        let done = page.len() < take;
        rows.extend(page);
        if done || before.is_none() {
            break;
        }
    }
    Ok(rows)
}

fn schedule(context: &Transaction<'_>, delivery: &Delivery) -> crate::cells::Result<()> {
    context.put_document(&due(delivery.due, delivery.id), &delivery.id)?;
    context.put_document(&key(delivery.id), delivery)
}

fn enqueue(
    context: &Transaction<'_>,
    subscription: Subscription,
    event: Event,
) -> crate::cells::Result<()> {
    enqueue_at(context, subscription, event, timestamp(context.now_ms())?)
}

fn enqueue_at(
    context: &Transaction<'_>,
    subscription: Subscription,
    event: Event,
    queued_at: u64,
) -> crate::cells::Result<()> {
    // Publication sync expansion also enters here; every producer must obey
    // the same subscription and operation filters before a delivery exists.
    if !event.enabled(&subscription) {
        return Ok(());
    }
    let now = timestamp(context.now_ms())?;
    schedule(
        context,
        &Delivery {
            id: Uuid::now_v7(),
            subscription,
            event,
            queued_at,
            status: Status::Queued,
            attempts: 0,
            http_status: None,
            recent_attempts: vec![],
            version: 0,
            failures: 0,
            due: now,
        },
    )
}

fn enqueue_event(context: &Transaction<'_>, event: Event) -> crate::cells::Result<()> {
    for (_, hook) in subscriptions(context)?
        .into_iter()
        .filter(|(_, hook)| event.enabled(hook))
    {
        enqueue(context, hook, event.clone())?;
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Publication {
    pub plan: String,
    pub created: Vec<String>,
    pub deleted: Vec<String>,
    /// Ref changes that commit in this transaction, if any do.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub updates: Vec<RefChange>,
}

pub(crate) struct QueuePublication;

impl Mutation for QueuePublication {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 430;
    type Input = Publication;
    type Output = ();

    fn execute(
        context: &mut Transaction<'_>,
        input: Publication,
    ) -> crate::cells::Result<MutationResult<()>> {
        let plan = input.plan;
        if plan.len() != 64 || blake3::Hash::from_hex(&plan).is_err() {
            return Err(crate::cells::Error::Invalid(
                "Invalid webhook publication plan",
            ));
        }
        // Keep the publication receipt key shared with existing push reservations
        // so recovery cannot enqueue a second push for the same committed plan.
        let recorded = format!("hooks/v1/push/{plan}");
        if context.document::<bool>(&recorded)?.is_some() {
            return Ok(MutationResult::Rejected(()));
        }
        // Freeze selected events before publication; delivery verifies refs against
        // this plan's receipt so later branch changes cannot change the payload.
        let committed = !input.updates.is_empty();
        let mut events = vec![Event::Push {
            plan: plan.clone(),
            updates: input.updates,
        }];
        events.extend(input.created.into_iter().map(|ref_name| Event::Create {
            plan: plan.clone(),
            ref_name,
            committed,
        }));
        events.extend(input.deleted.into_iter().map(|ref_name| Event::Delete {
            plan: plan.clone(),
            ref_name,
            committed,
        }));
        let mut subscriptions = subscriptions(context)?
            .into_iter()
            .filter(|(_, hook)| hook.active && events.iter().any(|event| event.enabled(hook)))
            .peekable();
        if subscriptions.peek().is_none() {
            return Ok(MutationResult::Rejected(()));
        }
        for (_, hook) in subscriptions {
            for event in events.iter().filter(|event| event.enabled(&hook)) {
                enqueue(context, hook.clone(), event.clone())?;
            }
        }
        context.put_document(&recorded, &true)?;
        Ok(MutationResult::Success(()))
    }
}

/// Ref changes that fit into the document of one delivery, whatever their names are.
const MAX_CHANGES: usize = 256;

/// Whether [`push_committed`] can store the deliveries of a push with so many ref changes.
///
/// Those of a direct publication name its receipt instead.
pub(in crate::cells::repository) fn can_deliver(
    context: &mut Transaction<'_>,
    changes: usize,
) -> crate::cells::Result<bool> {
    Ok(changes <= MAX_CHANGES || !HasSubscribers::execute(context, ())?)
}

/// Ref changes that a transaction makes, for events that commit with it.
pub(in crate::cells::repository) fn changes(
    transaction: &crab_metadata::capsule_protocol::CapsuleTransaction,
) -> Vec<RefChange> {
    let edits = transaction.edits().iter();
    edits
        .map(|edit| RefChange {
            name: edit.ref_name().to_owned(),
            before: edit.expected_old().map(str::to_owned),
            after: edit.new_oid().map(str::to_owned),
        })
        .collect()
}

/// Queue the deliveries of ref changes that commit in this transaction.
pub(in crate::cells::repository) fn push_committed(
    context: &mut Transaction<'_>,
    plan: &str,
    updates: Vec<RefChange>,
    destinations: Vec<String>,
) -> crate::cells::Result<()> {
    let named = |matches: fn(&RefChange) -> bool| {
        let updates = updates.iter().filter(|update| matches(update));
        updates.map(|update| update.name.clone()).collect()
    };
    let created = named(|update| update.before.is_none());
    let deleted = named(|update| update.after.is_none());
    let heads: BTreeMap<_, _> = updates
        .iter()
        .filter(|update| update.name.starts_with("refs/heads/"))
        .filter_map(|update| {
            let head = HeadChange {
                before: update.before.clone(),
                after: update.after.clone()?,
            };
            Some((update.name.clone(), head))
        })
        .collect();
    QueuePublication::execute(
        context,
        Publication {
            plan: plan.to_owned(),
            created,
            deleted,
            updates,
        },
    )?;
    if !heads.is_empty() {
        sync::Reserve::execute(
            context,
            sync::Reservation {
                plan: plan.to_owned(),
                source: None,
                destinations,
                heads,
            },
        )?;
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConfigureInput {
    pub destination: String,
    pub expected: Option<Uuid>,
    pub subscription: Option<Subscription>,
}

pub(crate) struct Configure;

impl Mutation for Configure {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 431;
    type Input = ConfigureInput;
    type Output = bool;

    fn execute(
        context: &mut Transaction<'_>,
        input: ConfigureInput,
    ) -> crate::cells::Result<MutationResult<bool>> {
        let active = subscriptions(context)?;
        let current = active
            .iter()
            .find(|(_, hook)| hook.destination == input.destination);
        if current.map(|(_, hook)| hook) == input.subscription.as_ref() {
            return Ok(MutationResult::Rejected(true));
        }
        if input.expected != current.map(|(_, hook)| hook.id) {
            return Ok(MutationResult::Rejected(false));
        }
        if let Some(next) = &input.subscription {
            let valid_kind = match (&next.url, current) {
                (Some(url), Some((_, prev))) => {
                    !url.is_empty()
                        && url.len() <= 1024
                        && prev.is_managed()
                        && (next.signing_id() == prev.signing_id() || next.signing_id() == next.id)
                        && !active.iter().any(|(_, hook)| {
                            hook.destination != input.destination
                                && hook.url.as_deref() == Some(url.as_str())
                        })
                }
                (Some(url), None) => {
                    !url.is_empty()
                        && url.len() <= 1024
                        && next.signing_id() == next.id
                        && !active
                            .iter()
                            .any(|(_, hook)| hook.url.as_deref() == Some(url.as_str()))
                }
                (None, Some((_, prev))) => {
                    !prev.is_managed() && next.active && next.secret_id.is_none()
                }
                (None, None) => next.active && next.secret_id.is_none(),
            };
            if settings::archived(context)?
                || !valid_kind
                || next.id.is_nil()
                || active.iter().any(|(_, hook)| hook.id == next.id)
                || (current.is_none() && active.len() >= MAX_OUTBOUND_WEBHOOKS)
                || !next.has_events()
                || !next.valid_operations()
                || next.destination != input.destination
                || next.destination.len() != 64
                || blake3::Hash::from_hex(&next.destination).is_err()
                || context.document::<bool>(&revoked(next.id))?.is_some()
            {
                return Ok(MutationResult::Rejected(false));
            }
        }
        if let Some((_, hook)) = current {
            context.put_document(&revoked(hook.id), &true)?;
        }
        if let Some(next) = input.subscription {
            let key = current
                .map(|(key, _)| key.clone())
                .unwrap_or_else(|| format!("{ACTIVE}/{}", input.destination));
            context.put_document(&key, &next)?;
        } else if let Some((key, _)) = current {
            context.delete_document(key)?;
        }
        Ok(MutationResult::Success(true))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Snapshot {
    pub subscriptions: Vec<Subscription>,
    pub deliveries: Vec<Delivery>,
    #[serde(default)]
    pub failed_by_destination: BTreeMap<String, usize>,
}

pub(crate) struct View;

impl Read for View {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 430;
    type Input = ();
    type Output = Snapshot;

    fn execute(context: &mut Transaction<'_>, _: ()) -> crate::cells::Result<Snapshot> {
        let now = timestamp(context.now_ms())?;
        let mut failed_by_destination = BTreeMap::new();
        for (_, entry) in list_all::<DeadLetter>(context, FAILED, MAX_DEAD_LETTER_HISTORY)? {
            if now.saturating_sub(entry.failed_at) <= DEAD_LETTER_RETENTION_MS {
                *failed_by_destination.entry(entry.destination).or_insert(0) += 1;
            }
        }
        Ok(Snapshot {
            subscriptions: subscriptions(context)?
                .into_iter()
                .map(|(_, hook)| hook)
                .collect(),
            deliveries: context
                .documents::<Delivery>(TASKS, None, MAX_HISTORY)?
                .into_iter()
                .map(|(_, row)| row)
                .collect(),
            failed_by_destination,
        })
    }
}

fn next_due(context: &Transaction<'_>) -> crate::cells::Result<Option<(String, Uuid)>> {
    let now = timestamp(context.now_ms())?;
    let boundary = format!("{DUE}{now:020}/~");
    Ok(context
        .documents_after(DUE, None, 1)?
        .into_iter()
        .next()
        .filter(|(key, _)| key < &boundary))
}

/// Whether the sender has anything to do now.
pub(in crate::cells::repository) fn is_due(
    context: &Transaction<'_>,
) -> crate::cells::Result<bool> {
    Ok(next_due(context)?.is_some() || sync::is_due(context)?)
}

#[derive(Default, Deserialize, Serialize)]
pub(crate) struct QueueStatsOutput {
    pub depth: usize,
    pub oldest_due_ms: Option<u64>,
}

pub(crate) struct QueueStats;

impl Read for QueueStats {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 480;
    type Input = ();
    type Output = QueueStatsOutput;

    fn execute(context: &mut Transaction<'_>, _: ()) -> crate::cells::Result<QueueStatsOutput> {
        let mut depth = 0usize;
        let mut oldest_due_ms = None;
        let mut after: Option<String> = None;
        while depth < MAX_DEAD_LETTER_HISTORY {
            let page = context.documents_after::<Uuid>(DUE, after.as_deref(), PAGE_SIZE)?;
            if page.is_empty() {
                break;
            }
            if oldest_due_ms.is_none()
                && let Some((first_key, _)) = page.first()
            {
                oldest_due_ms = first_key
                    .strip_prefix(DUE)
                    .and_then(|rest| rest.split('/').next())
                    .and_then(|digits| digits.parse::<u64>().ok());
            }
            let count = page.len();
            depth = depth.saturating_add(count);
            after = page.last().map(|(key, _)| key.clone());
            if count < PAGE_SIZE || after.is_none() {
                break;
            }
        }
        Ok(QueueStatsOutput {
            depth,
            oldest_due_ms,
        })
    }
}

pub(crate) struct HasSubscribers;

impl Read for HasSubscribers {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 516;
    type Input = ();
    type Output = bool;

    fn execute(context: &mut Transaction<'_>, _: ()) -> crate::cells::Result<bool> {
        Ok(subscriptions(context)?.iter().any(|(_, hook)| hook.active))
    }
}

pub(crate) struct HasWork;

impl Read for HasWork {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 431;
    type Input = ();
    type Output = bool;

    fn execute(context: &mut Transaction<'_>, _: ()) -> crate::cells::Result<bool> {
        Ok(next_due(context)?.is_some())
    }
}

pub(crate) struct Current;

impl Read for Current {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 432;
    type Input = Subscription;
    type Output = bool;

    fn execute(
        context: &mut Transaction<'_>,
        input: Subscription,
    ) -> crate::cells::Result<Self::Output> {
        is_active(context, &input)
    }
}

pub(crate) struct Claim;

impl Mutation for Claim {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 432;
    type Input = ();
    type Output = Option<Delivery>;

    fn execute(
        context: &mut Transaction<'_>,
        _: (),
    ) -> crate::cells::Result<MutationResult<Self::Output>> {
        let Some((scheduled, id)) = next_due(context)? else {
            return Ok(MutationResult::Rejected(None));
        };
        let mut delivery = context
            .document::<Delivery>(&key(id))?
            .ok_or(crate::cells::Error::Invalid("Missing webhook delivery"))?;
        context.delete_document(&scheduled)?;
        let now = timestamp(context.now_ms())?;
        if !is_active(context, &delivery.subscription)? {
            complete(context, &mut delivery, Status::Cancelled, now)?;
            return Ok(MutationResult::Success(None));
        }
        delivery.status = Status::Sending;
        delivery.version = next_version(delivery.version)?;
        delivery.due = now.saturating_add(60_000);
        schedule(context, &delivery)?;
        Ok(MutationResult::Success(Some(delivery)))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct ClaimBatchInput {
    #[serde(default)]
    pub cooled_down: Vec<String>,
    pub limit: usize,
}

pub(crate) struct ClaimBatch;

impl Mutation for ClaimBatch {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 480;
    type Input = ClaimBatchInput;
    type Output = Vec<Delivery>;

    fn execute(
        context: &mut Transaction<'_>,
        input: ClaimBatchInput,
    ) -> crate::cells::Result<MutationResult<Self::Output>> {
        let limit = input.limit.clamp(1, MAX_CLAIM_BATCH);
        let cooled_down: BTreeSet<&str> = input.cooled_down.iter().map(String::as_str).collect();
        let now = timestamp(context.now_ms())?;
        let boundary = format!("{DUE}{now:020}/~");
        let candidates = context.documents_after::<Uuid>(DUE, None, CLAIM_SCAN_LIMIT)?;
        let mut claimed = Vec::new();
        let mut claimed_destinations = BTreeSet::new();
        let mut cancelled_any = false;
        for (scheduled, id) in candidates {
            if scheduled >= boundary {
                break;
            }
            let mut delivery = context
                .document::<Delivery>(&key(id))?
                .ok_or(crate::cells::Error::Invalid("Missing webhook delivery"))?;
            if !is_active(context, &delivery.subscription)? {
                context.delete_document(&scheduled)?;
                complete(context, &mut delivery, Status::Cancelled, now)?;
                cancelled_any = true;
                continue;
            }
            let destination = &delivery.subscription.destination;
            if cooled_down.contains(destination.as_str())
                || claimed_destinations.contains(destination)
            {
                continue;
            }
            context.delete_document(&scheduled)?;
            delivery.status = Status::Sending;
            delivery.version = next_version(delivery.version)?;
            delivery.due = now.saturating_add(60_000);
            schedule(context, &delivery)?;
            claimed_destinations.insert(destination.clone());
            claimed.push(delivery);
            if claimed.len() >= limit {
                break;
            }
        }
        if claimed.is_empty() && !cancelled_any {
            return Ok(MutationResult::Rejected(Vec::new()));
        }
        Ok(MutationResult::Success(claimed))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Outcome {
    WaitingForPublication,
    Delivered(u16),
    Failed {
        http_status: Option<u16>,
        #[serde(default)]
        permanent: bool,
        #[serde(default)]
        retry_after_ms: Option<u64>,
    },
    Cancelled,
}

pub(crate) fn retry_delay_ms(id: Uuid, failures: u32, retry_after_ms: Option<u64>) -> u64 {
    if let Some(delay_ms) = retry_after_ms {
        return delay_ms.clamp(MIN_RETRY_AFTER_MS, MAX_RETRY_AFTER_MS);
    }
    let index = usize::try_from(failures.saturating_sub(1))
        .unwrap_or(RETRY_DELAYS_MS.len() - 1)
        .min(RETRY_DELAYS_MS.len() - 1);
    let base = RETRY_DELAYS_MS[index];
    let mut hasher = blake3::Hasher::new();
    hasher.update(id.as_bytes());
    hasher.update(&failures.to_le_bytes());
    let hash = hasher.finalize();
    let sample = u64::from(u16::from_le_bytes([hash.as_bytes()[0], hash.as_bytes()[1]]));
    if failures <= 1 {
        // Keep the initial retry bounded to 10s..11s so fast transient recovery stays timely.
        let jitter = (sample % 1_001) * base / 10_000;
        base.saturating_add(jitter)
    } else {
        // Deterministic +-15% jitter for Cellar log replay consistency.
        let permille = 850 + (sample % 301);
        base.saturating_mul(permille) / 1_000
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct FinishInput {
    pub id: Uuid,
    pub version: u64,
    pub outcome: Outcome,
}

pub(crate) struct Finish;

impl Mutation for Finish {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 433;
    type Input = FinishInput;
    type Output = ();

    fn execute(
        context: &mut Transaction<'_>,
        input: FinishInput,
    ) -> crate::cells::Result<MutationResult<()>> {
        let Some(mut delivery) = context.document::<Delivery>(&key(input.id))? else {
            return Ok(MutationResult::Rejected(()));
        };
        if delivery.version != input.version || !matches!(delivery.status, Status::Sending) {
            return Ok(MutationResult::Rejected(()));
        }
        context.delete_document(&due(delivery.due, delivery.id))?;
        let now = timestamp(context.now_ms())?;
        delivery.version = next_version(delivery.version)?;
        match input.outcome {
            Outcome::Cancelled => complete(context, &mut delivery, Status::Cancelled, now)?,
            Outcome::WaitingForPublication
                if now.saturating_sub(delivery.queued_at) > 3_600_000 =>
            {
                complete(context, &mut delivery, Status::Cancelled, now)?;
            }
            Outcome::WaitingForPublication => {
                delivery.status = Status::Queued;
                delivery.due = now.saturating_add(10_000);
                schedule(context, &delivery)?;
            }
            Outcome::Delivered(code) => {
                delivery.recent_attempts.truncate(9);
                delivery.recent_attempts.insert(
                    0,
                    Attempt {
                        at: now,
                        http_status: Some(code),
                    },
                );
                delivery.attempts = delivery.attempts.saturating_add(1);
                delivery.http_status = Some(code);
                complete(context, &mut delivery, Status::Delivered, now)?;
            }
            Outcome::Failed {
                http_status,
                permanent,
                retry_after_ms,
            } => {
                delivery.recent_attempts.truncate(9);
                delivery.recent_attempts.insert(
                    0,
                    Attempt {
                        at: now,
                        http_status,
                    },
                );
                delivery.attempts = delivery.attempts.saturating_add(1);
                delivery.failures = delivery.failures.saturating_add(1);
                delivery.http_status = http_status;
                if permanent || delivery.failures >= MAX_ATTEMPTS {
                    complete(context, &mut delivery, Status::Failed, now)?;
                } else {
                    delivery.status = Status::Queued;
                    let delay = retry_delay_ms(delivery.id, delivery.failures, retry_after_ms);
                    delivery.due = now.saturating_add(delay);
                    schedule(context, &delivery)?;
                }
            }
        }
        Ok(MutationResult::Success(()))
    }
}

fn complete(
    context: &Transaction<'_>,
    delivery: &mut Delivery,
    status: Status,
    now: u64,
) -> crate::cells::Result<()> {
    delivery.status = status;
    context.put_document(&key(delivery.id), delivery)?;
    if matches!(status, Status::Failed) {
        let entry = DeadLetter {
            id: delivery.id,
            destination: delivery.subscription.destination.clone(),
            failed_at: now,
        };
        context.put_document(&failed(delivery.id), &entry)?;
        prune_dead_letters(context, now)?;
    } else {
        context.put_document(&format!("{COMPLETED}{}", delivery.id), &delivery.id)?;
        // Retain the latest terminal deliveries and leave pending operations alone.
        // Push plan reservations survive history eviction to prevent duplicate events.
        if let Some((old, id)) = context
            .documents::<Uuid>(COMPLETED, None, MAX_HISTORY + 1)?
            .get(MAX_HISTORY)
        {
            context.delete_document(old)?;
            context.delete_document(&key(*id))?;
        }
    }
    Ok(())
}

fn prune_dead_letters(context: &Transaction<'_>, now: u64) -> crate::cells::Result<()> {
    let entries = list_all::<DeadLetter>(context, FAILED, MAX_DEAD_LETTER_HISTORY + PAGE_SIZE)?;
    let mut active = Vec::with_capacity(entries.len());
    for (dead_key, entry) in entries {
        if now.saturating_sub(entry.failed_at) > DEAD_LETTER_RETENTION_MS {
            context.delete_document(&dead_key)?;
            context.delete_document(&key(entry.id))?;
        } else {
            active.push((dead_key, entry));
        }
    }
    if active.len() > MAX_DEAD_LETTER_HISTORY {
        active.sort_by_key(|(_, a)| std::cmp::Reverse((a.failed_at, a.id)));
        for (dead_key, entry) in active.into_iter().skip(MAX_DEAD_LETTER_HISTORY) {
            context.delete_document(&dead_key)?;
            context.delete_document(&key(entry.id))?;
        }
    }
    Ok(())
}

pub(crate) struct Retry;

impl Mutation for Retry {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 434;
    type Input = (Uuid, u64, String);
    type Output = bool;

    fn execute(
        context: &mut Transaction<'_>,
        (id, version, destination): Self::Input,
    ) -> crate::cells::Result<MutationResult<bool>> {
        let Some(mut delivery) = context.document::<Delivery>(&key(id))? else {
            return Ok(MutationResult::Rejected(false));
        };
        if delivery.subscription.destination != destination
            || !is_active(context, &delivery.subscription)?
        {
            return Ok(MutationResult::Rejected(false));
        }
        let receipt = format!("hooks/v1/retry/{id}/{version}");
        if context.document::<bool>(&receipt)?.is_some() {
            return Ok(MutationResult::Rejected(true));
        }
        if delivery.version != version
            || !matches!(delivery.status, Status::Failed | Status::Delivered)
        {
            return Ok(MutationResult::Rejected(false));
        }
        context.delete_document(&format!("{COMPLETED}{id}"))?;
        context.delete_document(&failed(id))?;
        delivery.version = next_version(delivery.version)?;
        delivery.status = Status::Queued;
        delivery.failures = 0;
        delivery.due = timestamp(context.now_ms())?;
        schedule(context, &delivery)?;
        context.put_document(&receipt, &true)?;
        Ok(MutationResult::Success(true))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct BulkRetryInput {
    pub destination: String,
    #[serde(default)]
    pub since_hours: Option<u32>,
}

pub(crate) struct BulkRetry;

impl Mutation for BulkRetry {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 481;
    type Input = BulkRetryInput;
    type Output = usize;

    fn execute(
        context: &mut Transaction<'_>,
        input: BulkRetryInput,
    ) -> crate::cells::Result<MutationResult<usize>> {
        let active = subscriptions(context)?
            .into_iter()
            .any(|(_, hook)| hook.destination == input.destination && hook.active);
        if !active {
            return Ok(MutationResult::Rejected(0));
        }
        let now = timestamp(context.now_ms())?;
        let cutoff = input
            .since_hours
            .map(|hours| now.saturating_sub(u64::from(hours).saturating_mul(3_600_000)));
        let entries = list_all::<DeadLetter>(context, FAILED, MAX_DEAD_LETTER_HISTORY)?;
        let mut requeued = 0usize;
        for (dead_key, entry) in entries {
            if entry.destination != input.destination {
                continue;
            }
            if now.saturating_sub(entry.failed_at) > DEAD_LETTER_RETENTION_MS {
                context.delete_document(&dead_key)?;
                context.delete_document(&key(entry.id))?;
                continue;
            }
            if cutoff.is_some_and(|min_at| entry.failed_at < min_at) {
                continue;
            }
            let Some(mut delivery) = context.document::<Delivery>(&key(entry.id))? else {
                context.delete_document(&dead_key)?;
                continue;
            };
            context.delete_document(&dead_key)?;
            if !matches!(delivery.status, Status::Failed) {
                continue;
            }
            if !is_active(context, &delivery.subscription)? {
                complete(context, &mut delivery, Status::Cancelled, now)?;
                continue;
            }
            delivery.version = next_version(delivery.version)?;
            delivery.status = Status::Queued;
            delivery.failures = 0;
            delivery.due = now;
            schedule(context, &delivery)?;
            requeued = requeued.saturating_add(1);
        }
        Ok(MutationResult::Success(requeued))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_delay_schedule_grows_exponentially_with_deterministic_jitter() {
        let id = Uuid::now_v7();
        let first = retry_delay_ms(id, 1, None);
        assert!((10_000..=11_000).contains(&first));
        assert_eq!(retry_delay_ms(id, 1, None), first);

        let expected_bases = [
            30_000_u64, 120_000, 300_000, 900_000, 1_800_000, 3_600_000, 7_200_000,
        ];
        for (offset, base) in expected_bases.iter().enumerate() {
            let attempt = u32::try_from(offset + 2).unwrap();
            let delay = retry_delay_ms(id, attempt, None);
            let min = base.saturating_mul(850) / 1_000;
            let max = base.saturating_mul(1_150) / 1_000;
            assert!((min..=max).contains(&delay));
        }

        assert_eq!(retry_delay_ms(id, 2, Some(200)), MIN_RETRY_AFTER_MS);
        assert_eq!(retry_delay_ms(id, 2, Some(90_000)), 90_000);
        assert_eq!(retry_delay_ms(id, 2, Some(99_000_000)), MAX_RETRY_AFTER_MS);
    }
}
