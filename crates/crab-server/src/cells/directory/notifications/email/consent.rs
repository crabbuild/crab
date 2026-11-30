use super::*;
use crate::cells::directory::{
    connections::{
        Owner,
        platform::{GetDraft, lifecycle::GetRuntime},
    },
    identities::{self, GetBinding, LookupIdentity, preparation::Status},
};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ConsentSource {
    Original {
        client: String,
        preparation: [u8; 32],
    },
    Connection {
        generation: u64,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Consent {
    pub binding: identities::Binding,
    pub source: ConsentSource,
    pub account_revision: u64,
    pub provisioning_revision: u64,
}

impl Consent {
    pub(crate) fn connection(
        binding: identities::Binding,
        generation: u64,
        account_revision: u64,
        provisioning_revision: u64,
    ) -> Result<Self> {
        let consent = Self {
            binding,
            source: ConsentSource::Connection { generation },
            account_revision,
            provisioning_revision,
        };
        validate_shape(&consent)?;
        Ok(consent)
    }

    pub(crate) fn original(
        progress: &identities::preparation::Progress,
        binding: identities::Binding,
        account_revision: u64,
        provisioning_revision: u64,
    ) -> Result<Self> {
        let consent = Self {
            binding,
            source: ConsentSource::Original {
                client: client_fingerprint(&progress.client)?,
                preparation: progress.completed_digest()?,
            },
            account_revision,
            provisioning_revision,
        };
        validate_shape(&consent)?;
        if consent.binding.identity.connection != progress.connection
            || consent.binding.identity.identity.issuer != progress.client.issuer()
        {
            return Err(Error::Invalid("Retained consent belongs to another source"));
        }
        Ok(consent)
    }
}

pub(crate) fn client_fingerprint(
    client: &crate::auth::connections::ClientConfig,
) -> Result<String> {
    Ok(blake3::Hash::from_bytes(blake3::derive_key(
        "crab verified email consent source v1",
        &serde_json::to_vec(client)?,
    ))
    .to_hex()
    .to_string())
}

pub(super) fn consent_key(account: Uuid) -> String {
    format!("notifications/v3/email/consents/{account}")
}

pub(super) fn validate_shape(consent: &Consent) -> Result<()> {
    let binding = &consent.binding;
    if binding.id.is_nil()
        || binding.account.is_nil()
        || binding.identity.connection.is_nil()
        || binding.owner != Owner::Platform
        || !(1..=super::super::MAX_VERSION).contains(&binding.version)
        || !(1..=super::super::MAX_VERSION).contains(&binding.incarnation)
    {
        return Err(Error::Invalid("Email consent binding is invalid"));
    }
    binding.identity.identity.validate()?;
    match &consent.source {
        ConsentSource::Original { client, .. } => {
            if client.len() != 64
                || !client
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err(Error::Invalid("Original email consent source is invalid"));
            }
        }
        ConsentSource::Connection { generation } => {
            if !binding.active || !(1..=super::super::MAX_VERSION).contains(generation) {
                return Err(Error::Invalid("Email consent connection is invalid"));
            }
        }
    }
    Ok(())
}

pub(super) fn owner(
    context: &mut Transaction<'_>,
    account: Uuid,
    consent: &Consent,
) -> Result<identities::Binding> {
    validate_shape(consent)?;
    crate::cells::directory::accounts::require(context, account)?;
    if consent.binding.account != account {
        return Err(Error::Invalid("Email consent belongs to another account"));
    }
    let current =
        GetBinding::execute(context, consent.binding.id)?.ok_or(Error::SchemaUnavailable)?;
    if current.account != account
        || current.owner != consent.binding.owner
        || current.identity != consent.binding.identity
        || current.version < consent.binding.version
        || current.incarnation < consent.binding.incarnation
        || LookupIdentity::execute(context, current.identity.clone())?.as_ref() != Some(&current)
    {
        return Err(Error::SchemaUnavailable);
    }
    if let ConsentSource::Original {
        client,
        preparation,
    } = &consent.source
    {
        let progress = Status::execute(context, ())?.ok_or(Error::SchemaUnavailable)?;
        let draft =
            GetDraft::execute(context, progress.connection)?.ok_or(Error::SchemaUnavailable)?;
        if draft.client != progress.client || draft.version < progress.connection_version {
            return Err(Error::SchemaUnavailable);
        }
        if !progress.complete
            || progress.completed_digest()? != *preparation
            || client_fingerprint(&progress.client)? != *client
            || current.identity.connection != progress.connection
            || current.identity.identity.issuer != progress.client.issuer()
        {
            return Err(Error::SchemaUnavailable);
        }
    }
    Ok(current)
}

fn live(context: &mut Transaction<'_>, account: Uuid, consent: &Consent) -> Result<bool> {
    let current = owner(context, account, consent)?;
    if current != consent.binding || !current.active {
        return Ok(false);
    }
    let Some(runtime) = GetRuntime::execute(context, current.identity.connection)? else {
        return Ok(false);
    };
    if runtime.owner != Owner::Platform
        || runtime.evidence.client.issuer() != current.identity.identity.issuer
    {
        return Ok(false);
    }
    Ok(match &consent.source {
        ConsentSource::Connection { generation } => *generation == runtime.generation,
        // This is explicit retained consent for an immutable prepared client,
        // not an old-format serving fallback. A stopped login still denies mail.
        ConsentSource::Original { client, .. } => {
            client_fingerprint(&runtime.evidence.client)? == *client
        }
    })
}

pub(super) fn validate_connection(
    context: &mut Transaction<'_>,
    account: Uuid,
    consent: &Consent,
) -> Result<()> {
    if !matches!(&consent.source, ConsentSource::Connection { .. }) {
        return Err(Error::Invalid(
            "Retained consent requires explicit preparation",
        ));
    }
    if !live(context, account, consent)? {
        return Err(Error::Invalid(
            "Email consent authority is no longer active",
        ));
    }
    Ok(())
}

pub(super) fn current(context: &mut Transaction<'_>, account: Uuid) -> Result<Option<Consent>> {
    let consent: Option<Consent> = context.document(&consent_key(account))?;
    match consent {
        Some(consent) if live(context, account, &consent)? => Ok(Some(consent)),
        _ => Ok(None),
    }
}

pub(crate) struct GetConsent;
impl Read for GetConsent {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 590;
    type Input = Uuid;
    type Output = Option<Consent>;
    fn execute(context: &mut Transaction<'_>, account: Uuid) -> Result<Self::Output> {
        preparation::ensure_ready(context)?;
        crate::cells::directory::accounts::require(context, account)?;
        current(context, account)
    }
}
