use super::*;
use crate::cells::directory::connections::platform::lifecycle::GetRuntime;

const REGISTRATIONS: &str = "directory/v1/verified-login-registrations/";

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Input {
    pub identity: Identity,
    pub expected_connection: [u8; 32],
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Applied(Binding),
    ConnectionChanged,
    SourceNotPrepared,
    Inactive,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Registration {
    binding: Binding,
    connection: [u8; 32],
    created_at_ms: u64,
}

/// Resolve a provider-verified platform login to its fixed account binding.
///
/// The trusted HTTP provider driver must verify the OAuth response before this
/// command; connection-test callbacks must never enroll an account.
/// Historical native receipts can replay after disable; credential issuance must
/// recheck the current connection and binding independently of this response.
pub(crate) struct RegisterVerified;
impl Mutation for RegisterVerified {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 47;
    type Input = Input;
    type Output = Outcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        valid_id(input.identity.connection)?;
        input.identity.identity.validate()?;
        let Some(runtime) = GetRuntime::execute(context, input.identity.connection)? else {
            return Ok(MutationResult::Rejected(Outcome::ConnectionChanged));
        };
        if runtime.owner != connections::Owner::Platform
            || runtime.digest()? != input.expected_connection
            || runtime.evidence.client.issuer() != input.identity.identity.issuer
        {
            return Ok(MutationResult::Rejected(Outcome::ConnectionChanged));
        }
        let Some(source) = preparation::Status::execute(context, ())? else {
            return Ok(MutationResult::Rejected(Outcome::SourceNotPrepared));
        };
        let source_draft = connections::platform::GetDraft::execute(context, source.connection)?;
        if !source.complete || source_draft.is_none_or(|draft| draft.client != source.client) {
            return Ok(MutationResult::Rejected(Outcome::SourceNotPrepared));
        }
        let (binding, created) = resolve_platform_binding(context, input.identity)?;
        if !binding.active {
            return Ok(MutationResult::Rejected(Outcome::Inactive));
        }
        if !created {
            return Ok(MutationResult::Success(Outcome::Applied(binding)));
        }
        context.put_document(
            &format!("{REGISTRATIONS}{}", binding.id),
            &Registration {
                binding: binding.clone(),
                connection: input.expected_connection,
                created_at_ms: u64::try_from(context.now_ms())
                    .map_err(|_| Error::Invalid("Directory clock is negative"))?,
            },
        )?;
        advance(context)?;
        Ok(MutationResult::Success(Outcome::Applied(binding)))
    }
}

#[cfg(test)]
mod tests;
