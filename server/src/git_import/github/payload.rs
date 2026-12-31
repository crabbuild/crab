use super::{GitHubStage, ImportError};
use crate::cells::repository::{
    RepositoryAuthor, ReviewState,
    assignments::Assignee,
    github_import::{Contribution, Discussion, Entry, Feedback, ISSUER, Label, Pull},
    issues::lifecycle::Reason,
};
use serde::Deserialize;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub(super) fn parse(
    stage: GitHubStage,
    pull: Option<u64>,
    body: &[u8],
) -> Result<(Vec<Entry>, bool), ImportError> {
    // Count the original page, including PR stubs and private pending reviews.
    let mut entries = Vec::new();
    let size = match stage {
        GitHubStage::Labels => {
            let labels: Vec<Label> = serde_json::from_slice(body)?;
            let size = labels.len();
            entries.extend(labels.into_iter().map(Entry::Label));
            size
        }
        GitHubStage::Issues | GitHubStage::Pulls => {
            let items: Vec<Item> = serde_json::from_slice(body)?;
            let size = items.len();
            for item in items.into_iter().filter(|item| item.pull_request.is_none()) {
                let discussion = item.discussion(stage == GitHubStage::Pulls)?;
                entries.push(Entry::Discussion(Box::new(discussion)));
            }
            size
        }
        GitHubStage::Comments | GitHubStage::InlineComments => {
            let comments: Vec<Comment> = serde_json::from_slice(body)?;
            let size = comments.len();
            for comment in comments {
                entries.push(Entry::Contribution(comment.convert(stage)?));
            }
            size
        }
        GitHubStage::Reviews => {
            let source = pull.ok_or(INVALID)?;
            let reviews: Vec<Review> = serde_json::from_slice(body)?;
            let size = reviews.len();
            for review in reviews.into_iter().filter(|r| r.state != "PENDING") {
                entries.push(Entry::Contribution(review.convert(source)?));
            }
            size
        }
    };
    Ok((entries, size < 100))
}

#[derive(Deserialize)]
struct LabelId {
    id: u64,
}

fn author(user: Option<User>) -> RepositoryAuthor {
    let (subject, name) = match user {
        Some(user) => (user.id.to_string(), format!("{} (GitHub)", user.login)),
        None => ("deleted".into(), "Deleted GitHub user".into()),
    };
    RepositoryAuthor {
        issuer: ISSUER.into(),
        subject,
        name,
    }
}

impl User {
    fn assignee(self) -> Assignee {
        // Keep attribution stable across renames without linking by login or
        // claiming an account from Crab's Directory.
        let hash = blake3::derive_key("crab github assignee v1", &self.id.to_be_bytes());
        let mut bytes = [0; 16];
        bytes.copy_from_slice(&hash[..16]);
        Assignee {
            id: uuid::Builder::from_custom_bytes(bytes).into_uuid(),
            name: format!("{} (GitHub)", self.login),
        }
    }
}

#[derive(Deserialize)]
struct Comment {
    id: u64,
    user: Option<User>,
    body: String,
    created_at: String,
    updated_at: String,
    issue_url: Option<String>,
    pull_request_url: Option<String>,
    path: Option<String>,
    line: Option<u64>,
    original_line: Option<u64>,
}

impl Comment {
    fn convert(self, stage: GitHubStage) -> Result<Contribution, ImportError> {
        let (parent, feedback, body) = if stage == GitHubStage::InlineComments {
            // GitHub anchors may refer to unreachable commits. Preserve location
            // as text without creating a live Crab thread or a merge blocker.
            let path = self.path.ok_or(INVALID)?.replace(['\n', '\r', '`'], " ");
            let line = self
                .line
                .or(self.original_line)
                .map_or_else(String::new, |n| format!(":{n}"));
            (
                self.pull_request_url,
                Feedback::Inline,
                format!("GitHub review on `{path}{line}`\n\n{}", self.body),
            )
        } else {
            (self.issue_url, Feedback::Comment, self.body)
        };
        // Only a number from the returned link is used. Requests always use our own origin.
        let source = parent
            .as_deref()
            .and_then(|s| s.rsplit('/').next())
            .and_then(|n| n.parse().ok())
            .ok_or(INVALID)?;
        Ok(Contribution {
            source,
            id: self.id,
            author: author(self.user),
            body,
            feedback,
            created: timestamp(&self.created_at)?,
            updated: timestamp(&self.updated_at)?,
        })
    }
}

