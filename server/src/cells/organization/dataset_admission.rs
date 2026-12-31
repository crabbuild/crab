use super::*;
use crate::cells::repository::dataset_jobs::Target;

const KEY: &str = "organization/datasets/v1/preparation";
pub(crate) const WORK_MS: u64 = 300_000;
const DRAIN_MS: i64 = 60_000;
const TICKET_MS: i64 = WORK_MS as i64 + DRAIN_MS + 30_000;
const RETRY_MS: i64 = 30_000;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Ticket {
    pub organization: Uuid,
    pub generation: u64,
    pub target: Target,
    expires_at: i64,
}

impl Ticket {
    pub(crate) fn work_until(&self) -> i64 {
        self.expires_at.saturating_sub(DRAIN_MS)
    }
}

#[derive(Default, Deserialize, Serialize)]
struct Ledger {
    generation: u64,
    active: Option<Active>,
}

#[derive(Deserialize, Serialize)]
struct Active {
    ticket: Ticket,
    wake_at: i64,
}

fn ledger(context: &Transaction<'_>) -> Result<Ledger> {
    Ok(context.document(KEY)?.unwrap_or_default())
}

pub(super) fn next_wake(context: &Transaction<'_>) -> Result<Option<i64>> {
    Ok(ledger(context)?.active.map(|entry| entry.wake_at))
}

pub(in crate::cells) fn due(context: &Transaction<'_>) -> Result<Option<Ticket>> {
    let mut ledger = ledger(context)?;
    let Some(active) = ledger
        .active
        .as_mut()
        .filter(|active| active.wake_at <= context.now_ms())
    else {
        return Ok(None);
    };
    let ticket = active.ticket.clone();
    // Reconcile outside the transaction. The next alarm remains durable if
    // the Repository Cell is down or the fence reply is lost.
    active.wake_at = context.now_ms().saturating_add(RETRY_MS);
    context.put_document(KEY, &ledger)?;
    schedule_alarm(context)?;
    Ok(Some(ticket))
}

pub(crate) struct Reserve;

impl Mutation for Reserve {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 394;
    type Input = Target;
    type Output = Option<Ticket>;

    fn execute(
        context: &mut Transaction<'_>,
        target: Target,
    ) -> Result<MutationResult<Self::Output>> {
        target.key()?;
        if target.scope.repository.is_nil() || target.scope.placement_generation == 0 {
            return Err(Error::Invalid(
                "Dataset reservation has an invalid repository scope",
            ));
        }
        let mut ledger = ledger(context)?;
        if ledger.active.is_some() {
            return Ok(MutationResult::Rejected(None));
        }
        let organization = record(context)?.ok_or(Error::NotInitialized)?.id;
        let generation = ledger
            .generation
            .checked_add(1)
            .ok_or(Error::Invalid("Dataset reservation generation overflowed"))?;
        let expires_at = context.now_ms().saturating_add(TICKET_MS);
        let ticket = Ticket {
            organization,
            generation,
            target,
            expires_at,
        };
        ledger.generation = generation;
        ledger.active = Some(Active {
            ticket: ticket.clone(),
            wake_at: expires_at,
        });
        context.put_document(KEY, &ledger)?;
        schedule_alarm(context)?;
        Ok(MutationResult::Success(Some(ticket)))
    }
}

pub(crate) struct Release;

impl Mutation for Release {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 395;
    type Input = Ticket;
    type Output = ();

    fn execute(context: &mut Transaction<'_>, ticket: Ticket) -> Result<MutationResult<()>> {
        let mut ledger = ledger(context)?;
        if !ledger
            .active
            .as_ref()
            .is_some_and(|active| active.ticket == ticket)
        {
            return Ok(MutationResult::Rejected(()));
        }
        ledger.active = None;
        context.put_document(KEY, &ledger)?;
        schedule_alarm(context)?;
        Ok(MutationResult::Success(()))
    }
}

#[cfg(test)]
pub(super) struct Expire;

#[cfg(test)]
impl Mutation for Expire {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 59042;
    type Input = ();
    type Output = ();

    fn execute(context: &mut Transaction<'_>, (): ()) -> Result<MutationResult<()>> {
        let mut ledger = ledger(context)?;
        ledger.active.as_mut().unwrap().wake_at = context.now_ms();
        context.put_document(KEY, &ledger)?;
        schedule_alarm(context)?;
        Ok(MutationResult::Success(()))
    }
}
