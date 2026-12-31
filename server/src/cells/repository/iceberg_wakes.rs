//! The SQL share of the Repository alarm. At most one deadline per live ledger.
use std::collections::BTreeMap;
use uuid::Uuid;

use super::{Transaction, iceberg_query::MAX_ACTIVE, schedule};
use crate::cells::{Error, Result};

const KEY: &str = "iceberg-query/wakes";
const RETRY_MS: i64 = 10_000;

type Deadlines = BTreeMap<Uuid, i64>;

pub(super) fn deadline(cx: &Transaction<'_>) -> Result<Option<i64>> {
    let jobs = cx
        .document::<Deadlines>(KEY)?
        .and_then(|d| d.into_values().min());
    Ok(jobs
        .into_iter()
        .chain(super::iceberg_history::deadline(cx)?)
        .chain(super::iceberg_outputs::deadline(cx)?)
        .chain(super::iceberg_queue::deadline(cx)?)
        .min())
}

pub(super) fn update(cx: &Transaction<'_>, request: Uuid, at: Option<i64>) -> Result<()> {
    let mut deadlines = cx.document::<Deadlines>(KEY)?.unwrap_or_default();
    if let Some(at) = at {
        // A transient failure can yield a lease immediately. Delay its retry
        // so an unavailable provider cannot turn the alarm into a busy loop.
        deadlines.insert(request, at.max(cx.now_ms().saturating_add(RETRY_MS)));
    } else if deadlines.remove(&request).is_none() {
        return Ok(());
    }
    if deadlines.len() > MAX_ACTIVE {
        return Err(Error::Unavailable);
    }
    if deadlines.is_empty() {
        cx.delete_document(KEY)?;
    } else {
        cx.put_document(KEY, &deadlines)?;
    }
    schedule(cx)
}

#[derive(Default)]
pub(crate) struct Work {
    pub requests: Vec<Uuid>,
    pub cleanup: Vec<(Uuid, Uuid, usize)>,
    pub queued: Vec<super::iceberg_queue::Entry>,
}

impl Work {
    pub(in crate::cells) fn empty(&self) -> bool {
        self.requests.is_empty() && self.cleanup.is_empty() && self.queued.is_empty()
    }
}

pub(in crate::cells) fn take_due(cx: &Transaction<'_>) -> Result<Work> {
    super::iceberg_history::expire(cx)?;
    let mut work = Work {
        cleanup: super::iceberg_outputs::take_due(cx)?,
        queued: super::iceberg_queue::take_due(cx)?,
        ..Work::default()
    };
    let Some(mut deadlines) = cx.document::<Deadlines>(KEY)? else {
        return Ok(work);
    };

    for (&request, at) in &mut deadlines {
        if *at <= cx.now_ms() {
            work.requests.push(request);
            *at = cx.now_ms().saturating_add(RETRY_MS);
        }
    }
    if !work.requests.is_empty() {
        // The host can disappear between the alarm and the lease claim.
        // Persist the retry before handing off any work.
        cx.put_document(KEY, &deadlines)?;
        schedule(cx)?;
    }
    Ok(work)
}

pub(crate) struct Wake {
    pub repository: Uuid,
    pub work: Work,
}
