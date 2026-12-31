//! A private SQL object belongs to one attempt. Charge pending uploads and
//! failed deletes until the provider confirms removal.
use super::{Transaction, iceberg_results::Stream, schedule};
use crate::cells::{Error, Result};
use crate::iceberg::scan_plan::{FRAME_BYTES, MAX_PAGES, PAGE_ROWS};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const USAGE: &str = "iceberg-output/usage";
const DUE: &str = "iceberg-output/due/";
const LIMIT: usize = 1 << 30;
// Bound object count and index overhead even for single-row results.
const MIN_CHARGE: usize = 1 << 20;
pub(crate) const PART_BYTES: usize = 16 << 20;
pub(crate) const OVERHEAD: usize = 24 + 16;

#[derive(Serialize, Deserialize)]
pub(crate) struct Manifest {
    pub run: Uuid,
    pub lease: Uuid,
    // Export first, followed by independently authenticated Arrow pages.
    pub streams: Vec<Stream>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<Index>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Index {
    pub rows: usize,
    pub schema: usize,
    pub chunks: Vec<Chunk>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Chunk {
    pub pages: Vec<u32>,
    pub digest: String,
}

impl Index {
    pub(crate) fn pages(&self) -> usize {
        self.chunks.iter().map(|c| c.pages.len()).sum()
    }

    pub(crate) fn export_bytes(&self) -> Option<usize> {
        let pages = self.pages();
        if !(1..=MAX_PAGES).contains(&pages)
            || self.rows > pages * PAGE_ROWS
            || self.schema < 8
            || self.schema > FRAME_BYTES
        {
            return None;
        }
        let mut bytes = self.schema + 8;
        for chunk in &self.chunks {
            if chunk.pages.is_empty() || chunk.digest.len() != 64 {
                return None;
            }
            let mut size = 0;
            for &page in &chunk.pages {
                let len = page as usize;
                if len > FRAME_BYTES {
                    return None;
                }
                bytes += len.checked_sub(self.schema + 8)?;
                size += len + OVERHEAD;
            }
            if size > PART_BYTES {
                return None;
            }
        }
        Some(bytes)
    }
}

impl Manifest {
    pub(crate) fn size(&self) -> usize {
        if let Some(index) = &self.index {
            return index
                .chunks
                .iter()
                .flat_map(|c| &c.pages)
                .map(|&p| p as usize + OVERHEAD)
                .sum();
        }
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
    // Inclusive last part keeps the original one-object charge at zero.
    #[serde(default)]
    last: usize,
    #[serde(default)]
    removed: usize,
}

#[derive(Serialize, Deserialize)]
struct Due {
    at: i64,
    lease: Uuid,
}

pub(super) fn usage(cx: &Transaction<'_>) -> Result<(usize, usize)> {
    Ok((cx.document(USAGE)?.unwrap_or_default(), LIMIT))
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
    write_charge(cx, lease, charge)?;
    schedule(cx)
}

fn write_charge(cx: &Transaction<'_>, lease: Uuid, charge: &Charge) -> Result<()> {
    let at = charge.at;
    cx.put_document(&key(lease), charge)?;
    cx.put_document(&index(at, lease), &Due { at, lease })
}

pub(super) fn reserve(
    cx: &Transaction<'_>,
    run: Uuid,
    lease: Uuid,
    part: usize,
    bytes: usize,
) -> Result<bool> {
    let used = cx.document::<usize>(USAGE)?.unwrap_or_default();
    if bytes == 0 || bytes > PART_BYTES || part >= MAX_PAGES {
        return Ok(false);
    }
    let old = cx.document::<Charge>(&key(lease))?;
    let prior = match &old {
        None if part == 0 => 0,
        Some(c) if c.run == run && !c.deleting && c.at > cx.now_ms() && c.last + 1 == part => {
            c.bytes
        }
        _ => return Ok(false),
    };
    let total = prior + bytes;
    let extra = total.max(MIN_CHARGE) - if prior == 0 { 0 } else { prior.max(MIN_CHARGE) };
    if used.saturating_add(extra) > LIMIT {
        return Ok(false);
    }
    if let Some(c) = old {
        cx.delete_document(&index(c.at, lease))?;
    }
    cx.put_document(USAGE, &(used + extra))?;
    // The upload has a 30s timeout. Even a lost PUT reply or a dead writer
    // leaves a durable intent, well beyond the executing lease.
    arm(
        cx,
        lease,
        &Charge {
            run,
            bytes: total,
            last: part,
            removed: 0,
            at: cx.now_ms() + 15 * 60_000,
            deleting: false,
        },
    )?;
    Ok(true)
}

pub(super) fn seal(cx: &Transaction<'_>, manifest: &Manifest) -> Result<()> {
    let parts = manifest.index.as_ref().map_or(1, |i| i.chunks.len());
    seal_parts(
        cx,
        manifest.run,
        manifest.lease,
        manifest.size(),
        parts,
        None,
    )
}

// Dataset objects have a bounded lifetime independent of job history.
// Register expiry atomically with publication so abandoned repositories and
// ownership changes cannot strand a charge.
pub(super) fn seal_parts(
    cx: &Transaction<'_>,
    run: Uuid,
    lease: Uuid,
    bytes: usize,
    parts: usize,
    expires: Option<i64>,
) -> Result<()> {
    let mut charge = cx
        .document::<Charge>(&key(lease))?
        .ok_or(Error::Unavailable)?;
    if charge.run != run
        || charge.deleting
        || charge.at <= cx.now_ms()
        || charge.bytes != bytes
        || charge.last + 1 != parts
    {
        return Err(Error::Unavailable);
    }
    cx.delete_document(&index(charge.at, lease))?;
    if let Some(at) = expires {
        charge.at = at;
        return arm(cx, lease, &charge);
    }
    // Only the receipt's expiry or explicit deletion can now arm cleanup.
    charge.at = 0;
    cx.put_document(&key(lease), &charge)?;
    schedule(cx)
}

pub(super) fn retire(
    cx: &Transaction<'_>,
    run: Uuid,
    leases: impl IntoIterator<Item = Uuid>,
) -> Result<()> {
    for lease in leases {
        let Some(mut charge) = cx.document::<Charge>(&key(lease))? else {
            continue;
        };
        if charge.run != run || charge.at == 0 {
            return Err(Error::Unavailable);
        }
        if charge.deleting {
            continue;
        }
        cx.delete_document(&index(charge.at, lease))?;
        charge.at = cx.now_ms();
        charge.deleting = true;
        write_charge(cx, lease, &charge)?;
    }
    // Recompute the repository alarm once for the whole spill set.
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

pub(super) fn take_due(cx: &Transaction<'_>) -> Result<Vec<(Uuid, Uuid, usize)>> {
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
        pending.push((charge.run, due.lease, charge.removed));
    }
    Ok(pending)
}

pub(super) fn acknowledge(cx: &Transaction<'_>, run: Uuid, lease: Uuid, part: usize) -> Result<()> {
    let Some(mut charge) = cx.document::<Charge>(&key(lease))? else {
        return Ok(());
    };
    if !charge.deleting || charge.run != run {
        return Err(Error::Unavailable);
    }
    if part != charge.removed {
        return Ok(());
    }
    if part < charge.last {
        cx.delete_document(&index(charge.at, lease))?;
        charge.removed += 1;
        charge.at = cx.now_ms();
        return arm(cx, lease, &charge);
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
