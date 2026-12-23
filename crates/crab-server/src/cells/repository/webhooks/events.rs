use super::*;
use crate::cells::repository::{issues::lifecycle::Reason, pulls::ReviewState};

macro_rules! actions {
    ($name:ident { $($variant:ident => ($wire:literal, $label:literal, $description:literal)),+ $(,)? }) => {
        #[derive(Clone, Copy, Deserialize, Serialize)]
        pub(crate) enum $name { $(#[serde(rename = $wire)] $variant),+ }
        impl $name {
            pub(super) const OPERATIONS: &'static [&'static str] = &[$($wire),+];
            pub(super) const DETAILS: &'static [catalog::Operation] = &[$(catalog::Operation {
                id: $wire, label: $label, description: $description,
            }),+];
            pub(super) const fn name(self) -> &'static str { match self { $(Self::$variant => $wire),+ } }
        }
    };
}

actions! { PullAction {
    Opened => ("opened", "Opened", "A new pull request is created."),
    Edited => ("edited", "Title, description, or base branch edited", "The pull request title, description, or target branch changes."),
    Closed => ("closed", "Closed or merged", "The pull request is closed, including after a merge."),
    Reopened => ("reopened", "Reopened", "A closed pull request is opened again."),
    ReadyForReview => ("ready_for_review", "Ready for review", "A draft pull request is marked ready for review."),
    ConvertedToDraft => ("converted_to_draft", "Changed to draft", "A pull request is changed back to a draft."),
    Synchronize => ("synchronize", "Commits updated", "The source branch receives commits or the pull request switches source branches."),
    Labeled => ("labeled", "Label added", "A label is added to the pull request."),
    Unlabeled => ("unlabeled", "Label removed", "A label is removed from the pull request."),
    Assigned => ("assigned", "Assignee added", "Someone is assigned to the pull request."),
    Unassigned => ("unassigned", "Assignee removed", "Someone is removed from the pull request assignees."),
    Locked => ("locked", "Conversation locked", "The pull request conversation is locked to restrict new comments."),
    Unlocked => ("unlocked", "Conversation unlocked", "The conversation lock is removed."),
    Milestoned => ("milestoned", "Added to milestone", "The pull request is assigned to a milestone."),
    Demilestoned => ("demilestoned", "Removed from milestone", "The pull request is removed from its milestone."),
    ReviewRequested => ("review_requested", "Reviewer requested", "An individual reviewer is asked to review the pull request."),
    ReviewRequestRemoved => ("review_request_removed", "Reviewer request canceled", "An individual review request is canceled."),
    TeamReviewRequested => ("team_review_requested", "Team review requested", "A team is asked to review the pull request."),
    TeamReviewRequestRemoved => ("team_review_request_removed", "Team review request canceled", "A team review request is canceled."),
    CodeOwnerReviewsRequested => ("code_owner_reviews_requested", "Code owner reviews requested", "Reviews are requested from people or teams responsible for the changed files."),
    MergeQueuePrioritized => ("merge_queue_prioritized", "Moved to front of merge queue", "The pull request is moved to the front of its branch merge queue."),
    Linked => ("linked", "Issue linked", "An issue is linked to the pull request."),
    Unlinked => ("unlinked", "Issue link removed", "An issue is unlinked from the pull request."),
    ProjectChanged => ("project_changed", "Project added or updated", "The pull request is added to a project, or its project fields change."),
    ProjectRemoved => ("project_removed", "Removed from project", "The pull request is removed from a project."),
    MarkedAsDuplicate => ("marked_as_duplicate", "Marked as duplicate", "The pull request is marked as a duplicate of another pull request."),
    UnmarkedAsDuplicate => ("unmarked_as_duplicate", "Duplicate link removed", "The link marking this pull request as a duplicate is removed."),
} }

