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
            Bootstrap::ID
                | credentials::policy::SetPersonalPolicy::ID
                | credentials::personal::AuthorizeCredential::ID
                | credentials::personal::RevokeCredentialAuthorization::ID
                | credentials::personal::RevokeCredentialAuthorizationAsAdministrator::ID
                | SetAccount::ID
                | connections::SetDraft::ID
                | availability::Set::ID
                | connections::qualification::RecordTest::ID
                | sso::policy::SetPolicy::ID
                | connections::runtime::ApproveConnection::ID
                | connections::runtime::DisableConnection::ID
                | sso::authorizations::AuthorizeSession::ID
                | sso::authorizations::RevokeAuthorization::ID
                | sso::source::RevokeSource::ID,
            true
        ) | (
            Get::ID
                | credentials::policy::GetPersonalPolicy::ID
                | credentials::GetCredentialCandidate::ID
                | credentials::ValidateCredentialCandidate::ID
                | credentials::personal::GetCredentialAuthorization::ID
                | credentials::personal::CheckCredentialAuthorization::ID
                | credentials::personal::GetCredentialAuthorizationResult::ID
                | credentials::personal::ListCredentialAuthorizations::ID
                | GetAccount::ID
                | GetEligibility::ID
                | ListAudit::ID
                | connections::GetDraft::ID
                | connections::qualification::GetTestCandidate::ID
                | connections::qualification::GetStatus::ID
                | connections::qualification::GetTestReceipt::ID
                | sso::policy::GetPolicy::ID
                | connections::runtime::GetConnectionLifecycle::ID
                | connections::runtime::GetRuntime::ID
                | sso::GetSsoCandidate::ID
                | sso::authorizations::CheckSessionAuthorization::ID
                | sso::authorizations::GetSessionAuthorization::ID
                | sso::authorizations::GetAuthorizationResult::ID
                | sso::ValidateCandidate::ID
                | sso::source::ListSourceAudit::ID
                | sso::ListSsoConnections::ID,
            false
        ) | (availability::Get::ID, false)
    );
    #[cfg(test)]
    let known = known || mutation && operation == availability::tests::SeedRetained::ID;
    if !known {
        return Err(Error::Invalid("unknown tenant operation"));
    }
    if !mutation && operation == connections::runtime::GetRuntime::ID {
        // This internal metadata read never grants an account or resource role.
        return Ok(());
    }
    if mutation && operation == sso::source::RevokeSource::ID {
        let input = serde_json::from_value(input.clone())?;
        return sso::source::admit(context, &input);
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
    if !mutation && operation == GetEligibility::ID {
        // Trusted admission supplies the credential's account. This query
        // returns only that account's eligibility; administration stays separate.
        return Ok(());
    }
    if mutation && operation == credentials::personal::AuthorizeCredential::ID {
        return credentials::personal::admit(context, &serde_json::from_value(input.clone())?);
    }
    if mutation && operation == credentials::personal::RevokeCredentialAuthorization::ID {
        return credentials::personal::admit_revoke(
            context,
            &serde_json::from_value(input.clone())?,
        );
    }
    if !mutation && operation == credentials::ValidateCredentialCandidate::ID {
        return credentials::admit_validate(context, input);
    }
    if !mutation && operation == credentials::GetCredentialCandidate::ID {
        return credentials::admit_candidate(context, input);
    }
    if !mutation
        && matches!(
            operation,
            credentials::personal::GetCredentialAuthorization::ID
                | credentials::personal::CheckCredentialAuthorization::ID
        )
    {
        return Ok(());
    }
    if !mutation
        && matches!(
            operation,
            credentials::personal::GetCredentialAuthorizationResult::ID
                | credentials::personal::ListCredentialAuthorizations::ID
        )
    {
        #[derive(Deserialize)]
        struct AccountScope {
            actor: Uuid,
            account: Uuid,
        }
        let scope: AccountScope = serde_json::from_value(input.clone())?;
        return credentials::personal::admit_account(context, scope.actor, scope.account);
    }
    if mutation && operation == sso::authorizations::AuthorizeSession::ID {
        return sso::authorizations::admit(context, &serde_json::from_value(input.clone())?);
    }
    if mutation && operation == sso::authorizations::RevokeAuthorization::ID {
        return sso::authorizations::admit_revoke(context, &serde_json::from_value(input.clone())?);
    }
    if !mutation && operation == sso::authorizations::GetAuthorizationResult::ID {
        return sso::authorizations::admit_result(context, &serde_json::from_value(input.clone())?);
    }
    if !mutation
        && matches!(
            operation,
            sso::authorizations::CheckSessionAuthorization::ID
                | sso::authorizations::GetSessionAuthorization::ID
        )
    {
        return Ok(());
    }
    if !mutation
        && matches!(
            operation,
            sso::GetSsoCandidate::ID | sso::ListSsoConnections::ID
        )
    {
        return sso::member(context, actor.actor).map(|_| ());
    }
    if !mutation && operation == sso::ValidateCandidate::ID {
        let captured: sso::CandidateCheck = serde_json::from_value(input.clone())?;
        if captured.actor != captured.candidate.parent.account
            || account(context, captured.actor)?.is_none()
        {
            return Err(Error::AccessDenied);
        }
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
    if mutation
        && matches!(
            operation,
            sso::policy::SetPolicy::ID
                | credentials::policy::SetPersonalPolicy::ID
                | credentials::personal::RevokeCredentialAuthorizationAsAdministrator::ID
                | connections::runtime::ApproveConnection::ID
                | connections::runtime::DisableConnection::ID
        )
    {
        #[derive(Deserialize)]
        struct Pins {
            actor: Uuid,
            expected_operator_version: u64,
            expected_operator_incarnation: u64,
        }
        let pins: Pins = serde_json::from_value(input.clone())?;
        sso::admin_pins(
            context,
            pins.actor,
            pins.expected_operator_version,
            pins.expected_operator_incarnation,
        )?;
    }
    if mutation && operation == connections::qualification::RecordTest::ID {
        connections::qualification::authorize(context, input)?;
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
        credentials::policy::GetPersonalPolicy::ID => {
            invoke_read::<credentials::policy::GetPersonalPolicy>(context, input)
        }
        credentials::ValidateCredentialCandidate::ID => {
            invoke_read::<credentials::ValidateCredentialCandidate>(context, input)
        }
        credentials::GetCredentialCandidate::ID => {
            invoke_read::<credentials::GetCredentialCandidate>(context, input)
        }
        credentials::personal::GetCredentialAuthorization::ID => {
            invoke_read::<credentials::personal::GetCredentialAuthorization>(context, input)
        }
        credentials::personal::CheckCredentialAuthorization::ID => {
            invoke_read::<credentials::personal::CheckCredentialAuthorization>(context, input)
        }
        credentials::personal::GetCredentialAuthorizationResult::ID => {
            invoke_read::<credentials::personal::GetCredentialAuthorizationResult>(context, input)
        }
        credentials::personal::ListCredentialAuthorizations::ID => {
            invoke_read::<credentials::personal::ListCredentialAuthorizations>(context, input)
        }
        sso::policy::GetPolicy::ID => invoke_read::<sso::policy::GetPolicy>(context, input),
        connections::runtime::GetConnectionLifecycle::ID => {
            invoke_read::<connections::runtime::GetConnectionLifecycle>(context, input)
        }
        connections::runtime::GetRuntime::ID => {
            invoke_read::<connections::runtime::GetRuntime>(context, input)
        }
        sso::GetSsoCandidate::ID => invoke_read::<sso::GetSsoCandidate>(context, input),
        sso::authorizations::GetSessionAuthorization::ID => {
            invoke_read::<sso::authorizations::GetSessionAuthorization>(context, input)
        }
        sso::authorizations::CheckSessionAuthorization::ID => {
            invoke_read::<sso::authorizations::CheckSessionAuthorization>(context, input)
        }
        sso::authorizations::GetAuthorizationResult::ID => {
            invoke_read::<sso::authorizations::GetAuthorizationResult>(context, input)
        }
        sso::ValidateCandidate::ID => invoke_read::<sso::ValidateCandidate>(context, input),
        sso::source::ListSourceAudit::ID => {
            invoke_read::<sso::source::ListSourceAudit>(context, input)
        }
        sso::ListSsoConnections::ID => invoke_read::<sso::ListSsoConnections>(context, input),
        connections::qualification::GetTestCandidate::ID => {
            invoke_read::<connections::qualification::GetTestCandidate>(context, input)
        }
        connections::qualification::GetStatus::ID => {
            invoke_read::<connections::qualification::GetStatus>(context, input)
        }
        connections::qualification::GetTestReceipt::ID => {
            invoke_read::<connections::qualification::GetTestReceipt>(context, input)
        }
        connections::GetDraft::ID => invoke_read::<connections::GetDraft>(context, input),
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
        credentials::policy::SetPersonalPolicy::ID => {
            invoke_mutation::<credentials::policy::SetPersonalPolicy>(context, input)
        }
        credentials::personal::AuthorizeCredential::ID => {
            invoke_mutation::<credentials::personal::AuthorizeCredential>(context, input)
        }
        credentials::personal::RevokeCredentialAuthorizationAsAdministrator::ID => {
            invoke_mutation::<credentials::personal::RevokeCredentialAuthorizationAsAdministrator>(
                context, input,
            )
        }
        credentials::personal::RevokeCredentialAuthorization::ID => {
            invoke_mutation::<credentials::personal::RevokeCredentialAuthorization>(context, input)
        }
        sso::policy::SetPolicy::ID => invoke_mutation::<sso::policy::SetPolicy>(context, input),
        connections::runtime::ApproveConnection::ID => {
            invoke_mutation::<connections::runtime::ApproveConnection>(context, input)
        }
        connections::runtime::DisableConnection::ID => {
            invoke_mutation::<connections::runtime::DisableConnection>(context, input)
        }
        sso::authorizations::AuthorizeSession::ID => {
            invoke_mutation::<sso::authorizations::AuthorizeSession>(context, input)
        }
        sso::authorizations::RevokeAuthorization::ID => {
            invoke_mutation::<sso::authorizations::RevokeAuthorization>(context, input)
        }
        sso::source::RevokeSource::ID => {
            invoke_mutation::<sso::source::RevokeSource>(context, input)
        }
        #[cfg(test)]
        availability::tests::SeedRetained::ID => {
            invoke_mutation::<availability::tests::SeedRetained>(context, input)
        }
        connections::qualification::RecordTest::ID => {
            invoke_mutation::<connections::qualification::RecordTest>(context, input)
        }
        connections::SetDraft::ID => invoke_mutation::<connections::SetDraft>(context, input),
        Bootstrap::ID => invoke_mutation::<Bootstrap>(context, input),
        SetAccount::ID => invoke_mutation::<SetAccount>(context, input),
        availability::Set::ID => invoke_mutation::<availability::Set>(context, input),
        _ => Err(Error::Invalid("unknown tenant command")),
    }
}
