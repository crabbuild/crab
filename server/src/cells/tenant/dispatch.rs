use super::*;
use crate::cells::OperationId;
use serde_json::Value;

pub(in crate::cells) fn authorize(
    context: &Transaction<'_>,
    operation: u32,
    mutation: bool,
    input: &Value,
) -> Result<()> {
    let known = matches!(
        (operation, mutation),
        (
            sso::Update::ID
                | sso::Authorize::ID
                | approvals::Set::ID
                | Bootstrap::ID
                | SetAccount::ID
                | availability::Set::ID,
            true
        ) | (
            Get::ID
                | GetAccount::ID
                | approvals::Check::ID
                | sso::Select::ID
                | sso::Admit::ID
                | GetEligibility::ID
                | ListAudit::ID
                | availability::Get::ID,
            false
        )
    );
    #[cfg(test)]
    let known = known || mutation && operation == availability::SeedRetained::ID;
    if !known {
        return Err(Error::Invalid("unknown tenant operation"));
    }
    if !mutation && operation == availability::Get::ID {
        // Trusted service admission receives only the tenant stop bit.
        return Ok(());
    }
    #[derive(Deserialize)]
    struct Actor {
        actor: Uuid,
    }
    let actor: Actor = serde_json::from_value(input.clone())?;
    valid_actor(actor.actor)?;
    if (mutation && operation == sso::Authorize::ID)
        || (!mutation
            && matches!(
                operation,
                sso::Admit::ID | sso::Select::ID | GetEligibility::ID | approvals::Check::ID
            ))
    {
        // Trusted admission supplies the credential's account. This query
        // returns only that account's eligibility; administration stays separate.
        return Ok(());
    }
    // Only private management exposes bootstrap. Public account creation must
    // never let a caller claim an uninitialized tenant's first administrator.
    if mutation && operation == Bootstrap::ID && record(context)?.is_none() {
        return Ok(());
    }
    // Current authority precedes transport receipt replay. A removed admin
    // cannot recover another account's privileged state through an old command.
    if !account(context, actor.actor)?
        .is_some_and(|account| account.active && account.administrator)
    {
        return Err(Error::AccessDenied);
    }
    Ok(())
}

// Authorization also selects by operation ID. Overlap must fail compilation,
// otherwise a narrow eligibility exception could admit an administrative read.
crate::cells::operation::dispatch! {
    Read dispatch_read, "unknown tenant query";
    approvals::Check => "tenant.approvals.check",
    sso::Select => "tenant.sso.select",
    sso::Admit => "tenant.sso.admit",
    Get => "tenant.get",
    GetAccount => "tenant.get_account",
    GetEligibility => "tenant.get_eligibility",
    availability::Get => "tenant.availability.get",
    ListAudit => "tenant.list_audit",
}

crate::cells::operation::dispatch! {
    Mutation dispatch_mutation, "unknown tenant command";
    #[cfg(test)]
    availability::SeedRetained => "tenant.availability.seed_retained",
    approvals::Set => "tenant.approvals.set",
    sso::Update => "tenant.sso.update",
    sso::Authorize => "tenant.sso.authorize",
    Bootstrap => "tenant.bootstrap",
    SetAccount => "tenant.set_account",
    availability::Set => "tenant.availability.set",
}