actions! { IssueAction {
    Opened => ("opened", "Opened", "A new issue is created."),
    Edited => ("edited", "Title or description edited", "The issue title or description changes."),
    Closed => ("closed", "Closed", "An open issue is closed, including by a related commit or pull request."),
    Reopened => ("reopened", "Reopened", "A closed issue is opened again."),
    Labeled => ("labeled", "Label added", "A label is added to the issue."),
    Unlabeled => ("unlabeled", "Label removed", "A label is removed from the issue."),
    Assigned => ("assigned", "Assignee added", "Someone is assigned to the issue."),
    Unassigned => ("unassigned", "Assignee removed", "Someone is removed from the issue assignees."),
    Locked => ("locked", "Conversation locked", "The issue conversation is locked to restrict new comments."),
    Unlocked => ("unlocked", "Conversation unlocked", "The conversation lock is removed."),
    Pinned => ("pinned", "Pinned", "The issue is added to the repository pinned issue list."),
    Unpinned => ("unpinned", "Unpinned", "The issue is removed from the repository pinned issue list."),
    Milestoned => ("milestoned", "Added to milestone", "The issue is assigned to a milestone."),
    Demilestoned => ("demilestoned", "Removed from milestone", "The issue is removed from its milestone."),
    ParentAssigned => ("parent_assigned", "Parent issue set", "This issue is placed under another issue as a sub-issue."),
    ParentRemoved => ("parent_removed", "Parent issue removed", "This issue is detached from its parent issue."),
    DependencyChanged => ("dependency_changed", "Blocking issue changed", "A blocking issue is linked to or unlinked from this issue."),
    MarkedAsDuplicate => ("marked_as_duplicate", "Marked as duplicate", "The issue is marked as a duplicate of another issue."),
    UnmarkedAsDuplicate => ("unmarked_as_duplicate", "Duplicate link removed", "The link marking this issue as a duplicate is removed."),
    ProjectChanged => ("project_changed", "Project added or updated", "The issue is added to a project, or its project fields change."),
    ProjectRemoved => ("project_removed", "Removed from project", "The issue is removed from a project."),
    CloseReasonChanged => ("close_reason_changed", "Closure reason changed", "A closed issue changes its reason, such as completed or not planned."),
} }

actions! { CommentAction {
    Created => ("created", "Comment posted", "A new comment is published."),
    Edited => ("edited", "Comment edited", "A published comment is edited."),
} }

actions! { ReviewAction {
    Submitted => ("submitted", "Review submitted", "An approval, request for changes, or comment-only review is published."),
    Edited => ("edited", "Review summary edited", "The summary text of a published review changes."),
    Dismissed => ("dismissed", "Review dismissed", "A published review is explicitly dismissed."),
} }

actions! { CrudAction {
    Created => ("created", "Label created", "A new repository label is created."),
    Edited => ("edited", "Label edited", "A repository label name, color, or description changes."),
    Deleted => ("deleted", "Label deleted", "A repository label is deleted."),
} }

actions! { ReleaseAction {
    Created => ("created", "Created", "A new release is created, including drafts."),
    Published => ("published", "Published", "A release is published and becomes visible to repository readers."),
    Edited => ("edited", "Details edited", "The release title, notes, or prerelease setting changes."),
    Unpublished => ("unpublished", "Returned to draft", "A published release is changed back to a draft."),
    Deleted => ("deleted", "Deleted", "A release is deleted."),
} }

actions! { MilestoneAction {
    Created => ("created", "Created", "A new milestone is created."),
    Edited => ("edited", "Details edited", "The milestone title, description, or due date changes."),
    Closed => ("closed", "Closed", "An open milestone is closed."),
    Opened => ("opened", "Reopened", "A closed milestone is opened again."),
} }

actions! { CheckAction {
    Created => ("created", "Created", "A new check run is recorded, even if it is already running or finished."),
    InProgress => ("in_progress", "Started running", "A check starts running, or is first reported as already running."),
    Completed => ("completed", "Finished", "A check finishes with a result, such as success, failure, or cancellation."),
    Updated => ("updated", "Details or progress updated", "Another check update is recorded, such as new output."),
} }

actions! { ThreadAction {
    Resolved => ("resolved", "Marked resolved", "An inline review conversation is marked resolved."),
    Unresolved => ("unresolved", "Reopened", "A resolved inline review conversation is reopened."),
} }

