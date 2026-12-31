//! Private, permanently deduplicated account security events.

use super::*;

const MAX_EVENT_BYTES: usize = 32 * 1024;
const PAGE_BYTES: usize = 512 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Managed {
    pub(crate) id: Uuid,
    pub(crate) version: u64,
    pub(crate) active: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Initiator {
    Operator { certificate_sha256: [u8; 32] },
    // The source authenticates this event's target issuer; no duplicate issuer
    // string can disagree with that identity or exhaust negative-event capacity.
    Provisioning,
    SignIn,
    Browser { sign_in_id: Uuid },
    ProviderLogout { delivery_id: Uuid },
    SessionMaintenance,
    CredentialMaintenance,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Change {
    ScimUserDeleted {
        resource_id: Uuid,
        version: u64,
    },
    DeployTokenIssued {
        repository_id: Uuid,
        credential_id: Uuid,
        expires_at: u64,
    },
    DeployTokenRevoked {
        repository_id: Uuid,
        credential_id: Uuid,
    },
    SignInRejected {
        issuer: String,
        attempt_id: Uuid,
        stage: SignInStage,
        outcome: SignInOutcome,
    },
    CredentialIssued {
        credential_id: Uuid,
        account_revision: u64,
        scope: crate::auth::account_credentials::Scope,
        expires_at: u64,
    },
    CredentialRevoked {
        credential_id: Uuid,
        account_revision: u64,
        reason: CredentialRevocation,
    },
    SessionFence,
    SessionIssued {
        sign_in_id: Uuid,
        account_revision: u64,
        session_generation: u64,
    },
    GitIssued {
        sign_in_id: Uuid,
        account_revision: u64,
        session_generation: u64,
        credential_id: Uuid,
        repository_id: Uuid,
        access: crate::RepositoryAccess,
        close_related_issues: bool,
    },
    GitBatchFenced {
        sign_in_id: Uuid,
        credential_ids: Vec<Uuid>,
    },
    SessionRevoked {
        sign_in_id: Uuid,
    },
    OperatorHold {
        before: bool,
        after: bool,
    },
    ManagedState {
        before: Option<Managed>,
        after: Managed,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SignInStage {
    Request,
    Discovery,
    Exchange,
    Verification,
    Profile,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SignInOutcome {
    Rejected,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CredentialRevocation {
    Explicit,
    AccountChanged,
    Expired,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Delta {
    pub(crate) id: Uuid,
    pub(crate) occurred_at_ms: u64,
    // These revisions belong to the envelope's source authority. Account uses
    // its lifecycle fence, not the Directory recording sequence.
    pub(crate) previous_revision: u64,
    pub(crate) revision: u64,
    pub(crate) initiator: Initiator,
    pub(crate) change: Change,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Source {
    ScimUser,
    DeployToken,
    Flow,
    Account,
    IdentitySessions,
    Session,
    PersonalToken,
    S3Key,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Event {
    pub(crate) format: u32,
    pub(crate) source: Source,
    pub(crate) target: Option<IdentityKey>,
    pub(crate) delta: Delta,
}

impl Event {
    pub(crate) fn bytes(&self) -> Result<Vec<u8>> {
        match (self.source, &self.target) {
            (Source::Flow | Source::DeployToken, None) => (),
            (Source::Flow | Source::DeployToken, Some(_)) | (_, None) => {
                return Err(Error::Invalid(
                    "security audit target does not match its source",
                ));
            }
            (_, Some(target)) => target.validate()?,
        }
        let d = &self.delta;
        let valid_change = match (self.source, &d.initiator, &d.change) {
            (
                Source::ScimUser,
                Initiator::Provisioning,
                Change::ScimUserDeleted {
                    resource_id,
                    version,
                },
            ) => !resource_id.is_nil() && *version > 1 && *version == d.revision,
            (
                Source::DeployToken,
                Initiator::Browser { sign_in_id },
                Change::DeployTokenIssued {
                    repository_id,
                    credential_id,
                    expires_at,
                },
            ) => {
                !sign_in_id.is_nil()
                    && !repository_id.is_nil()
                    && !credential_id.is_nil()
                    && *expires_at > 0
            }
            (
                Source::DeployToken,
                Initiator::Browser { sign_in_id },
                Change::DeployTokenRevoked {
                    repository_id,
                    credential_id,
                },
            ) => !sign_in_id.is_nil() && !repository_id.is_nil() && !credential_id.is_nil(),
            (
                Source::Flow,
                Initiator::SignIn,
                Change::SignInRejected {
                    issuer, attempt_id, ..
                },
            ) => {
                !attempt_id.is_nil()
                    && !issuer.is_empty()
                    && issuer.chars().count() <= 4096
                    && !issuer.chars().any(char::is_control)
            }
            (
                source @ (Source::PersonalToken | Source::S3Key),
                Initiator::Browser { sign_in_id },
                Change::CredentialIssued {
                    credential_id,
                    scope,
                    expires_at,
                    ..
                },
            ) => {
                !sign_in_id.is_nil()
                    && !credential_id.is_nil()
                    && *expires_at > 0
                    && matches!(
                        (source, scope.family()),
                        (
                            Source::PersonalToken,
                            crate::auth::account_credentials::Family::PersonalToken
                        ) | (
                            Source::S3Key,
                            crate::auth::account_credentials::Family::S3Key
                        )
                    )
            }
            (
                Source::PersonalToken | Source::S3Key,
                initiator,
                Change::CredentialRevoked {
                    credential_id,
                    reason,
                    ..
                },
            ) => {
                !credential_id.is_nil()
                    && match (initiator, reason) {
                        (Initiator::Browser { sign_in_id }, CredentialRevocation::Explicit) => {
                            !sign_in_id.is_nil()
                        }
                        (
                            Initiator::CredentialMaintenance,
                            CredentialRevocation::AccountChanged | CredentialRevocation::Expired,
                        ) => true,
                        _ => false,
                    }
            }
            (
                Source::Account,
                Initiator::Operator { .. },
                Change::OperatorHold { before, after },
            ) => before != after,
            (Source::Account, Initiator::Provisioning, Change::ManagedState { before, after }) => {
                !after.id.is_nil()
                    && after.version > 0
                    && before.is_none_or(|old| {
                        old.id == after.id
                            && old.version > 0
                            && old.version < after.version
                            && old.active != after.active
                    })
            }
            (
                Source::IdentitySessions,
                Initiator::ProviderLogout { delivery_id },
                Change::SessionFence,
            ) => !delivery_id.is_nil(),
            (Source::Session, Initiator::SignIn, Change::SessionIssued { sign_in_id, .. }) => {
                !sign_in_id.is_nil()
            }
            (
                Source::Session,
                Initiator::Browser { sign_in_id: actor },
                Change::GitIssued {
                    sign_in_id,
                    credential_id,
                    repository_id,
                    access,
                    close_related_issues,
                    ..
                },
            ) => {
                !sign_in_id.is_nil()
                    && actor == sign_in_id
                    && !credential_id.is_nil()
                    && !repository_id.is_nil()
                    && matches!(
                        access,
                        crate::RepositoryAccess::Read | crate::RepositoryAccess::Write
                    )
                    && (!close_related_issues || *access == crate::RepositoryAccess::Write)
            }
            (
                Source::Session,
                Initiator::Browser { sign_in_id: actor },
                Change::GitBatchFenced {
                    sign_in_id,
                    credential_ids,
                },
            ) => {
                !sign_in_id.is_nil()
                    && actor == sign_in_id
                    && credential_ids.len() <= 10
                    && credential_ids.iter().all(|id| !id.is_nil())
                    && credential_ids
                        .iter()
                        .collect::<std::collections::HashSet<_>>()
                        .len()
                        == credential_ids.len()
            }
            (Source::Session, initiator, Change::SessionRevoked { sign_in_id }) => {
                !sign_in_id.is_nil()
                    && match initiator {
                        Initiator::Browser { sign_in_id: actor } => actor == sign_in_id,
                        Initiator::ProviderLogout { delivery_id } => !delivery_id.is_nil(),
                        Initiator::SessionMaintenance => true,
                        _ => false,
                    }
            }
            _ => false,
        };
        if self.format != 1
            || d.id.is_nil()
            || !valid_change
            || d.previous_revision.checked_add(1) != Some(d.revision)
            || d.occurred_at_ms > i64::MAX as u64
        {
            return Err(Error::Invalid("account security event is invalid"));
        }
        let bytes = serde_json::to_vec(self).map_err(Error::sdk)?;
        if bytes.len() > MAX_EVENT_BYTES {
            return Err(Error::Invalid(
                "account security event exceeds its byte limit",
            ));
        }
        Ok(bytes)
    }

    pub(crate) fn digest(&self) -> Result<[u8; 32]> {
        Ok(*blake3::hash(&self.bytes()?).as_bytes())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Ack {
    pub(crate) id: Uuid,
    pub(crate) digest: [u8; 32],
    pub(crate) sequence: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Status {
    Missing,
    Ready { format: u32, through: u64 },
}

pub(crate) struct GetStatus;

impl Read for GetStatus {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 86;
    type Input = ();
    type Output = Status;

    fn execute(context: &mut Transaction<'_>, _: ()) -> Result<Status> {
        if context
            .query(
                "SELECT 1 FROM sqlite_master WHERE type='table' AND name='security_audit_identity'",
                &[],
            )?
            .rows
            .is_empty()
        {
            return Ok(Status::Missing);
        }
        let rows = context.query(
            "SELECT format, next_sequence FROM security_audit_identity WHERE singleton=1",
            &[],
        )?;
        let Some([SqlValue::Integer(1), SqlValue::Integer(next)]) =
            rows.rows.first().map(Vec::as_slice)
        else {
            return Err(Error::Invalid("security audit schema is invalid"));
        };
        let next = u64::try_from(*next)
            .map_err(|_| Error::Invalid("security audit sequence is invalid"))?;
        if next == 0 {
            return Err(Error::Invalid("security audit sequence is invalid"));
        }
        Ok(Status::Ready {
            format: 1,
            through: next - 1,
        })
    }
}

pub(crate) struct Prepare;

impl Mutation for Prepare {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 86;
    type Input = ();
    type Output = Status;

    fn execute(context: &mut Transaction<'_>, _: ()) -> Result<MutationResult<Status>> {
        if GetStatus::execute(context, ())? == Status::Missing {
            context.install_schema(include_str!("security_audit/schema.sql"))?;
        }
        Ok(MutationResult::Success(GetStatus::execute(context, ())?))
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AppendInput {
    pub(crate) event: Event,
    pub(crate) digest: [u8; 32],
}

pub(crate) struct Append;

impl Mutation for Append {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 87;
    type Input = AppendInput;
    type Output = Ack;

    fn execute(context: &mut Transaction<'_>, input: AppendInput) -> Result<MutationResult<Ack>> {
        let Status::Ready { through, .. } = GetStatus::execute(context, ())? else {
            return Err(Error::SchemaUnavailable);
        };
        let body = input.event.bytes()?;
        if input.event.digest()? != input.digest {
            return Err(Error::Invalid("security audit digest does not match"));
        }
        let id = input.event.delta.id;
        let rows = context.query(
            "SELECT sequence, digest FROM security_audit_events WHERE id=?",
            &[SqlValue::Blob(id.as_bytes().to_vec())],
        )?;
        if let Some([SqlValue::Integer(sequence), SqlValue::Blob(digest)]) =
            rows.rows.first().map(Vec::as_slice)
        {
            if digest.as_slice() != input.digest {
                return Err(Error::Invalid("security audit event ID was reused"));
            }
            return Ok(MutationResult::Success(Ack {
                id,
                digest: input.digest,
                sequence: u64::try_from(*sequence)
                    .map_err(|_| Error::Invalid("security audit sequence is invalid"))?,
            }));
        }
        let sequence = through
            .checked_add(1)
            .filter(|n| *n < i64::MAX as u64)
            .ok_or(Error::Invalid("security audit sequence exhausted"))?;
        context.query("INSERT INTO security_audit_events(sequence,id,digest,recorded_at_ms,body) VALUES (?,?,?,?,?)", &[SqlValue::Integer(sequence as i64), SqlValue::Blob(id.as_bytes().to_vec()), SqlValue::Blob(input.digest.to_vec()), SqlValue::Integer(context.now_ms()), SqlValue::Blob(body)])?;
        context.query(
            "UPDATE security_audit_identity SET next_sequence=? WHERE singleton=1",
            &[SqlValue::Integer((sequence + 1) as i64)],
        )?;
        Ok(MutationResult::Success(Ack {
            id,
            digest: input.digest,
            sequence,
        }))
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Filter {
    pub(crate) target: Option<IdentityKey>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Cursor {
    pub(crate) filter: Filter,
    pub(crate) through: u64,
    pub(crate) after: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PageInput {
    pub(crate) filter: Filter,
    pub(crate) continuation: Option<Cursor>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub(crate) sequence: u64,
    pub(crate) recorded_at_ms: u64,
    pub(crate) event: Event,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Page {
    pub(crate) through: u64,
    pub(crate) entries: Vec<Entry>,
    pub(crate) next: Option<Cursor>,
}

pub(crate) struct Export;

impl Read for Export {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 87;
    type Input = PageInput;
    type Output = Page;

    fn execute(context: &mut Transaction<'_>, input: PageInput) -> Result<Page> {
        let Status::Ready {
            through: highest, ..
        } = GetStatus::execute(context, ())?
        else {
            return Err(Error::SchemaUnavailable);
        };
        if let Some(target) = &input.filter.target {
            target.validate()?;
        }
        let (after, through) = match &input.continuation {
            Some(cursor)
                if cursor.filter == input.filter
                    && cursor.after <= cursor.through
                    && cursor.through <= highest =>
            {
                (cursor.after, cursor.through)
            }
            Some(_) => return Err(Error::Invalid("security audit continuation does not match")),
            None => (0, highest),
        };
        // Bound raw rows as well as output: a selective filter cannot make one
        // export command scan the lifetime ledger or exceed the native result budget.
        let rows = context.query("SELECT sequence,recorded_at_ms,digest,body FROM security_audit_events WHERE sequence>? AND sequence<=? ORDER BY sequence LIMIT 12", &[SqlValue::Integer(after as i64), SqlValue::Integer(through as i64)])?;
        if rows.rows.is_empty() && after < through {
            return Err(Error::Invalid(
                "security audit ledger has a missing sequence",
            ));
        }
        let mut scanned = after;
        let mut entries = Vec::new();
        let mut bytes = 0;
        for row in rows.rows {
            let [
                SqlValue::Integer(sequence),
                SqlValue::Integer(recorded),
                SqlValue::Blob(digest),
                SqlValue::Blob(body),
            ] = row.as_slice()
            else {
                return Err(Error::Invalid("security audit row is invalid"));
            };
            bytes += body.len();
            if bytes > PAGE_BYTES {
                return Err(Error::Invalid("security audit page exceeds its byte limit"));
            }
            let event: Event = serde_json::from_slice(body).map_err(Error::sdk)?;
            if event.digest()?.as_slice() != digest.as_slice() {
                return Err(Error::Invalid(
                    "security audit stored digest does not match",
                ));
            }
            let previous = scanned;
            scanned = u64::try_from(*sequence)
                .map_err(|_| Error::Invalid("security audit sequence is invalid"))?;
            if previous.checked_add(1) != Some(scanned) || scanned > through {
                return Err(Error::Invalid("security audit sequence is invalid"));
            }
            if input
                .filter
                .target
                .as_ref()
                .is_none_or(|target| event.target.as_ref() == Some(target))
            {
                entries.push(Entry {
                    sequence: scanned,
                    recorded_at_ms: u64::try_from(*recorded)
                        .map_err(|_| Error::Invalid("security audit timestamp is invalid"))?,
                    event,
                });
            }
        }
        Ok(Page {
            through,
            entries,
            next: (scanned < through).then_some(Cursor {
                filter: input.filter,
                through,
                after: scanned,
            }),
        })
    }
}

#[cfg(test)]
#[path = "security_audit_tests.rs"]
mod tests;
