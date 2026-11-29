use super::*;
use crate::cells::repository::{
    collaboration::{SubjectKind, Target, activity as timeline},
    issues::lifecycle::Reason,
    pulls::{PullRecord, PullReviewRecord},
};

pub(in crate::cells::repository) fn pull(
    context: &Transaction<'_>,
    record: &PullRecord,
    action: PullAction,
) -> crate::cells::Result<()> {
    if matches!(action, PullAction::Reopened | PullAction::Synchronize) {
        sync::route_changed(context, record.number)?;
    }
    enqueue_event(context, pull_event(record, action, None))
}

pub(in crate::cells::repository) fn issue(
    context: &Transaction<'_>,
    issue: &IssueRecord,
    action: IssueAction,
    reason: Option<Reason>,
) -> crate::cells::Result<()> {
    enqueue_event(
        context,
        Event::Issues {
            action,
            number: issue.number,
            title: issue.title.clone(),
            state: if issue.state == 0 {
                State::Open
            } else {
                State::Closed
            },
            state_reason: reason,
            version: issue.version,
            activity: None,
        },
    )
}

pub(in crate::cells::repository) fn comment(
    context: &Transaction<'_>,
    subject: Subject,
    comment: u64,
    version: u64,
    action: CommentAction,
) -> crate::cells::Result<()> {
    enqueue_event(
        context,
        Event::IssueComment {
            action,
            subject,
            comment,
            version,
        },
    )
}

pub(in crate::cells::repository) fn review(
    context: &Transaction<'_>,
    record: &PullReviewRecord,
    version: u64,
    action: ReviewAction,
) -> crate::cells::Result<()> {
    enqueue_event(
        context,
        Event::PullRequestReview {
            action,
            pull: record.pull,
            review: record.number,
            version,
            commit_oid: record.commit_oid.clone(),
            decision: record.state,
        },
    )
}

pub(super) fn pull_event(
    record: &PullRecord,
    action: PullAction,
    head_change: Option<HeadChange>,
) -> Event {
    let merge = record.merge.as_ref();
    let (base_sha, head_sha) = match (merge, record.retargeted_base.as_ref()) {
        (Some(merge), _) => (&merge.base_oid, &merge.head_oid),
        (None, Some(snapshot)) => (&snapshot.base_oid, &snapshot.head_oid),
        _ => (&record.base_oid, &record.head_oid),
    };
    Event::PullRequest {
        action,
        number: record.number,
        title: record.title.clone(),
        draft: record.draft,
        version: record.version,
        base_ref: record.base_ref.clone(),
        base_sha: base_sha.clone(),
        head_ref: record.head_ref.clone(),
        head_sha: head_change
            .as_ref()
            .map_or_else(|| head_sha.clone(), |change| change.after.clone()),
        head_repository: record.head_repository,
        merge_commit: merge.map(|value| value.commit_oid.clone()),
        head_change,
        activity: None,
    }
}

pub(in crate::cells::repository) fn release(
    context: &Transaction<'_>,
    record: &releases::ReleaseRecord,
    action: ReleaseAction,
) -> crate::cells::Result<()> {
    enqueue_event(
        context,
        Event::Release {
            action,
            number: record.number,
            tag_name: record.tag_name.clone(),
            target_oid: record.target_oid.clone(),
            title: record.title.clone(),
            draft: record.draft,
            prerelease: record.prerelease,
            version: record.version,
        },
    )
}

pub(in crate::cells::repository) fn release_asset(
    context: &Transaction<'_>,
    release: u64,
    version: u64,
    asset: &releases::ReleaseAssetRecord,
    action: CrudAction,
) -> crate::cells::Result<()> {
    enqueue_event(
        context,
        Event::ReleaseAsset {
            action,
            release,
            asset: Uuid::from_bytes(asset.request_id),
            name: asset.name.clone(),
            size: asset.size,
            digest: asset.digest.clone(),
            version,
        },
    )
}

