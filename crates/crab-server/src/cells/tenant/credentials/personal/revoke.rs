use super::*;
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RevokeInput {
    pub actor: Uuid,
    pub authorization: Uuid,
    pub expected_version: u64,
    pub reason: String,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RevokeReceipt {
    input: RevokeInput,
    output: Revocation,
}
pub(in crate::cells::tenant) fn admit_revoke(
    context: &Transaction<'_>,
    input: &RevokeInput,
) -> Result<()> {
    let actor = account(context, input.actor)?.ok_or(Error::AccessDenied)?;
    let saved = record(context, input.authorization)?.ok_or(Error::AccessDenied)?;
    if saved.input.actor != input.actor && !(actor.active && actor.administrator) {
        return Err(Error::AccessDenied);
    }
    Ok(())
}
pub(crate) struct RevokeCredentialAuthorization;
impl Mutation for RevokeCredentialAuthorization {
    const CLASS: &'static str = super::super::super::CLASS;
    const ID: u32 = 14;
    type Input = RevokeInput;
    type Output = Change<Revocation>;
    fn execute(
        context: &mut Transaction<'_>,
        input: RevokeInput,
    ) -> Result<MutationResult<Self::Output>> {
        remove(context, input)
    }
}

fn remove(
    context: &mut Transaction<'_>,
    input: RevokeInput,
) -> Result<MutationResult<Change<Revocation>>> {
    admit_revoke(context, &input)?;
    reason(&input.reason)?;
    let key = format!(
        "{CHANGES}{}/{:016x}",
        input.authorization, input.expected_version
    );
    if let Some(receipt) = context.document::<RevokeReceipt>(&key)? {
        if receipt.input != input {
            return Err(Error::RequestConflict);
        }
        return Ok(MutationResult::Success(Change::Applied(receipt.output)));
    }
    let mut revoked = revocation(context, input.authorization)?;
    if revoked.revision != input.expected_version {
        return Ok(MutationResult::Rejected(Change::Conflict));
    }
    if revoked.revoked {
        return Ok(MutationResult::Success(Change::Applied(revoked)));
    }
    if revoked.revision == MAX_VERSION {
        return Err(Error::Invalid(
            "Personal credential revocation revision exhausted",
        ));
    }
    let saved = record(context, input.authorization)?.ok_or(Error::Invalid(
        "Revoked personal credential approval is missing",
    ))?;
    if let Some(mut current) = pointer(
        context,
        saved.input.actor,
        saved.input.candidate.credential.credential,
    )? && current.current == input.authorization
        && current.revision < MAX_VERSION
    {
        // Retire captured successors too. At the limit none can issue,
        // so pointer exhaustion must never prevent removing authority.
        current.revision += 1;
        context.put_document(&pointer_key(current.account, current.credential), &current)?;
    }
    revoked.revision += 1;
    revoked.revoked = true;
    revoked.actor = input.actor;
    revoked.reason = input.reason.clone();
    revoked.created_at_ms =
        u64::try_from(context.now_ms()).map_err(|_| Error::Invalid("Tenant clock is negative"))?;
    context.put_document(&format!("{REVOCATIONS}{}", input.authorization), &revoked)?;
    context.put_document(
        &key,
        &RevokeReceipt {
            input: input.clone(),
            output: revoked.clone(),
        },
    )?;
    advance(
        context,
        input.actor,
        Action::PersonalCredentialAuthorizationRevoked {
            authorization: input.authorization,
            reason: input.reason,
        },
    )?;
    Ok(MutationResult::Success(Change::Applied(revoked)))
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct AdministratorRevokeInput {
    pub actor: Uuid,
    pub authorization: Uuid,
    pub expected_version: u64,
    pub expected_operator_version: u64,
    pub expected_operator_incarnation: u64,
    pub reason: String,
}

pub(crate) struct RevokeCredentialAuthorizationAsAdministrator;
impl Mutation for RevokeCredentialAuthorizationAsAdministrator {
    const CLASS: &'static str = super::super::super::CLASS;
    const ID: u32 = 15;
    type Input = AdministratorRevokeInput;
    type Output = Change<Revocation>;
    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        // Private removal must not degrade to the inactive-owner exception.
        // Dispatch repeats these pins before even a transport receipt replay.
        sso::admin_pins(
            context,
            input.actor,
            input.expected_operator_version,
            input.expected_operator_incarnation,
        )?;
        remove(
            context,
            RevokeInput {
                actor: input.actor,
                authorization: input.authorization,
                expected_version: input.expected_version,
                reason: input.reason,
            },
        )
    }
}
