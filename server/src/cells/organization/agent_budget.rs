//! Organization-wide Agent spend shares one authority across repositories and hosts.
use super::*;
use crate::{
    AgentOrganizationBudget,
    cells::{agents::Key, directory::IdentityKey},
};

const TOTAL: &str = "organization/agents/v1/spend";

impl AgentOrganizationBudget {
    pub(crate) fn valid(self) -> bool {
        !self.id.is_nil()
            && (1..=MAX_VERSION).contains(&self.version)
            && (1..=MAX_VERSION).contains(&self.spend_microusd)
            && (1..=self.spend_microusd).contains(&self.actor_spend_microusd)
    }
}

#[derive(Deserialize, Serialize)]
struct Ledger {
    policy: AgentOrganizationBudget,
    spent: u64,
}

// Decisions are serialized within a session. One high-water mark rejects
// stale debits and refunds even after the transport receipt has expired.
#[derive(Deserialize, Serialize)]
struct Charge {
    decision: usize,
    scope: [u8; 32],
    actual: Option<u64>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Bill {
    pub policy: AgentOrganizationBudget,
    pub key: Key,
    pub epoch: u32,
    pub actor: IdentityKey,
    pub decision: usize,
    pub maximum: u64,
    // None reserves before dispatch. Only a saved decision supplies usage.
    pub actual: Option<u64>,
}

impl Mutation for Bill {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 396;
    type Input = Self;
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, bill: Self) -> Result<MutationResult<bool>> {
        let Self {
            policy,
            key,
            epoch,
            actor,
            decision,
            maximum,
            actual,
        } = bill;
        actor.validate()?;
        if !policy.valid()
            || key.repository.is_nil()
            || key.session.is_nil()
            || decision == 0
            || maximum == 0
            || actual.is_some_and(|n| n == 0 || n > maximum)
            || record(ctx)?.is_none_or(|org| org.id != policy.id)
        {
            return Err(Error::Invalid("invalid organization Agent charge"));
        }
        let author = blake3::hash(&serde_json::to_vec(&actor)?);
        let actor_key = format!("{TOTAL}/actor/{author}");
        let head = format!("{TOTAL}/session/{}", key.session);
        let scope = *blake3::hash(&serde_json::to_vec(&(
            key,
            epoch,
            author.as_bytes(),
            policy,
            maximum,
        ))?)
        .as_bytes();
        let previous = ctx.document::<Charge>(&head)?;
        let mut ledger = ctx
            .document::<Ledger>(TOTAL)?
            .unwrap_or(Ledger { policy, spent: 0 });
        let mut spent = ctx.document::<u64>(&actor_key)?.unwrap_or_default();

        if let Some(used) = actual {
            // Settlement belongs to the original policy even if an operator
            // lowered the cap while the provider was answering.
            let old = previous
                .filter(|old| old.decision == decision && old.scope == scope)
                .ok_or(Error::RequestConflict)?;
            if let Some(saved) = old.actual {
                return if saved == used {
                    Ok(MutationResult::Success(true))
                } else {
                    Err(Error::RequestConflict)
                };
            }
            let refund = maximum - used;
            ledger.spent = ledger
                .spent
                .checked_sub(refund)
                .ok_or(Error::SchemaUnavailable)?;
            spent = spent.checked_sub(refund).ok_or(Error::SchemaUnavailable)?;
        } else {
            if policy.version < ledger.policy.version
                || (policy.version == ledger.policy.version && policy != ledger.policy)
            {
                return Err(Error::AccessDenied);
            }
            if let Some(old) = previous {
                if decision == old.decision && scope == old.scope && old.actual.is_none() {
                    return Ok(MutationResult::Success(true));
                }
                if decision <= old.decision || old.actual.is_none() {
                    return Err(Error::RequestConflict);
                }
            }
            // Persist a tighter version even when it rejects this reservation.
            // A stale host must not be able to continue under the old ceiling.
            ledger.policy = policy;
            if maximum > policy.spend_microusd.saturating_sub(ledger.spent)
                || maximum > policy.actor_spend_microusd.saturating_sub(spent)
            {
                ctx.put_document(TOTAL, &ledger)?;
                return Ok(MutationResult::Success(false));
            }
            ledger.spent += maximum;
            spent += maximum;
        }
        ctx.put_document(TOTAL, &ledger)?;
        ctx.put_document(&actor_key, &spent)?;
        ctx.put_document(
            &head,
            &Charge {
                decision,
                scope,
                actual,
            },
        )?;
        Ok(MutationResult::Success(true))
    }
}

#[cfg(test)]
#[path = "agent_budget_tests.rs"]
mod tests;
