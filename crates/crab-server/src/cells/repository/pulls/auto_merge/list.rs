use super::*;
use crate::cells::{Error, Result};

const LIMIT: usize = 16;

#[derive(Deserialize, Serialize)]
pub(crate) struct Query {
    pub branch: String,
    pub before: Option<String>,
    pub actor: RepositoryAuthor,
    pub can_write: bool,
    pub can_admin: bool,
}

#[derive(Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "MergeQueueState"))]
#[serde(rename_all = "snake_case")]
pub(crate) enum EntryState {
    Waiting,
    Preparing,
    CandidateScheduled,
    Publishing,
}

#[derive(Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "MergeQueueItem"))]
pub(crate) struct Entry {
    pull: u64,
    title: String,
    request_id: Uuid,
    head_oid: String,
    state: EntryState,
    can_remove: bool,
    can_prioritize: bool,
}

#[derive(Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "MergeQueuePage"))]
pub(crate) struct Page {
    items: Vec<Entry>,
    next: Option<String>,
}

pub(crate) struct List;

impl Read for List {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 440;
    type Input = Query;
    type Output = Page;

    fn execute(context: &mut Transaction<'_>, input: Query) -> Result<Page> {
        super::super::operations::validate_ref(&input.branch)?;
        validate_author(&input.actor)?;
        let prefix = queue_prefix(&input.branch);
        if let Some(before) = &input.before
            && !before.strip_prefix(&prefix).is_some_and(|key| {
                let key = key.strip_prefix("priority/").unwrap_or(key);
                key.len() == 16
                    && key
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
        {
            return Err(Error::Invalid(
                "Merge queue cursor is invalid for this branch",
            ));
        }

        let rows = context.documents::<u64>(&prefix, input.before.as_deref(), LIMIT + 1)?;
        let settings = settings::merge_methods::load_for_ref(context, &input.branch)?;
        let width = usize::from(settings.merge_queue_builds);
        let window = if input.before.is_none() {
            rows.iter()
                .take(width)
                .map(|(_, pull)| *pull)
                .collect::<Vec<_>>()
        } else {
            window::pulls(context, &input.branch, width)?
        };
        let order_revision = priority::revision(context, &input.branch)?;
        let first = window.first().copied();
        let can_reorder = if let Some(first) = first.filter(|_| input.can_admin) {
            let publishing = context.query(
                "SELECT pending_merge IS NOT NULL FROM repository_pulls WHERE number=?",
                &[integer(first)?],
            )?;
            publishing
                .rows
                .first()
                .map(|row| result_u64_from_row(row, 0))
                .transpose()?
                .is_some_and(|publishing| publishing == 0)
        } else {
            false
        };
        let next = (rows.len() > LIMIT).then(|| rows[LIMIT - 1].0.clone());
        let mut items = Vec::with_capacity(rows.len().min(LIMIT));
        for (position, number) in rows.into_iter().take(LIMIT) {
            let Some(job) = context.document::<Job>(&key(ACTIVE, number))? else {
                return Err(Error::Invalid("Merge queue entry has no active job"));
            };
            let Some(queue) = job.queue.filter(|queue| {
                job.base_ref == input.branch && queue_key(&job.base_ref, queue) == position
            }) else {
                return Err(Error::Invalid("Merge queue entry does not match its key"));
            };
            // A queue row only needs the current PR summary and authority.
            // Avoid loading descriptions, review decisions, and merge receipts.
            let pull = context.query(
                "SELECT title, version, author_issuer, author_subject, pending_merge IS NOT NULL
                 FROM repository_pulls WHERE number=?",
                &[integer(number)?],
            )?;
            let [row] = pull.rows.as_slice() else {
                return Err(Error::Invalid("Merge queue entry has no pull request"));
            };
            let version = result_u64_from_row(row, 1)?;
            let publishing = result_u64_from_row(row, 4)? != 0;
            let owns_pull = input.actor.issuer == result_text(row, 2)?
                && input.actor.subject == result_text(row, 3)?;
            let state = if publishing {
                EntryState::Publishing
            } else if !window.contains(&number) {
                EntryState::Waiting
            } else if queue.testing.is_some_and(|test| {
                test.version == version && test.order_revision == order_revision
            }) {
                EntryState::CandidateScheduled
            } else {
                EntryState::Preparing
            };
            items.push(Entry {
                pull: number,
                title: result_text(row, 0)?,
                request_id: job.id,
                head_oid: job.head_oid,
                state,
                can_remove: !publishing && (input.can_write || owns_pull),
                can_prioritize: can_reorder && !publishing && first != Some(number),
            });
        }
        Ok(Page { items, next })
    }
}

#[cfg(test)]
#[path = "list_tests.rs"]
mod tests;
