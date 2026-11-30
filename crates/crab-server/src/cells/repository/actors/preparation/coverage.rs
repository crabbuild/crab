use super::*;

const PREFIX: &str = "repository/actors/v1/coverage/";
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct Coverage {
    authority: ActorAuthority,
    source: [u8; 32],
    location: Option<String>,
}
fn key(address: &ActorAddress) -> Result<String> {
    Ok(format!(
        "{PREFIX}{}",
        blake3::hash(address.key()?.as_bytes())
    ))
}
fn observed(context: &Transaction<'_>, address: &ActorAddress) -> Result<Coverage> {
    let (authority, source) =
        super::super::binding(context, address)?.ok_or(Error::SchemaUnavailable)?;
    let rows = context.query(
        "SELECT location FROM repository_actor_authorities WHERE address=?",
        &[SqlValue::Text(address.key()?)],
    )?;
    let location = match rows.rows.first().map(Vec::as_slice) {
        Some([SqlValue::Null]) => None,
        Some([SqlValue::Text(location)]) => Some(location.clone()),
        _ => return Err(Error::SchemaUnavailable),
    };
    if let Some(location) = &location {
        if super::super::locations::inspected_owner(context, location)? != *address {
            return Err(Error::SchemaUnavailable);
        }
    } else if matches!(address, ActorAddress::PrivateOwner { .. }) {
        return Err(Error::SchemaUnavailable);
    }
    Ok(Coverage {
        authority,
        source,
        location,
    })
}
pub(super) fn record(context: &Transaction<'_>, entries: &[Entry]) -> Result<()> {
    for entry in entries {
        let address = match &entry.address {
            SourceAddress::Actor { address } => Some(address.clone()),
            SourceAddress::PrivateState {
                family: SourceKind::WorkerRecipes,
                ..
            }
            | SourceAddress::Receipt { .. } => None,
            SourceAddress::PrivateState { key, .. } => {
                Some(super::super::locations::inspected_owner(context, key)?)
            }
        };
        if let Some(address) = address {
            let value = observed(context, &address)?;
            let key = key(&address)?;
            if let Some(previous) = context.document::<Coverage>(&key)? {
                if previous != value {
                    return Err(Error::Invalid(
                        "Companion source coverage changed during preparation",
                    ));
                }
            } else {
                context.put_document(&key, &value)?;
            }
        }
    }
    Ok(())
}
pub(super) fn check(context: &Transaction<'_>, address: &ActorAddress) -> Result<()> {
    let expected = context
        .document::<Coverage>(&key(address)?)?
        .ok_or(Error::Invalid(
            "Actor companion has no covered canonical source",
        ))?;
    if observed(context, address)? != expected {
        return Err(Error::Invalid(
            "Actor companion disagrees with its covered source",
        ));
    }
    Ok(())
}
