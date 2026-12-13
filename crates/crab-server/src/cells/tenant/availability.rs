use super::*;

pub(super) const KEY: &str = "tenant/v1/availability";
const RECEIPTS: &str = "tenant/v1/availability-changes/";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Availability {
    pub enabled: bool,
    pub revision: u64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChangeAvailability {
    pub actor: Uuid,
    pub expected_revision: u64,
    pub enabled: bool,
    pub reason: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    digest: String,
    tenant: Tenant,
}

pub(super) fn record(context: &Transaction<'_>) -> Result<Option<Availability>> {
    let value = context.document::<Availability>(KEY)?;
    if value
        .as_ref()
        .is_some_and(|value| value.revision == 0 || value.revision > MAX_VERSION)
    {
        return Err(Error::SchemaUnavailable);
    }
    if let Some(value) = &value {
        let rows = context.query(
            "SELECT app_revision FROM tenant_identity WHERE singleton = 1",
            &[],
        )?;
        let Some([revision]) = rows.rows.first().map(Vec::as_slice) else {
            return Err(Error::SchemaUnavailable);
        };
        if value.revision > number(revision)? {
            return Err(Error::SchemaUnavailable);
        }
    }
    Ok(value)
}

pub(super) fn required(context: &Transaction<'_>) -> Result<Availability> {
    record(context)?.ok_or(Error::SchemaUnavailable)
}

pub(crate) struct Get;

impl Read for Get {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6;
    type Input = ();
    type Output = bool;

    fn execute(context: &mut Transaction<'_>, _: ()) -> Result<bool> {
        Ok(required(context)?.enabled)
    }
}

pub(crate) struct Set;

impl Mutation for Set {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 4;
    type Input = ChangeAvailability;
    type Output = Change<Tenant>;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        if input.expected_revision == 0 || input.expected_revision >= MAX_VERSION {
            return Err(Error::Invalid("tenant revision is invalid"));
        }
        if input.reason.trim() != input.reason
            || input.reason.is_empty()
            || input.reason.chars().count() > 512
            || input.reason.chars().any(char::is_control)
        {
            return Err(Error::Invalid(
                "tenant availability reason must contain 1–512 characters without surrounding whitespace or controls",
            ));
        }
        let key = format!("{RECEIPTS}{:016x}", input.expected_revision);
        let digest = blake3::hash(&serde_json::to_vec(&input)?)
            .to_hex()
            .to_string();
        // HTTP retries receive fresh transport IDs. Keep the exact audited
        // intent recoverable after later changes, without replaying its effect.
        if let Some(receipt) = context.document::<Receipt>(&key)? {
            return Ok(if receipt.digest == digest {
                MutationResult::Success(Change::Applied(receipt.tenant))
            } else {
                MutationResult::Rejected(Change::Conflict)
            });
        }
        let tenant = super::record(context)?.ok_or(Error::NotInitialized)?;
        if tenant.revision != input.expected_revision {
            return Ok(MutationResult::Rejected(Change::Conflict));
        }
        let current = Availability {
            enabled: input.enabled,
            revision: tenant.revision + 1,
        };
        // Missing state is prepared only by this explicit private command.
        // A malformed retained document fails in record(), never default-enables.
        context.put_document(KEY, &current)?;
        advance(
            context,
            input.actor,
            Action::AvailabilityChanged {
                previous: tenant.availability,
                current,
                reason: input.reason,
            },
        )?;
        let tenant = super::record(context)?.ok_or(Error::NotInitialized)?;
        context.put_document(
            &key,
            &Receipt {
                digest,
                tenant: tenant.clone(),
            },
        )?;
        Ok(MutationResult::Success(Change::Applied(tenant)))
    }
}

#[cfg(test)]
#[path = "availability_tests.rs"]
mod tests;

#[cfg(test)]
pub(super) use tests::SeedRetained;
