use super::{Subscription, events::*};
use serde::Serialize;

#[derive(Serialize)]
pub(crate) struct EventType {
    pub id: &'static str,
    pub label: &'static str,
    pub delivery_label: &'static str,
    pub description: &'static str,
    pub operations: &'static [&'static str],
    #[serde(skip)]
    pub subscribed: fn(&Subscription) -> bool,
}

macro_rules! catalog {
    ($($field:ident => ($label:literal, $delivery_label:literal, $description:literal, $operations:expr)),+ $(,)?) => {
        pub(crate) const TYPES: &[EventType] = &[$(EventType {
            id: stringify!($field), label: $label, delivery_label: $delivery_label, description: $description,
            operations: $operations, subscribed: |hook| hook.$field,
        }),+];
    };
}

catalog! {
    push => ("Git pushes", "Push", "Committed branch and tag updates.", &[]),
    create => ("Branch and tag creation", "Branch or tag created", "New branches and tags.", &["branch", "tag"]),
    delete => ("Branch and tag deletion", "Branch or tag deleted", "Deleted branches and tags.", &["branch", "tag"]),
    pull_request => ("Pull requests", "Pull request", "Lifecycle, head changes, metadata, review requests and collaboration.", PullAction::OPERATIONS),
    issues => ("Issues", "Issue", "Lifecycle, labels, assignments, locks, milestones, sub-issues and dependencies.", IssueAction::OPERATIONS),
    issue_comment => ("Issue and pull request comments", "Comment", "Published conversation comments.", CommentAction::OPERATIONS),
    pull_request_review => ("Pull request reviews", "Review", "Published reviews and explicit dismissals.", ReviewAction::OPERATIONS),
    pull_request_review_comment => ("Inline review comments", "Inline comment", "Published inline comments and replies; private review drafts are excluded.", CommentAction::OPERATIONS),
    pull_request_review_thread => ("Review threads", "Review thread", "Resolution and reopening of inline review threads.", ThreadAction::OPERATIONS),
    release => ("Releases", "Release", "Draft creation, confirmed publication, edits, withdrawal and deletion.", ReleaseAction::OPERATIONS),
    release_asset => ("Release assets", "Release asset", "Completed asset attachment and removal.", &["created", "deleted"]),
    label => ("Labels", "Label", "Repository label definitions.", CrudAction::OPERATIONS),
    milestone => ("Milestones", "Milestone", "Repository milestone definitions and open/closed transitions.", MilestoneAction::OPERATIONS),
    status => ("Commit statuses", "Commit status", "New exact-commit status reports, filtered by reported state.", StatusAction::OPERATIONS),
    check_run => ("Check runs", "Check run", "Exact-commit checks, progress updates and completion.", CheckAction::OPERATIONS),
}
