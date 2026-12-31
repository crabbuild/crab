use super::*;
use crate::cells::directory::IdentityKey;
use crate::cells::organization::teams::sync::{SyncAction, SyncInput};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "TeamIdentityGroupChange"))]
pub(crate) enum OwnerChange {
    Link { group: Uuid, enrollment: Enrollment },
    Unlink { generation: Uuid },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct OwnerRequest {
    pub actor: Uuid,
    pub team: Uuid,
    pub request_id: Uuid,
    pub version: u64,
    pub change: OwnerChange,
}

impl OwnerRequest {
    pub(crate) fn valid(&self) -> bool {
        !self.actor.is_nil()
            && !self.team.is_nil()
            && !self.request_id.is_nil()
            && (1..=MAX_VERSION).contains(&self.version)
            && match self.change {
                OwnerChange::Link { group, .. } => !group.is_nil(),
                OwnerChange::Unlink { generation } => !generation.is_nil(),
            }
    }

    fn digest(&self, context: &Transaction<'_>) -> Result<blake3::Hash> {
        if !self.valid() {
            return Err(Error::Invalid("identity-group request is invalid"));
        }
        let organization = record(context)?.ok_or(Error::NotInitialized)?.id;
        let mut hash =
            blake3::Hasher::new_derive_key("crab organization identity-group request v1");
        hash.update(organization.as_bytes());
        hash.update(&encode(self)?);
        Ok(hash.finalize())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct OwnerConsent {
    pub request_id: Uuid,
    pub actor: Uuid,
    pub identity: IdentityKey,
    pub member_version: u64,
    pub membership_epoch: u64,
    pub account_revision: u64,
}

impl OwnerConsent {
    pub(crate) fn valid(&self) -> bool {
        !self.request_id.is_nil()
            && !self.actor.is_nil()
            && self.identity.validate().is_ok()
            && (1..=MAX_VERSION).contains(&self.member_version)
            && (1..=self.member_version).contains(&self.membership_epoch)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ProjectionOrigin {
    Automatic {
        issuer: String,
    },
    Owner {
        issuer: String,
        consent: Box<OwnerConsent>,
    },
}

impl ProjectionOrigin {
    pub(crate) fn issuer(&self) -> &str {
        match self {
            Self::Automatic { issuer } | Self::Owner { issuer, .. } => issuer,
        }
    }

    pub(crate) fn valid(&self, action: SyncAction) -> bool {
        let issuer = self.issuer();
        if issuer.is_empty()
            || issuer.chars().count() > 4096
            || issuer.chars().any(char::is_control)
        {
            return false;
        }
        match (self, action) {
            (Self::Automatic { .. }, SyncAction::Refresh | SyncAction::Retire) => true,
            (
                Self::Owner { consent, .. },
                SyncAction::Link { actor, .. } | SyncAction::Unlink { actor, .. },
            ) => consent.valid() && consent.actor == actor,
            _ => false,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct OwnerIncarnation {
    pub member_version: u64,
    pub membership_epoch: u64,
}

pub(crate) struct CaptureOwnerConsent;

impl Read for CaptureOwnerConsent {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 116;
    type Input = OwnerRequest;
    type Output = Option<OwnerIncarnation>;

    fn execute(context: &mut Transaction<'_>, input: OwnerRequest) -> Result<Self::Output> {
        ensure_ready(context)?;
        input.digest(context)?;
        let Some(value) = member(context, input.actor)?
            .filter(|member| member.active && member.role == Role::Owner)
        else {
            return Ok(None);
        };
        if !teams::team(context, input.team)?.is_some_and(|team| team.version == input.version) {
            return Ok(None);
        }
        Ok(Some(OwnerIncarnation {
            member_version: value.version,
            membership_epoch: teams::membership_epoch(context, input.actor)?,
        }))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct OwnerSource {
    pub issuer: String,
    pub generation: Uuid,
    pub revision: u64,
    pub core_digest: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum OwnerOutcome {
    Admitted {
        consent: Box<OwnerConsent>,
        source: OwnerSource,
        progress: Progress,
        complete: bool,
    },
    NoEffect {
        consent: Box<OwnerConsent>,
        reason: NoEffectReason,
    },
    NoConsent {
        authority: NoConsentAuthority,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum NoConsentAuthority {
    TeamChanged { version: Option<u64> },
    OwnerUnavailable { member_version: u64 },
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NoEffectReason {
    NativeAuthorityChanged,
    AccountFenced { revision: u64 },
    SourceSuperseded { from: u64, through: u64 },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(
    tag = "state",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(crate) enum OwnerRequestState {
    Missing,
    Saved(Box<OwnerOutcome>),
    SubmissionConflict,
}

pub(crate) struct OwnerRequestStatus;

impl Read for OwnerRequestStatus {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 115;
    type Input = OwnerRequest;
    type Output = OwnerRequestState;

    fn execute(context: &mut Transaction<'_>, input: OwnerRequest) -> Result<Self::Output> {
        ensure_ready(context)?;
        recover(context, &input)
    }
}

fn recover(context: &Transaction<'_>, input: &OwnerRequest) -> Result<OwnerRequestState> {
    let digest = input.digest(context)?;
    let rows = context.query(
        "SELECT actor,digest,outcome FROM organization_team_submissions WHERE request_id=?",
        &[blob(input.request_id)],
    )?;
    let Some(row) = rows.rows.first() else {
        return Ok(OwnerRequestState::Missing);
    };
    let [owner, SqlValue::Blob(saved), SqlValue::Blob(outcome)] = row.as_slice() else {
        return Err(Error::Invalid("identity-group receipt is invalid"));
    };
    // The shared PK is permanent. Compare family/scope before decoding so a
    // team command can neither reveal nor cancel an identity-group submission.
    if uuid(owner)? != input.actor || saved.as_slice() != digest.as_bytes() {
        return Ok(OwnerRequestState::SubmissionConflict);
    }
    Ok(OwnerRequestState::Saved(Box::new(serde_json::from_slice(
        outcome,
    )?)))
}

fn save(
    context: &Transaction<'_>,
    input: &OwnerRequest,
    outcome: &OwnerOutcome,
    update: bool,
) -> Result<()> {
    let digest = input.digest(context)?;
    let bytes = encode(outcome)?;
    if update {
        let result = context.query("UPDATE organization_team_submissions SET outcome=? WHERE request_id=? AND actor=? AND digest=?", &[SqlValue::Blob(bytes), blob(input.request_id), blob(input.actor), SqlValue::Blob(digest.as_bytes().to_vec())])?;
        if result.rows_affected != 1 {
            return Err(Error::Invalid("identity-group receipt changed"));
        }
    } else {
        context.query("INSERT INTO organization_team_submissions(request_id,actor,digest,outcome) VALUES (?,?,?,?)", &[blob(input.request_id), blob(input.actor), SqlValue::Blob(digest.as_bytes().to_vec()), SqlValue::Blob(bytes)])?;
    }
    Ok(())
}

fn request(input: &SyncInput, consent: &OwnerConsent) -> Result<OwnerRequest> {
    let (actor, version, change) = match input.action {
        SyncAction::Link { actor, version } => (
            actor,
            version,
            OwnerChange::Link {
                group: input.binding.group,
                enrollment: input.binding.enrollment,
            },
        ),
        SyncAction::Unlink { actor, version } => (
            actor,
            version,
            OwnerChange::Unlink {
                generation: input.binding.generation,
            },
        ),
        SyncAction::Refresh | SyncAction::Retire => {
            return Err(Error::Invalid(
                "automatic projection cannot carry Owner consent",
            ));
        }
    };
    Ok(OwnerRequest {
        actor,
        team: input.team,
        request_id: consent.request_id,
        version,
        change,
    })
}

pub(super) fn check(context: &Transaction<'_>, input: &SyncInput) -> Result<bool> {
    if !input.origin.valid(input.action) {
        return Err(Error::Invalid("projection origin is invalid"));
    }
    let ProjectionOrigin::Owner { consent, issuer } = &input.origin else {
        return Ok(true);
    };
    let request = request(input, consent)?;
    match recover(context, &request)? {
        OwnerRequestState::SubmissionConflict => {
            return Err(Error::Invalid("identity-group request identity was reused"));
        }
        OwnerRequestState::Saved(saved) => {
            return Ok(
                matches!(*saved, OwnerOutcome::Admitted { consent: ref old, source: ref saved, complete: false, .. }
            if old == consent && saved.issuer == *issuer && saved.generation == input.binding.generation && saved.revision == input.binding.revision && saved.core_digest == projection::core_digest(input)?.to_hex().as_str()),
            );
        }
        OwnerRequestState::Missing => {}
    }
    let current = member(context, consent.actor)?;
    Ok(current.is_some_and(|member| {
        member.active && member.role == Role::Owner && member.version == consent.member_version
    }) && teams::membership_epoch(context, consent.actor)? == consent.membership_epoch)
}

pub(super) fn remember(
    context: &Transaction<'_>,
    input: &SyncInput,
    progress: &Progress,
) -> Result<()> {
    let ProjectionOrigin::Owner { consent, issuer } = &input.origin else {
        return Ok(());
    };
    let request = request(input, consent)?;
    let update = match recover(context, &request)? {
        OwnerRequestState::Missing => false,
        OwnerRequestState::Saved(_) => true,
        OwnerRequestState::SubmissionConflict => {
            return Err(Error::Invalid("identity-group request identity was reused"));
        }
    };
    save(
        context,
        &request,
        &OwnerOutcome::Admitted {
            consent: consent.clone(),
            source: OwnerSource {
                issuer: issuer.clone(),
                generation: input.binding.generation,
                revision: input.binding.revision,
                core_digest: projection::core_digest(input)?.to_hex().to_string(),
            },
            progress: progress.clone(),
            complete: progress.next.is_none(),
        },
        update,
    )
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum NoEffect {
    Captured {
        request: OwnerRequest,
        consent: Box<OwnerConsent>,
        reason: NoEffectReason,
    },
    Uncaptured {
        request: OwnerRequest,
    },
}

pub(crate) struct FinishOwnerNoEffect;

impl Mutation for FinishOwnerNoEffect {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 115;
    type Input = NoEffect;
    type Output = OwnerRequestState;

    fn execute(
        context: &mut Transaction<'_>,
        input: NoEffect,
    ) -> Result<MutationResult<Self::Output>> {
        ensure_ready(context)?;
        let request = match &input {
            NoEffect::Captured { request, .. } | NoEffect::Uncaptured { request } => request,
        };
        if !request.valid() {
            return Err(Error::Invalid("terminal request is invalid"));
        }
        let old = recover(context, request)?;
        if !matches!(old, OwnerRequestState::Missing) {
            return Ok(MutationResult::Success(old));
        }
        let outcome = match &input {
            NoEffect::Captured {
                consent, reason, ..
            } => {
                if !consent.valid()
                    || consent.actor != request.actor
                    || consent.request_id != request.request_id
                {
                    return Err(Error::Invalid("terminal consent is invalid"));
                }
                let proved = match *reason {
                    NoEffectReason::NativeAuthorityChanged => {
                        member(context, request.actor)?
                            .is_some_and(|member| member.version > consent.member_version)
                            || teams::team(context, request.team)?
                                .is_none_or(|team| team.version > request.version)
                    }
                    // Trusted orchestration supplies this account-owner fact only
                    // after its Catalog barrier; it conveys no positive authority.
                    NoEffectReason::AccountFenced { revision } => {
                        revision > consent.account_revision
                    }
                    NoEffectReason::SourceSuperseded { from, through } => {
                        from > 0 && through > from && through <= MAX_VERSION
                    }
                };
                if !proved {
                    return Err(Error::Invalid("unadmitted consent has no terminal proof"));
                }
                OwnerOutcome::NoEffect {
                    consent: consent.clone(),
                    reason: *reason,
                }
            }
            NoEffect::Uncaptured { .. } => {
                let owner = member(context, request.actor)?.ok_or(Error::AccessDenied)?;
                let team_version = teams::team(context, request.team)?.map(|team| team.version);
                let authority = if team_version.is_none_or(|version| version > request.version) {
                    NoConsentAuthority::TeamChanged {
                        version: team_version,
                    }
                } else if !owner.active || owner.role != Role::Owner {
                    // A retry after promotion must not borrow a fresh Owner
                    // incarnation for this earlier unadmitted request.
                    NoConsentAuthority::OwnerUnavailable {
                        member_version: owner.version,
                    }
                } else {
                    return Err(Error::Invalid(
                        "uncaptured request has no terminal authority proof",
                    ));
                };
                OwnerOutcome::NoConsent { authority }
            }
        };
        save(context, request, &outcome, false)?;
        Ok(MutationResult::Success(OwnerRequestState::Saved(Box::new(
            outcome,
        ))))
    }
}
