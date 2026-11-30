use super::*;

const OWNERS: &str = "directory/v1/connection-owners/";

pub(crate) mod oidc_applications;
pub(crate) mod platform;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "scope", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Owner {
    Platform,
    Tenant { tenant: Uuid },
}

impl Owner {
    pub(super) fn validate(self) -> Result<()> {
        if let Self::Tenant { tenant } = self {
            valid_id(tenant)?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConnectionClaim {
    pub connection: Uuid,
    pub owner: Owner,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ClaimOutcome {
    Created,
    Existing,
    Conflict,
}

fn claim(context: &Transaction<'_>, input: &ConnectionClaim) -> Result<ClaimOutcome> {
    valid_id(input.connection)?;
    input.owner.validate()?;
    let key = format!("{OWNERS}{}", input.connection);
    if let Some(current) = context.document::<Owner>(&key)? {
        return Ok(if current == input.owner {
            ClaimOutcome::Existing
        } else {
            ClaimOutcome::Conflict
        });
    }
    context.put_document(&key, &input.owner)?;
    Ok(ClaimOutcome::Created)
}

fn valid_id(id: Uuid) -> Result<()> {
    if id.is_nil() {
        return Err(Error::Invalid("Connection and tenant IDs must not be nil"));
    }
    Ok(())
}

pub(crate) struct ClaimConnection;
impl Mutation for ClaimConnection {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 40;
    type Input = ConnectionClaim;
    type Output = ClaimOutcome;
    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let result = claim(context, &input)?;
        if result == ClaimOutcome::Created {
            advance(context)?;
        }
        Ok(if result == ClaimOutcome::Conflict {
            MutationResult::Rejected(result)
        } else {
            MutationResult::Success(result)
        })
    }
}

pub(crate) struct GetConnectionOwner;
impl Read for GetConnectionOwner {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 40;
    type Input = Uuid;
    type Output = Option<Owner>;
    fn execute(context: &mut Transaction<'_>, connection: Uuid) -> Result<Self::Output> {
        owner(context, connection)
    }
}

fn owner(context: &Transaction<'_>, connection: Uuid) -> Result<Option<Owner>> {
    valid_id(connection)?;
    let owner: Option<Owner> = context.document(&format!("{OWNERS}{connection}"))?;
    if let Some(owner) = owner {
        owner.validate()?;
    }
    Ok(owner)
}
