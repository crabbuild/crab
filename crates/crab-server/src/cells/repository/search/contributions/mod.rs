use crate::cells::{
    Error, Result,
    application::{SqlValue, Transaction},
    repository::{RepositoryActor, actors, collaboration::Target, integer},
};
use serde::{Deserialize, Serialize};

mod rebuild;
mod text;
pub(in crate::cells::repository::search) use rebuild::{clear, rebuild, reset};
pub(in crate::cells::repository) use text::flush;

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    IssueComment,
    PullComment,
    Review,
    Thread,
    Reply,
}
impl Source {
    const fn code(self) -> i64 {
        match self {
            Self::IssueComment => 0,
            Self::PullComment => 1,
            Self::Review => 2,
            Self::Thread => 3,
            Self::Reply => 4,
        }
    }
    const fn table(self) -> &'static str {
        match self {
            Self::IssueComment => "repository_issue_comments",
            Self::PullComment => "repository_pull_comments",
            Self::Review => "repository_pull_reviews",
            Self::Thread => "repository_pull_review_threads",
            Self::Reply => "repository_pull_review_replies",
        }
    }
    const fn next(self) -> Option<Self> {
        match self {
            Self::IssueComment => Some(Self::PullComment),
            Self::PullComment => Some(Self::Review),
            Self::Review => Some(Self::Thread),
            Self::Thread => Some(Self::Reply),
            Self::Reply => None,
        }
    }
}

pub(in crate::cells::repository::search) fn install(context: &Transaction<'_>) -> Result<()> {
    context.install_schema(include_str!("schema.sql"))?;
    context.install_schema(include_str!("text.sql"))
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Key {
    source: Source,
    discussion: u64,
    thread: u64,
    number: u64,
}
impl Key {
    fn target(&self) -> Target {
        match self.source {
            Source::IssueComment => Target::IssueComment {
                issue: self.discussion,
                number: self.number,
            },
            Source::PullComment => Target::PullComment {
                pull: self.discussion,
                number: self.number,
            },
            Source::Review => Target::PullReview {
                pull: self.discussion,
                number: self.number,
            },
            Source::Thread => Target::PullThread {
                pull: self.discussion,
                number: self.number,
            },
            Source::Reply => Target::PullReply {
                pull: self.discussion,
                thread: self.thread,
                number: self.number,
            },
        }
    }
}
impl TryFrom<Target> for Key {
    type Error = Error;
    fn try_from(target: Target) -> Result<Self> {
        let (source, discussion, thread, number) = match target {
            Target::IssueComment { issue, number } => (Source::IssueComment, issue, 0, number),
            Target::PullComment { pull, number } => (Source::PullComment, pull, 0, number),
            Target::PullReview { pull, number } => (Source::Review, pull, 0, number),
            Target::PullThread { pull, number } => (Source::Thread, pull, 0, number),
            Target::PullReply {
                pull,
                thread,
                number,
            } => (Source::Reply, pull, thread, number),
            _ => {
                return Err(Error::Invalid(
                    "Contribution source must be a comment or submitted review",
                ));
            }
        };
        Ok(Self {
            source,
            discussion,
            thread,
            number,
        })
    }
}

pub(in crate::cells::repository) fn project(
    context: &Transaction<'_>,
    target: Target,
    author: &RepositoryActor,
    body: &str,
) -> Result<()> {
    let key = Key::try_from(target)?;
    insert(context, &key, author.authority, body)
}

pub(in crate::cells::repository) fn edit(
    context: &Transaction<'_>,
    target: Target,
    body: &str,
) -> Result<()> {
    text::edit(context, &Key::try_from(target)?, body)
}

pub(in crate::cells::repository) fn retire_issue(
    context: &Transaction<'_>,
    issue: u64,
) -> Result<()> {
    loop {
        let deleted = context.query(
            "DELETE FROM discussion_index_commenters WHERE source = 0 AND discussion = ?1 AND number IN (SELECT number FROM discussion_index_commenters WHERE source = 0 AND discussion = ?1 ORDER BY number LIMIT 64)",
            &[integer(issue)?],
        )?;
        if deleted.rows_affected == 0 {
            return Ok(());
        }
        flush(context)?;
    }
}

fn insert(
    context: &Transaction<'_>,
    key: &Key,
    authority: crate::auth::ActorAuthority,
    body: &str,
) -> Result<()> {
    let identity = actors::identity(authority)?;
    context.query("INSERT INTO discussion_index_commenters(source, kind, discussion, thread, number, identity) VALUES (?, ?, ?, ?, ?, ?)", &[
        SqlValue::Integer(key.source.code()),
        SqlValue::Integer(i64::from(!matches!(key.source, Source::IssueComment))),
        integer(key.discussion)?, integer(key.thread)?, integer(key.number)?, SqlValue::Blob(identity.to_vec()),
    ])?;
    text::insert(context, key, body)
}

#[cfg(test)]
pub(in crate::cells::repository) mod tests;
