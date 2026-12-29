//! What the log stores of a push, and what stays of it once the push is filed.
//!
//! Each push is one row. Every page that a push changes is written several times on each
//! node that follows the log, so its other records wait until many pushes are filed at
//! once.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use bytes::Bytes;
use crab_metadata::capsule_protocol::CapsulePointer;
use serde::{Deserialize, Serialize};

use super::{Entry, Hints, MAX_LEAF};
use crate::cells::{Error, Result, application::Transaction};

/// Accepted pushes by position. Another format needs another prefix.
const RECORDS: &str = "git/log/record/";
/// Receipts of filed pushes, by the last position of each batch.
const RECEIPTS: &str = "git/log/receipts/";
/// A higher level takes much longer and saves little on hashes and Git packs.
const LEVEL: i32 = 1;
/// Leaf bytes that take about as long to file as one ref does.
const LEAF_WORK: usize = 128 * 1024;
/// How long a client can repeat a push and learn that it already committed.
pub(super) const RECEIPT_TTL_MS: i64 = 60 * 60 * 1000;
/// Later pushes after which a receipt may go earlier. A search reads all receipts.
pub(super) const RECEIPTS_KEPT: u64 = 128 * 1024;
/// No receipt goes before this, because a push can take a while to learn its outcome.
pub(super) const RECEIPT_LEAST_MS: i64 = 10 * 60 * 1000;

const DAMAGED: Error = Error::Invalid("Git log row is damaged");

/// Compressed bytes of a leaf. They travel as base64 text.
#[derive(Clone, Deserialize, Serialize)]
#[serde(try_from = "String", into = "String")]
pub(crate) struct Leaf(Bytes);

impl Leaf {
    pub(crate) fn pack(leaf: &[u8]) -> Result<Self> {
        let packed = zstd::bulk::compress(leaf, LEVEL).map_err(Error::sdk)?;
        Ok(Self(packed.into()))
    }

    /// Length of the text that carries this leaf in a request.
    pub(crate) fn text_len(&self) -> usize {
        self.0.len().div_ceil(3) * 4
    }

    /// Restore the leaf and prove that it is the one that `pointer` names.
    pub(crate) fn unpack(&self, pointer: &CapsulePointer) -> Result<Bytes> {
        let differs = Error::Invalid("Git log leaf differs from its publication");
        let size = pointer.size() as usize;
        if size > MAX_LEAF {
            return Err(differs);
        }
        match zstd::bulk::decompress(&self.0, size) {
            Ok(leaf)
                if leaf.len() == size
                    && blake3::hash(&leaf).to_hex().as_str() == pointer.hash() =>
            {
                Ok(leaf.into())
            }
            _ => Err(differs),
        }
    }
}

impl From<Leaf> for String {
    fn from(leaf: Leaf) -> Self {
        STANDARD.encode(leaf.0)
    }
}

impl TryFrom<String> for Leaf {
    type Error = base64::DecodeError;

    fn try_from(text: String) -> std::result::Result<Self, Self::Error> {
        Ok(Self(STANDARD.decode(text)?.into()))
    }
}

/// How others find an accepted push.
#[derive(Clone, Copy)]
pub(super) struct Names {
    /// Digest of the client's request, which a client can repeat.
    pub(super) request: blake3::Hash,
    /// Transaction of the push, which no other attempt shares.
    pub(super) transaction: blake3::Hash,
}

impl Names {
    const SIZE: usize = 2 * blake3::OUT_LEN;

    fn write(&self, row: &mut Vec<u8>) {
        row.extend_from_slice(self.request.as_bytes());
        row.extend_from_slice(self.transaction.as_bytes());
    }

    /// Read the names that a row starts with, and return them with its rest.
    fn read(row: &[u8]) -> Option<(Self, &[u8])> {
        let (request, rest) = row.split_first_chunk()?;
        let (transaction, rest) = rest.split_first_chunk()?;
        let names = Self {
            request: blake3::Hash::from_bytes(*request),
            transaction: blake3::Hash::from_bytes(*transaction),
        };
        Some((names, rest))
    }
}

/// One accepted push that is not filed yet.
///
/// Its row holds the names, the length of the header, the header as JSON and the leaf.
pub(super) struct Record {
    pub(super) names: Names,
    pub(super) header: Header,
    /// Nothing if the origin has the leaf.
    pub(super) leaf: Option<Leaf>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Header {
    /// Time of the commit.
    pub(super) at_ms: i64,
    pub(super) entry: Entry,
    pub(super) hints: Hints,
}

impl Record {
    /// What filing this push takes, compared to one of a single ref.
    pub(super) fn work(&self) -> u64 {
        let leaf = self.leaf.as_ref().map_or(0, |leaf| leaf.0.len());
        (self.header.entry.accepted.refs.len() + leaf / LEAF_WORK) as u64
    }

    pub(super) fn put(&self, context: &Transaction<'_>, sequence: u64) -> Result<()> {
        let header = serde_json::to_vec(&self.header)?;
        let leaf = self.leaf.as_ref().map_or(&[][..], |leaf| &leaf.0);
        let mut row = Vec::with_capacity(Names::SIZE + 4 + header.len() + leaf.len());
        self.names.write(&mut row);
        row.extend_from_slice(&(header.len() as u32).to_le_bytes());
        row.extend_from_slice(&header);
        row.extend_from_slice(leaf);
        context.put_bytes(&key(RECORDS, sequence), row)
    }

