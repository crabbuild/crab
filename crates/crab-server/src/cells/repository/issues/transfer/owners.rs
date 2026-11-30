use super::*;
use crate::{
    auth::ActorAuthority,
    cells::repository::{
        RepositoryActor, RepositoryAuthor,
        actors::{self, ActorAddress, TransferField},
    },
};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Owner {
    pub field: TransferField,
    pub authority: ActorAuthority,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(transparent)]
pub(crate) struct Owners(pub Vec<Owner>);

pub(in crate::cells::repository) enum Witness {
    Recorded(RepositoryAuthor),
    Marker([u8; 32]),
}

pub(in crate::cells::repository) fn witnesses(
    frame: &Frame,
) -> Result<Vec<(TransferField, Witness)>> {
    let mut values = Vec::new();
    match &frame.records {
        Records::Issue { header } => values.push((
            TransferField::Issue,
            Witness::Recorded(header.issue.author.clone()),
        )),
        Records::Comments { items, .. } => values.extend(items.iter().map(|item| {
            (
                TransferField::Comment {
                    number: item.record.number,
                },
                Witness::Recorded(item.record.author.clone()),
            )
        })),
        Records::Activity { items, edits, .. } => {
            values.extend(items.iter().map(|event| {
                (
                    TransferField::Activity {
                        number: event.number,
                    },
                    Witness::Recorded(event.actor.clone()),
                )
            }));
            for edit in edits {
                let raw = serde_json::to_value(edit)?;
                if let Some(redaction) = raw.get("redaction").filter(|value| !value.is_null()) {
                    let actor = serde_json::from_value(
                        redaction
                            .get("author")
                            .cloned()
                            .ok_or(Error::Invalid("Transfer edit redactor is missing"))?,
                    )?;
                    values.push((
                        TransferField::EditRedactor {
                            number: edit.number,
                        },
                        Witness::Recorded(actor),
                    ));
                }
            }
        }
        Records::Reactions { page } => {
            let raw = serde_json::to_value(page)?;
            let rows = raw
                .get("rows")
                .and_then(serde_json::Value::as_array)
                .ok_or(Error::Invalid("Transfer reaction source is invalid"))?;
            let mut index = 0;
            for row in rows {
                let position = row
                    .get("position")
                    .and_then(|value| value.get("entry"))
                    .ok_or(Error::Invalid("Transfer reaction position is missing"))?;
                if position.get("kind").and_then(serde_json::Value::as_str) == Some("actor") {
                    let marker = serde_json::from_value(
                        position
                            .get("digest")
                            .cloned()
                            .ok_or(Error::Invalid("Transfer reaction witness is missing"))?,
                    )?;
                    values.push((TransferField::Reaction { index }, Witness::Marker(marker)));
                    index += 1;
                }
            }
        }
    }
    for upload in frame.records.uploads() {
        values.push((
            TransferField::Attachment { id: upload.id },
            Witness::Recorded(upload.owner.clone()),
        ));
    }
    let mut unique = std::collections::BTreeMap::new();
    for (field, witness) in values {
        let key = serde_json::to_string(&field)?;
        if let Some((_, previous)) = unique.get(&key) {
            let equal = match (previous, &witness) {
                (Witness::Recorded(a), Witness::Recorded(b)) => a == b,
                (Witness::Marker(a), Witness::Marker(b)) => a == b,
                _ => false,
            };
            if !equal {
                return Err(Error::Invalid(
                    "Transfer field has conflicting source attribution",
                ));
            }
        } else {
            unique.insert(key, (field, witness));
        }
    }
    Ok(unique.into_values().collect())
}

impl Owners {
    pub(crate) fn authority(&self, field: &TransferField) -> Result<ActorAuthority> {
        self.0
            .iter()
            .find(|owner| &owner.field == field)
            .map(|owner| owner.authority)
            .ok_or(Error::SchemaUnavailable)
    }
    pub(super) fn optional(&self, field: &TransferField) -> Option<ActorAuthority> {
        self.0
            .iter()
            .find(|owner| &owner.field == field)
            .map(|owner| owner.authority)
    }
    pub(super) fn reactions(&self) -> Result<Vec<ActorAuthority>> {
        let mut values = self
            .0
            .iter()
            .filter_map(|owner| match owner.field {
                TransferField::Reaction { index } => Some((index, owner.authority)),
                _ => None,
            })
            .collect::<Vec<_>>();
        values.sort_by_key(|(index, _)| *index);
        if values
            .iter()
            .enumerate()
            .any(|(index, (actual, _))| usize::from(*actual) != index)
        {
            return Err(Error::SchemaUnavailable);
        }
        Ok(values.into_iter().map(|(_, owner)| owner).collect())
    }
    pub(super) fn validate(&self, frame: &Frame) -> Result<()> {
        let witnesses = witnesses(frame)?;
        if witnesses.len() != self.0.len() {
            return Err(Error::Invalid(
                "Transfer owner evidence does not cover its exact source frame",
            ));
        }
        let mut unique = std::collections::BTreeSet::new();
        for owner in &self.0 {
            owner.authority.validate().map_err(Error::Invalid)?;
            if !unique.insert(serde_json::to_string(&owner.field)?)
                || !witnesses.iter().any(|(field, _)| field == &owner.field)
            {
                return Err(Error::Invalid(
                    "Transfer owner evidence is duplicated or outside its frame",
                ));
            }
        }
        Ok(())
    }
}

