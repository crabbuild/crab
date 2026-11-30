//! Repository collaboration documents within the native Cell transaction.

use serde::{Deserialize, Serialize};

use super::{SqlBatch, SqlValue, Transaction, integer, statement, validate_number};

pub(crate) mod activity;
pub(crate) mod attachments;
pub(crate) mod bulk;
pub(crate) mod conversation;
pub(crate) mod creation;
pub(crate) mod dependencies;
pub(crate) mod duplicates;
pub(crate) mod edit_history;
pub(crate) mod lifecycle;
pub(crate) mod links;
pub(crate) mod locks;
pub(crate) mod mention_settings;
pub(crate) mod mentions;
pub(crate) mod milestones;
pub(crate) mod minimization;
pub(crate) mod reactions;
pub(crate) mod state;
pub(crate) mod submissions;
mod target;
pub(crate) mod watches;
pub(crate) use target::Target;

pub(in crate::cells::repository) fn body_written(
    context: &Transaction<'_>,
    source: &activity::OwnedEvent,
    previous: Option<&str>,
    body: &str,
) -> crate::cells::Result<()> {
    if previous == Some(body) {
        return Ok(());
    }
    // Inline threads record body and suggestion together in their writer.
    if let Some(previous) = previous
        && !matches!(source.event.target, Target::PullThread { .. })
    {
        edit_history::record(context, source, previous, None)?;
    }
    // Body side effects commit with the same native write and its receipt.
    attachments::claim(
        context,
        source.event.target,
        &super::RepositoryActor {
            authority: source.authority,
            attribution: source.event.actor.clone(),
        },
        body,
    )?;
    mentions::record(context, source, previous, body)
}

const PREFIX: &str = "collaboration/v1";

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SubjectKind {
    Issue,
    Pull,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Subject {
    pub kind: SubjectKind,
    pub number: u64,
}

impl Subject {
    pub(crate) fn key(self) -> String {
        let kind = match self.kind {
            SubjectKind::Issue => "issue",
            SubjectKind::Pull => "pull",
        };
        format!("{kind}/{:016x}", self.number)
    }

    pub(crate) fn closed(self, context: &Transaction<'_>) -> crate::cells::Result<Option<bool>> {
        validate_number(self.number)?;
        let query = match self.kind {
            SubjectKind::Issue => "SELECT state FROM repository_issues WHERE number = ?",
            SubjectKind::Pull => "SELECT state FROM repository_pulls WHERE number = ?",
        };
        let rows = context.sql(&SqlBatch {
            statements: vec![statement(query, vec![integer(self.number)?])],
        })?;
        match rows[0].rows.first().map(Vec::as_slice) {
            None => Ok(None),
            Some([SqlValue::Integer(state)])
                if (0..=1).contains(state) || self.kind == SubjectKind::Pull && *state == 2 =>
            {
                Ok(Some(*state != 0))
            }
            _ => Err(crate::cells::Error::Invalid(
                "collaboration subject state is invalid",
            )),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct SubjectSummary {
    pub subject: Subject,
    pub title: String,
    pub state: SubjectState,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct DevelopmentEndpoint {
    pub work: SubjectSummary,
    pub issue_origin: Option<super::issues::transfer::publication::Destination>,
}

pub(crate) struct GetDevelopmentEndpoint;
impl crate::cells::application::Read for GetDevelopmentEndpoint {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 467;
    type Input = Subject;
    type Output = Option<DevelopmentEndpoint>;

    fn execute(
        context: &mut Transaction<'_>,
        subject: Subject,
    ) -> crate::cells::Result<Self::Output> {
        let Some(work) = subject.summary(context)? else {
            return Ok(None);
        };
        let issue_origin = if subject.kind == SubjectKind::Issue {
            super::issues::transfer::publication::origin(context, subject.number)?
        } else {
            None
        };
        Ok(Some(DevelopmentEndpoint { work, issue_origin }))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SubjectState {
    Open,
    Closed,
    Merged,
}

impl Subject {
    pub(crate) fn summary(
        self,
        context: &Transaction<'_>,
    ) -> crate::cells::Result<Option<SubjectSummary>> {
        validate_number(self.number)?;
        let query = match self.kind {
            SubjectKind::Issue => "SELECT title, state FROM repository_issues WHERE number = ?",
            SubjectKind::Pull => "SELECT title, state FROM repository_pulls WHERE number = ?",
        };
        let rows = context.sql(&SqlBatch {
            statements: vec![statement(query, vec![integer(self.number)?])],
        })?;
        let Some(row) = rows[0].rows.first() else {
            return Ok(None);
        };
        Ok(Some(self.summary_from_row(row)?))
    }

    pub(in crate::cells::repository) fn summary_from_row(
        self,
        row: &[SqlValue],
    ) -> crate::cells::Result<SubjectSummary> {
        let [SqlValue::Text(title), SqlValue::Integer(code)] = row else {
            return Err(crate::cells::Error::Invalid(
                "collaboration subject summary is invalid",
            ));
        };
        let state = match (self.kind, code) {
            (_, 0) => SubjectState::Open,
            (_, 1) => SubjectState::Closed,
            (SubjectKind::Pull, 2) => SubjectState::Merged,
            _ => {
                return Err(crate::cells::Error::Invalid(
                    "collaboration subject state is invalid",
                ));
            }
        };
        Ok(SubjectSummary {
            subject: self,
            title: title.clone(),
            state,
        })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Page<T> {
    pub items: Vec<T>,
    pub next: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) enum Decision<T> {
    Applied(T),
    Archived,
    NotFound,
    Conflict,
    Forbidden,
    NameConflict,
    LimitReached,
}

pub(in crate::cells::repository) fn next_version(value: u64) -> crate::cells::Result<u64> {
    value
        .checked_add(1)
        .filter(|next| *next <= super::MAX_NUMBER)
        .ok_or(crate::cells::Error::Invalid(
            "collaboration version is exhausted",
        ))
}
