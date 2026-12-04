use super::*;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Applied {
    generation: Uuid,
    revision: u64,
    at_ms: u64,
}

fn key(team: Uuid) -> String {
    format!("organization/membership/v1/applied/{team}")
}

pub(super) fn remember(
    context: &Transaction<'_>,
    team: Uuid,
    generation: Uuid,
    revision: u64,
) -> Result<()> {
    let at_ms = u64::try_from(context.now_ms())
        .map_err(|_| Error::Invalid("organization clock is negative"))?;
    context.put_document(
        &key(team),
        &Applied {
            generation,
            revision,
            at_ms,
        },
    )
}

pub(in crate::cells::organization) fn at(
    context: &Transaction<'_>,
    team: Uuid,
    generation: Uuid,
    revision: Option<u64>,
) -> Result<Option<u64>> {
    // This is informational, never membership authority. Old completed frames
    // legitimately have no time record; replay must not invent their timestamp.
    Ok(context
        .document::<Applied>(&key(team))?
        .filter(|saved| saved.generation == generation && Some(saved.revision) == revision)
        .map(|saved| saved.at_ms))
}
