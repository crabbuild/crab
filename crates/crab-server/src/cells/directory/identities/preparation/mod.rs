use super::*;
use crate::auth::connections::ClientConfig;

const SOURCE: &str = "directory/v1/identity-preparation";
// Includes room for the continuation row at the maximum UTF-8 identity width.
const BATCH: usize = 50;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Progress {
    pub connection: Uuid,
    pub connection_version: u64,
    pub client: ClientConfig,
    pub actor: Uuid,
    pub reason: String,
    pub after: Option<Uuid>,
    pub copied: u64,
    pub complete: bool,
}

impl Progress {
    pub(in crate::cells::directory) fn validate_definition(&self) -> Result<()> {
        if self.connection.is_nil() || !(1..=MAX_VERSION).contains(&self.connection_version) {
            return Err(Error::Invalid("Identity source preparation is invalid"));
        }
        self.client.validate().map_err(Error::Invalid)?;
        Ok(())
    }
    /// Digest the completed original registration without mutable audit metadata.
    pub(crate) fn completed_digest(&self) -> Result<[u8; 32]> {
        if !self.complete {
            return Err(Error::Invalid("Identity source preparation is incomplete"));
        }
        self.validate_definition()?;
        Ok(blake3::derive_key(
            "crab prepared original identity source v1",
            &serde_json::to_vec(&(self.connection, self.connection_version, &self.client))?,
        ))
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Input {
    pub connection: Uuid,
    pub connection_version: u64,
    pub client: ClientConfig,
    pub actor: Uuid,
    pub reason: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Applied(Box<Progress>),
    UnknownConnection,
    SourceMismatch,
    SourceConflict,
    BindingConflict,
}

pub(crate) struct Status;
impl Read for Status {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 47;
    type Input = ();
    type Output = Option<Progress>;
    fn execute(context: &mut Transaction<'_>, _: ()) -> Result<Self::Output> {
        selected(context)
    }
}

pub(in crate::cells::directory) fn selected(context: &Transaction<'_>) -> Result<Option<Progress>> {
    let progress: Option<Progress> = context.document(SOURCE)?;
    if let Some(progress) = &progress {
        progress.validate_definition()?;
    }
    Ok(progress)
}

pub(in crate::cells::directory) fn fences_origin(
    context: &Transaction<'_>,
    issuer: &str,
) -> Result<bool> {
    Ok(selected(context)?.is_some_and(|progress| progress.client.issuer() == issuer))
}

pub(in crate::cells::directory) fn validate_draft_change(
    context: &Transaction<'_>,
    connection: Uuid,
    client: &ClientConfig,
) -> Result<()> {
    if selected(context)?
        .is_some_and(|progress| progress.connection == connection && progress.client != *client)
    {
        return Err(Error::Invalid(
            "The prepared source client is immutable until the identity cutover is complete",
        ));
    }
    Ok(())
}

pub(crate) struct Prepare;
impl Mutation for Prepare {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 43;
    type Input = Input;
    type Output = Outcome;
    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        validate_operator_attribution(context, input.actor, &input.reason)?;
        input.client.validate().map_err(Error::Invalid)?;
        let Some(draft) = connections::platform::GetDraft::execute(context, input.connection)?
        else {
            return Ok(MutationResult::Rejected(Outcome::UnknownConnection));
        };
        if draft.version != input.connection_version || draft.client != input.client {
            return Ok(MutationResult::Rejected(Outcome::SourceMismatch));
        }
        if !connections::oidc_applications::permits_definition(
            context,
            &input.client,
            input.connection,
        )? {
            return Ok(MutationResult::Rejected(Outcome::SourceConflict));
        }
        let existing = selected(context)?;
        let mut progress = if let Some(existing) = existing {
            if existing.connection != input.connection || existing.client != input.client {
                return Ok(MutationResult::Rejected(Outcome::SourceConflict));
            }
            if existing.complete {
                return Ok(MutationResult::Success(Outcome::Applied(Box::new(
                    existing,
                ))));
            }
            existing
        } else {
            Progress {
                connection: input.connection,
                connection_version: input.connection_version,
                client: input.client,
                actor: input.actor,
                reason: input.reason,
                after: None,
                copied: 0,
                complete: false,
            }
        };
        let after = progress.after.unwrap_or(Uuid::nil());
        let rows = context.query(
            &format!(
                "SELECT account_id, subject FROM account_origins \
                 WHERE issuer = ? AND account_id > ? ORDER BY account_id LIMIT {}",
                BATCH + 1
            ),
            &[
                SqlValue::Text(progress.client.issuer().into()),
                SqlValue::Blob(after.as_bytes().to_vec()),
            ],
        )?;
        progress.complete = rows.rows.len() <= BATCH;
        for row in rows.rows.into_iter().take(BATCH) {
            let [SqlValue::Blob(account), SqlValue::Text(subject)] = row.as_slice() else {
                return Err(Error::Invalid("Retained account origin is invalid"));
            };
            let account = Uuid::from_slice(account).map_err(Error::sdk)?;
            let identity = Identity {
                connection: progress.connection,
                identity: IdentityKey {
                    issuer: progress.client.issuer().into(),
                    subject: subject.clone(),
                },
            };
            if let Some(binding) = LookupIdentity::execute(context, identity.clone())? {
                if binding.account != account
                    || binding.owner != connections::Owner::Platform
                    || !binding.active
                {
                    return Ok(MutationResult::Rejected(Outcome::BindingConflict));
                }
            } else {
                let result = OperatorSetBinding::execute(
                    context,
                    OperatorChange {
                        actor: progress.actor,
                        connection_version: progress.connection_version,
                        account,
                        identity,
                        expected_version: 0,
                        active: true,
                        reason: progress.reason.clone(),
                    },
                )?;
                if !matches!(result, MutationResult::Success(super::Outcome::Applied(_))) {
                    return Err(Error::Invalid("Retained identity binding was not prepared"));
                }
            }
            progress.after = Some(account);
            progress.copied = progress
                .copied
                .checked_add(1)
                .filter(|copied| *copied <= MAX_VERSION)
                .ok_or(Error::Invalid("Identity preparation count limit reached"))?;
        }
        // Origin creation is fenced by this same transaction. A random UUID
        // inserted behind the cursor must never escape the completed inventory.
        context.put_document(SOURCE, &progress)?;
        advance(context)?;
        Ok(MutationResult::Success(Outcome::Applied(Box::new(
            progress,
        ))))
    }
}

#[cfg(test)]
mod tests;
