use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    RepositoryActor, RepositoryAuthor, collaboration::Target, validate_author, validate_number,
};
use crate::{
    auth::ActorAuthority,
    cells::{
        Error, Result,
        application::{SqlValue, Transaction},
    },
};

mod locations;
pub(crate) mod preparation;
pub(crate) use locations::{
    PrivateFamily, PrivateScope, allocate_location, bind_location, load_location, owner_at_location,
};
#[cfg(test)]
pub(crate) mod tests;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum TransferField {
    Issue,
    Comment { number: u64 },
    Activity { number: u64 },
    Attachment { id: Uuid },
    EditRedactor { number: u64 },
    Reaction { index: u16 },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum AttributionTarget {
    EditRedactor { target: Target, revision: u64 },
    ReviewRequester { pull: u64, recipient_key: String },
    ThreadResolver { pull: u64, thread: u64 },
    ReviewDismisser { pull: u64, review: u64 },
}

impl AttributionTarget {
    fn validate(&self) -> Result<()> {
        match self {
            Self::EditRedactor { target, revision } => {
                target.validate()?;
                validate_number(*revision)?;
            }
            Self::ReviewRequester {
                pull,
                recipient_key,
            } => {
                validate_number(*pull)?;
                if recipient_key.len() != 64
                    || !recipient_key
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                {
                    return Err(Error::Invalid("Review requester target is invalid"));
                }
            }
            Self::ThreadResolver { pull, thread } => {
                validate_number(*pull)?;
                validate_number(*thread)?;
            }
            Self::ReviewDismisser { pull, review } => {
                validate_number(*pull)?;
                validate_number(*review)?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ActorAddress {
    CommitPublication {
        plan: String,
    },
    ProjectHistory {
        project: Uuid,
        version: u64,
    },
    TransferRecord {
        request: Uuid,
        ordinal: u64,
        field: TransferField,
    },
    DevelopmentBranch {
        request: Uuid,
    },
    IssueTransfer {
        request: Uuid,
    },
    Attribution {
        target: AttributionTarget,
    },
    Resource {
        target: Target,
    },
    Activity {
        number: u64,
    },
    Attachment {
        id: Uuid,
    },
    CheckRun {
        number: u64,
    },
    CommitStatus {
        oid: String,
        number: u64,
    },
    Release {
        number: u64,
    },
    ReleaseAsset {
        release: u64,
        request: Uuid,
    },
    Merge {
        pull: u64,
        request: Uuid,
    },
    PrivateOwner {
        family: PrivateFamily,
        scope: PrivateScope,
        owner: ActorAuthority,
    },
    Rotation {
        team: Uuid,
        reviewer_hash: String,
    },
    Push {
        reference_key: String,
        epoch: String,
        transaction: String,
    },
}

impl ActorAddress {
    fn key(&self) -> Result<String> {
        match self {
            Self::CommitPublication { plan } => {
                if plan.len() != 64
                    || !plan
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                {
                    return Err(Error::Invalid(
                        "Commit publication actor address is invalid",
                    ));
                }
            }
            Self::ProjectHistory { project, version } => {
                if project.is_nil() {
                    return Err(Error::Invalid("Project history address is invalid"));
                }
                validate_number(*version)?;
            }
            Self::TransferRecord {
                request,
                ordinal,
                field,
            } => {
                if request.is_nil() {
                    return Err(Error::Invalid("Transfer record request is invalid"));
                }
                validate_number(*ordinal)?;
                match field {
                    TransferField::Comment { number }
                    | TransferField::Activity { number }
                    | TransferField::EditRedactor { number } => validate_number(*number)?,
                    TransferField::Attachment { id } if id.is_nil() => {
                        return Err(Error::Invalid("Transfer attachment source is invalid"));
                    }
                    TransferField::Reaction { index } if *index >= 50 => {
                        return Err(Error::Invalid("Transfer reaction position is invalid"));
                    }
                    _ => (),
                }
            }
            Self::DevelopmentBranch { request } | Self::IssueTransfer { request } => {
                if request.is_nil() {
                    return Err(Error::Invalid("Actor job address is invalid"));
                }
            }
            Self::Attribution { target } => target.validate()?,
            Self::Resource { target } => target.validate()?,
            Self::Activity { number } | Self::CheckRun { number } | Self::Release { number } => {
                validate_number(*number)?
            }
            Self::Attachment { id } if id.is_nil() => {
                return Err(Error::Invalid("Actor address is invalid"));
            }
            Self::CommitStatus { oid, number } => {
                validate_number(*number)?;
                if oid.len() != 40 || gix_hash::ObjectId::from_hex(oid.as_bytes()).is_err() {
                    return Err(Error::Invalid("Actor status address is invalid"));
                }
            }
            Self::ReleaseAsset { release, request } => {
                validate_number(*release)?;
                if request.is_nil() {
                    return Err(Error::Invalid("Release asset actor address is invalid"));
                }
            }
            Self::Merge { pull, request } => {
                validate_number(*pull)?;
                if request.is_nil() {
                    return Err(Error::Invalid("Actor merge address is invalid"));
                }
            }
            Self::Rotation {
                team,
                reviewer_hash,
            } => {
                if team.is_nil()
                    || reviewer_hash.len() != 64
                    || !reviewer_hash
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                {
                    return Err(Error::Invalid("Review rotation actor address is invalid"));
                }
            }
            Self::Push {
                reference_key,
                epoch,
                transaction,
            } => {
                let reference = reference_key.strip_prefix("collaboration/v1/push-attribution/");
                if !reference.is_some_and(|value| {
                    value.len() == 64
                        && value
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                }) || epoch.is_empty()
                    || epoch.len() > 256
                    || transaction.is_empty()
                    || transaction.len() > 256
                    || [reference_key, epoch, transaction]
                        .into_iter()
                        .any(|v| v.chars().any(char::is_control))
                {
                    return Err(Error::Invalid("Actor publication address is invalid"));
                }
            }
            Self::PrivateOwner {
                family,
                scope,
                owner,
            } => {
                owner.validate().map_err(Error::Invalid)?;
                locations::prefix(*family, scope)?;
                if *family == PrivateFamily::ReviewRequest && owner.account().is_none() {
                    return Err(Error::Invalid("A review recipient must be an account"));
                }
            }
            Self::Attachment { .. } => (),
        }
        Ok(serde_json::to_string(self)?)
    }
}

pub(in crate::cells::repository) fn repository(context: &Transaction<'_>) -> Result<Uuid> {
    let rows = context.query(
        "SELECT repository_uuid FROM repository_identity WHERE singleton=1",
        &[],
    )?;
    let Some([SqlValue::Blob(id)]) = rows.rows.first().map(Vec::as_slice) else {
        return Err(Error::Invalid("Repository actor identity is missing"));
    };
    let id = Uuid::from_slice(id).map_err(Error::sdk)?;
    if id.is_nil() {
        return Err(Error::Invalid("Repository actor identity is invalid"));
    }
    Ok(id)
}

pub(crate) fn validate(actor: &RepositoryActor) -> Result<()> {
    actor.authority.validate().map_err(Error::Invalid)?;
    validate_author(&actor.attribution)
}

pub(crate) fn hash(hasher: &mut blake3::Hasher, authority: ActorAuthority) -> Result<()> {
    authority.validate().map_err(Error::Invalid)?;
    let bytes = serde_json::to_vec(&authority)?;
    let length = u64::try_from(bytes.len())
        .map_err(|_| Error::Invalid("Actor authority encoding is invalid"))?;
    hasher.update(&length.to_be_bytes());
    hasher.update(&bytes);
    Ok(())
}

pub(crate) fn identity(authority: ActorAuthority) -> Result<[u8; 32]> {
    authority.validate().map_err(Error::Invalid)?;
    Ok(blake3::derive_key(
        "crab repository actor identity v1",
        &serde_json::to_vec(&authority)?,
    ))
}

fn source(attribution: &RepositoryAuthor) -> Result<[u8; 32]> {
    validate_author(attribution)?;
    Ok(blake3::derive_key(
        "crab repository actor attribution v1",
        &serde_json::to_vec(attribution)?,
    ))
}

pub(crate) fn bind(
    context: &Transaction<'_>,
    address: &ActorAddress,
    actor: &RepositoryActor,
) -> Result<()> {
    bind_source(
        context,
        address,
        actor.authority,
        source(&actor.attribution)?,
    )
}

pub(super) fn bind_source(
    context: &Transaction<'_>,
    address: &ActorAddress,
    authority: ActorAuthority,
    expected: [u8; 32],
) -> Result<()> {
    authority.validate().map_err(Error::Invalid)?;
    if matches!(address, ActorAddress::Rotation { .. }) && authority.account().is_none() {
        return Err(Error::Invalid("Review routing owners must be accounts"));
    }
    if matches!(address, ActorAddress::PrivateOwner { .. }) {
        return Err(Error::Invalid(
            "Private ownership requires a canonical location",
        ));
    }
    if let ActorAuthority::Integration { repository, .. } = authority {
        let rows = context.query(
            "SELECT repository_uuid FROM repository_identity WHERE singleton=1",
            &[],
        )?;
        if rows.rows.as_slice() != [vec![SqlValue::Blob(repository.as_bytes().to_vec())]] {
            return Err(Error::Invalid(
                "Integration actor belongs to a different repository",
            ));
        }
    }
    let address = address.key()?;
    let encoded = serde_json::to_vec(&authority)?;
    let rows = context.query(
        "SELECT authority,source FROM repository_actor_authorities WHERE address=?",
        &[SqlValue::Text(address.clone())],
    )?;
    if let Some(row) = rows.rows.first() {
        return if row.as_slice() == [SqlValue::Blob(encoded), SqlValue::Blob(expected.to_vec())] {
            Ok(())
        } else {
            Err(Error::Invalid("Actor authority cannot be rebound"))
        };
    }
    context.query(
        "INSERT INTO repository_actor_authorities(address,authority,source) VALUES (?,?,?)",
        &[
            SqlValue::Text(address),
            SqlValue::Blob(encoded),
            SqlValue::Blob(expected.to_vec()),
        ],
    )?;
    Ok(())
}

pub(super) fn binding(
    context: &Transaction<'_>,
    address: &ActorAddress,
) -> Result<Option<(ActorAuthority, [u8; 32])>> {
    let rows = context.query(
        "SELECT authority,source FROM repository_actor_authorities WHERE address=?",
        &[SqlValue::Text(address.key()?)],
    )?;
    let Some(row) = rows.rows.first() else {
        return Ok(None);
    };
    let [SqlValue::Blob(authority), SqlValue::Blob(source)] = row.as_slice() else {
        return Err(Error::Invalid("Actor binding is invalid"));
    };
    let authority: ActorAuthority = serde_json::from_slice(authority)?;
    authority.validate().map_err(Error::Invalid)?;
    if let ActorAuthority::Integration {
        repository: scope, ..
    } = authority
    {
        if scope != repository(context)? {
            return Err(Error::SchemaUnavailable);
        }
    }
    let source = source
        .as_slice()
        .try_into()
        .map_err(|_| Error::Invalid("Actor binding source is invalid"))?;
    Ok(Some((authority, source)))
}

pub(crate) fn authority(
    context: &Transaction<'_>,
    address: &ActorAddress,
) -> Result<ActorAuthority> {
    binding(context, address)?
        .map(|(authority, _)| authority)
        .ok_or(Error::SchemaUnavailable)
}

pub(crate) fn load(
    context: &Transaction<'_>,
    address: &ActorAddress,
    attribution: &RepositoryAuthor,
) -> Result<RepositoryActor> {
    let (authority, expected) = binding(context, address)?.ok_or(Error::SchemaUnavailable)?;
    if expected != source(attribution)? {
        return Err(Error::Invalid(
            "Actor attribution does not match its immutable binding",
        ));
    }
    Ok(RepositoryActor {
        authority,
        attribution: attribution.clone(),
    })
}

pub(in crate::cells) fn initialize(context: &Transaction<'_>) -> Result<()> {
    context.install_schema(include_str!("schema.sql"))?;
    preparation::initialize(context)
}

pub(in crate::cells) fn ensure_ready(context: &Transaction<'_>) -> Result<()> {
    preparation::ensure_ready(context)
}

pub(in crate::cells::repository) fn bind_marker(
    context: &Transaction<'_>,
    address: &ActorAddress,
    authority: ActorAuthority,
    marker: [u8; 32],
) -> Result<()> {
    if !matches!(
        address,
        ActorAddress::Push { .. }
            | ActorAddress::Rotation { .. }
            | ActorAddress::TransferRecord {
                field: TransferField::Reaction { .. },
                ..
            }
    ) {
        return Err(Error::Invalid("Actor marker address is invalid"));
    }
    bind_source(context, address, authority, marker)
}

pub(in crate::cells::repository) fn marker_authority(
    context: &Transaction<'_>,
    address: &ActorAddress,
    marker: [u8; 32],
) -> Result<ActorAuthority> {
    let (authority, source) = binding(context, address)?.ok_or(Error::SchemaUnavailable)?;
    if !matches!(
        address,
        ActorAddress::Push { .. }
            | ActorAddress::Rotation { .. }
            | ActorAddress::TransferRecord {
                field: TransferField::Reaction { .. },
                ..
            }
    ) || source != marker
    {
        return Err(Error::SchemaUnavailable);
    }
    Ok(authority)
}

pub(in crate::cells::repository) fn replace_attribution(
    context: &Transaction<'_>,
    target: AttributionTarget,
    actor: Option<&RepositoryActor>,
) -> Result<()> {
    let address = ActorAddress::Attribution { target };
    address.key()?;
    // Only current display attribution may change with its domain CAS. Resource
    // ownership and immutable events never use this replacement operation.
    match actor {
        Some(actor) => {
            validate(actor)?;
            if let ActorAuthority::Integration {
                repository: owner, ..
            } = actor.authority
            {
                if repository(context)? != owner {
                    return Err(Error::Invalid(
                        "Integration attribution belongs to another repository",
                    ));
                }
            }
            context.query("INSERT INTO repository_actor_authorities(address,authority,source) VALUES (?,?,?) ON CONFLICT(address) DO UPDATE SET authority=excluded.authority,source=excluded.source WHERE repository_actor_authorities.location IS NULL", &[SqlValue::Text(address.key()?), SqlValue::Blob(serde_json::to_vec(&actor.authority)?), SqlValue::Blob(source(&actor.attribution)?.to_vec())])?;
        }
        None => {
            context.query(
                "DELETE FROM repository_actor_authorities WHERE address=? AND location IS NULL",
                &[SqlValue::Text(address.key()?)],
            )?;
        }
    }
    Ok(())
}

fn qualified_source(identity: &crate::cells::directory::IdentityKey) -> Result<[u8; 32]> {
    identity.validate()?;
    Ok(blake3::derive_key(
        "crab repository qualified attribution v1",
        &serde_json::to_vec(identity)?,
    ))
}

pub(in crate::cells::repository) fn bind_identity(
    context: &Transaction<'_>,
    address: &ActorAddress,
    authority: ActorAuthority,
    identity: &crate::cells::directory::IdentityKey,
) -> Result<()> {
    if !matches!(
        address,
        ActorAddress::DevelopmentBranch { .. } | ActorAddress::IssueTransfer { .. }
    ) {
        return Err(Error::Invalid("Qualified attribution address is invalid"));
    }
    if !matches!(
        authority,
        ActorAuthority::Account { .. } | ActorAuthority::Local
    ) {
        return Err(Error::Invalid(
            "Browser job authority must be an account or local operator",
        ));
    }
    bind_source(context, address, authority, qualified_source(identity)?)
}

pub(in crate::cells::repository) fn identity_authority(
    context: &Transaction<'_>,
    address: &ActorAddress,
    identity: &crate::cells::directory::IdentityKey,
) -> Result<ActorAuthority> {
    if !matches!(
        address,
        ActorAddress::DevelopmentBranch { .. } | ActorAddress::IssueTransfer { .. }
    ) {
        return Err(Error::Invalid("Qualified attribution address is invalid"));
    }
    let (authority, source) = binding(context, address)?.ok_or(Error::SchemaUnavailable)?;
    if !matches!(
        authority,
        ActorAuthority::Account { .. } | ActorAuthority::Local
    ) {
        return Err(Error::SchemaUnavailable);
    }
    if source != qualified_source(identity)? {
        return Err(Error::SchemaUnavailable);
    }
    Ok(authority)
}

pub(in crate::cells::repository) fn collect(
    context: &Transaction<'_>,
    address: &ActorAddress,
) -> Result<()> {
    if !matches!(
        address,
        ActorAddress::CommitPublication { .. }
            | ActorAddress::Push { .. }
            | ActorAddress::Attachment { .. }
            | ActorAddress::TransferRecord { .. }
            | ActorAddress::Resource {
                target: Target::Issue { .. } | Target::IssueComment { .. }
            }
            | ActorAddress::Attribution {
                target: AttributionTarget::EditRedactor { .. }
            }
    ) {
        return Err(Error::Invalid(
            "Actor companion cannot be collected independently of its source",
        ));
    }
    context.query(
        "DELETE FROM repository_actor_authorities WHERE address=? AND location IS NULL",
        &[SqlValue::Text(address.key()?)],
    )?;
    Ok(())
}
