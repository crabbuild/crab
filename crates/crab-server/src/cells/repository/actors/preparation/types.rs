use super::super::ActorAddress;
use crate::{
    auth::ActorAuthority,
    cells::{directory::IdentityKey, repository::RepositoryAuthor},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SourceKind {
    Issue,
    IssueComment,
    Pull,
    PullComment,
    Review,
    ReviewDecision,
    ReviewDismissal,
    Thread,
    Reply,
    Activity,
    EditHistory,
    CheckRun,
    CommitStatus,
    Release,
    ReleaseAsset,
    DeletedReleaseAssets,
    Attachment,
    Merge,
    PrivatePullState,
    Reactions,
    PushAttribution,
    QueuePriority,
    RoutingState,
    TeamReviewReceipts,
    WorkerRecipes,
    QueueCandidateState,
    RecentPushes,
    DevelopmentBranches,
    CommitPublications,
    TransferJobs,
    TransferFrames,
    SqlReceipts,
    DomainReceipts,
    ProjectHistory,
    AuthorityBindings,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Query {
    pub kind: SourceKind,
    pub after: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HashKind {
    Reviewer,
    PendingReview,
    Viewed,
    Reaction,
    PushActor,
    RecentPush,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum SourceAddress {
    Actor { address: ActorAddress },
    PrivateState { family: SourceKind, key: String },
    Receipt { family: SourceKind, key: String },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Evidence {
    Qualified { identity: IdentityKey },
    Recorded { attribution: RepositoryAuthor },
    Hashed { algorithm: HashKind, digest: String },
    OpaqueReceipt { digest: String },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub address: SourceAddress,
    pub evidence: Evidence,
    pub authority: Option<ActorAuthority>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Frame {
    pub repository: Uuid,
    pub query: Query,
    pub digest: String,
    pub entries: Vec<Entry>,
    pub next: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Mapping {
    Bind {
        address: SourceAddress,
        identity: IdentityKey,
        authority: ActorAuthority,
    },
    Reserve {
        address: SourceAddress,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Input {
    pub query: Query,
    pub expected_digest: String,
    pub source: String,
    pub actor: Uuid,
    pub reason: String,
    pub mappings: Vec<Mapping>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum PreparationStatus {
    Outdated,
    Preparing {
        source: String,
        version: u64,
        copied: u64,
        after: Option<Query>,
    },
    Ready {
        source: Option<String>,
        copied: u64,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Prepared {
    Applied(Frame),
    Conflict,
    SourceConflict,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Certification {
    pub source: String,
    pub expected_version: u64,
    pub actor: Uuid,
    pub reason: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Certified {
    Ready,
    Incomplete,
    Conflict,
}
