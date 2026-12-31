use super::*;
use crate::cells::directory::security_audit::{
    self as sink, Change, Delta, Event, Initiator, Source,
};

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pending {
    pub(crate) event: Event,
    pub(crate) digest: [u8; 32],
}

pub(super) fn repository(context: &Transaction<'_>) -> crate::cells::Result<Uuid> {
    let rows = context.query(
        "SELECT repository_uuid FROM repository_identity WHERE singleton=1",
        &[],
    )?;
    let row = rows.rows.first().ok_or(crate::cells::Error::Invalid(
        "Repository identity is missing",
    ))?;
    Uuid::from_slice(result_blob(row, 0)?).map_err(crate::cells::Error::sdk)
}

impl Ledger {
    fn event(
        &self,
        context: &Transaction<'_>,
        sign_in_id: Uuid,
        change: Change,
    ) -> crate::cells::Result<Pending> {
        let event = Event {
            format: 1,
            source: Source::DeployToken,
            target: None,
            delta: Delta {
                id: Uuid::new_v4(),
                occurred_at_ms: timestamp(context.now_ms())?,
                previous_revision: self.version,
                revision: next_version(self.version)?,
                initiator: Initiator::Browser { sign_in_id },
                change,
            },
        };
        let digest = event.digest()?;
        Ok(Pending { event, digest })
    }

    pub(super) fn record(
        &mut self,
        context: &Transaction<'_>,
        sign_in_id: Uuid,
        change: Change,
    ) -> crate::cells::Result<()> {
        let pending = self.event(context, sign_in_id, change)?;
        self.version = pending.event.delta.revision;
        self.outbox.push(pending);
        Ok(())
    }

    pub(super) fn validate(&self, context: &Transaction<'_>) -> crate::cells::Result<()> {
        if self.format != 2
            || self.tokens.len() > LIMIT
            || self.outbox.len() + self.tokens.len() > AUDIT_LIMIT
            || self
                .version
                .checked_add(self.tokens.len() as u64)
                .is_none_or(|v| v > MAX_NUMBER)
        {
            return Err(crate::cells::Error::Invalid(
                "Deploy token ledger exceeds its reserved capacity",
            ));
        }
        let mut ids = std::collections::HashSet::new();
        for token in &self.tokens {
            let s = &token.summary;
            if s.id.is_nil()
                || !ids.insert(s.id)
                || s.name.is_empty()
                || s.name != s.name.trim()
                || s.name.chars().count() > 80
                || s.name.chars().any(char::is_control)
                || s.creator_name.is_empty()
                || s.creator_name.chars().count() > 160
                || s.creator_name.chars().any(char::is_control)
                || s.expires_at <= s.created_at
            {
                return Err(crate::cells::Error::Invalid(
                    "Deploy token ledger is invalid",
                ));
            }
        }
        let repository = repository(context)?;
        let mut previous = 0;
        ids.clear();
        for pending in &self.outbox {
            let d = &pending.event.delta;
            let target = match &d.change {
                Change::DeployTokenIssued { repository_id, .. }
                | Change::DeployTokenRevoked { repository_id, .. } => *repository_id,
                _ => {
                    return Err(crate::cells::Error::Invalid(
                        "Deploy token event has the wrong source",
                    ));
                }
            };
            if pending.event.source != Source::DeployToken
                || target != repository
                || !ids.insert(d.id)
                || d.revision <= previous
                || d.revision > self.version
                || pending.event.digest()? != pending.digest
            {
                return Err(crate::cells::Error::Invalid(
                    "Deploy token event binding is invalid",
                ));
            }
            previous = d.revision;
        }
        Ok(())
    }

