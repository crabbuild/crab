//! A private SQL object belongs to one attempt. Charge pending uploads and
//! failed deletes until the provider confirms removal.
use super::{Transaction, iceberg_results::Stream, schedule};
use crate::cells::{Error, Result};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const USAGE: &str = "iceberg-output/usage";
const DUE: &str = "iceberg-output/due/";
const LIMIT: usize = 1 << 30;
// Bound object count and index overhead even for single-row results.
const MIN_CHARGE: usize = 1 << 20;
pub(crate) const OVERHEAD: usize = 24 + 16;

#[derive(Serialize, Deserialize)]
pub(crate) struct Manifest {
    pub run: Uuid,
    pub lease: Uuid,
    // Export first, followed by independently authenticated Arrow pages.
    pub streams: Vec<Stream>,
}

impl Manifest {
    pub(crate) fn size(&self) -> usize {
        self.streams.iter().map(|s| s.bytes + OVERHEAD).sum()
    }
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum Stored {
    Inline(String),
    Object(Manifest),
}

#[derive(Serialize, Deserialize)]
struct Charge {
    run: Uuid,
    bytes: usize,
    at: i64,
    deleting: bool,
}

#[derive(Serialize, Deserialize)]
struct Due {
    at: i64,
    lease: Uuid,
}

fn key(lease: Uuid) -> String {
    format!("iceberg-output/charge/{lease}")
}

fn index(at: i64, lease: Uuid) -> String {
    format!("{DUE}{at:019}/{lease}")
}

pub(super) fn deadline(cx: &Transaction<'_>) -> Result<Option<i64>> {
    Ok(cx
        .documents_after::<Due>(DUE, None, 1)?
        .first()
        .map(|(_, d)| d.at))
}

fn arm(cx: &Transaction<'_>, lease: Uuid, charge: &Charge) -> Result<()> {
    let at = charge.at;
    cx.put_document(&key(lease), charge)?;
    cx.put_document(&index(at, lease), &Due { at, lease })?;
    schedule(cx)
}

pub(super) fn reserve(cx: &Transaction<'_>, run: Uuid, lease: Uuid, bytes: usize) -> Result<bool> {
    let used = cx.document::<usize>(USAGE)?.unwrap_or_default();
    if bytes == 0
        || bytes > 16 << 20
        || used.saturating_add(bytes.max(MIN_CHARGE)) > LIMIT
        || cx.document::<Charge>(&key(lease))?.is_some()
    {
        return Ok(false);
    }
    cx.put_document(USAGE, &(used + bytes.max(MIN_CHARGE)))?;
    // The upload has a 30s timeout. Even a lost PUT reply or a dead writer
    // leaves a durable intent, well beyond the executing lease.
    arm(
        cx,
        lease,
        &Charge {
            run,
            bytes,
            at: cx.now_ms() + 15 * 60_000,
            deleting: false,
        },
    )?;
    Ok(true)
}

pub(super) fn seal(cx: &Transaction<'_>, manifest: &Manifest) -> Result<()> {
    let lease = manifest.lease;
    let mut charge = cx
        .document::<Charge>(&key(lease))?
        .ok_or(Error::Unavailable)?;
    if charge.run != manifest.run
        || charge.deleting
        || charge.at <= cx.now_ms()
        || charge.bytes != manifest.size()
    {
        return Err(Error::Unavailable);
    }
    cx.delete_document(&index(charge.at, lease))?;
    // Only the receipt's expiry or explicit deletion can now arm cleanup.
    charge.at = 0;
    cx.put_document(&key(lease), &charge)?;
    schedule(cx)
}

pub(super) fn discard(cx: &Transaction<'_>, manifest: Manifest) -> Result<()> {
    let lease = manifest.lease;
    let mut charge = cx
        .document::<Charge>(&key(lease))?
        .ok_or(Error::Unavailable)?;
    if charge.run != manifest.run || charge.at != 0 {
        return Err(Error::Unavailable);
    }
    charge.deleting = true;
    charge.at = cx.now_ms();
    arm(cx, lease, &charge)
}

pub(super) fn take_due(cx: &Transaction<'_>) -> Result<Vec<(Uuid, Uuid)>> {
    let end = format!("{DUE}{:019}/", cx.now_ms() + 1);
    let mut pending = Vec::new();
    for (row, due) in cx.oldest_before::<Due>(DUE, end, 4)? {
        let mut charge = cx
            .document::<Charge>(&key(due.lease))?
            .ok_or(Error::Unavailable)?;
        if charge.at != due.at {
            return Err(Error::Unavailable);
        }
        cx.delete_document(&row)?;
        charge.deleting = true;
        charge.at = cx.now_ms() + 60_000;
        arm(cx, due.lease, &charge)?;
        pending.push((charge.run, due.lease));
    }
    Ok(pending)
}

pub(super) fn acknowledge(cx: &Transaction<'_>, run: Uuid, lease: Uuid) -> Result<()> {
    let Some(charge) = cx.document::<Charge>(&key(lease))? else {
        return Ok(());
    };
    if !charge.deleting || charge.run != run {
        return Err(Error::Unavailable);
    }
    let next = cx
        .document::<usize>(USAGE)?
        .and_then(|u| u.checked_sub(charge.bytes.max(MIN_CHARGE)))
        .ok_or(Error::Unavailable)?;
    cx.put_document(USAGE, &next)?;
    cx.delete_document(&index(charge.at, lease))?;
    cx.delete_document(&key(lease))?;
    schedule(cx)
}