pub(super) fn capture(
    context: &Transaction<'_>,
    frame: &Frame,
    reactions: Option<Vec<ActorAuthority>>,
) -> Result<Owners> {
    let reactions = reactions.unwrap_or_default();
    let mut values = Vec::new();
    for (field, witness) in witnesses(frame)? {
        let address = match &field {
            TransferField::Issue => Some(ActorAddress::Resource {
                target: Target::Issue {
                    number: frame.source.issue,
                },
            }),
            TransferField::Comment { number } => Some(ActorAddress::Resource {
                target: Target::IssueComment {
                    issue: frame.source.issue,
                    number: *number,
                },
            }),
            TransferField::Activity { number } => Some(ActorAddress::Activity { number: *number }),
            TransferField::Attachment { id } => Some(ActorAddress::Attachment { id: *id }),
            TransferField::EditRedactor { number } => {
                let Records::Activity { items, .. } = &frame.records else {
                    return Err(Error::SchemaUnavailable);
                };
                let event = items
                    .iter()
                    .find(|event| event.number == *number)
                    .ok_or(Error::SchemaUnavailable)?;
                Some(ActorAddress::Attribution {
                    target: actors::AttributionTarget::EditRedactor {
                        target: event.target,
                        revision: *number,
                    },
                })
            }
            TransferField::Reaction { .. } => None,
        };
        let authority = match (address, witness, &field) {
            (Some(address), Witness::Recorded(attribution), _) => {
                actors::load(context, &address, &attribution)?.authority
            }
            (None, Witness::Marker(_), TransferField::Reaction { index }) => *reactions
                .get(usize::from(*index))
                .ok_or(Error::SchemaUnavailable)?,
            _ => return Err(Error::SchemaUnavailable),
        };
        values.push(Owner { field, authority });
    }
    let owners = Owners(values);
    owners.validate(frame)?;
    Ok(owners)
}

pub(super) fn bind(
    context: &Transaction<'_>,
    request: Uuid,
    ordinal: u64,
    frame: &Frame,
    owners: &Owners,
) -> Result<()> {
    owners.validate(frame)?;
    for (field, witness) in witnesses(frame)? {
        let authority = owners.authority(&field)?;
        let address = ActorAddress::TransferRecord {
            request,
            ordinal,
            field,
        };
        match witness {
            Witness::Recorded(attribution) => actors::bind(
                context,
                &address,
                &RepositoryActor {
                    authority,
                    attribution,
                },
            )?,
            Witness::Marker(marker) => actors::bind_marker(context, &address, authority, marker)?,
        }
    }
    Ok(())
}

pub(super) fn load(
    context: &Transaction<'_>,
    request: Uuid,
    ordinal: u64,
    frame: &Frame,
) -> Result<Owners> {
    let mut owners = Vec::new();
    for (field, witness) in witnesses(frame)? {
        let address = ActorAddress::TransferRecord {
            request,
            ordinal,
            field: field.clone(),
        };
        let authority = match witness {
            Witness::Recorded(attribution) => {
                actors::load(context, &address, &attribution)?.authority
            }
            Witness::Marker(marker) => actors::marker_authority(context, &address, marker)?,
        };
        owners.push(Owner { field, authority });
    }
    Ok(Owners(owners))
}

pub(super) fn forget(
    context: &Transaction<'_>,
    request: Uuid,
    ordinal: u64,
    owners: &Owners,
) -> Result<()> {
    for owner in &owners.0 {
        actors::collect(
            context,
            &ActorAddress::TransferRecord {
                request,
                ordinal,
                field: owner.field.clone(),
            },
        )?;
    }
    Ok(())
}
