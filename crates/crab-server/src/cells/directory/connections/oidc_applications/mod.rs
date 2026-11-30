use super::*;
use crate::auth::connections::ClientConfig;

const APPLICATIONS: &str = "directory/v1/oidc-applications/";

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub(crate) struct ApplicationKey([u8; 32]);

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Application {
    pub issuer: String,
    pub client_id: String,
}
impl Application {
    pub(crate) fn from_client(client: &ClientConfig) -> Result<Option<Self>> {
        client.validate().map_err(Error::Invalid)?;
        Ok(match client {
            ClientConfig::Oidc {
                issuer, client_id, ..
            } => Some(Self {
                issuer: issuer.clone(),
                client_id: client_id.clone(),
            }),
            ClientConfig::GitHub { .. } => None,
        })
    }
    pub(crate) fn key(&self) -> Result<ApplicationKey> {
        ClientConfig::Oidc {
            issuer: self.issuer.clone(),
            client_id: self.client_id.clone(),
            client_secret_file: None,
        }
        .validate()
        .map_err(Error::Invalid)?;
        Ok(ApplicationKey(blake3::derive_key(
            "crab OIDC application ownership v1",
            &serde_json::to_vec(&(&self.issuer, &self.client_id))?,
        )))
    }
}
fn path(key: ApplicationKey) -> String {
    format!("{APPLICATIONS}{}", blake3::Hash::from_bytes(key.0))
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reservation {
    format: u8,
    pub application: Application,
    pub connection: Uuid,
    pub owner: Owner,
    pub actor: Uuid,
    pub reason: String,
    pub created_at_ms: u64,
}
fn load(context: &Transaction<'_>, key: ApplicationKey) -> Result<Option<Reservation>> {
    let saved: Option<Reservation> = context.document(&path(key))?;
    if let Some(value) = &saved {
        if value.format != 1
            || value.application.key()? != key
            || value.actor.is_nil()
            || value.connection.is_nil()
            || value.reason.is_empty()
            || value.reason.trim() != value.reason
            || value.reason.chars().count() > 1000
            || value.reason.chars().any(char::is_control)
        {
            return Err(Error::Invalid("OIDC application reservation is malformed"));
        }
        value.owner.validate()?;
        if super::owner(context, value.connection)? != Some(value.owner) {
            return Err(Error::Invalid(
                "OIDC application connection ownership is missing",
            ));
        }
    }
    Ok(saved)
}

pub(crate) struct GetOwner;
impl Read for GetOwner {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 56;
    type Input = ApplicationKey;
    type Output = Option<ConnectionClaim>;
    fn execute(context: &mut Transaction<'_>, key: ApplicationKey) -> Result<Self::Output> {
        Ok(load(context, key)?.map(|saved| ConnectionClaim {
            connection: saved.connection,
            owner: saved.owner,
        }))
    }
}

pub(super) fn require(
    context: &Transaction<'_>,
    client: &ClientConfig,
    connection: Uuid,
    owner: Owner,
) -> Result<()> {
    let Some(application) = Application::from_client(client)? else {
        return Ok(());
    };
    if !load(context, application.key()?)?
        .is_some_and(|saved| saved.connection == connection && saved.owner == owner)
    {
        return Err(Error::SchemaUnavailable);
    }
    Ok(())
}

// The selected original client is already immutable preparation authority,
// including during a partial copy. No new row may steal its app before activation.
fn original_allows(
    context: &Transaction<'_>,
    application: &Application,
    claim: ConnectionClaim,
) -> Result<bool> {
    let Some(original) = identities::preparation::selected(context)? else {
        return Ok(true);
    };
    Ok(
        Application::from_client(&original.client)?.as_ref() != Some(application)
            || (claim.connection == original.connection && claim.owner == Owner::Platform),
    )
}

pub(in crate::cells::directory) fn permits_definition(
    context: &Transaction<'_>,
    client: &ClientConfig,
    connection: Uuid,
) -> Result<bool> {
    let Some(application) = Application::from_client(client)? else {
        return Ok(true);
    };
    Ok(load(context, application.key()?)?
        .is_none_or(|saved| saved.connection == connection && saved.owner == Owner::Platform))
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Input {
    pub actor: Uuid,
    pub connection: Uuid,
    pub owner: Owner,
    pub application: Application,
    pub reason: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Applied(Reservation),
    Conflict,
}

pub(in crate::cells::directory) fn authorize(
    context: &Transaction<'_>,
    input: &Input,
) -> Result<()> {
    validate_operator_attribution(context, input.actor, &input.reason)?;
    valid_id(input.connection)?;
    input.owner.validate()?;
    input.application.key()?;
    // Malformed selected source authority also refuses an old receipt replay.
    let _ = identities::preparation::selected(context)?;
    if super::owner(context, input.connection)? != Some(input.owner) {
        return Err(Error::AccessDenied);
    }
    Ok(())
}

// Only trusted orchestration supplies a Tenant app after its actual earned test
// and current administrator checks. Platform activation calls this in its own turn.
pub(super) fn reserve(
    context: &mut Transaction<'_>,
    input: Input,
) -> Result<MutationResult<Outcome>> {
    authorize(context, &input)?;
    let key = input.application.key()?;
    if !original_allows(
        context,
        &input.application,
        ConnectionClaim {
            connection: input.connection,
            owner: input.owner,
        },
    )? {
        return Ok(MutationResult::Rejected(Outcome::Conflict));
    }
    if let Some(saved) = load(context, key)? {
        return Ok(
            if saved.connection == input.connection && saved.owner == input.owner {
                MutationResult::Success(Outcome::Applied(saved))
            } else {
                MutationResult::Rejected(Outcome::Conflict)
            },
        );
    }
    let saved = Reservation {
        format: 1,
        application: input.application,
        connection: input.connection,
        owner: input.owner,
        actor: input.actor,
        reason: input.reason,
        created_at_ms: u64::try_from(context.now_ms())
            .map_err(|_| Error::Invalid("Directory clock is negative"))?,
    };
    context.put_document(&path(key), &saved)?;
    advance(context)?;
    Ok(MutationResult::Success(Outcome::Applied(saved)))
}

pub(crate) struct Reserve;
impl Mutation for Reserve {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 56;
    type Input = Input;
    type Output = Outcome;
    fn execute(context: &mut Transaction<'_>, input: Input) -> Result<MutationResult<Outcome>> {
        reserve(context, input)
    }
}

#[cfg(test)]
pub(crate) mod tests;
