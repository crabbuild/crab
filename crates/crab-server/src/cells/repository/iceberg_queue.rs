//! Repository-local admission order. No worker, execution quota or bulk read
//! permit is held while a recoverable statement waits for dispatch.
use super::{Transaction, iceberg_history as history, iceberg_query::Attempt, schedule};
use crate::cells::{Result, directory::sql_quota::ACCOUNT_LIMIT};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const KEY: &str = "iceberg-query/waiting";
const LIMIT: usize = 8;
// Leave time to renew the five-minute retained capture after handoff.
pub(super) const WAIT_MS: i64 = 120_000;

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) struct Share {
    pub weight: u8,
    pub inputs: u8,
    pub submitted: i64,
}

impl Default for Share {
    fn default() -> Self {
        Self {
            weight: 1,
            inputs: 1,
            submitted: 0,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Entry {
    pub attempt: Attempt,
    pub account: [u8; 32],
    #[serde(default)]
    pub share: Share,
    until: i64,
    next: i64,
}

pub(super) fn key(request: Uuid) -> String {
    format!("iceberg-query/queued/{request}")
}

fn entries(cx: &Transaction<'_>) -> Result<Vec<Entry>> {
    Ok(cx.document(KEY)?.unwrap_or_default())
}

fn save(cx: &Transaction<'_>, queue: &[Entry]) -> Result<()> {
    if queue.is_empty() {
        cx.delete_document(KEY)?;
    } else {
        cx.put_document(KEY, &queue)?;
    }
    schedule(cx)
}

pub(super) fn deadline(cx: &Transaction<'_>) -> Result<Option<i64>> {
    Ok(entries(cx)?.iter().map(|e| e.next.min(e.until)).min())
}

fn saturated(queue: &[Entry], account: [u8; 32]) -> bool {
    queue.len() >= LIMIT || queue.iter().filter(|e| e.account == account).count() >= ACCOUNT_LIMIT
}

pub(super) fn full(cx: &Transaction<'_>, account: [u8; 32]) -> Result<bool> {
    Ok(saturated(&entries(cx)?, account))
}

pub(super) fn enqueue(
    cx: &Transaction<'_>,
    attempt: Attempt,
    account: [u8; 32],
    until: i64,
    share: Share,
) -> Result<bool> {
    let mut queue = entries(cx)?;
    if saturated(&queue, account) {
        return Ok(false);
    }
    queue.push(Entry {
        attempt,
        account,
        share,
        until,
        next: cx.now_ms() + 10_000,
    });
    save(cx, &queue)?;
    Ok(true)
}

pub(super) fn remove(cx: &Transaction<'_>, attempt: Attempt, cancel: bool) -> Result<bool> {
    let mut queue = entries(cx)?;
    let Some(i) = queue.iter().position(|e| e.attempt == attempt) else {
        return Ok(false);
    };
    // Keep FIFO within an account without blocking another tenant on its quota.
    let entry = &queue[i];
    if !cancel
        && (entry.until <= cx.now_ms() || queue[..i].iter().any(|e| e.account == entry.account))
    {
        return Ok(false);
    }
    queue.remove(i);
    cx.delete_document(&key(attempt.request))?;
    save(cx, &queue)?;
    Ok(true)
}

pub(super) fn take_due(cx: &Transaction<'_>) -> Result<Vec<Entry>> {
    let mut queue = entries(cx)?;
    let now = cx.now_ms();
    let mut history = history::Page::default();
    let mut ready = Vec::new();
    let mut changed = false;
    // Rank every eligible account together. Otherwise the first timer
    // can occupy the only slot before later accounts enter arbitration.
    let dispatch = queue.iter().any(|e| e.next <= now);
    let mut i = 0;
    while i < queue.len() {
        if queue[i].until <= now {
            let item = queue.remove(i);
            history.leave_queue(cx, item.attempt.lease, None)?;
            // No worker can have adopted this capture. Its provider TTL
            // bounds retention even if no host is available to release it.
            cx.delete_document(&key(item.attempt.request))?;
            changed = true;
            continue;
        }
        if dispatch {
            queue[i].next = now + 10_000;
            if !queue[..i].iter().any(|e| e.account == queue[i].account) {
                ready.push(Entry { ..queue[i] });
            }
            changed = true;
        }
        i += 1;
    }
    if changed {
        history.flush(cx)?;
        save(cx, &queue)?;
    }
    Ok(ready)
}
