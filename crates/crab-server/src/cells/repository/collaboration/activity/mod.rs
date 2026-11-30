use serde::{Deserialize, Serialize};

use super::super::{
    Read, RepositoryAuthor, Transaction, timestamp, validate_author, validate_number,
    validate_title,
};
use super::{Page, Subject, Target};

const ROOT: &str = "collaboration/v1/activity";
const SEQUENCE: &str = "collaboration/v1/activity/sequence";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExternalCommit {
    pub repository: uuid::Uuid,
    pub oid: String,
}

impl ExternalCommit {
    pub(super) fn valid(&self) -> bool {
        !self.repository.is_nil()
            && self.oid.len() == 40
            && gix_hash::ObjectId::from_hex(self.oid.as_bytes()).is_ok()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Action {
    ProjectChanged {
        project: uuid::Uuid,
        title: String,
    },
    ProjectRemoved {
        project: uuid::Uuid,
        title: String,
    },
    ParentAssigned {
        number: u64,
        title: String,
    },
    ParentRemoved {
        number: u64,
        title: String,
    },
    DependencyChanged {
        number: u64,
        title: String,
        active: bool,
    },
    DuplicateMarked {
        number: u64,
        subject_kind: super::SubjectKind,
        title: String,
    },
    DuplicateUnmarked {
        number: u64,
        subject_kind: super::SubjectKind,
        title: String,
    },
    Created,
    Drafted,
    ReadyForReview,
    BaseChanged {
        from: String,
        to: String,
    },
    HeadChanged {
        from: String,
        to: String,
    },
    ReviewRequested {
        reviewer: String,
    },
    ReviewRequestCancelled {
        reviewer: String,
    },
    TeamReviewRequested,
    TeamReviewRequestCancelled,
    CodeOwnerReviewsRequested,
    MergeQueuePrioritized,
    Updated,
    Locked {
        reason: Option<super::locks::Reason>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires_at_ms: Option<u64>,
    },
    Unlocked,
    CommentHidden {
        reason: super::minimization::Reason,
    },
    CommentRestored,
    Closed,
    IssueClosed {
        reason: crate::cells::repository::issues::lifecycle::Reason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pull: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        external_commit: Option<ExternalCommit>,
    },
    IssueCloseReasonChanged {
        from: Option<crate::cells::repository::issues::lifecycle::Reason>,
        to: crate::cells::repository::issues::lifecycle::Reason,
    },
    Reopened,
    Pinned,
    Unpinned,
    Approved,
    ChangesRequested,
    ReviewDismissed,
    Commented,
    Merged,
    Resolved,
    Unresolved,
    MilestoneAssigned {
        number: u64,
        title: String,
    },
    MilestoneRemoved {
        number: u64,
        title: String,
    },
    IssueLinked {
        number: u64,
        title: String,
    },
    IssueUnlinked {
        number: u64,
        title: String,
    },
}

impl Action {
    pub(super) fn related_subject(&self) -> Option<Subject> {
        match self {
            Self::DuplicateMarked {
                number,
                subject_kind,
                ..
            }
            | Self::DuplicateUnmarked {
                number,
                subject_kind,
                ..
            } => Some(Subject {
                kind: *subject_kind,
                number: *number,
            }),
            Self::IssueLinked { number, .. }
            | Self::IssueUnlinked { number, .. }
            | Self::ParentAssigned { number, .. }
            | Self::DependencyChanged { number, .. }
            | Self::ParentRemoved { number, .. } => Some(Subject {
                kind: super::SubjectKind::Issue,
                number: *number,
            }),
            _ => None,
        }
    }

    fn validate(&self, target: Target) -> crate::cells::Result<()> {
        if let Self::DuplicateMarked {
            number,
            subject_kind,
            title,
        }
        | Self::DuplicateUnmarked {
            number,
            subject_kind,
            title,
        } = self
        {
            validate_number(*number)?;
            validate_title(title)?;
            if matches!(target, Target::Issue { .. } | Target::Pull { .. })
                && *subject_kind == target.subject().kind
                && *number != target.subject().number
            {
                return Ok(());
            }
            return Err(crate::cells::Error::Invalid(
                "duplicate action does not match its discussion",
            ));
        }
        if matches!(self, Self::CommentHidden { .. } | Self::CommentRestored)
            && super::minimization::supports(target)
        {
            return Ok(());
        }
        let valid = match target {
            Target::Issue { .. } => matches!(
                self,
                Self::ProjectChanged { .. }
                    | Self::ProjectRemoved { .. }
                    | Self::ParentAssigned { .. }
                    | Self::ParentRemoved { .. }
                    | Self::DependencyChanged { .. }
                    | Self::Created
                    | Self::Updated
                    | Self::Locked { .. }
                    | Self::Unlocked
                    | Self::Closed
                    | Self::Reopened
                    | Self::Pinned
                    | Self::Unpinned
                    | Self::IssueClosed { .. }
                    | Self::IssueCloseReasonChanged { .. }
                    | Self::MilestoneAssigned { .. }
                    | Self::MilestoneRemoved { .. }
            ),
            Target::Pull { .. } => matches!(
                self,
                Self::ProjectChanged { .. }
                    | Self::ProjectRemoved { .. }
                    | Self::Created
                    | Self::Updated
                    | Self::Locked { .. }
                    | Self::Unlocked
                    | Self::Closed
                    | Self::Reopened
                    | Self::Merged
                    | Self::Drafted
                    | Self::ReadyForReview
                    | Self::BaseChanged { .. }
                    | Self::HeadChanged { .. }
                    | Self::ReviewRequested { .. }
                    | Self::ReviewRequestCancelled { .. }
                    | Self::TeamReviewRequested
                    | Self::TeamReviewRequestCancelled
                    | Self::CodeOwnerReviewsRequested
                    | Self::MergeQueuePrioritized
                    | Self::IssueLinked { .. }
                    | Self::IssueUnlinked { .. }
                    | Self::MilestoneAssigned { .. }
                    | Self::MilestoneRemoved { .. }
            ),
            Target::IssueComment { .. } | Target::PullComment { .. } | Target::PullReply { .. } => {
                matches!(self, Self::Created | Self::Updated)
            }
            Target::PullReview { .. } => matches!(
                self,
                Self::Approved
                    | Self::ChangesRequested
                    | Self::Commented
                    | Self::Updated
                    | Self::ReviewDismissed
            ),
            Target::PullThread { .. } => matches!(
                self,
                Self::Created | Self::Updated | Self::Resolved | Self::Unresolved
            ),
        };
        if let Self::MilestoneAssigned { number, title }
        | Self::MilestoneRemoved { number, title }
        | Self::IssueLinked { number, title }
        | Self::IssueUnlinked { number, title }
        | Self::ParentAssigned { number, title }
        | Self::DependencyChanged { number, title, .. }
        | Self::ParentRemoved { number, title } = self
        {
            validate_number(*number)?;
            validate_title(title)?;
        }
        if let Self::ProjectChanged { project, title } | Self::ProjectRemoved { project, title } =
            self
        {
            if project.is_nil() {
                return Err(crate::cells::Error::Invalid("activity project is invalid"));
            }
            validate_title(title)?;
        }
        if let Self::ReviewRequested { reviewer } | Self::ReviewRequestCancelled { reviewer } = self
        {
            validate_title(reviewer)?;
        }
        if matches!(
            self,
            Self::IssueClosed {
                reason: super::super::issues::lifecycle::Reason::Reopened,
                ..
            } | Self::IssueCloseReasonChanged {
                from: Some(super::super::issues::lifecycle::Reason::Reopened),
                ..
            } | Self::IssueCloseReasonChanged {
                to: super::super::issues::lifecycle::Reason::Reopened,
                ..
            }
        ) {
            return Err(crate::cells::Error::Invalid(
                "closure activity reason is invalid",
            ));
        }
        if let Self::IssueClosed {
            pull: Some(pull), ..
        } = self
        {
            validate_number(*pull)?;
        }
        if let Self::IssueClosed {
            pull,
            commit: Some(commit),
            reason,
            external_commit,
        } = self
            && (pull.is_some()
                || external_commit.is_some()
                || *reason != super::super::issues::lifecycle::Reason::Completed
                || commit.len() != 40
                || gix_hash::ObjectId::from_hex(commit.as_bytes()).is_err())
        {
            return Err(crate::cells::Error::Invalid("invalid closing commit"));
        }
        if let Self::IssueClosed {
            pull,
            reason,
            external_commit: Some(commit),
            ..
        } = self
            && (pull.is_some()
                || *reason != super::super::issues::lifecycle::Reason::Completed
                || !commit.valid())
        {
            return Err(crate::cells::Error::Invalid(
                "invalid external closing commit",
            ));
        }
        if !valid {
            return Err(crate::cells::Error::Invalid(
                "activity action does not match its target",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Event {
    pub number: u64,
    pub target: Target,
    pub title: String,
    pub actor: RepositoryAuthor,
    pub action: Action,
    pub created_at: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct OwnedEvent {
    pub event: Event,
    pub authority: crate::auth::ActorAuthority,
}

impl std::ops::Deref for OwnedEvent {
    type Target = Event;
    fn deref(&self) -> &Event {
        &self.event
    }
}

fn owned(context: &Transaction<'_>, event: Event) -> crate::cells::Result<OwnedEvent> {
    let actor = super::super::actors::load(
        context,
        &super::super::actors::ActorAddress::Activity {
            number: event.number,
        },
        &event.actor,
    )?;
    Ok(OwnedEvent {
        event,
        authority: actor.authority,
    })
}

fn events(subject: Option<Subject>) -> String {
    subject.map_or_else(
        || format!("{ROOT}/events/"),
        |subject| format!("{ROOT}/subjects/{}/events/", subject.key()),
    )
}

pub(super) fn latest(context: &Transaction<'_>) -> crate::cells::Result<u64> {
    let number = context
        .document::<u64>(SEQUENCE)?
        .map(|number| {
            validate_number(number)?;
            Ok::<_, crate::cells::Error>(number)
        })
        .transpose()?;
    Ok(number.unwrap_or_default())
}

pub(in crate::cells::repository) fn append(
    context: &Transaction<'_>,
    target: Target,
    actor: &super::super::RepositoryActor,
    action: Action,
) -> crate::cells::Result<OwnedEvent> {
    super::super::actors::ensure_ready(context)?;
    actor
        .authority
        .validate()
        .map_err(crate::cells::Error::Invalid)?;
    validate_author(&actor.attribution)?;
    action.validate(target)?;
    if !target.exists(context)? {
        return Err(crate::cells::Error::Invalid("activity target is missing"));
    }
    let subject = target.subject();
    let summary = subject
        .summary(context)?
        .ok_or(crate::cells::Error::Invalid("activity subject is missing"))?;
    let number = super::next_version(latest(context)?)?;
    let event = Event {
        number,
        target,
        title: summary.title,
        actor: actor.attribution.clone(),
        action,
        created_at: timestamp(context.now_ms())?,
    };
    store(context, &event)?;
    super::super::actors::bind(
        context,
        &super::super::actors::ActorAddress::Activity { number },
        actor,
    )?;
    super::super::webhooks::activity(context, &event)?;
    let event = owned(context, event)?;
    super::watches::participate(context, &event)?;
    super::mentions::watched(context, &event)?;
    Ok(event)
}

pub(in crate::cells::repository) fn import(
    context: &Transaction<'_>,
    source: OwnedEvent,
) -> crate::cells::Result<OwnedEvent> {
    let actor = super::super::RepositoryActor {
        authority: source.authority,
        attribution: source.event.actor.clone(),
    };
    actor
        .authority
        .validate()
        .map_err(crate::cells::Error::Invalid)?;
    let mut event = source.event;
    validate_author(&event.actor)?;
    event.action.validate(event.target)?;
    if !event.target.exists(context)? {
        return Err(crate::cells::Error::Invalid(
            "Imported activity target is missing",
        ));
    }
    event.number = super::next_version(latest(context)?)?;
    store(context, &event)?;
    super::super::actors::bind(
        context,
        &super::super::actors::ActorAddress::Activity {
            number: event.number,
        },
        &actor,
    )?;
    owned(context, event)
}

fn store(context: &Transaction<'_>, event: &Event) -> crate::cells::Result<()> {
    let number = event.number;
    let subject = event.target.subject();
    // The caller's SQL write, event, indexes, and sequence share the native
    // command transaction. A rejected command cannot leave phantom activity.
    context.put_document(SEQUENCE, &number)?;
    context.put_document(&format!("{}{number:016x}", events(None)), event)?;
    context.put_document(&format!("{}{number:016x}", events(Some(subject))), &true)?;
    if let Some(related) = event.action.related_subject() {
        if related.closed(context)?.is_none() {
            return Err(crate::cells::Error::Invalid(
                "related activity subject is missing",
            ));
        }
        // A relationship is one repository event visible from both subjects.
        context.put_document(&format!("{}{number:016x}", events(Some(related))), &true)?;
    }
    super::conversation::project_event(context, event)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Query {
    pub subject: Option<Subject>,
    pub before: Option<u64>,
    pub limit: u8,
}

pub(crate) struct ListActivity;
impl Read for ListActivity {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 220;
    type Input = Query;
    type Output = Option<Page<OwnedEvent>>;

    fn execute(context: &mut Transaction<'_>, input: Query) -> crate::cells::Result<Self::Output> {
        if !(1..=50).contains(&input.limit) {
            return Err(crate::cells::Error::Invalid(
                "activity pages require 1–50 events",
            ));
        }
        if let Some(before) = input.before {
            validate_number(before)?;
        }
        if let Some(subject) = input.subject
            && subject.closed(context)?.is_none()
        {
            return Ok(None);
        }
        let prefix = events(input.subject);
        let before = input.before.map(|number| format!("{prefix}{number:016x}"));
        let limit = usize::from(input.limit);
        let mut items = if input.subject.is_some() {
            context
                .documents::<bool>(&prefix, before.as_deref(), limit + 1)?
                .into_iter()
                .map(|(key, marker)| {
                    if !marker {
                        return Err(crate::cells::Error::Invalid(
                            "activity index marker is invalid",
                        ));
                    }
                    let number = number(&key, &prefix)?;
                    let key = format!("{}{number:016x}", events(None));
                    let event = context
                        .document::<Event>(&key)?
                        .ok_or(crate::cells::Error::Invalid("activity index has no event"))?;
                    owned(context, validate(event, number, input.subject)?)
                })
                .collect::<crate::cells::Result<Vec<_>>>()?
        } else {
            context
                .documents::<Event>(&prefix, before.as_deref(), limit + 1)?
                .into_iter()
                .map(|(key, event)| {
                    let number = number(&key, &prefix)?;
                    owned(context, validate(event, number, None)?)
                })
                .collect::<crate::cells::Result<Vec<_>>>()?
        };
        let has_more = items.len() > limit;
        items.truncate(limit);
        let next = if has_more {
            items.last().map(|event| event.event.number)
        } else {
            None
        };
        Ok(Some(Page { items, next }))
    }
}

pub(super) fn event(
    context: &Transaction<'_>,
    number: u64,
    subject: Option<Subject>,
) -> crate::cells::Result<Option<OwnedEvent>> {
    validate_number(number)?;
    context
        .document::<Event>(&format!("{}{number:016x}", events(None)))?
        .map(|event| owned(context, validate(event, number, subject)?))
        .transpose()
}

fn number(key: &str, prefix: &str) -> crate::cells::Result<u64> {
    let suffix = key
        .strip_prefix(prefix)
        .filter(|suffix| suffix.len() == 16)
        .ok_or(crate::cells::Error::Invalid("activity key is invalid"))?;
    let number = u64::from_str_radix(suffix, 16)
        .map_err(|_| crate::cells::Error::Invalid("activity key is invalid"))?;
    validate_number(number)?;
    Ok(number)
}

fn validate(event: Event, number: u64, subject: Option<Subject>) -> crate::cells::Result<Event> {
    if event.number != number
        || subject.is_some_and(|subject| {
            event.target.subject() != subject && event.action.related_subject() != Some(subject)
        })
    {
        return Err(crate::cells::Error::Invalid(
            "activity event does not match its index",
        ));
    }
    validate_author(&event.actor)?;
    validate_title(&event.title)?;
    if event.created_at > super::super::MAX_NUMBER {
        return Err(crate::cells::Error::Invalid(
            "activity timestamp is invalid",
        ));
    }
    event.target.validate()?;
    event.action.validate(event.target)?;
    Ok(event)
}

#[cfg(test)]
mod tests;
