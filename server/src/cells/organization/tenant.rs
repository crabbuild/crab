use super::*;

const BINDING: &str = "organization/v1/tenant";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    pub tenant: Uuid,
    pub actor: Uuid,
    pub created_at_ms: u64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BindInput {
    pub actor: Uuid,
    pub tenant: Uuid,
}

pub(crate) struct GetBinding;

impl Read for GetBinding {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 101;
    type Input = ();
    type Output = Option<Binding>;

    fn execute(context: &mut Transaction<'_>, _: ()) -> Result<Self::Output> {
        context.document(BINDING)
    }
}

pub(crate) struct Bind;

impl Mutation for Bind {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 101;
    type Input = BindInput;
    type Output = ChangeOutcome<Binding>;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        actor(input.tenant)?;
        if let Some(current) = context.document::<Binding>(BINDING)? {
            return Ok(if current.tenant == input.tenant {
                MutationResult::Success(ChangeOutcome::Applied(current))
            } else {
                MutationResult::Rejected(ChangeOutcome::Conflict)
            });
        }
        // The private caller first admits this actor as a tenant administrator.
        // Native authorization separately requires current organization ownership;
        // neither role alone can attach someone else's customer resources.
        let binding = Binding {
            tenant: input.tenant,
            actor: input.actor,
            created_at_ms: u64::try_from(context.now_ms())
                .map_err(|_| Error::Invalid("organization clock is negative"))?,
        };
        context.put_document(BINDING, &binding)?;
        advance(
            context,
            input.actor,
            Action::TenantBound {
                tenant: input.tenant,
            },
        )?;
        Ok(MutationResult::Success(ChangeOutcome::Applied(binding)))
    }
}
