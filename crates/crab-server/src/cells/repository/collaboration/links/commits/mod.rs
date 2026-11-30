use std::collections::BTreeMap;

use super::*;
use crate::cells::{
    Result,
    repository::{
        GetRepositoryLifecycle, RepositoryActor, RepositoryAuthor,
        actors::{self, ActorAddress},
        collaboration::activity::ExternalCommit,
        issues::{
            self,
            transfer::publication::{self, Destination},
        },
    },
};
use uuid::Uuid;

const PENDING: &str = "collaboration/v1/links/commit-publications/due/";
const RETRY_MS: u64 = 10_000;
const RESERVATION_MS: u64 = 24 * 60 * 60 * 1000;
pub(crate) const MAX_CLOSURES: usize = 100;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Publication {
    pub plan: String,
    pub reference: String,
    pub before: Option<String>,
    pub after: String,
}

#[derive(Clone, Deserialize, Serialize)]
struct StoredReservation {
    publication: Publication,
    actor: RepositoryAuthor,
    issues: BTreeMap<u64, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cross: Option<CrossClosure>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Reservation {
    pub publication: Publication,
    pub actor: RepositoryActor,
    pub issues: BTreeMap<u64, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cross: Option<CrossClosure>,
}

impl Reservation {
    fn same_request(&self, other: &Self) -> bool {
        self.actor.authority == other.actor.authority
            && self.publication == other.publication
            && self.issues == other.issues
            && self.cross == other.cross
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct CrossClosure {
    pub organization: Uuid,
    pub issues: Vec<CapturedIssue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<PublishedDescription>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct PublishedDescription {
    pub pull: u64,
    pub issues: Vec<Destination>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct CapturedIssue {
    pub origin: Destination,
    pub state_version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_commit: Option<ExternalCommit>,
}

#[derive(Deserialize, Serialize)]
struct StoredJob {
    due: u64,
    created_at: u64,
    reservation: StoredReservation,
}

struct Job {
    due: u64,
    created_at: u64,
    reservation: Reservation,
}

impl From<&Job> for StoredJob {
    fn from(job: &Job) -> Self {
        Self {
            due: job.due,
            created_at: job.created_at,
            reservation: StoredReservation {
                publication: job.reservation.publication.clone(),
                actor: job.reservation.actor.attribution.clone(),
                issues: job.reservation.issues.clone(),
                cross: job.reservation.cross.clone(),
            },
        }
    }
}

fn validate_job(context: &Transaction<'_>, plan: &str, job: &StoredJob) -> Result<()> {
    if job.reservation.publication.plan != plan
        || context
            .document::<String>(&due_key(plan, job.due))?
            .as_deref()
            != Some(plan)
    {
        return Err(crate::cells::Error::SchemaUnavailable);
    }
    Ok(())
}

pub(in crate::cells::repository) fn preparation_actor(
    context: &Transaction<'_>,
    key: &str,
    raw: serde_json::Value,
) -> Result<Option<(String, RepositoryAuthor)>> {
    let plans = format!("{ROOT}/commit-publications/plans/");
    if let Some(plan) = key.strip_prefix(&plans) {
        if !valid_plan(plan) {
            return Err(crate::cells::Error::Invalid(
                "Commit publication plan is invalid",
            ));
        }
        let Some(job) = serde_json::from_value::<Option<StoredJob>>(raw)? else {
            return Ok(None);
        };
        validate_job(context, plan, &job)?;
        return Ok(Some((plan.to_owned(), job.reservation.actor)));
    }
    if key.starts_with(PENDING) {
        let plan = serde_json::from_value::<String>(raw)?;
        let job = context
            .document::<Option<StoredJob>>(&job_key(&plan))?
            .flatten()
            .ok_or(crate::cells::Error::SchemaUnavailable)?;
        if !valid_plan(&plan) || key != due_key(&plan, job.due) {
            return Err(crate::cells::Error::SchemaUnavailable);
        }
        validate_job(context, &plan, &job)?;
        return Ok(None);
    }
    Err(crate::cells::Error::Invalid(
        "Commit publication source locator is invalid",
    ))
}

fn owned(context: &Transaction<'_>, plan: &str, job: StoredJob) -> Result<Job> {
    validate_job(context, plan, &job)?;
    let actor = actors::load(
        context,
        &ActorAddress::CommitPublication {
            plan: plan.to_owned(),
        },
        &job.reservation.actor,
    )?;
    Ok(Job {
        due: job.due,
        created_at: job.created_at,
        reservation: Reservation {
            publication: job.reservation.publication,
            actor,
            issues: job.reservation.issues,
            cross: job.reservation.cross,
        },
    })
}

fn load(context: &Transaction<'_>, plan: &str) -> Result<Option<Job>> {
    context
        .document::<Option<StoredJob>>(&job_key(plan))?
        .flatten()
        .map(|job| owned(context, plan, job))
        .transpose()
}

fn save(context: &Transaction<'_>, job: &Job) -> Result<()> {
    context.put_document(
        &job_key(&job.reservation.publication.plan),
        &Some(StoredJob::from(job)),
    )
}

fn retire(context: &Transaction<'_>, plan: &str) -> Result<()> {
    // Keep the original terminal shape permanently: collecting the companion
    // must never let a later reservation reuse a publication plan.
    context.put_document(&job_key(plan), &Option::<StoredJob>::None)?;
    actors::collect(
        context,
        &ActorAddress::CommitPublication {
            plan: plan.to_owned(),
        },
    )
}

fn job_key(plan: &str) -> String {
    format!("{ROOT}/commit-publications/plans/{plan}")
}

fn due_key(plan: &str, due: u64) -> String {
    format!("{PENDING}{due:020}/{plan}")
}

fn valid_plan(plan: &str) -> bool {
    blake3::Hash::from_hex(plan).is_ok_and(|hash| hash.to_hex().as_str() == plan)
}

fn is_oid(oid: &str) -> bool {
    oid.len() == 40 && gix_hash::ObjectId::from_hex(oid.as_bytes()).is_ok()
}

pub(crate) struct Reserve;
impl Mutation for Reserve {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 441;
    type Input = Reservation;
    type Output = bool;

    fn execute(context: &mut Transaction<'_>, input: Reservation) -> Result<MutationResult<bool>> {
        actors::validate(&input.actor)?;
        let publication = &input.publication;
        if !valid_plan(&publication.plan)
            || !publication.reference.starts_with("refs/heads/")
            || !is_oid(&publication.after)
            || publication
                .before
                .as_deref()
                .is_some_and(|oid| !is_oid(oid) || oid == publication.after)
            || input.issues.len() > MAX_CLOSURES
        {
            return Err(crate::cells::Error::Invalid(
                "invalid issue closure publication",
            ));
        }
        if let Some(cross) = &input.cross {
            let commit_closures = cross
                .issues
                .iter()
                .filter(|issue| issue.external_commit.is_some())
                .count();
            if cross.organization.is_nil()
                || (cross.issues.is_empty() && cross.description.is_none())
                || input.issues.len() + commit_closures > MAX_CLOSURES
                || cross.issues.len() - commit_closures > 2 * MAX_CLOSING_ISSUES
            {
                return Err(crate::cells::Error::Invalid(
                    "invalid cross-repository issue closure",
                ));
            }
            if let Some(description) = &cross.description {
                validate_number(description.pull)?;
                if description.issues.len() > MAX_CLOSING_ISSUES {
                    return Err(crate::cells::Error::Invalid("Too many described issues"));
                }
                for issue in &description.issues {
                    validate_number(issue.number)?;
                    if issue.repository.is_nil() {
                        return Err(crate::cells::Error::Invalid(
                            "Invalid described issue repository",
                        ));
                    }
                }
            }
            for issue in &cross.issues {
                if issue.origin.repository.is_nil()
                    || issue
                        .external_commit
                        .as_ref()
                        .is_some_and(|commit| !commit.valid())
                {
                    return Err(crate::cells::Error::Invalid(
                        "invalid closing issue repository",
                    ));
                }
                validate_number(issue.origin.number)?;
                if issue.state_version != 0 {
                    validate_number(issue.state_version)?;
                }
            }
        }
        let key = job_key(&publication.plan);
        if let Some(existing) = context.document::<Option<StoredJob>>(&key)? {
            let Some(existing) = existing else {
                return Ok(MutationResult::Rejected(false));
            };
            let existing = owned(context, &publication.plan, existing)?;
            if !existing.reservation.same_request(&input) {
                return Err(crate::cells::Error::Invalid(
                    "Issue closure plan belongs to another intent",
                ));
            }
            return Ok(MutationResult::Rejected(true));
        }
        let mut open = false;
        for (&number, oid) in &input.issues {
            validate_number(number)?;
            if !is_oid(oid) {
                return Err(crate::cells::Error::Invalid("invalid issue closing commit"));
            }
            if issues::GetIssue::execute(context, number)?.is_some_and(|issue| issue.state == 0) {
                open = true;
            }
        }
        if !open && input.cross.is_none() {
            return Ok(MutationResult::Rejected(false));
        }
        issues::lifecycle::ensure_ready(context)?;
        let now = crate::cells::repository::timestamp(context.now_ms())?;
        let due = due_key(&publication.plan, now);
        actors::bind(
            context,
            &ActorAddress::CommitPublication {
                plan: publication.plan.clone(),
            },
            &input.actor,
        )?;
        context.put_document(&due, &publication.plan)?;
        // Preserve the complete captured request for exact retry comparison.
        // Already-closed issues remain harmless no-ops at completion.
        save(
            context,
            &Job {
                due: now,
                created_at: now,
                reservation: input,
            },
        )?;
        Ok(MutationResult::Success(true))
    }
}

pub(crate) struct Cross;
impl Read for Cross {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 468;
    type Input = String;
    type Output = Option<(CrossClosure, RepositoryActor)>;

    fn execute(context: &mut Transaction<'_>, plan: String) -> Result<Self::Output> {
        Ok(load(context, &plan)?.and_then(|job| {
            job.reservation
                .cross
                .map(|cross| (cross, job.reservation.actor))
        }))
    }
}

pub(crate) struct OpenStateVersion;
impl Read for OpenStateVersion {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 469;
    type Input = u64;
    type Output = Option<u64>;

    fn execute(context: &mut Transaction<'_>, issue: u64) -> Result<Self::Output> {
        let subject = Subject {
            kind: SubjectKind::Issue,
            number: issue,
        };
        if subject.closed(context)? != Some(false) {
            return Ok(None);
        }
        Ok(Some(
            issues::lifecycle::state_version(context, issue)?.unwrap_or_default(),
        ))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct DeliverCross {
    pub target: Destination,
    pub captured: CapturedIssue,
    pub actor: RepositoryActor,
}

pub(crate) struct CloseCross;
impl Mutation for CloseCross {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 468;
    type Input = DeliverCross;
    type Output = bool;

    fn execute(context: &mut Transaction<'_>, input: DeliverCross) -> Result<MutationResult<bool>> {
        actors::validate(&input.actor)?;
        let number = input.target.number;
        let Some(issue) = issues::GetIssue::execute(context, number)? else {
            return Ok(MutationResult::Rejected(false));
        };
        if publication::origin(context, number)?.unwrap_or(input.target) != input.captured.origin {
            return Err(crate::cells::Error::Invalid(
                "closing issue has a different origin",
            ));
        }
        // The issue carries its state revision through transfers. A later
        // reopen wins over a delayed publication, including a lost reply.
        if issue.state != 0
            || issues::lifecycle::state_version(context, number)?.unwrap_or_default()
                != input.captured.state_version
            || GetRepositoryLifecycle::execute(context, ())?.archived
        {
            return Ok(MutationResult::Rejected(true));
        }
        let source = input.captured.external_commit.as_ref().map_or(
            issues::ClosingSource::ExternalPull,
            issues::ClosingSource::ExternalCommit,
        );
        issues::close_linked_issue(context, number, source, &input.actor)?;
        Ok(MutationResult::Success(true))
    }
}

pub(crate) struct Next;
impl Read for Next {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 441;
    type Input = ();
    type Output = Option<(u64, Publication)>;

    fn execute(context: &mut Transaction<'_>, (): ()) -> Result<Self::Output> {
        let now = crate::cells::repository::timestamp(context.now_ms())?;
        let Some((key, plan)) = context
            .documents_after::<String>(PENDING, None, 1)?
            .into_iter()
            .next()
        else {
            return Ok(None);
        };
        let job = load(context, &plan)?.ok_or(crate::cells::Error::SchemaUnavailable)?;
        if key != due_key(&plan, job.due) {
            return Err(crate::cells::Error::SchemaUnavailable);
        }
        Ok((job.due <= now).then_some((job.due, job.reservation.publication)))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Resolution {
    Committed(String),
    Uncommitted { plan: String, due: u64 },
}

pub(crate) struct Resolve;
impl Mutation for Resolve {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 442;
    type Input = Resolution;
    type Output = ();

    fn execute(context: &mut Transaction<'_>, input: Resolution) -> Result<MutationResult<()>> {
        let plan = match &input {
            Resolution::Committed(plan) | Resolution::Uncommitted { plan, .. } => plan,
        };
        let Some(mut job) = load(context, plan)? else {
            return Ok(MutationResult::Rejected(()));
        };
        match input {
            Resolution::Committed(_) => {
                context.delete_document(&due_key(plan, job.due))?;
                if let Some(description) = job.reservation.cross.and_then(|cross| cross.description)
                {
                    keywords::projection::record_publication(
                        context,
                        description.pull,
                        &description.issues,
                    )?;
                }
                // Receipt recovery and live completion share this transaction.
                // Removing the job with the transitions prevents a retry closing a reopened issue.
                for (number, oid) in job.reservation.issues {
                    issues::close_linked_issue(
                        context,
                        number,
                        issues::ClosingSource::Commit(&oid),
                        &job.reservation.actor,
                    )?;
                }
                retire(context, plan)?;
            }
            Resolution::Uncommitted { due, .. } if due == job.due => {
                context.delete_document(&due_key(plan, job.due))?;
                let now = crate::cells::repository::timestamp(context.now_ms())?;
                if now.saturating_sub(job.created_at) > RESERVATION_MS {
                    retire(context, plan)?;
                } else {
                    job.due = now.saturating_add(RETRY_MS);
                    context.put_document(&due_key(plan, job.due), plan)?;
                    save(context, &job)?;
                }
            }
            Resolution::Uncommitted { .. } => return Ok(MutationResult::Rejected(())),
        }
        Ok(MutationResult::Success(()))
    }
}

#[cfg(test)]
pub(crate) mod tests;
