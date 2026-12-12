use super::*;
use crate::cells::application::{invoke_mutation, invoke_read};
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
    let known = known || mutation && operation == availability::tests::SeedRetained::ID;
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
#[deny(unreachable_patterns)]
pub(in crate::cells) fn dispatch_read(
    context: &mut Transaction<'_>,
    operation: u32,
    input: Value,
) -> Result<Value> {
    match operation {
        approvals::Check::ID => invoke_read::<approvals::Check>(context, input),
        sso::Select::ID => invoke_read::<sso::Select>(context, input),
        sso::Admit::ID => invoke_read::<sso::Admit>(context, input),
        Get::ID => invoke_read::<Get>(context, input),
        GetAccount::ID => invoke_read::<GetAccount>(context, input),
        GetEligibility::ID => invoke_read::<GetEligibility>(context, input),
        availability::Get::ID => invoke_read::<availability::Get>(context, input),
        ListAudit::ID => invoke_read::<ListAudit>(context, input),
        _ => Err(Error::Invalid("unknown tenant query")),
    }
}

#[deny(unreachable_patterns)]
pub(in crate::cells) fn dispatch_mutation(
    context: &mut Transaction<'_>,
    operation: u32,
    input: Value,
) -> Result<MutationResult<Value>> {
    match operation {
        #[cfg(test)]
        availability::tests::SeedRetained::ID => {
            invoke_mutation::<availability::tests::SeedRetained>(context, input)
        }
        approvals::Set::ID => invoke_mutation::<approvals::Set>(context, input),
        sso::Update::ID => invoke_mutation::<sso::Update>(context, input),
        sso::Authorize::ID => invoke_mutation::<sso::Authorize>(context, input),
        Bootstrap::ID => invoke_mutation::<Bootstrap>(context, input),
        SetAccount::ID => invoke_mutation::<SetAccount>(context, input),
        availability::Set::ID => invoke_mutation::<availability::Set>(context, input),
        _ => Err(Error::Invalid("unknown tenant command")),
    }
}
