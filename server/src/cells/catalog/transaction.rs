//! Durable decisions for changes that span catalog authorities.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::{Partition, advance, bump_revision, snapshot};
use crate::cells::{
    Error, Result,
    application::{Mutation, MutationResult, Read, Transaction, invoke_mutation, invoke_read},
};

pub(crate) const ROW_SHARDS: u16 = 16;
pub(crate) const INDEX_SHARDS: u16 = 64;
pub(crate) const WINDOW_MS: i64 = 30_000;
const RETRY_MS: i64 = 1_000;
const HEAD: &str = "catalog/v2/head";
const PREPARED: &str = "catalog/v2/prepared";
const SWEEP_CURSOR: &str = "catalog/v2/sweep-cursor";

impl Partition {
    pub(crate) fn rows(repository: Uuid) -> Self {
        Self::Rows(1 + index("crab catalog rows v2", repository.as_bytes(), ROW_SHARDS))
    }

    pub(crate) fn names(name: &str) -> Self {
        Self::Names(index(
            "crab catalog names v2",
            name.as_bytes(),
            INDEX_SHARDS,
        ))
    }

    pub(crate) fn prefixes(prefix: &str) -> Self {
        let root = prefix.split('/').next().unwrap_or_default();
        Self::Prefixes(index(
            "crab catalog prefixes v2",
            root.as_bytes(),
            INDEX_SHARDS,
        ))
    }

    pub(crate) fn decision(id: Uuid) -> Self {
        Self::Decisions(index(
            "crab catalog decisions v2",
            id.as_bytes(),
            INDEX_SHARDS,
        ))
    }
}

