use super::*;
use crate::cells::repository::collaboration::reactions;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PrivateFamily {
    RecentPush,
    PendingReview,
    Viewed,
    Reaction,
    ReviewRequest,
    TeamReviewReceipt,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum PrivateScope {
    Repository,
    TeamReviewReceipt {
        pull: u64,
        team: Uuid,
        version: u64,
    },
    Pull {
        pull: u64,
    },
    Reaction {
        target: Target,
        reaction: reactions::Kind,
    },
}

pub(super) fn prefix(family: PrivateFamily, scope: &PrivateScope) -> Result<String> {
    match (family, scope) {
        (PrivateFamily::RecentPush, PrivateScope::Repository) => Ok("recent-pushes/v1/".into()),
        (
            PrivateFamily::TeamReviewReceipt,
            PrivateScope::TeamReviewReceipt {
                pull,
                team,
                version,
            },
        ) => {
            validate_number(*pull)?;
            validate_number(*version)?;
            if team.is_nil() {
                return Err(Error::Invalid("Team receipt scope is invalid"));
            }
            Ok(format!(
                "collaboration/v1/team-review-submissions/{pull:016x}/{team}/{version:016x}/"
            ))
        }
        (PrivateFamily::PendingReview, PrivateScope::Pull { pull }) => {
            validate_number(*pull)?;
            Ok(format!(
                "collaboration/v1/pulls/{pull:016x}/pending-reviews/"
            ))
        }
        (PrivateFamily::Viewed, PrivateScope::Pull { pull }) => {
            validate_number(*pull)?;
            Ok(format!("collaboration/v1/pulls/{pull:016x}/viewed/"))
        }
        (PrivateFamily::ReviewRequest, PrivateScope::Pull { pull }) => {
            validate_number(*pull)?;
            Ok(format!(
                "collaboration/v1/pulls/{pull:016x}/review-requests/"
            ))
        }
        (PrivateFamily::Reaction, PrivateScope::Reaction { target, .. }) => {
            target.validate()?;
            Ok(format!(
                "collaboration/v1/reactions/{}/actors/",
                target.key()
            ))
        }
        _ => Err(Error::Invalid("Private actor family and scope disagree")),
    }
}

pub(super) fn checked(address: &ActorAddress, location: &str) -> Result<ActorAuthority> {
    let ActorAddress::PrivateOwner {
        family,
        scope,
        owner,
    } = address
    else {
        return Err(Error::Invalid("Actor location requires private ownership"));
    };
    let prefix = prefix(*family, scope)?;
    let suffix = location
        .strip_prefix(&prefix)
        .ok_or(Error::Invalid("Actor location is outside its typed scope"))?;
    let digest = if let PrivateScope::Reaction { reaction, .. } = scope {
        suffix
            .strip_suffix(&format!("/{}", reaction.key()))
            .ok_or(Error::Invalid("Actor reaction location is invalid"))?
    } else {
        suffix
    };
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(Error::Invalid("Actor location suffix is invalid"));
    }
    owner.validate().map_err(Error::Invalid)?;
    if *family == PrivateFamily::ReviewRequest && owner.account().is_none() {
        return Err(Error::Invalid("A review recipient must be an account"));
    }
    Ok(*owner)
}

pub(crate) fn load_location(
    context: &Transaction<'_>,
    address: &ActorAddress,
) -> Result<Option<String>> {
    preparation::ensure_ready(context)?;
    let rows = context.query(
        "SELECT authority,source,location FROM repository_actor_authorities WHERE address=?",
        &[SqlValue::Text(address.key()?)],
    )?;
    let Some(row) = rows.rows.first() else {
        return Ok(None);
    };
    let [
        SqlValue::Blob(authority),
        SqlValue::Blob(source),
        SqlValue::Text(location),
    ] = row.as_slice()
    else {
        return Err(Error::SchemaUnavailable);
    };
    let actual: ActorAuthority = serde_json::from_slice(authority)?;
    if actual != checked(address, location)? || source.as_slice() != location_source(location) {
        return Err(Error::Invalid("Actor location belongs to another owner"));
    }
    Ok(Some(location.clone()))
}

pub(crate) fn bind_location(
    context: &Transaction<'_>,
    address: &ActorAddress,
    location: &str,
) -> Result<()> {
    let authority = checked(address, location)?;
    let source = location_source(location);
    if let Some((current, expected)) = binding(context, address)? {
        let rows = context.query(
            "SELECT location FROM repository_actor_authorities WHERE address=?",
            &[SqlValue::Text(address.key()?)],
        )?;
        if current == authority
            && expected == source
            && rows.rows.as_slice() == [vec![SqlValue::Text(location.to_owned())]]
        {
            return Ok(());
        }
        return Err(Error::Invalid("Private actor ownership cannot be rebound"));
    }
    let reverse = context.query(
        "SELECT address FROM repository_actor_authorities WHERE location=?",
        &[SqlValue::Text(location.to_owned())],
    )?;
    if !reverse.rows.is_empty() {
        return Err(Error::Invalid(
            "Private actor location already has an owner",
        ));
    }
    context.query("INSERT INTO repository_actor_authorities(address,authority,source,location) VALUES (?,?,?,?)",&[SqlValue::Text(address.key()?),SqlValue::Blob(serde_json::to_vec(&authority)?),SqlValue::Blob(source.to_vec()),SqlValue::Text(location.to_owned())])?;
    Ok(())
}

pub(crate) fn allocate_location(
    context: &Transaction<'_>,
    address: &ActorAddress,
) -> Result<String> {
    if let Some(location) = load_location(context, address)? {
        return Ok(location);
    }
    let ActorAddress::PrivateOwner {
        family,
        scope,
        owner,
    } = address
    else {
        return Err(Error::Invalid("Actor location requires private ownership"));
    };
    let root = prefix(*family, scope)?;
    let digest = blake3::Hash::from_bytes(super::identity(*owner)?)
        .to_hex()
        .to_string();
    let location = if let PrivateScope::Reaction { reaction, .. } = scope {
        format!("{root}{digest}/{}", reaction.key())
    } else {
        format!("{root}{digest}")
    };
    if context.document::<serde_json::Value>(&location)?.is_some() {
        return Err(Error::SchemaUnavailable);
    }
    bind_location(context, address, &location)?;
    Ok(location)
}

fn location_source(location: &str) -> [u8; 32] {
    blake3::derive_key(
        "crab repository private actor location v1",
        location.as_bytes(),
    )
}

pub(crate) fn owner_at_location(context: &Transaction<'_>, location: &str) -> Result<ActorAddress> {
    preparation::ensure_ready(context)?;
    inspected_owner(context, location)
}

pub(super) fn inspected_owner(context: &Transaction<'_>, location: &str) -> Result<ActorAddress> {
    let rows = context.query(
        "SELECT address,authority,source FROM repository_actor_authorities WHERE location=?",
        &[SqlValue::Text(location.to_owned())],
    )?;
    let Some(
        [
            SqlValue::Text(address),
            SqlValue::Blob(authority),
            SqlValue::Blob(source),
        ],
    ) = rows.rows.first().map(Vec::as_slice)
    else {
        return Err(Error::SchemaUnavailable);
    };
    let address: ActorAddress = serde_json::from_str(address)?;
    let authority: ActorAuthority = serde_json::from_slice(authority)?;
    if authority != checked(&address, location)? || source.as_slice() != location_source(location) {
        return Err(Error::SchemaUnavailable);
    }
    Ok(address)
}