actions! { StatusAction {
    Error => ("error", "Error reported", "A new commit status report indicates an error."),
    Failure => ("failure", "Failure reported", "A new commit status report indicates failure."),
    Pending => ("pending", "Pending reported", "A new commit status report indicates work is pending."),
    Success => ("success", "Success reported", "A new commit status report indicates success."),
} }

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub(crate) enum Event {
    Push {
        plan: String,
        /// Ref changes that committed with this event. Without them, delivery
        /// has to prove the plan from its receipt.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        updates: Vec<RefChange>,
    },
    Create {
        plan: String,
        ref_name: String,
        /// Whether the change committed with this event.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        committed: bool,
    },
    Delete {
        plan: String,
        ref_name: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        committed: bool,
    },
    Release {
        action: ReleaseAction,
        number: u64,
        tag_name: String,
        target_oid: String,
        title: String,
        draft: bool,
        prerelease: bool,
        version: u64,
    },
    ReleaseAsset {
        action: CrudAction,
        release: u64,
        asset: Uuid,
        name: String,
        size: u64,
        digest: String,
        version: u64,
    },
    Label {
        action: CrudAction,
        number: u64,
        name: String,
        color: String,
        version: u64,
    },
    Milestone {
        action: MilestoneAction,
        number: u64,
        title: String,
        state: super::super::collaboration::milestones::MilestoneState,
        due_on: Option<String>,
        version: u64,
    },
    Status {
        state: StatusAction,
        number: u64,
        oid: String,
        context: String,
    },
    CheckRun {
        action: CheckAction,
        number: u64,
        oid: String,
        name: String,
        status: String,
        conclusion: Option<String>,
        version: u64,
    },
    PullRequestReviewComment {
        action: CommentAction,
        pull: u64,
        thread: u64,
        reply: Option<u64>,
        version: u64,
    },
    PullRequestReviewThread {
        action: ThreadAction,
        pull: u64,
        thread: u64,
        version: u64,
    },
    PullRequest {
        action: PullAction,
        number: u64,
        title: String,
        draft: bool,
        version: u64,
        base_ref: String,
        base_sha: String,
        head_ref: String,
        head_sha: String,
        head_repository: Option<Uuid>,
        merge_commit: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        head_change: Option<HeadChange>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        activity: Option<u64>,
    },
    Issues {
        action: IssueAction,
        number: u64,
        title: String,
        state: State,
        state_reason: Option<Reason>,
        version: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        activity: Option<u64>,
    },
    IssueComment {
        action: CommentAction,
        subject: Subject,
        comment: u64,
        version: u64,
    },
    PullRequestReview {
        action: ReviewAction,
        pull: u64,
        review: u64,
        version: u64,
        commit_oid: String,
        decision: ReviewState,
    },
}

impl Event {
    pub(crate) const fn name(&self) -> &'static str {
        match self {
            Self::Push { .. } => "push",
            Self::Create { .. } => "create",
            Self::Delete { .. } => "delete",
            Self::PullRequest { .. } => "pull_request",
            Self::Issues { .. } => "issues",
            Self::IssueComment { .. } => "issue_comment",
            Self::PullRequestReview { .. } => "pull_request_review",
            Self::Release { .. } => "release",
            Self::ReleaseAsset { .. } => "release_asset",
            Self::Label { .. } => "label",
            Self::Milestone { .. } => "milestone",
            Self::Status { .. } => "status",
            Self::CheckRun { .. } => "check_run",
            Self::PullRequestReviewComment { .. } => "pull_request_review_comment",
            Self::PullRequestReviewThread { .. } => "pull_request_review_thread",
        }
    }

    pub(crate) fn operation(&self) -> Option<&'static str> {
        match self {
            Self::Push { .. } => None,
            Self::Create { ref_name, .. } | Self::Delete { ref_name, .. } => {
                if ref_name.starts_with("refs/heads/") {
                    Some("branch")
                } else if ref_name.starts_with("refs/tags/") {
                    Some("tag")
                } else {
                    None
                }
            }
            Self::PullRequest { action, .. } => Some(action.name()),
            Self::Issues { action, .. } => Some(action.name()),
            Self::IssueComment { action, .. } | Self::PullRequestReviewComment { action, .. } => {
                Some(action.name())
            }
            Self::PullRequestReview { action, .. } => Some(action.name()),
            Self::Release { action, .. } => Some(action.name()),
            Self::ReleaseAsset { action, .. } | Self::Label { action, .. } => Some(action.name()),
            Self::Milestone { action, .. } => Some(action.name()),
            Self::Status { state, .. } => Some(state.name()),
            Self::CheckRun { action, .. } => Some(action.name()),
            Self::PullRequestReviewThread { action, .. } => Some(action.name()),
        }
    }

    pub(super) fn enabled(&self, hook: &Subscription) -> bool {
        hook.accepts(self.name(), self.operation())
    }
}
