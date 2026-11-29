use super::*;
use crate::cells::repository::{issues::lifecycle::Reason, pulls::ReviewState};

macro_rules! actions {
    ($name:ident { $($variant:ident => $wire:literal),+ $(,)? }) => {
        #[derive(Clone, Copy, Deserialize, Serialize)]
        pub(crate) enum $name { $(#[serde(rename = $wire)] $variant),+ }
        impl $name {
            pub(super) const OPERATIONS: &'static [&'static str] = &[$($wire),+];
            pub(super) const fn name(self) -> &'static str { match self { $(Self::$variant => $wire),+ } }
        }
    };
}

actions! { PullAction {
    Opened => "opened",
    Edited => "edited",
    Closed => "closed",
    Reopened => "reopened",
    ReadyForReview => "ready_for_review",
    ConvertedToDraft => "converted_to_draft",
    Synchronize => "synchronize",
    Labeled => "labeled",
    Unlabeled => "unlabeled",
    Assigned => "assigned",
    Unassigned => "unassigned",
    Locked => "locked",
    Unlocked => "unlocked",
    Milestoned => "milestoned",
    Demilestoned => "demilestoned",
    ReviewRequested => "review_requested",
    ReviewRequestRemoved => "review_request_removed",
    TeamReviewRequested => "team_review_requested",
    TeamReviewRequestRemoved => "team_review_request_removed",
    CodeOwnerReviewsRequested => "code_owner_reviews_requested",
    MergeQueuePrioritized => "merge_queue_prioritized",
    Linked => "linked",
    Unlinked => "unlinked",
    ProjectChanged => "project_changed",
    ProjectRemoved => "project_removed",
    MarkedAsDuplicate => "marked_as_duplicate",
    UnmarkedAsDuplicate => "unmarked_as_duplicate",
} }

actions! { IssueAction {
    Opened => "opened",
    Edited => "edited",
    Closed => "closed",
    Reopened => "reopened",
    Labeled => "labeled",
    Unlabeled => "unlabeled",
    Assigned => "assigned",
    Unassigned => "unassigned",
    Locked => "locked",
    Unlocked => "unlocked",
    Pinned => "pinned",
    Unpinned => "unpinned",
    Milestoned => "milestoned",
    Demilestoned => "demilestoned",
    ParentAssigned => "parent_assigned",
    ParentRemoved => "parent_removed",
    DependencyChanged => "dependency_changed",
    MarkedAsDuplicate => "marked_as_duplicate",
    UnmarkedAsDuplicate => "unmarked_as_duplicate",
    ProjectChanged => "project_changed",
    ProjectRemoved => "project_removed",
    CloseReasonChanged => "close_reason_changed",
} }

actions! { CommentAction {
    Created => "created",
    Edited => "edited",
} }

actions! { ReviewAction {
    Submitted => "submitted",
    Edited => "edited",
    Dismissed => "dismissed",
} }

actions! { CrudAction {
    Created => "created",
    Edited => "edited",
    Deleted => "deleted",
} }

actions! { ReleaseAction {
    Created => "created",
    Published => "published",
    Edited => "edited",
    Unpublished => "unpublished",
    Deleted => "deleted",
} }

actions! { MilestoneAction {
    Created => "created",
    Edited => "edited",
    Closed => "closed",
    Opened => "opened",
} }

actions! { CheckAction {
    Created => "created",
    InProgress => "in_progress",
    Completed => "completed",
    Updated => "updated",
} }

actions! { ThreadAction {
    Resolved => "resolved",
    Unresolved => "unresolved",
} }

actions! { StatusAction {
    Error => "error",
    Failure => "failure",
    Pending => "pending",
    Success => "success",
} }

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub(crate) enum Event {
    Push {
        plan: String,
    },
    Create {
        plan: String,
        ref_name: String,
    },
    Delete {
        plan: String,
        ref_name: String,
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