    pub(super) fn reserve(&self, context: &Transaction<'_>) -> crate::cells::Result<()> {
        self.validate(context)?;
        let mut reserved = self.clone();
        // Every retained grant keeps a future negative slot, source revision and
        // encoded bytes. Delivery failure must never make its revoke too large.
        for (index, token) in self.tokens.iter().enumerate() {
            let mut pending = reserved.event(
                context,
                Uuid::from_u128(u128::MAX),
                Change::DeployTokenRevoked {
                    repository_id: repository(context)?,
                    credential_id: token.summary.id,
                },
            )?;
            pending.event.delta.id = Uuid::from_u128(u128::MAX - index as u128);
            pending.event.delta.occurred_at_ms = i64::MAX as u64;
            pending.digest = [255; 32];
            reserved.version = pending.event.delta.revision;
            reserved.outbox.push(pending);
        }
        if serde_json::to_vec(&reserved)?.len() > crate::cells::application::MAX_DOCUMENT_BYTES {
            return Err(crate::cells::Error::Invalid(
                "Deploy token audit reservation exceeds document capacity",
            ));
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize, PartialEq, Eq, Debug)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum AuditStatus {
    Missing,
    Legacy,
    Ready { pending: usize },
}

pub(crate) struct GetAuditStatus;

impl Read for GetAuditStatus {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 483;
    type Input = ();
    type Output = AuditStatus;

    fn execute(context: &mut Transaction<'_>, _: ()) -> crate::cells::Result<AuditStatus> {
        let Some(value) = context.document::<serde_json::Value>(KEY)? else {
            return Ok(AuditStatus::Missing);
        };
        if value.get("format").is_none() {
            return Ok(AuditStatus::Legacy);
        }
        Ok(AuditStatus::Ready {
            pending: ledger(context)?.outbox.len(),
        })
    }
}

pub(crate) struct PrepareAudit;

impl Mutation for PrepareAudit {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 483;
    type Input = ();
    type Output = AuditStatus;

    fn execute(
        context: &mut Transaction<'_>,
        _: (),
    ) -> crate::cells::Result<MutationResult<AuditStatus>> {
        match GetAuditStatus::execute(context, ())? {
            AuditStatus::Ready { .. } => {
                return Ok(MutationResult::Rejected(GetAuditStatus::execute(
                    context,
                    (),
                )?));
            }
            AuditStatus::Missing => initialize(context)?,
            AuditStatus::Legacy => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Legacy {
                    version: u64,
                    tokens: Vec<Token>,
                }
                let old: Legacy = context
                    .document(KEY)?
                    .ok_or(crate::cells::Error::SchemaUnavailable)?;
                let state = Ledger {
                    format: 2,
                    version: old.version,
                    tokens: old.tokens,
                    outbox: vec![],
                };
                state.reserve(context)?;
                context.put_document(KEY, &state)?;
            }
        }
        Ok(MutationResult::Success(GetAuditStatus::execute(
            context,
            (),
        )?))
    }
}

pub(crate) struct PendingAudit;

impl Read for PendingAudit {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 484;
    type Input = ();
    type Output = Option<Pending>;

    fn execute(context: &mut Transaction<'_>, _: ()) -> crate::cells::Result<Self::Output> {
        Ok(ledger(context)?.outbox.into_iter().next())
    }
}

pub(crate) struct Acknowledge;

impl Mutation for Acknowledge {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 484;
    type Input = sink::Ack;
    type Output = bool;

    fn execute(
        context: &mut Transaction<'_>,
        ack: sink::Ack,
    ) -> crate::cells::Result<MutationResult<bool>> {
        if ack.sequence == 0 || ack.id.is_nil() {
            return Err(crate::cells::Error::Invalid(
                "Deploy token audit acknowledgement is invalid",
            ));
        }
        let mut state = ledger(context)?;
        let Some(index) = state
            .outbox
            .iter()
            .position(|pending| pending.event.delta.id == ack.id)
        else {
            return Ok(MutationResult::Rejected(false));
        };
        if state.outbox[index].digest != ack.digest {
            return Err(crate::cells::Error::Invalid(
                "Deploy token audit acknowledgement differs",
            ));
        }
        state.outbox.remove(index);
        context.put_document(KEY, &state)?;
        Ok(MutationResult::Success(true))
    }
}