pub(in crate::cells::repository) fn label(
    context: &Transaction<'_>,
    record: &LabelRecord,
    action: CrudAction,
) -> crate::cells::Result<()> {
    enqueue_event(
        context,
        Event::Label {
            action,
            number: record.number,
            name: record.name.clone(),
            color: record.color.clone(),
            version: record.version,
        },
    )
}

pub(in crate::cells::repository) fn milestone(
    context: &Transaction<'_>,
    record: &collaboration::milestones::Milestone,
    action: MilestoneAction,
) -> crate::cells::Result<()> {
    enqueue_event(
        context,
        Event::Milestone {
            action,
            number: record.number,
            title: record.title.clone(),
            state: record.state,
            due_on: record.due_on.clone(),
            version: record.version,
        },
    )
}

pub(in crate::cells::repository) fn status(
    context: &Transaction<'_>,
    record: &CommitStatusRecord,
) -> crate::cells::Result<()> {
    let state = match record.state {
        0 => StatusAction::Error,
        1 => StatusAction::Failure,
        2 => StatusAction::Pending,
        3 => StatusAction::Success,
        _ => return Err(crate::cells::Error::Invalid("Invalid webhook status state")),
    };
    enqueue_event(
        context,
        Event::Status {
            state,
            number: record.number,
            oid: record.oid.clone(),
            context: record.context.clone(),
        },
    )
}

pub(in crate::cells::repository) fn check(
    context: &Transaction<'_>,
    record: &CheckRunRecord,
    action: CheckAction,
) -> crate::cells::Result<()> {
    let status = ["queued", "in_progress", "completed"]
        .get(usize::from(record.status))
        .ok_or(crate::cells::Error::Invalid("Invalid webhook check status"))?
        .to_string();
    let conclusion = record
        .conclusion
        .map(|code| {
            [
                "action_required",
                "cancelled",
                "failure",
                "neutral",
                "skipped",
                "success",
                "timed_out",
            ]
            .get(usize::from(code))
            .map(|name| name.to_string())
            .ok_or(crate::cells::Error::Invalid(
                "Invalid webhook check conclusion",
            ))
        })
        .transpose()?;
    enqueue_event(
        context,
        Event::CheckRun {
            action,
            number: record.number,
            oid: record.oid.clone(),
            name: record.name.clone(),
            status,
            conclusion,
            version: record.version,
        },
    )
}

pub(in crate::cells::repository) fn review_comment(
    context: &Transaction<'_>,
    pull: u64,
    thread: u64,
    reply: Option<u64>,
    version: u64,
    action: CommentAction,
) -> crate::cells::Result<()> {
    enqueue_event(
        context,
        Event::PullRequestReviewComment {
            action,
            pull,
            thread,
            reply,
            version,
        },
    )
}

pub(in crate::cells::repository) fn review_thread(
    context: &Transaction<'_>,
    pull: u64,
    thread: u64,
    version: u64,
    resolved: bool,
) -> crate::cells::Result<()> {
    let action = if resolved {
        ThreadAction::Resolved
    } else {
        ThreadAction::Unresolved
    };
    enqueue_event(
        context,
        Event::PullRequestReviewThread {
            action,
            pull,
            thread,
            version,
        },
    )
}