fn index(domain: &str, key: &[u8], shards: u16) -> u16 {
    let digest = blake3::derive_key(domain, key);
    u16::from_be_bytes([digest[0], digest[1]]) % shards
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Head {
    pub(crate) generation: u64,
    pub(crate) changes: u64,
    pub(crate) pages: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Write {
    pub(crate) expected: u64,
    pub(crate) next: Option<Head>,
    // Transport only. Prepared records retain digests, never a duplicate page body.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) inline: Vec<snapshot::Page>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Commit {
    pub(crate) id: Uuid,
    pub(crate) expires_at_ms: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Prepared {
    pub(crate) commit: Commit,
    pub(crate) write: Write,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct View {
    pub(crate) head: Head,
    pub(crate) prepared: Option<Prepared>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) enum Outcome {
    Pending,
    Committed,
    Aborted,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub(crate) enum DecideInput {
    Begin(Commit),
    Commit(Commit),
    Abort(Commit),
    Expire(Commit),
}

impl DecideInput {
    fn commit(self) -> Commit {
        match self {
            Self::Begin(value) | Self::Commit(value) | Self::Abort(value) | Self::Expire(value) => {
                value
            }
        }
    }
}

#[derive(Deserialize, Serialize)]
struct Decision {
    commit: Commit,
    outcome: Outcome,
}

fn decision_key(id: Uuid) -> String {
    format!("catalog/v2/transaction/{id}")
}

fn decision(context: &Transaction<'_>, commit: Commit) -> Result<Option<Outcome>> {
    let Some(saved) = context.document::<Decision>(&decision_key(commit.id))? else {
        return Ok(None);
    };
    if saved.commit != commit {
        return Err(Error::Invalid("catalog transaction identity differs"));
    }
    Ok(Some(saved.outcome))
}

fn view(context: &Transaction<'_>) -> Result<View> {
    Ok(View {
        head: context.document(HEAD)?.unwrap_or_default(),
        prepared: context.document(PREPARED)?,
    })
}

fn stage_write(
    context: &mut Transaction<'_>,
    head: &Head,
    input: &Write,
    inline: Vec<snapshot::Page>,
) -> Result<bool> {
    if head.generation != input.expected {
        return Ok(false);
    }
    if !inline.is_empty() && input.next.is_none() {
        return Err(Error::Invalid("catalog guard cannot stage pages"));
    }
    if let Some(next) = &input.next {
        if next.generation != advance(head.generation)?
            || !(head.changes..=advance(head.changes)?).contains(&next.changes)
            || next.pages.len() > snapshot::MAX_PAGES
        {
            return Err(Error::Invalid("catalog partition generation is invalid"));
        }
        if !inline.is_empty() {
            if inline.iter().any(|page| !next.pages.contains(&page.digest)) {
                return Err(Error::Invalid("unreferenced inline catalog page"));
            }
            let staged = snapshot::StagedPages {
                shard: 0,
                staged_from: Some(input.expected),
                pages: inline,
            };
            if let MutationResult::Rejected(()) = snapshot::PutPages::execute(context, staged)? {
                return Ok(false);
            }
        }
        for digest in &next.pages {
            if context
                .document::<String>(&snapshot::page_path(digest)?)?
                .is_none()
            {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn install(context: &Transaction<'_>, head: &Head) -> Result<()> {
    context.put_document(HEAD, head)?;
    context.delete_document(SWEEP_CURSOR)?;
    rearm(context)
}

fn rearm(context: &Transaction<'_>) -> Result<()> {
    context.set_alarm(Some(context.now_ms().saturating_add(RETRY_MS)))
}

pub(crate) struct ReadView;

impl Read for ReadView {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 10;
    type Input = ();
    type Output = View;

    fn execute(context: &mut Transaction<'_>, (): ()) -> Result<View> {
        view(context)
    }
}

pub(crate) struct ReadDecision;

impl Read for ReadDecision {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 11;
    type Input = Commit;
    type Output = Option<Outcome>;

    fn execute(context: &mut Transaction<'_>, commit: Commit) -> Result<Self::Output> {
        decision(context, commit)
    }
}

pub(crate) struct Decide;

impl Mutation for Decide {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 10;
    type Input = DecideInput;
    type Output = Outcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: DecideInput,
    ) -> Result<MutationResult<Outcome>> {
        let commit = input.commit();
        let now = context.now_ms();
        let saved = decision(context, commit)?;
        let outcome = match (saved, input) {
            (None, DecideInput::Begin(_))
                if (now..=now.saturating_add(WINDOW_MS * 2)).contains(&commit.expires_at_ms) =>
            {
                Outcome::Pending
            }
            (Some(Outcome::Pending), DecideInput::Commit(_)) if now < commit.expires_at_ms => {
                Outcome::Committed
            }
            (Some(Outcome::Pending), DecideInput::Abort(_)) => Outcome::Aborted,
            (Some(Outcome::Pending), _) if now >= commit.expires_at_ms => Outcome::Aborted,
            (Some(outcome), _) => return Ok(MutationResult::Success(outcome)),
            (None, _) => return Err(Error::Invalid("catalog transaction did not begin")),
        };
        context.put_document(&decision_key(commit.id), &Decision { commit, outcome })?;
        bump_revision(context)?;
        Ok(MutationResult::Success(outcome))
    }
}

pub(crate) struct Save;

impl Mutation for Save {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 11;
    type Input = Write;
    type Output = bool;

    fn execute(context: &mut Transaction<'_>, mut input: Write) -> Result<MutationResult<bool>> {
        let state = view(context)?;
        let inline = std::mem::take(&mut input.inline);
        if state.prepared.is_some() || !stage_write(context, &state.head, &input, inline)? {
            return Ok(MutationResult::Rejected(false));
        }
        if let Some(head) = &input.next {
            install(context, head)?;
            bump_revision(context)?;
        }
        Ok(MutationResult::Success(true))
    }
}

pub(crate) struct Prepare;

impl Mutation for Prepare {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 12;
    type Input = Prepared;
    type Output = bool;

    fn execute(context: &mut Transaction<'_>, mut input: Prepared) -> Result<MutationResult<bool>> {
        let state = view(context)?;
        let inline = std::mem::take(&mut input.write.inline);
        if let Some(pending) = state.prepared {
            return Ok(if pending == input {
                MutationResult::Success(true)
            } else {
                MutationResult::Rejected(false)
            });
        }
        if input.commit.id.is_nil()
            || context.now_ms() >= input.commit.expires_at_ms
            || !stage_write(context, &state.head, &input.write, inline)?
        {
            return Ok(MutationResult::Rejected(false));
        }
        context.put_document(PREPARED, &input)?;
        // A prepared value needs a recovering participant even if the
        // caller vanishes before returning from this command.
        rearm(context)?;
        Ok(MutationResult::Success(true))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Resolution {
    pub(crate) commit: Commit,
    pub(crate) outcome: Outcome,
}

pub(in crate::cells) fn settle(context: &Transaction<'_>, input: Resolution) -> Result<()> {
    let Some(pending) = context.document::<Prepared>(PREPARED)? else {
        return Ok(());
    };
    if pending.commit != input.commit || input.outcome == Outcome::Pending {
        return Ok(());
    }
    if input.outcome == Outcome::Committed
        && let Some(head) = &pending.write.next
    {
        install(context, head)?;
        bump_revision(context)?;
    }
    context.delete_document(PREPARED)?;
    rearm(context)
}

pub(crate) struct Settle;

impl Mutation for Settle {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 13;
    type Input = Resolution;
    type Output = ();

    fn execute(context: &mut Transaction<'_>, input: Resolution) -> Result<MutationResult<()>> {
        settle(context, input)?;
        Ok(MutationResult::Success(()))
    }
}

pub(in crate::cells) fn alarm_work(context: &mut Transaction<'_>) -> Result<Option<Commit>> {
    let state = view(context)?;
    if let Some(prepared) = state.prepared {
        rearm(context)?;
        return Ok(Some(prepared.commit));
    }
    if state.head.generation == 0 {
        context.set_alarm(None)?;
        return Ok(None);
    }
    // The generation check also blocks late staged pages behind this
    // cursor. Audit pages live under separate Snapshot addresses.
    let work = snapshot::Sweep {
        shard: 0,
        revision: state.head.generation,
        retained: state.head.pages,
        after: context.document(SWEEP_CURSOR)?,
    };
    let MutationResult::Success(next) = snapshot::SweepPages::execute(context, work)? else {
        return Err(Error::Invalid("catalog page sweep did not complete"));
    };
    if let Some(next) = next {
        context.put_document(SWEEP_CURSOR, &next)?;
        rearm(context)?;
    } else {
        context.delete_document(SWEEP_CURSOR)?;
        context.set_alarm(None)?;
    }
    Ok(None)
}

pub(super) fn dispatch_read(
    context: &mut Transaction<'_>,
    partition: Partition,
    operation: u32,
    input: Value,
) -> Result<Value> {
    if matches!(partition, Partition::Decisions(_)) {
        let commit: Commit = serde_json::from_value(input)?;
        if operation != ReadDecision::ID || partition != Partition::decision(commit.id) {
            return Err(Error::Invalid(
                "catalog decision read belongs to another authority",
            ));
        }
        return Ok(serde_json::to_value(ReadDecision::execute(
            context, commit,
        )?)?);
    }
    match operation {
        ReadView::ID => invoke_read::<ReadView>(context, input),
        snapshot::ReadPages::ID => invoke_read::<snapshot::ReadPages>(context, input),
        _ => Err(Error::Invalid("unknown catalog partition read")),
    }
}

pub(super) fn dispatch_mutation(
    context: &mut Transaction<'_>,
    partition: Partition,
    operation: u32,
    input: Value,
) -> Result<MutationResult<Value>> {
    if matches!(partition, Partition::Decisions(_)) {
        let decision: DecideInput = serde_json::from_value(input.clone())?;
        if operation != Decide::ID
            || decision.commit().id.is_nil()
            || partition != Partition::decision(decision.commit().id)
        {
            return Err(Error::Invalid(
                "catalog decision write belongs to another authority",
            ));
        }
        return invoke_mutation::<Decide>(context, input);
    }
    match operation {
        Save::ID => invoke_mutation::<Save>(context, input),
        Prepare::ID => invoke_mutation::<Prepare>(context, input),
        Settle::ID => invoke_mutation::<Settle>(context, input),
        snapshot::PutPages::ID => invoke_mutation::<snapshot::PutPages>(context, input),
        _ => Err(Error::Invalid("unknown catalog partition write")),
    }
}