#[derive(Deserialize)]
struct Review {
    id: u64,
    user: Option<User>,
    body: Option<String>,
    state: String,
    submitted_at: Option<String>,
    commit_id: Option<String>,
}

impl Review {
    fn convert(self, source: u64) -> Result<Contribution, ImportError> {
        let created = timestamp(self.submitted_at.as_deref().ok_or(INVALID)?)?;
        let mut body = self.body.unwrap_or_default();
        let state = match self.state.as_str() {
            "APPROVED" => ReviewState::Approved,
            "CHANGES_REQUESTED" => ReviewState::ChangesRequested,
            "COMMENTED" => ReviewState::Commented,
            // GitHub omits the original decision and dismissal actor.
            "DISMISSED" => {
                body.insert_str(0, "Dismissed on GitHub.\n\n");
                ReviewState::Commented
            }
            _ => return Err(INVALID),
        };
        Ok(Contribution {
            source,
            id: self.id,
            author: author(self.user),
            body,
            created,
            updated: created,
            feedback: Feedback::Review {
                state,
                commit: self.commit_id.ok_or(INVALID)?,
            },
        })
    }
}

#[derive(Deserialize)]
struct Item {
    number: u64,
    title: String,
    #[serde(default)]
    labels: Vec<LabelId>,
    #[serde(default)]
    assignees: Vec<User>,
    body: Option<String>,
    user: Option<User>,
    state: String,
    state_reason: Option<String>,
    created_at: String,
    updated_at: String,
    closed_at: Option<String>,
    pull_request: Option<serde::de::IgnoredAny>,
    merged_at: Option<String>,
    draft: Option<bool>,
    base: Option<Branch>,
    head: Option<Branch>,
}

#[derive(Deserialize)]
struct User {
    id: u64,
    login: String,
}

#[derive(Deserialize)]
struct Branch {
    r#ref: String,
    sha: String,
    repo: Option<Repository>,
}

#[derive(Deserialize)]
struct Repository {
    id: u64,
}

const INVALID: ImportError = ImportError::Invalid("Invalid GitHub discussion");

fn timestamp(value: &str) -> Result<u64, ImportError> {
    let date = OffsetDateTime::parse(value, &Rfc3339).map_err(|_| INVALID)?;
    u64::try_from(date.unix_timestamp_nanos() / 1_000_000).map_err(|_| INVALID)
}

impl Item {
    fn discussion(self, is_pull: bool) -> Result<Discussion, ImportError> {
        let closed = self.closed_at.as_deref().map(timestamp).transpose()?;
        if !matches!(
            (self.state.as_str(), closed),
            ("open", None) | ("closed", Some(_))
        ) {
            return Err(INVALID);
        }
        let reason = match (self.state_reason.as_deref(), closed) {
            (Some("not_planned"), Some(_)) => Some(Reason::NotPlanned),
            (Some("completed"), Some(_)) => Some(Reason::Completed),
            (Some("reopened"), None) => Some(Reason::Reopened),
            _ => None,
        };
        let pull = if is_pull {
            let base = self.base.ok_or(INVALID)?;
            let head = self.head.ok_or(INVALID)?;
            // A GitHub fork (possibly deleted) is never a local branch. A colon
            // cannot occur in a Git ref, so this display name cannot resolve.
            let local = matches!((&head.repo, &base.repo), (Some(h), Some(b)) if h.id == b.id);
            let head_ref = if local {
                format!("refs/heads/{}", head.r#ref)
            } else {
                format!("refs/heads/github-{}:{}", self.number, head.r#ref)
            };
            Some(Pull {
                base_ref: format!("refs/heads/{}", base.r#ref),
                head_ref,
                base_oid: base.sha,
                head_oid: head.sha,
                draft: self.draft.unwrap_or(false),
                merged: self.merged_at.as_deref().map(timestamp).transpose()?,
            })
        } else {
            None
        };
        let mut assignees: Vec<_> = self.assignees.into_iter().map(User::assignee).collect();
        assignees.sort_unstable_by_key(|a| a.id);
        Ok(Discussion {
            number: self.number,
            author: author(self.user),
            labels: self.labels.into_iter().map(|label| label.id).collect(),
            assignees,
            title: self.title.trim().to_owned(),
            body: self.body.unwrap_or_default(),
            created: timestamp(&self.created_at)?,
            updated: timestamp(&self.updated_at)?,
            closed,
            reason,
            pull,
        })
    }
}