    fn decode(row: Vec<u8>) -> Result<Self> {
        let row = Bytes::from(row);
        let (names, rest) = Names::read(&row).ok_or(DAMAGED)?;
        let (length, rest) = rest.split_first_chunk().ok_or(DAMAGED)?;
        let length = u32::from_le_bytes(*length) as usize;
        let (header, leaf) = rest.split_at_checked(length).ok_or(DAMAGED)?;
        Ok(Self {
            names,
            header: serde_json::from_slice(header)?,
            leaf: (!leaf.is_empty()).then(|| Leaf(row.slice_ref(leaf))),
        })
    }
}

fn key(prefix: &str, sequence: u64) -> String {
    format!("{prefix}{sequence:020}")
}

pub(super) fn position(prefix: &str, key: &str) -> Result<u64> {
    let sequence = key.strip_prefix(prefix).and_then(|key| key.parse().ok());
    sequence.ok_or(Error::Invalid("invalid Git log key"))
}

/// Records after a position, in order.
pub(super) fn after(
    context: &Transaction<'_>,
    sequence: u64,
) -> Result<impl Iterator<Item = Result<(u64, Record)>> + use<>> {
    let rows = context.bytes_after(RECORDS, Some(key(RECORDS, sequence)))?;
    Ok(rows.map(|row| {
        let (key, row) = row?;
        Ok((position(RECORDS, &key)?, Record::decode(row)?))
    }))
}

/// Hints of the pushes that are not filed yet, the latest first, with their times.
pub(in crate::cells::repository) fn unfiled(
    context: &Transaction<'_>,
) -> Result<impl Iterator<Item = Result<(i64, Hints)>> + use<>> {
    Ok(context.bytes(RECORDS)?.map(|row| {
        let Header { at_ms, hints, .. } = Record::decode(row?.1)?.header;
        Ok((at_ms, hints))
    }))
}

/// Look at accepted pushes, the latest first, until one gives the answer.
///
/// This finds filed ones as long as their receipts are kept.
pub(super) fn find<T>(
    context: &Transaction<'_>,
    mut visit: impl FnMut(u64, Names) -> Option<T>,
) -> Result<Option<T>> {
    for row in context.bytes(RECORDS)? {
        let (key, row) = row?;
        let (names, _) = Names::read(&row).ok_or(DAMAGED)?;
        if let Some(found) = visit(position(RECORDS, &key)?, names) {
            return Ok(Some(found));
        }
    }
    for row in context.bytes(RECEIPTS)? {
        let (_, pushes) = read_receipts(&row?.1)?;
        let mut pushes = pushes.into_iter().rev();
        if let Some(found) = pushes.find_map(|(sequence, names)| visit(sequence, names)) {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// File pushes up to position `last`, the oldest first. They take at most `limit` work
/// together, unless the first one takes more.
///
/// This stores their hints where readers look for them and turns the rows into
/// receipts. Returns the last position that needs no more filing.
pub(super) fn file(context: &mut Transaction<'_>, last: u64, limit: u64) -> Result<u64> {
    let mut pushes = Vec::<(u64, _, _)>::new();
    let mut done = 0;
    let mut filed = last;
    for record in after(context, 0)? {
        let (sequence, record) = record?;
        if sequence > last {
            break;
        }
        done += record.work();
        if done > limit
            && let Some((latest, ..)) = pushes.last()
        {
            filed = *latest;
            break;
        }
        pushes.push((sequence, record.names, record.header));
    }
    let mut receipts = Vec::with_capacity(8 + pushes.len() * (8 + Names::SIZE));
    receipts.extend_from_slice(&context.now_ms().to_le_bytes());
    let latest = pushes.last().map(|(sequence, ..)| *sequence);
    for (sequence, names, header) in pushes {
        header.hints.record(context, header.at_ms);
        receipts.extend_from_slice(&sequence.to_le_bytes());
        names.write(&mut receipts);
        context.delete_document(&key(RECORDS, sequence))?;
    }
    if let Some(latest) = latest {
        context.put_bytes(&key(RECEIPTS, latest), receipts)?;
        expire(context, latest)?;
    }
    Ok(filed)
}

/// Delete the oldest receipts that no client needs anymore.
///
/// Two of them for each new one catch up with a busier past.
fn expire(context: &Transaction<'_>, latest: u64) -> Result<()> {
    let mut expired = Vec::new();
    for row in context.bytes_after(RECEIPTS, None)?.take(2) {
        let (key, row) = row?;
        let later = latest.saturating_sub(position(RECEIPTS, &key)?);
        let limit = if later > RECEIPTS_KEPT {
            RECEIPT_LEAST_MS
        } else {
            RECEIPT_TTL_MS
        };
        if context.now_ms().saturating_sub(read_receipts(&row)?.0) < limit {
            break;
        }
        expired.push(key);
    }
    for key in expired {
        context.delete_document(&key)?;
    }
    Ok(())
}

/// When a batch was filed, and the position and names of each push in it.
fn read_receipts(row: &[u8]) -> Result<(i64, Vec<(u64, Names)>)> {
    let (at_ms, mut rest) = row.split_first_chunk().ok_or(DAMAGED)?;
    let mut pushes = Vec::with_capacity(rest.len() / (8 + Names::SIZE));
    while let Some((sequence, names)) = rest.split_first_chunk() {
        let (names, next) = Names::read(names).ok_or(DAMAGED)?;
        pushes.push((u64::from_le_bytes(*sequence), names));
        rest = next;
    }
    if !rest.is_empty() {
        return Err(DAMAGED);
    }
    Ok((i64::from_le_bytes(*at_ms), pushes))
}
