use super::*;
use crate::auth::ActorAuthority;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct IssueSnapshot {
    pub number: u64,
    pub author: RepositoryAuthor,
    pub title: String,
    pub body: String,
    pub state: u8,
    pub label_ids: Vec<u64>,
    pub assignees: Vec<crate::cells::repository::assignments::Assignee>,
    pub version: u64,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}
impl From<&IssueRecord> for IssueSnapshot {
    fn from(value: &IssueRecord) -> Self {
        Self {
            author: value.author.attribution.clone(),
            number: value.number.clone(),
            title: value.title.clone(),
            body: value.body.clone(),
            state: value.state.clone(),
            label_ids: value.label_ids.clone(),
            assignees: value.assignees.clone(),
            version: value.version.clone(),
            created_at_ms: value.created_at_ms.clone(),
            updated_at_ms: value.updated_at_ms.clone(),
        }
    }
}
impl IssueSnapshot {
    pub(super) fn owned(self, authority: ActorAuthority) -> IssueRecord {
        IssueRecord {
            author: RepositoryActor {
                authority,
                attribution: self.author,
            },
            number: self.number,
            title: self.title,
            body: self.body,
            state: self.state,
            label_ids: self.label_ids,
            assignees: self.assignees,
            version: self.version,
            created_at_ms: self.created_at_ms,
            updated_at_ms: self.updated_at_ms,
        }
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct CommentSnapshot {
    pub issue: u64,
    pub number: u64,
    pub author: RepositoryAuthor,
    pub body: String,
    pub version: u64,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}
impl From<&CommentRecord> for CommentSnapshot {
    fn from(value: &CommentRecord) -> Self {
        Self {
            author: value.author.attribution.clone(),
            issue: value.issue.clone(),
            number: value.number.clone(),
            body: value.body.clone(),
            version: value.version.clone(),
            created_at_ms: value.created_at_ms.clone(),
            updated_at_ms: value.updated_at_ms.clone(),
        }
    }
}
impl CommentSnapshot {
    pub(super) fn owned(self, authority: ActorAuthority) -> CommentRecord {
        CommentRecord {
            author: RepositoryActor {
                authority,
                attribution: self.author,
            },
            issue: self.issue,
            number: self.number,
            body: self.body,
            version: self.version,
            created_at_ms: self.created_at_ms,
            updated_at_ms: self.updated_at_ms,
        }
    }
}
