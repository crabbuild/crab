#[derive(Clone, Debug, serde::Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RepositoryAuthor {
    pub issuer: String,
    pub subject: String,
    pub name: String,
}

impl From<&RepositoryAuthor> for crate::auth::Identity {
    fn from(value: &RepositoryAuthor) -> Self {
        Self {
            issuer: value.issuer.clone(),
            subject: value.subject.clone(),
            name: value.name.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct CommitStatusRecord {
    pub number: u64,
    pub submission_id: [u8; 16],
    pub author: RepositoryActor,
    pub oid: String,
    pub context: String,
    pub state: u8,
    pub description: Option<String>,
    pub target_url: Option<String>,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct CreateCommitStatusInput {
    pub submission_id: [u8; 16],
    pub author: RepositoryActor,
    pub oid: String,
    pub context: String,
    pub state: u8,
    pub description: Option<String>,
    pub target_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum CreateCommitStatusOutcome {
    Created(Box<CommitStatusRecord>),
    RequestConflict,
    ContextLimit,
    SubmissionLimit,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct CommitStatusSubmissionKey {
    pub oid: String,
    pub submission_id: [u8; 16],
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct CommitStatusCatalog {
    pub statuses: Vec<CommitStatusRecord>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct LabelRecord {
    pub number: u64,
    pub name: String,
    pub color: String,
    pub description: Option<String>,
    pub version: u64,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct LabelCatalog {
    pub labels: Vec<LabelRecord>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct CreateLabelInput {
    pub submission_id: [u8; 16],
    pub author: RepositoryActor,
    pub name: String,
    pub color: String,
    pub description: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum CreateLabelOutcome {
    Archived,
    Created(LabelRecord),
    RequestConflict,
    NameConflict,
    NotFound,
    LimitReached,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct UpdateLabelInput {
    pub number: u64,
    pub version: u64,
    pub name: String,
    pub color: String,
    pub description: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum UpdateLabelOutcome {
    Archived,
    Updated(LabelRecord),
    NotFound,
    NameConflict,
    Conflict,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct DeleteLabelInput {
    pub number: u64,
    pub version: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum DeleteLabelOutcome {
    Archived,
    Deleted,
    NotFound,
    Conflict,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct CreateIssueInput {
    pub metadata: super::collaboration::creation::Input,
    pub submission_id: [u8; 16],
    pub author: RepositoryActor,
    pub title: String,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum CreateIssueOutcome {
    MetadataRejected(super::collaboration::creation::Failure),
    Archived,
    Created(Box<IssueRecord>),
    Transferred(u64),
    RequestConflict,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct IssueRecord {
    pub number: u64,
    pub author: RepositoryActor,
    pub title: String,
    pub body: String,
    pub state: u8,
    pub label_ids: Vec<u64>,
    pub assignees: Vec<super::assignments::Assignee>,
    pub version: u64,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct CreateCommentInput {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_post_locked: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_mark_duplicate: bool,
    pub submission_id: [u8; 16],
    pub issue: u64,
    pub author: RepositoryActor,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct CommentRecord {
    pub issue: u64,
    pub number: u64,
    pub author: RepositoryActor,
    pub body: String,
    pub version: u64,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum CreateCommentOutcome {
    Locked,
    Archived,
    Created(CommentRecord),
    IssueNotFound,
    RequestConflict,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct CommentKey {
    pub issue: u64,
    pub number: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct UpdateIssueInput {
    // Absence retains the persisted command digest for pre-lifecycle receipts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_reason: Option<super::issues::lifecycle::Reason>,
    pub number: u64,
    pub actor: RepositoryActor,
    pub can_triage: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_moderate: bool,
    pub version: u64,
    pub title: Option<String>,
    pub body: Option<String>,
    pub state: Option<u8>,
    pub label_ids: Option<Vec<u64>>,
    pub assignees: Option<Vec<super::assignments::Assignee>>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum UpdateIssueOutcome {
    Archived,
    Updated(Box<IssueRecord>),
    NotFound,
    Forbidden,
    LabelForbidden,
    LabelInvalid,
    AssigneeForbidden,
    InvalidStateReason,
    Conflict,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct UpdateCommentInput {
    pub key: CommentKey,
    pub actor: RepositoryActor,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_moderate: bool,
    pub version: u64,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum UpdateCommentOutcome {
    Locked,
    Archived,
    Updated(CommentRecord),
    NotFound,
    Forbidden,
    Conflict,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct IssueSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_type: Option<super::issues::issue_type::Selection>,
    pub lifecycle: super::issues::lifecycle::Lifecycle,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub blocked: bool,
    pub number: u64,
    pub author: RepositoryActor,
    pub title: String,
    pub state: u8,
    pub label_ids: Vec<u64>,
    pub assignees: Vec<super::assignments::Assignee>,
    pub version: u64,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    pub comment_count: u64,
    pub reaction_count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct ListCommentsInput {
    pub issue: u64,
    pub before: Option<u64>,
    pub limit: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum CommentPage {
    Found {
        items: Vec<CommentRecord>,
        next: Option<u64>,
    },
    IssueNotFound,
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RepositoryActor {
    pub authority: crate::auth::ActorAuthority,
    pub attribution: RepositoryAuthor,
}

impl RepositoryActor {
    /// Reference a human recipient by account without asserting provider authentication.
    pub(crate) fn account_recipient(
        account: uuid::Uuid,
        name: String,
    ) -> crate::cells::Result<Self> {
        let actor = Self {
            authority: crate::auth::ActorAuthority::Account { account },
            attribution: RepositoryAuthor {
                issuer: "urn:crab:account".into(),
                subject: account.to_string(),
                name,
            },
        };
        super::actors::validate(&actor)?;
        Ok(actor)
    }
}
