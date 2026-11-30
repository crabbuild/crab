use super::recovery::Work;
use super::*;
use crate::cells::repository::collaboration::{mentions::TransferMentions, milestones};
use crate::{
    auth::ActorAuthority,
    cells::repository::{RepositoryActor, RepositoryAuthor, actors},
};

const MOVED: &str = "collaboration/v1/issue-transfers/moved/";
const RESERVED: &str = "collaboration/v1/issue-transfers/reserved/";
const CANCELLED: &str = "collaboration/v1/issue-transfers/cancelled/";
const PUBLICATION_GRACE_MS: i64 = 5_000;
const CLEANUP_INTERVAL_MS: i64 = 100;

fn origin_key(number: u64) -> String {
    format!("collaboration/v1/issue-transfers/origins/{number:016x}")
}

pub(in crate::cells::repository) fn origin(
    context: &Transaction<'_>,
    number: u64,
) -> Result<Option<Destination>> {
    context.document(&origin_key(number))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Destination {
    pub repository: Uuid,
    pub number: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reservation {
    pub request: Uuid,
    pub source: Source,
    pub destination: Destination,
    pub ownership_epoch: u32,
    pub actor: IdentityKey,
    pub authority: ActorAuthority,
    pub commitment: [u8; 32],
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct StoredReservation {
    request: Uuid,
    source: Source,
    destination: Destination,
    ownership_epoch: u32,
    actor: IdentityKey,
    commitment: [u8; 32],
}
impl From<&Reservation> for StoredReservation {
    fn from(value: &Reservation) -> Self {
        Self {
            request: value.request,
            source: value.source,
            destination: value.destination,
            ownership_epoch: value.ownership_epoch,
            actor: value.actor.clone(),
            commitment: value.commitment,
        }
    }
}
fn owned_reservation(context: &Transaction<'_>, value: StoredReservation) -> Result<Reservation> {
    let authority = actors::identity_authority(
        context,
        &actors::ActorAddress::IssueTransfer {
            request: value.request,
        },
        &value.actor,
    )?;
    Ok(Reservation {
        request: value.request,
        source: value.source,
        destination: value.destination,
        ownership_epoch: value.ownership_epoch,
        actor: value.actor,
        authority,
        commitment: value.commitment,
    })
}
fn load_reservation(context: &Transaction<'_>, key: &str) -> Result<Option<Reservation>> {
    context
        .document::<StoredReservation>(key)?
        .map(|value| owned_reservation(context, value))
        .transpose()
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredDecision {
    reservation: StoredReservation,
    source_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mentions: Option<TransferMentions>,
}
fn stored_decision(value: &Decision) -> StoredDecision {
    StoredDecision {
        reservation: (&value.reservation).into(),
        source_revision: value.source_revision,
        mentions: value.mentions.clone(),
    }
}

#[derive(Deserialize, Serialize)]
pub(super) struct Prepared {
    number: u64,
    ownership_epoch: u32,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum DestinationState {
    Prepared(Prepared),
    Published(Prepared),
    Cancelled,
}

impl DestinationState {
    fn prepared(&self) -> Option<&Prepared> {
        match self {
            Self::Prepared(value) | Self::Published(value) => Some(value),
            Self::Cancelled => None,
        }
    }
}

fn job_key(request: Uuid) -> String {
    format!("{PREFIX}{request}")
}

fn move_key(number: u64) -> String {
    format!("{MOVED}{number:016x}")
}

fn reservation_key(request: Uuid) -> String {
    format!("{RESERVED}{request}")
}

fn cancellation_key(request: Uuid) -> String {
    format!("{CANCELLED}{request}")
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PrepareInput {
    pub request: Uuid,
    pub source: Source,
    pub actor: IdentityKey,
    pub authority: ActorAuthority,
    pub commitment: [u8; 32],
    pub ownership_epoch: u32,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum PrepareOutcome {
    Reserved { reservation: Box<Reservation> },
    Missing,
    Conflict,
    Incomplete,
    Archived,
    Expired,
}

pub(crate) struct Prepare;

impl Mutation for Prepare {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 457;
    type Input = PrepareInput;
    type Output = PrepareOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: PrepareInput,
    ) -> Result<MutationResult<PrepareOutcome>> {
        let key = job_key(input.request);
        actors::ensure_ready(context)?;
        let Some(mut job) = context.document::<Job>(&key)? else {
            return Ok(MutationResult::Rejected(PrepareOutcome::Missing));
        };
        actors::ensure_ready(context)?;
        let authority = actors::identity_authority(
            context,
            &actors::ActorAddress::IssueTransfer {
                request: input.request,
            },
            &job.actor,
        )?;
        if authority != input.authority || job.source != input.source {
            return Ok(MutationResult::Rejected(PrepareOutcome::Conflict));
        }
        if matches!(job.publication, Some(DestinationState::Cancelled)) {
            return Ok(MutationResult::Rejected(PrepareOutcome::Expired));
        }
        if job.progress.frames == 0 || job.progress.next.is_some() {
            return Ok(MutationResult::Rejected(PrepareOutcome::Incomplete));
        }
        if job.progress.commitment != input.commitment {
            return Ok(MutationResult::Rejected(PrepareOutcome::Conflict));
        }
        let number = if let Some(prepared) = job
            .publication
            .as_ref()
            .and_then(DestinationState::prepared)
        {
            if prepared.ownership_epoch != input.ownership_epoch {
                return Ok(MutationResult::Rejected(PrepareOutcome::Conflict));
            }
            prepared.number
        } else {
            if settings::archived(context)? {
                return Ok(MutationResult::Rejected(PrepareOutcome::Archived));
            }
            lifecycle::ensure_ready(context)?;
            let number = allocate_issue(context)?;
            let (repository, _) = identity(context)?;
            let reservation = Reservation {
                request: input.request,
                source: job.source,
                destination: Destination { repository, number },
                ownership_epoch: input.ownership_epoch,
                actor: job.actor.clone(),
                authority,
                commitment: job.progress.commitment,
            };
            // Check the same installation and projections before allowing the
            // source to retire. A rejected nested scope discards the preview.
            context.apply(|preview| {
                install(preview, &reservation, job.progress.frames)?;
                search::index::flush(preview)?;
                Ok(MutationResult::Rejected(()))
            })?;
            job.publication = Some(DestinationState::Prepared(Prepared {
                number,
                ownership_epoch: input.ownership_epoch,
            }));
            context.put_document(&key, &job)?;
            // The ownership route checks this fence under the same policy
            // lease the ingress coordinator must hold when it prepares.
            context.put_document(&reservation_key(input.request), &input.request)?;
            recovery::arm(context, Work::Expire(input.request), recovery::IDLE_MS)?;
            number
        };
        let (repository, _) = identity(context)?;
        Ok(MutationResult::Success(PrepareOutcome::Reserved {
            reservation: Box::new(Reservation {
                request: input.request,
                source: input.source,
                destination: Destination { repository, number },
                ownership_epoch: input.ownership_epoch,
                actor: job.actor.clone(),
                authority,
                commitment: input.commitment,
            }),
        }))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Decision {
    reservation: Reservation,
    source_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mentions: Option<TransferMentions>,
}

impl Decision {
    pub(crate) fn destination(&self) -> Destination {
        self.reservation.destination
    }

    pub(crate) fn matches_request(
        &self,
        request: Uuid,
        destination: Uuid,
        version: u64,
        authority: ActorAuthority,
    ) -> bool {
        self.reservation.request == request
            && self.reservation.destination.repository == destination
            && self.reservation.source.version == version
            && self.reservation.authority == authority
    }
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum RetireOutcome {
    Committed { decision: Box<Decision> },
    Missing,
    Conflict,
    Changed,
    Archived,
    Expired,
}

pub(crate) struct Retire;

fn validate_source_reservation(context: &Transaction<'_>, reservation: &Reservation) -> Result<()> {
    let (repository, _) = identity(context)?;
    validate_number(reservation.source.issue)?;
    validate_number(reservation.destination.number)?;
    actors::ensure_ready(context)?;
    reservation.actor.validate()?;
    reservation.authority.validate().map_err(Error::Invalid)?;
    if reservation.source.repository != repository
        || reservation.destination.repository.is_nil()
        || reservation.destination.repository == repository
        || reservation.request.is_nil()
    {
        return Err(Error::Invalid(
            "Issue transfer source does not match this repository",
        ));
    }
    Ok(())
}

// Ingress orchestration must prove the reservation with the destination owner
// and both current grants before sending this private command.
impl Mutation for Retire {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 458;
    type Input = Reservation;
    type Output = RetireOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        reservation: Reservation,
    ) -> Result<MutationResult<RetireOutcome>> {
        validate_source_reservation(context, &reservation)?;
        if let Some(decision) = moved(context, reservation.source.issue)? {
            return Ok(if decision.reservation == reservation {
                MutationResult::Success(RetireOutcome::Committed {
                    decision: Box::new(decision),
                })
            } else {
                MutationResult::Rejected(RetireOutcome::Conflict)
            });
        }
        if load_reservation(context, &cancellation_key(reservation.request))?.is_some() {
            return Ok(MutationResult::Rejected(RetireOutcome::Expired));
        }
        if settings::archived(context)? {
            return Ok(MutationResult::Rejected(RetireOutcome::Archived));
        }
        let Some(issue) = GetIssue::execute(context, reservation.source.issue)? else {
            return Ok(MutationResult::Rejected(RetireOutcome::Missing));
        };
        if issue.state != 0 || observed(context, &issue)? != reservation.source {
            return Ok(MutationResult::Rejected(RetireOutcome::Changed));
        }
        actors::bind_identity(
            context,
            &actors::ActorAddress::IssueTransfer {
                request: reservation.request,
            },
            reservation.authority,
            &reservation.actor,
        )?;
        let mentions = TransferMentions::capture(context, &issue.body)?;
        let subject = Subject {
            kind: SubjectKind::Issue,
            number: issue.number,
        };
        pins::retire(context, issue.number)?;
        links::branches::retire(context, issue.number)?;
        context.delete_document(&origin_key(issue.number))?;
        lifecycle::store_state_version(context, issue.number, None)?;
        milestones::transfer_assignment(context, subject, None)?;
        search::contributions::retire_issue(context, issue.number)?;
        if !context.query(
            "SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'repository_issue_parents'",
            &[],
        )?.rows.is_empty() {
            // Removing a parent leaves a revisioned empty relationship row.
            context.query(
                "DELETE FROM repository_issue_parents WHERE child = ? AND parent IS NULL",
                &[integer(issue.number)?],
            )?;
        }
        let mut after = 0;
        loop {
            let rows=context.query("SELECT number FROM repository_issue_comments WHERE issue_number=? AND number>? ORDER BY number LIMIT 64",&[integer(issue.number)?,integer(after)?])?;
            for row in &rows.rows {
                after = result_u64_from_row(row, 0)?;
                actors::collect(
                    context,
                    &actors::ActorAddress::Resource {
                        target: Target::IssueComment {
                            issue: issue.number,
                            number: after,
                        },
                    },
                )?;
            }
            if rows.rows.len() < 64 {
                break;
            }
        }
        actors::collect(
            context,
            &actors::ActorAddress::Resource {
                target: Target::Issue {
                    number: issue.number,
                },
            },
        )?;
        // Cascades remove ordinary comment reads. The search projections and
        // durable redirect commit in the same source transaction.
        let removed = context.query(
            "DELETE FROM repository_issues WHERE number = ?",
            &[integer(issue.number)?],
        )?;
        if removed.rows_affected == 0 {
            return Err(Error::Invalid("Issue transfer source disappeared"));
        }
        advance_revision(context)?;
        let (_, source_revision) = identity(context)?;
        let decision = Decision {
            reservation,
            source_revision,
            mentions,
        };
        context.put_document(&move_key(issue.number), &stored_decision(&decision))?;
        recovery::arm(context, Work::Publish(issue.number), PUBLICATION_GRACE_MS)?;
        Ok(MutationResult::Success(RetireOutcome::Committed {
            decision: Box::new(decision),
        }))
    }
}

pub(in crate::cells::repository) fn moved(
    context: &Transaction<'_>,
    number: u64,
) -> Result<Option<Decision>> {
    validate_number(number)?;
    context
        .document::<StoredDecision>(&move_key(number))?
        .map(|raw| {
            Ok(Decision {
                reservation: owned_reservation(context, raw.reservation)?,
                source_revision: raw.source_revision,
                mentions: raw.mentions,
            })
        })
        .transpose()
}

pub(crate) struct GetMove;

impl Read for GetMove {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 457;
    type Input = u64;
    type Output = Option<Decision>;

    fn execute(context: &mut Transaction<'_>, number: u64) -> Result<Self::Output> {
        moved(context, number)
    }
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Location {
    Present,
    Moved { destination: Destination },
    Missing,
}

pub(crate) struct GetLocation;

impl Read for GetLocation {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 459;
    type Input = u64;
    type Output = Location;

    fn execute(context: &mut Transaction<'_>, number: u64) -> Result<Self::Output> {
        if let Some(decision) = moved(context, number)? {
            return Ok(Location::Moved {
                destination: decision.destination(),
            });
        }
        // Read the move and live issue in one snapshot. Retirement removes
        // the issue and commits the redirect in the same source transaction.
        let live = context.query(
            "SELECT 1 FROM repository_issues WHERE number = ?",
            &[integer(number)?],
        )?;
        Ok(if live.rows.is_empty() {
            Location::Missing
        } else {
            Location::Present
        })
    }
}

pub(crate) struct GetLocations;

impl Read for GetLocations {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 460;
    type Input = Vec<u64>;
    type Output = Vec<Location>;

    fn execute(context: &mut Transaction<'_>, numbers: Vec<u64>) -> Result<Self::Output> {
        if numbers.len() > 5_000 {
            return Err(Error::Invalid(
                "Issue location lookup exceeds 5,000 numbers",
            ));
        }
        if numbers.is_empty() {
            return Ok(Vec::new());
        }
        for &number in &numbers {
            validate_number(number)?;
        }
        let present = context.query(
            "SELECT number FROM repository_issues WHERE number IN (SELECT value FROM json_each(?))",
            &[SqlValue::Text(serde_json::to_string(&numbers)?)],
        )?.rows.iter().map(|row| result_u64_from_row(row, 0)).collect::<Result<std::collections::BTreeSet<_>>>()?;
        // Live issues and moved records are mutually exclusive. Only non-live
        // numbers need an individual lookup in the transfer ledger.
        numbers
            .into_iter()
            .map(|number| {
                if present.contains(&number) {
                    return Ok(Location::Present);
                }
                Ok(
                    moved(context, number)?.map_or(Location::Missing, |decision| Location::Moved {
                        destination: decision.destination(),
                    }),
                )
            })
            .collect()
    }
}

pub(crate) struct HasReservations;

impl Read for HasReservations {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 458;
    type Input = ();
    type Output = bool;

    fn execute(context: &mut Transaction<'_>, (): ()) -> Result<bool> {
        Ok(!context.documents::<Uuid>(RESERVED, None, 1)?.is_empty())
    }
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FenceOutcome {
    Cancelled,
    Committed,
    Conflict,
}

pub(crate) struct Fence;

impl Mutation for Fence {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 460;
    type Input = Reservation;
    type Output = FenceOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        reservation: Reservation,
    ) -> Result<MutationResult<FenceOutcome>> {
        validate_source_reservation(context, &reservation)?;
        if moved(context, reservation.source.issue)?
            .is_some_and(|decision| decision.reservation == reservation)
        {
            return Ok(MutationResult::Success(FenceOutcome::Committed));
        }
        let key = cancellation_key(reservation.request);
        if let Some(previous) = load_reservation(context, &key)? {
            return Ok(if previous == reservation {
                MutationResult::Success(FenceOutcome::Cancelled)
            } else {
                MutationResult::Rejected(FenceOutcome::Conflict)
            });
        }
        // Fence and Retire serialize at the source even if the destination
        // stopped waiting for the original retirement reply.
        actors::bind_identity(
            context,
            &actors::ActorAddress::IssueTransfer {
                request: reservation.request,
            },
            reservation.authority,
            &reservation.actor,
        )?;
        context.put_document(&key, &StoredReservation::from(&reservation))?;
        Ok(MutationResult::Success(FenceOutcome::Cancelled))
    }
}

pub(in crate::cells) enum Recovery {
    Publish(Decision),
    Fence(Reservation),
}

pub(in crate::cells) fn due(context: &Transaction<'_>) -> Result<Option<Recovery>> {
    match recovery::due(context)? {
        None => Ok(None),
        Some(Work::Publish(number)) => {
            let decision = moved(context, number)?
                .ok_or(Error::Invalid("Issue transfer wake has no source decision"))?;
            Ok(Some(Recovery::Publish(decision)))
        }
        Some(Work::Expire(request)) => {
            let key = job_key(request);
            let Some(job) = context.document::<Job>(&key)? else {
                return Err(Error::Invalid(
                    "Issue transfer expiration has no staging job",
                ));
            };
            match &job.publication {
                Some(DestinationState::Prepared(prepared)) => {
                    let (repository, _) = identity(context)?;
                    Ok(Some(Recovery::Fence(Reservation {
                        request,
                        source: job.source,
                        destination: Destination {
                            repository,
                            number: prepared.number,
                        },
                        ownership_epoch: prepared.ownership_epoch,
                        authority: actors::identity_authority(
                            context,
                            &actors::ActorAddress::IssueTransfer { request },
                            &job.actor,
                        )?,
                        actor: job.actor,
                        commitment: job.progress.commitment,
                    })))
                }
                None => {
                    cancel(context, request, job)?;
                    Ok(None)
                }
                Some(DestinationState::Cancelled) => {
                    prune_frame(context, request, job.source)?;
                    Ok(None)
                }
                Some(DestinationState::Published(_)) => {
                    recovery::finish(context, Work::Expire(request))?;
                    Ok(None)
                }
            }
        }
    }
}

pub(in crate::cells) fn acknowledged(context: &Transaction<'_>, decision: &Decision) -> Result<()> {
    let number = decision.reservation.source.issue;
    if moved(context, number)?.as_ref() != Some(decision) {
        return Err(Error::Invalid(
            "Issue transfer acknowledgement does not match its decision",
        ));
    }
    recovery::finish(context, Work::Publish(number))
}

pub(in crate::cells) fn fenced(
    context: &Transaction<'_>,
    reservation: &Reservation,
    outcome: FenceOutcome,
) -> Result<()> {
    let request = reservation.request;
    let (repository, _) = identity(context)?;
    let job = context
        .document::<Job>(&job_key(request))?
        .ok_or(Error::Invalid(
            "Issue transfer expiration has no staging job",
        ))?;
    let prepared = job
        .publication
        .as_ref()
        .and_then(DestinationState::prepared)
        .ok_or(Error::Invalid("Issue transfer no longer has a reservation"))?;
    if repository != reservation.destination.repository
        || prepared.number != reservation.destination.number
        || prepared.ownership_epoch != reservation.ownership_epoch
        || job.source != reservation.source
        || actors::identity_authority(
            context,
            &actors::ActorAddress::IssueTransfer { request },
            &job.actor,
        )? != reservation.authority
        || job.progress.commitment != reservation.commitment
    {
        return Err(Error::Invalid(
            "Issue transfer fence does not match its reservation",
        ));
    }
    match outcome {
        FenceOutcome::Cancelled
            if matches!(job.publication, Some(DestinationState::Prepared(_))) =>
        {
            cancel(context, request, job)
        }
        // The source already owns a durable publication retry. Keep its
        // reservation and let publication close the ownership fence.
        FenceOutcome::Committed => recovery::finish(context, Work::Expire(request)),
        _ => Err(Error::Invalid("Issue transfer could not fence its source")),
    }
}

fn cancel(context: &Transaction<'_>, request: Uuid, mut job: Job) -> Result<()> {
    job.publication = Some(DestinationState::Cancelled);
    context.put_document(&job_key(request), &job)?;
    context.delete_document(&reservation_key(request))?;
    prune_frame(context, request, job.source)
}

fn prune_frame(context: &Transaction<'_>, request: Uuid, source: Source) -> Result<()> {
    let key = SqlValue::Blob(request.as_bytes().to_vec());
    let result = context.query(
        "SELECT digest, payload, ordinal FROM repository_issue_transfer_frames WHERE transfer = ? ORDER BY ordinal LIMIT 1",
        std::slice::from_ref(&key),
    )?;
    let Some(row) = result.rows.first() else {
        return recovery::finish(context, Work::Expire(request));
    };
    let records = decode_frame(row, source)?;
    let ordinal = result_u64_from_row(row, 2)?;
    let raw = Frame {
        source,
        records: records.clone(),
    };
    for (field, _) in owners::witnesses(&raw)? {
        actors::collect(
            context,
            &actors::ActorAddress::TransferRecord {
                request,
                ordinal,
                field,
            },
        )?;
    }
    for upload in records.uploads() {
        attachments::discard_transfer(context, request, upload.id)?;
    }
    context.query(
        "DELETE FROM repository_issue_transfer_frames WHERE transfer = ? AND ordinal = ?",
        &[key, integer(result_u64_from_row(row, 2)?)?],
    )?;
    recovery::arm(context, Work::Expire(request), CLEANUP_INTERVAL_MS)
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum PublishOutcome {
    Published { destination: Destination },
    Conflict,
}

pub(crate) struct Publish;

impl Mutation for Publish {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 459;
    type Input = Decision;
    type Output = PublishOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        decision: Decision,
    ) -> Result<MutationResult<PublishOutcome>> {
        let reservation = decision.reservation;
        let key = job_key(reservation.request);
        let (repository, _) = identity(context)?;
        actors::ensure_ready(context)?;
        let Some(mut job) = context.document::<Job>(&key)? else {
            return Ok(MutationResult::Rejected(PublishOutcome::Conflict));
        };
        let Some(state) = &job.publication else {
            return Ok(MutationResult::Rejected(PublishOutcome::Conflict));
        };
        let Some(prepared) = state.prepared() else {
            return Ok(MutationResult::Rejected(PublishOutcome::Conflict));
        };
        if reservation.destination.repository != repository
            || reservation.destination.number != prepared.number
            || reservation.ownership_epoch != prepared.ownership_epoch
            || reservation.authority
                != actors::identity_authority(
                    context,
                    &actors::ActorAddress::IssueTransfer {
                        request: reservation.request,
                    },
                    &job.actor,
                )?
            || reservation.source != job.source
            || reservation.commitment != job.progress.commitment
            || decision.source_revision <= reservation.source.revision
        {
            return Ok(MutationResult::Rejected(PublishOutcome::Conflict));
        }
        if matches!(state, DestinationState::Prepared(_)) {
            // A committed source move must recover even if the repository has
            // archived since the reservation was admitted.
            install(context, &reservation, job.progress.frames)?;
            if let Some(mentions) = decision.mentions {
                mentions.publish(
                    context,
                    reservation.source.repository,
                    reservation.destination.number,
                    &RepositoryActor {
                        authority: reservation.authority,
                        attribution: RepositoryAuthor {
                            issuer: reservation.actor.issuer.clone(),
                            subject: reservation.actor.subject.clone(),
                            name: "Repository moderator".into(),
                        },
                    },
                )?;
            }
            job.publication = Some(DestinationState::Published(Prepared {
                number: reservation.destination.number,
                ownership_epoch: reservation.ownership_epoch,
            }));
            context.put_document(&key, &job)?;
            context.delete_document(&reservation_key(reservation.request))?;
            recovery::finish(context, Work::Expire(reservation.request))?;
            advance_revision(context)?;
        }
        Ok(MutationResult::Success(PublishOutcome::Published {
            destination: reservation.destination,
        }))
    }
}

fn frame(
    context: &Transaction<'_>,
    reservation: &Reservation,
    ordinal: u64,
) -> Result<(Records, Owners)> {
    let result = context.query(
        "SELECT digest, payload FROM repository_issue_transfer_frames WHERE transfer = ? AND ordinal = ?",
        &[SqlValue::Blob(reservation.request.as_bytes().to_vec()), integer(ordinal)?],
    )?;
    let row = result
        .rows
        .first()
        .ok_or(Error::Invalid("Reserved issue frame is missing"))?;
    let records = decode_frame(row, reservation.source)?;
    let owners = owners::load(
        context,
        reservation.request,
        ordinal,
        &Frame {
            source: reservation.source,
            records: records.clone(),
        },
    )?;
    Ok((records, owners))
}

fn decode_frame(row: &[SqlValue], source: Source) -> Result<Records> {
    let bytes = result_blob(row, 1)?;
    if blake3::hash(bytes).as_bytes() != result_blob(row, 0)? {
        return Err(Error::Invalid("Reserved issue frame digest does not match"));
    }
    let frame: Frame = serde_json::from_slice(bytes)?;
    if frame.source != source {
        return Err(Error::Invalid(
            "Reserved issue frame belongs to another source",
        ));
    }
    Ok(frame.records)
}

fn install(context: &mut Transaction<'_>, reservation: &Reservation, count: u64) -> Result<()> {
    let number = reservation.destination.number;
    let (Records::Issue { header }, owners) = frame(context, reservation, 1)? else {
        return Err(Error::Invalid("Reserved issue transfer has no header"));
    };
    let mut issue = header
        .issue
        .owned(owners.authority(&actors::TransferField::Issue)?);
    issue.number = number;
    attachments::publish_transfer(
        context,
        reservation.request,
        reservation.source.repository,
        reservation.destination.repository,
        Target::Issue { number },
        &mut issue.body,
    )?;
    let names = header
        .labels
        .iter()
        .map(|name| name.to_lowercase())
        .collect::<std::collections::BTreeSet<_>>();
    issue.label_ids = ListLabels::execute(context, ())?
        .labels
        .into_iter()
        .filter(|label| names.contains(&label.name.to_lowercase()))
        .map(|label| label.number)
        .collect();
    issue.label_ids.sort_unstable();
    validate_issue(&issue)?;
    insert_issue(context, &issue)?;
    actors::bind(
        context,
        &actors::ActorAddress::Resource {
            target: Target::Issue { number },
        },
        &issue.author,
    )?;
    let origin = header.origin.unwrap_or(Destination {
        repository: reservation.source.repository,
        number: reservation.source.issue,
    });
    context.put_document(&origin_key(number), &origin)?;
    links::branches::install(context, number, &header.branches)?;
    lifecycle::store(context, number, &header.lifecycle)?;
    if let Some(version) = header.state_version {
        lifecycle::store_state_version(context, number, Some(version))?;
    }
    let subject = Subject {
        kind: SubjectKind::Issue,
        number,
    };
    if header.lock.version != 0 {
        locks::store(context, subject, header.lock)?;
    }
    if let Some(selection) = header.issue_type {
        issue_type::store(
            context,
            number,
            issue_type::Assignment {
                version: reservation.source.issue_type_version,
                selection: Some(issue_type::Selection {
                    ownership_epoch: reservation.ownership_epoch,
                    ..selection
                }),
            },
        )?;
    }
    if let Some(milestone) = header.milestone {
        let matched = milestones::find_transfer_match(
            context,
            &milestone.title,
            milestone.due_on.as_deref(),
        )?;
        milestones::transfer_assignment(context, subject, matched)?;
    }

    owners::forget(context, reservation.request, 1, &owners)?;
    let mut last = 0;
    let mut activity_from = count + 1;
    for ordinal in 2..=count {
        let (records, owners) = frame(context, reservation, ordinal)?;
        let items = match records {
            Records::Comments { items, .. } => items,
            Records::Reactions { page } => {
                reactions::install(
                    context,
                    number,
                    reactions::OwnedPage {
                        page,
                        owners: owners.reactions()?,
                    },
                )?;
                owners::forget(context, reservation.request, ordinal, &owners)?;
                continue;
            }
            Records::Activity { .. } | Records::Issue { .. } => {
                activity_from = ordinal;
                break;
            }
        };
        for item in items {
            let comment_number = item.record.number;
            let mut comment =
                item.record
                    .owned(owners.authority(&actors::TransferField::Comment {
                        number: comment_number,
                    })?);
            comment.issue = number;
            let target = Target::IssueComment {
                issue: number,
                number: comment.number,
            };
            attachments::publish_transfer(
                context,
                reservation.request,
                reservation.source.repository,
                reservation.destination.repository,
                target,
                &mut comment.body,
            )?;
            validate_comment(&comment)?;
            last = last.max(comment.number);
            insert_comment(context, &comment)?;
            actors::bind(
                context,
                &actors::ActorAddress::Resource { target },
                &comment.author,
            )?;
            if let Some(visibility) = item.visibility {
                minimization::store(context, target, visibility)?;
            }
            search::contributions::project(context, target, &comment.author, &comment.body)?;
        }
        search::contributions::flush(context)?;
        owners::forget(context, reservation.request, ordinal, &owners)?;
    }
    if last != 0 {
        context.query(
            "INSERT INTO repository_comment_sequences(issue_number, last) VALUES (?, ?)",
            &[integer(number)?, integer(last)?],
        )?;
    }

    install_activity(context, reservation, activity_from..=count)
}

fn install_activity(
    context: &Transaction<'_>,
    reservation: &Reservation,
    ordinals: std::ops::RangeInclusive<u64>,
) -> Result<()> {
    for ordinal in ordinals.rev() {
        let (
            Records::Activity {
                before,
                items,
                edits,
                next,
            },
            owners,
        ) = frame(context, reservation, ordinal)?
        else {
            return Err(Error::Invalid("Reserved issue activity is out of order"));
        };
        if !edits.is_empty() {
            // Settled transfers replay using the original digest. Keep the
            // activity, but discard staged copies of redactable edit text.
            let scrubbed = Frame {
                source: reservation.source,
                records: Records::Activity {
                    before,
                    items: items.clone(),
                    edits: Vec::new(),
                    next,
                },
            };
            context.query(
                "UPDATE repository_issue_transfer_frames SET payload = ? WHERE transfer = ? AND ordinal = ?",
                &[
                    SqlValue::Blob(serde_json::to_vec(&scrubbed)?),
                    SqlValue::Blob(reservation.request.as_bytes().to_vec()),
                    integer(ordinal)?,
                ],
            )?;
        }
        let mut edits = edits.into_iter().rev().peekable();
        for mut event in items.into_iter().rev() {
            let edit = edits.next_if(|edit| edit.number == event.number);
            if relocate_event(
                &mut event,
                reservation.source.issue,
                reservation.destination.number,
            ) {
                let authority = owners.authority(&actors::TransferField::Activity {
                    number: event.number,
                })?;
                let imported =
                    activity::import(context, activity::OwnedEvent { event, authority })?;
                if let Some(edit) = edit {
                    edit_history::install(
                        context,
                        reservation.request,
                        reservation.source.repository,
                        reservation.destination.repository,
                        &imported.event,
                        owners.optional(&actors::TransferField::EditRedactor {
                            number: edit.number,
                        }),
                        edit,
                    )?;
                }
            } else if edit.is_some() {
                return Err(Error::Invalid(
                    "Reserved issue edit has no destination activity",
                ));
            }
        }
        if edits.next().is_some() {
            return Err(Error::Invalid(
                "Reserved issue edit is missing its activity",
            ));
        }
        owners::forget(context, reservation.request, ordinal, &owners)?;
    }
    Ok(())
}

fn relocate_event(event: &mut activity::Event, source: u64, destination: u64) -> bool {
    // Keep the original frame for relationships that still identify resources
    // in the source repository. A numeric link must not resolve in the target.
    if !matches!(
        event.action,
        Action::Created
            | Action::Updated
            | Action::Closed
            | Action::Reopened
            | Action::Locked { .. }
            | Action::Unlocked
            | Action::CommentHidden { .. }
            | Action::CommentRestored
            | Action::IssueCloseReasonChanged { .. }
            | Action::IssueClosed {
                pull: None,
                commit: None,
                ..
            }
    ) {
        return false;
    }
    match &mut event.target {
        Target::Issue { number } if *number == source => *number = destination,
        Target::IssueComment { issue, .. } if *issue == source => *issue = destination,
        _ => return false,
    }
    true
}
