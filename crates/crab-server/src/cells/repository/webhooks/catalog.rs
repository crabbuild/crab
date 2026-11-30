use super::{Subscription, events::*};
use serde::Serialize;

#[derive(Serialize)]
pub(crate) struct Operation {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
}

#[derive(Serialize)]
pub(crate) struct EventType {
    pub id: &'static str,
    pub label: &'static str,
    pub delivery_label: &'static str,
    pub description: &'static str,
    pub operations: &'static [&'static str],
    pub operation_details: &'static [Operation],
    #[serde(skip)]
    pub subscribed: fn(&Subscription) -> bool,
}

macro_rules! catalog {
    ($($field:ident => ($label:literal, $delivery_label:literal, $description:literal, $operations:expr, $details:expr)),+ $(,)?) => {
        pub(crate) const TYPES: &[EventType] = &[$(EventType {
            id: stringify!($field), label: $label, delivery_label: $delivery_label, description: $description,
            operations: $operations, operation_details: $details, subscribed: |hook| hook.$field,
        }),+];
    };
}

const CREATE_DETAILS: &[Operation] = &[
    Operation {
        id: "branch",
        label: "Branch created",
        description: "A new repository branch is created.",
    },
    Operation {
        id: "tag",
        label: "Tag created",
        description: "A new repository tag is created.",
    },
];
const DELETE_DETAILS: &[Operation] = &[
    Operation {
        id: "branch",
        label: "Branch deleted",
        description: "An existing repository branch is deleted.",
    },
    Operation {
        id: "tag",
        label: "Tag deleted",
        description: "An existing repository tag is deleted.",
    },
];
const ASSET_DETAILS: &[Operation] = &[
    Operation {
        id: "created",
        label: "File uploaded",
        description: "An upload completes and the file is attached to the release.",
    },
    Operation {
        id: "deleted",
        label: "File deleted",
        description: "A file is removed from the release.",
    },
];

catalog! {
    push => ("Git pushes", "Push", "Git updates to branches and tags, including creation and deletion.", &[], &[]),
    create => ("Branch and tag creation", "Branch or tag created", "A new branch or tag is created.", &["branch", "tag"], CREATE_DETAILS),
    delete => ("Branch and tag deletion", "Branch or tag deleted", "An existing branch or tag is deleted.", &["branch", "tag"], DELETE_DETAILS),
    pull_request => ("Pull requests", "Pull request", "Pull requests are opened, closed, merged, or updated, including their commits and review requests.", PullAction::OPERATIONS, PullAction::DETAILS),
    issues => ("Issues", "Issue", "Issues are opened, closed, or updated, including labels, assignees, milestones, and related issues.", IssueAction::OPERATIONS, IssueAction::DETAILS),
    issue_comment => ("Issue and pull request comments", "Comment", "Comments posted or edited in issue and pull request conversations.", CommentAction::OPERATIONS, CommentAction::DETAILS),
    pull_request_review => ("Pull request reviews", "Review", "Submitted reviews, edits to review summaries, and dismissed reviews.", ReviewAction::OPERATIONS, ReviewAction::DETAILS),
    pull_request_review_comment => ("Inline review comments", "Inline comment", "Comments and replies on specific lines of a pull request diff. Private draft saves do not send events.", CommentAction::OPERATIONS, CommentAction::DETAILS),
    pull_request_review_thread => ("Review conversations", "Review conversation", "Inline review conversations are marked resolved or reopened.", ThreadAction::OPERATIONS, ThreadAction::DETAILS),
    release => ("Releases", "Release", "Releases are created, published, edited, returned to draft, or deleted.", ReleaseAction::OPERATIONS, ReleaseAction::DETAILS),
    release_asset => ("Release files", "Release file", "Files uploaded to or deleted from a release.", &["created", "deleted"], ASSET_DETAILS),
    label => ("Label definitions", "Label definition", "Labels are created, renamed, recolored, or deleted. For labels added to an issue or pull request, select those event types.", CrudAction::OPERATIONS, CrudAction::DETAILS),
    milestone => ("Milestones", "Milestone", "Milestones are created, edited, closed, or reopened. For issues or pull requests added to milestones, choose those event types.", MilestoneAction::OPERATIONS, MilestoneAction::DETAILS),
    status => ("Commit status reports", "Commit status", "Status reports attached to a commit, such as build or deployment results.", StatusAction::OPERATIONS, StatusAction::DETAILS),
    check_run => ("Check runs", "Check run", "Progress and results from named checks on a commit, such as CI jobs.", CheckAction::OPERATIONS, CheckAction::DETAILS),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_supported_operation_has_readable_catalog_metadata() {
        for event in TYPES {
            let ids = event
                .operation_details
                .iter()
                .map(|operation| operation.id)
                .collect::<Vec<_>>();
            assert_eq!(
                ids, event.operations,
                "{} metadata must match its supported wire IDs",
                event.id
            );
            for operation in event.operation_details {
                assert!(
                    !operation.label.is_empty() && !operation.description.is_empty(),
                    "{}.{} needs a label and explanation",
                    event.id,
                    operation.id
                );
            }
        }
        let json = serde_json::to_value(TYPES).unwrap();
        let issues = json
            .as_array()
            .unwrap()
            .iter()
            .find(|event| event["id"] == "issues")
            .unwrap();
        assert!(
            issues["operations"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("demilestoned"))
        );
        let removed = issues["operation_details"]
            .as_array()
            .unwrap()
            .iter()
            .find(|operation| operation["id"] == "demilestoned")
            .unwrap();
        assert_eq!(removed["label"], "Removed from milestone");
    }
}
