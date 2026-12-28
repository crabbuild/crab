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

pub(in crate::cells) fn take_due(cx: &Transaction<'_>) -> Result<Vec<Uuid>> {
    super::iceberg_history::expire(cx)?;
    let Some(mut deadlines) = cx.document::<Deadlines>(KEY)? else {
        return Ok(Vec::new());
    };
    let mut ready = Vec::new();
    for (&request, at) in &mut deadlines {
        if *at <= cx.now_ms() {
            ready.push(request);
            *at = cx.now_ms().saturating_add(RETRY_MS);
        }
    }
    if !ready.is_empty() {
        // The host can disappear between the alarm and the lease claim.
        // Persist the retry before handing off any work.
        cx.put_document(KEY, &deadlines)?;
        schedule(cx)?;
    }
    Ok(ready)
}

pub(crate) struct Wake {
    pub repository: Uuid,
    pub requests: Vec<Uuid>,
}