pub(in crate::cells::repository) fn activity(
    context: &Transaction<'_>,
    event: &timeline::Event,
) -> crate::cells::Result<()> {
    use timeline::Action;
    // Lifecycle and body writers already enqueue their canonical events. Only
    // collaboration operations owned by the activity transaction are routed here.
    let operation = match event.action {
        Action::Locked { .. } => "locked",
        Action::Unlocked => "unlocked",
        Action::Pinned => "pinned",
        Action::Unpinned => "unpinned",
        Action::MilestoneAssigned { .. } => "milestoned",
        Action::MilestoneRemoved { .. } => "demilestoned",
        Action::ReviewRequested { .. } => "review_requested",
        Action::ReviewRequestCancelled { .. } => "review_request_removed",
        Action::TeamReviewRequested => "team_review_requested",
        Action::TeamReviewRequestCancelled => "team_review_request_removed",
        Action::CodeOwnerReviewsRequested => "code_owner_reviews_requested",
        Action::MergeQueuePrioritized => "merge_queue_prioritized",
        Action::ProjectChanged { .. } => "project_changed",
        Action::ProjectRemoved { .. } => "project_removed",
        Action::ParentAssigned { .. } => "parent_assigned",
        Action::ParentRemoved { .. } => "parent_removed",
        Action::DependencyChanged { .. } => "dependency_changed",
        Action::DuplicateMarked { .. } => "marked_as_duplicate",
        Action::DuplicateUnmarked { .. } => "unmarked_as_duplicate",
        Action::IssueLinked { .. } => "linked",
        Action::IssueUnlinked { .. } => "unlinked",
        Action::IssueCloseReasonChanged { .. } => "close_reason_changed",
        _ => return Ok(()),
    };
    if !matches!(event.target, Target::Issue { .. } | Target::Pull { .. }) {
        return Ok(());
    }
    discussion(
        context,
        event.target.subject(),
        operation,
        Some(event.number),
    )
}

fn discussion(
    context: &Transaction<'_>,
    subject: Subject,
    operation: &str,
    activity: Option<u64>,
) -> crate::cells::Result<()> {
    let family = match subject.kind {
        SubjectKind::Issue => "issues",
        SubjectKind::Pull => "pull_request",
    };
    if !subscriptions(context)?
        .iter()
        .any(|(_, hook)| hook.accepts(family, Some(operation)))
    {
        return Ok(());
    }
    let mut event = match subject.kind {
        SubjectKind::Issue => {
            let rows = context.query(
                "SELECT title, state, version FROM repository_issues WHERE number=?",
                &[integer(subject.number)?],
            )?;
            let row = rows
                .rows
                .first()
                .ok_or(crate::cells::Error::Invalid("Missing webhook issue"))?;
            let closed = result_u64_from_row(row, 1)? != 0;
            let action: IssueAction =
                serde_json::from_value(serde_json::Value::String(operation.to_owned()))?;
            Event::Issues {
                action,
                number: subject.number,
                title: result_text(row, 0)?,
                state: if closed { State::Closed } else { State::Open },
                state_reason: super::super::issues::lifecycle::get(
                    context,
                    subject.number,
                    closed,
                )?
                .state_reason,
                version: result_u64_from_row(row, 2)?,
                activity,
            }
        }
        SubjectKind::Pull => {
            let record = super::super::pulls::storage::load_pull(context, subject.number)?
                .ok_or(crate::cells::Error::Invalid("Missing webhook pull request"))?;
            let action: PullAction =
                serde_json::from_value(serde_json::Value::String(operation.to_owned()))?;
            pull_event(&record, action, None)
        }
    };
    if let Event::PullRequest {
        activity: target, ..
    } = &mut event
    {
        *target = activity;
    }
    enqueue_event(context, event)
}

pub(in crate::cells::repository) fn metadata(
    context: &Transaction<'_>,
    subject: Subject,
    labels: (&[u64], &[u64]),
    assignees: (&[assignments::Assignee], &[assignments::Assignee]),
) -> crate::cells::Result<()> {
    let operations = [
        ("labeled", labels.1.iter().any(|id| !labels.0.contains(id))),
        (
            "unlabeled",
            labels.0.iter().any(|id| !labels.1.contains(id)),
        ),
        (
            "assigned",
            assignees
                .1
                .iter()
                .any(|item| !assignees.0.iter().any(|before| before.id == item.id)),
        ),
        (
            "unassigned",
            assignees
                .0
                .iter()
                .any(|item| !assignees.1.iter().any(|after| after.id == item.id)),
        ),
    ];
    for (operation, changed) in operations {
        if changed {
            discussion(context, subject, operation, None)?;
        }
    }
    Ok(())
}
