//! Documents of the push log as v2.0.0-alpha.3 and v2.0.0-alpha.4 wrote them.
//!
//! A server that starts after one of them reads, installs and deletes what it left, and
//! writes none of them. An owner that did not stop cleanly leaves entries, and each one
//! leaves the receipts of its last hour. Remove this once no supported upgrade starts
//! from those versions.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use crab_metadata::capsule_protocol::{AcceptedPublication, CapsuleTransaction};
use serde::Deserialize;

use super::{Entry, Leaf, Logged, record::position};
use crate::cells::{Error, Result, application::Transaction};

const ENTRIES: &str = "git/log/entry/";
const LEAVES: &str = "git/log/leaf/";
const REQUESTS: &str = "git/log/request/";
const EXPIRIES: &str = "git/log/expiry/";
/// A result has to hold this many entries of any size.
const PAGE: usize = 15;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Shipped {
    placement: u64,
    accepted: AcceptedPublication,
    /// Leaf documents beside this entry. Zero means that the origin has the leaf.
    chunks: usize,
}

/// Latest publication of one client request.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    sequence: u64,
    transaction: CapsuleTransaction,
}

/// Position of one receipt in its removal order.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Expiry {
    at_ms: i64,
    request: String,
}

fn leaf_key(sequence: u64, chunk: usize) -> String {
    format!("{LEAVES}{sequence:020}/{chunk:04}")
}

/// Entries after a position, in order. Without any, the log has only newer records.
pub(super) fn after(
    context: &Transaction<'_>,
    sequence: u64,
) -> Result<impl Iterator<Item = Result<Logged>>> {
    let start = format!("{ENTRIES}{sequence:020}");
    let entries = context.documents_after::<Shipped>(ENTRIES, Some(&start), PAGE)?;
    Ok(entries.into_iter().map(|(key, entry)| {
        let sequence = position(ENTRIES, &key)?;
        let mut leaf = Vec::new();
        for chunk in 0..entry.chunks {
            let part = context.document::<String>(&leaf_key(sequence, chunk))?;
            let decoded = part.map(|part| STANDARD.decode_vec(part, &mut leaf));
            if !matches!(decoded, Some(Ok(()))) {
                return Err(Error::Invalid("Git log entry lacks its leaf"));
            }
        }
        let leaf = (entry.chunks > 0).then(|| Leaf::pack(&leaf));
        let entry = Entry {
            placement: entry.placement,
            accepted: entry.accepted,
        };
        Ok((sequence, entry, leaf.transpose()?))
    }))
}

/// Delete the oldest entries up to position `last`, and return the latest deleted one.
pub(super) fn delete(context: &Transaction<'_>, last: u64) -> Result<Option<u64>> {
    let mut deleted = None;
    for (key, entry) in context.documents_after::<Shipped>(ENTRIES, None, PAGE)? {
        let sequence = position(ENTRIES, &key)?;
        if sequence > last {
            break;
        }
        for chunk in 0..entry.chunks {
            context.delete_document(&leaf_key(sequence, chunk))?;
        }
        context.delete_document(&key)?;
        deleted = Some(sequence);
    }
    Ok(deleted)
}

/// Find the transaction that committed a client request.
pub(super) fn find(context: &Transaction<'_>, request: &str) -> Result<Option<String>> {
    let receipt = context.document::<Receipt>(&format!("{REQUESTS}{request}"))?;
    let id = |receipt: Receipt| receipt.transaction.id().map_err(Error::sdk);
    receipt.map(id).transpose()
}

/// Delete the oldest receipts that expired.
pub(super) fn expire(context: &Transaction<'_>) -> Result<()> {
    for (key, expiry) in context.documents_after::<Expiry>(EXPIRIES, None, PAGE)? {
        if expiry.at_ms > context.now_ms() {
            break;
        }
        let sequence = position(EXPIRIES, &key)?;
        let receipt = format!("{REQUESTS}{}", expiry.request);
        // A later publication of this request has its own expiry.
        let latest = context.document::<Receipt>(&receipt)?;
        if latest.is_some_and(|latest| latest.sequence == sequence) {
            context.delete_document(&receipt)?;
        }
        context.delete_document(&key)?;
    }
    Ok(())
}
