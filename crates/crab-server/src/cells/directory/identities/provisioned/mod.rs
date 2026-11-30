use super::*;

const REGISTRATIONS: &str = "directory/v1/provisioned-identity-registrations/";

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProvisioningInput {
    pub identity: Identity,
    pub expected_preparation: [u8; 32],
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ProvisioningOutcome {
    Applied(Binding),
    SourceNotPrepared,
    SourceChanged,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Registration {
    binding: Binding,
    preparation: [u8; 32],
    created_at_ms: u64,
}

/// Enroll an original-connector identity without requiring browser login activation.
///
/// The authenticated connector must qualify its immutable lifecycle namespace
/// before calling. Managed activity is separate from binding activation; existing
/// inactive bindings remain reserved and are returned unchanged. Historical
/// native receipts are registration facts, not current login authority; callers
/// must freshly check a binding before using its active status.
pub(crate) struct RegisterProvisioned;
impl Mutation for RegisterProvisioned {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 48;
    type Input = ProvisioningInput;
    type Output = ProvisioningOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        valid_id(input.identity.connection)?;
        input.identity.identity.validate()?;
        let Some(source) = preparation::Status::execute(context, ())? else {
            return Ok(MutationResult::Rejected(
                ProvisioningOutcome::SourceNotPrepared,
            ));
        };
        if !source.complete {
            return Ok(MutationResult::Rejected(
                ProvisioningOutcome::SourceNotPrepared,
            ));
        }
        let digest = source.completed_digest()?;
        if digest != input.expected_preparation
            || input.identity.connection != source.connection
            || input.identity.identity.issuer != source.client.issuer()
        {
            return Ok(MutationResult::Rejected(ProvisioningOutcome::SourceChanged));
        }
        let Some(draft) = connections::platform::GetDraft::execute(context, source.connection)?
        else {
            return Ok(MutationResult::Rejected(ProvisioningOutcome::SourceChanged));
        };
        if draft.client != source.client || draft.version < source.connection_version {
            return Ok(MutationResult::Rejected(ProvisioningOutcome::SourceChanged));
        }
        let (binding, created) = resolve_platform_binding(context, input.identity)?;
        if created {
            context.put_document(
                &format!("{REGISTRATIONS}{}", binding.id),
                &Registration {
                    binding: binding.clone(),
                    preparation: digest,
                    created_at_ms: u64::try_from(context.now_ms())
                        .map_err(|_| Error::Invalid("Directory clock is negative"))?,
                },
            )?;
            advance(context)?;
        }
        Ok(MutationResult::Success(ProvisioningOutcome::Applied(
            binding,
        )))
    }
}

#[cfg(test)]
mod tests;
