use super::*;
use crate::auth::connections::{ClientConfig, Draft, validate_draft};

const DRAFTS: &str = "tenant/v1/connection-drafts/";

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChangeDraft {
    pub actor: Uuid,
    pub connection: Uuid,
    pub expected_version: u64,
    pub name: String,
    pub client: ClientConfig,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DraftKey {
    pub actor: Uuid,
    pub connection: Uuid,
}

pub(crate) struct GetDraft;
impl Read for GetDraft {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 4;
    type Input = DraftKey;
    type Output = Option<Draft>;
    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        valid_actor(input.connection)?;
        context.document(&format!("{DRAFTS}{}", input.connection))
    }
}

pub(crate) struct SetDraft;
impl Mutation for SetDraft {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 3;
    type Input = ChangeDraft;
    type Output = Change<Draft>;
    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        valid_actor(input.connection)?;
        if input.expected_version > MAX_VERSION {
            return Err(Error::Invalid(
                "Connection configuration version is invalid",
            ));
        }
        validate_draft(&input.name, &input.client).map_err(Error::Invalid)?;
        let key = format!("{DRAFTS}{}", input.connection);
        let previous = context.document::<Draft>(&key)?;
        let version = previous.as_ref().map_or(0, |draft| draft.version);
        if input.expected_version != version {
            return Ok(MutationResult::Rejected(Change::Conflict));
        }
        if let Some(previous) = &previous {
            input
                .client
                .validate_replacement(&previous.client)
                .map_err(Error::Invalid)?;
        }
        if let Some(previous) = previous
            && previous.name == input.name
            && previous.client == input.client
        {
            return Ok(MutationResult::Success(Change::Applied(previous)));
        }
        if version == MAX_VERSION {
            return Err(Error::Invalid(
                "Connection configuration revision limit reached",
            ));
        }
        let draft = Draft {
            id: input.connection,
            name: input.name,
            client: input.client,
            version: version + 1,
        };
        context.put_document(&key, &draft)?;
        advance(
            context,
            input.actor,
            Action::ConnectionDraftChanged {
                connection: draft.id,
                version: draft.version,
            },
        )?;
        Ok(MutationResult::Success(Change::Applied(draft)))
    }
}

#[cfg(test)]
mod tests;
