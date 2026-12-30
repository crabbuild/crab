//! Deltas between the versions of files and directories that one response holds.
//!
//! A client that gets a hundred objects or more indexes their pack. For each delta base
//! that the pack lacks, it then appends a compressed copy, which can take longer than the
//! rest of the fetch. A version that is stored whole takes its full size once more. So such
//! versions become deltas of a newer one that the client gets too. They build on newer
//! ones only, so clients at different distances get most of the same deltas.

use std::collections::{BTreeSet, HashMap};
use std::io;
use std::iter::successors;
use std::ops::RangeInclusive;
use std::sync::Arc;

use bytes::Bytes;
use crab_git::delta;
use gix_hash::ObjectId;
use gix_pack::data::entry::Header;
use tokio_util::sync::CancellationToken;

use crate::pack::{GENERATION_PART_OBJECTS, io_error, write_entry};
use crate::reader::{RemoteGitPackedEntry, materialized_bytes};
use crate::{Error, OperationContext, RemoteGitObject, Result};

/// Sizes of responses that can relate the versions they hold.
///
/// Git clients unpack fewer objects one by one, unless they set `fetch.unpackLimit`, and
/// that needs no copies of bases. More objects are not in memory at once.
pub const RELATED_OBJECTS: RangeInclusive<usize> = 100..=GENERATION_PART_OBJECTS;
/// Newer versions that are tried as the base of an older one.
const CANDIDATES: usize = 64;
/// Objects that a client may have to read for the base of a new delta.
const LONGEST_CHAIN: usize = 50;
/// Content that is expanded for one response. What exceeds it goes out as it is stored,
/// and the next such response finds the rest done.
const EXPANDED_BYTES: u64 = 64 * 1024 * 1024;

/// Two versions of the file or directory at one path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VersionPair {
    pub newer: ObjectId,
    pub older: ObjectId,
}

/// The new entry of a version, which names another base than the stored one.
pub(crate) struct RelatedEntry {
    pub(crate) base: ObjectId,
    pub(crate) entry: Bytes,
}

/// An object that becomes a delta of another one. Both are positions in the response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Link {
    entry: usize,
    base: usize,
}

/// Links whose objects are in memory together.
#[derive(Debug, Default, PartialEq, Eq)]
struct Batch {
    links: Vec<Link>,
    objects: BTreeSet<usize>,
    bytes: u64,
}

/// Find new entries for the versions in a response.
///
/// `entries` are all of its stored entries. `bases` has the base of each of them that can go
/// out as a delta. `versions` starts with the newest ones. Holds about `batch_bytes` of
/// expanded objects at once. An object without a new entry had better go out as it is
/// stored, because compressing it anew takes the server as long as a client needs for its
/// base.
pub(crate) async fn relate(
    operation: &OperationContext,
    entries: &Arc<Vec<RemoteGitPackedEntry>>,
    bases: &[Option<ObjectId>],
    versions: &[VersionPair],
    batch_bytes: u64,
    cancellation: &CancellationToken,
) -> Result<HashMap<ObjectId, RelatedEntry>> {
    if versions.is_empty() || !RELATED_OBJECTS.contains(&entries.len()) {
        return Ok(HashMap::new());
    }
    let runtime = operation.runtime();
    let identity = &operation.state().identity;
    let described = size_of_val(entries.as_slice()) as u64;
    let choose = {
        let (entries, bases, versions) = (Arc::clone(entries), bases.to_vec(), versions.to_vec());
        move || Ok(choose(&entries, &bases, &versions))
    };
    let links = runtime.run_sized(described, cancellation, choose).await?;
    let pair = |link: &Link| VersionPair {
        newer: entries[link.base].oid,
        older: entries[link.entry].oid,
    };
    let mut deltas = runtime.cached_deltas(identity, links.iter().map(pair));
    let open = links
        .iter()
        .filter(|link| !deltas.contains_key(&pair(link)));
    let open = open.copied().collect::<Vec<_>>();
    if !open.is_empty() {
        let split = {
            let entries = Arc::clone(entries);
            move || batches(&entries, open, batch_bytes)
        };
        for batch in runtime.run_sized(described, cancellation, split).await? {
            let room = &runtime.expanded_room;
            let _expanded_room = room.take(batch.bytes, cancellation).await?;
            let oids = batch.objects.iter().map(|at| entries[*at].oid);
            let oids = oids.collect::<Vec<_>>();
            let encoded = async {
                let objects = operation.materialize_packed_entries(entries.to_vec(), &oids);
                let objects = objects.await?;
                let pairs = batch.links.iter().map(pair).collect();
                let encode = move || encode(pairs, &objects);
                runtime.run_sized(batch.bytes, cancellation, encode).await
            };
            match encoded.await {
                Ok(encoded) => deltas.extend(runtime.cache_deltas(identity, &encoded)),
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                // No client needs these deltas. Other requests can leave too little memory
                // for them, and one of their stored bases can be unreadable.
                Err(error) => {
                    tracing::warn!(%error, "a response goes out without new deltas");
                    break;
                }
            }
        }
    }
    let related = links.iter().filter_map(|link| {
        let (stored, base) = (&entries[link.entry], entries[link.base].oid);
        let entry = deltas
            .remove(&pair(link))
            .filter(|entry| !entry.is_empty())?;
        let is_better = stored.base_oid.is_some() || entry.len() < stored.bytes.len();
        is_better.then_some((stored.oid, RelatedEntry { base, entry }))
    });
    Ok(related.collect())
}

/// Choose which versions become deltas of which others.
///
/// A stored delta stays if the response holds its base. Any other version takes the
/// nearest newer one whose own chain is short enough and doesn't lead back to it.
fn choose(
    entries: &[RemoteGitPackedEntry],
    bases: &[Option<ObjectId>],
    versions: &[VersionPair],
) -> Vec<Link> {
    let positions = entries
        .iter()
        .enumerate()
        .map(|(at, entry)| (entry.oid, at));
    let positions = positions.collect::<HashMap<_, _>>();
    let stored = bases.iter().map(|base| positions.get(&(*base)?).copied());
    let mut bases = stored.collect::<Vec<_>>();
    let mut newer = vec![None; entries.len()];
    let mut links = Vec::new();
    for pair in versions {
        let found = (positions.get(&pair.older), positions.get(&pair.newer));
        let (Some(&entry), Some(&nearest)) = found else {
            continue;
        };
        // The first pair of an older version names the newest commit that changed it.
        if newer[entry].is_some() {
            continue;
        }
        newer[entry] = Some(nearest);
        if bases[entry].is_none() {
            let mut candidates = successors(Some(nearest), |at| newer[*at]).take(CANDIDATES);
            let base = candidates.find(|base| fits(&bases, entry, *base));
            links.extend(base.map(|base| Link { entry, base }));
            bases[entry] = base;
        }
    }
    links
}

/// Whether `entry` can build on `base`, given what every other entry builds on.
fn fits(bases: &[Option<usize>], entry: usize, base: usize) -> bool {
    let chain = || successors(Some(base), |at| bases[*at]).take(LONGEST_CHAIN + 1);
    chain().count() <= LONGEST_CHAIN && chain().all(|at| at != entry)
}

/// Split `links` so that the objects of one batch take at most `batch_bytes`, if several
/// links share it. Leaves out what exceeds [`EXPANDED_BYTES`].
fn batches(
    entries: &[RemoteGitPackedEntry],
    links: Vec<Link>,
    batch_bytes: u64,
) -> Result<Vec<Batch>> {
    let mut inflate = gix_features::zlib::Inflate::default();
    // Successive versions share objects, which count once.
    let mut added = |batch: &Batch, link: &Link| {
        let new = [link.entry, link.base].into_iter();
        let new = new.filter(|at| !batch.objects.contains(at));
        new.map(|at| materialized_bytes(&entries[at], &mut inflate))
            .sum::<Result<u64>>()
    };
    let mut batches = Vec::new();
    let mut batch = Batch::default();
    let mut total = 0;
    for link in links {
        let mut bytes = added(&batch, &link)?;
        if !batch.links.is_empty() && batch.bytes + bytes > batch_bytes {
            batches.push(std::mem::take(&mut batch));
            bytes = added(&batch, &link)?;
        }
        if total + bytes > EXPANDED_BYTES {
            continue;
        }
        total += bytes;
        batch.bytes += bytes;
        batch.objects.extend([link.entry, link.base]);
        batch.links.push(link);
    }
    if !batch.links.is_empty() {
        batches.push(batch);
    }
    Ok(batches)
}

/// Encode the older object of each pair as a delta of the newer one.
fn encode(
    pairs: Vec<VersionPair>,
    objects: &[RemoteGitObject],
) -> Result<Vec<(VersionPair, Vec<u8>)>> {
    let objects = objects.iter().map(|object| (object.oid, object));
    let objects = objects.collect::<HashMap<_, _>>();
    let find = |oid| {
        objects.get(&oid).copied().ok_or(Error::InternalInvariant {
            invariant: "a version was not expanded for its delta",
        })
    };
    let encoded = pairs.into_iter().map(|pair| {
        let entry = delta_entry(find(pair.newer)?, find(pair.older)?);
        Ok((pair, entry.map_err(io_error)?))
    });
    encoded.collect()
}

/// Write `object` as a delta of `base`. The entry is empty if that saves next to nothing.
fn delta_entry(base: &RemoteGitObject, object: &RemoteGitObject) -> io::Result<Vec<u8>> {
    let mut entry = Vec::new();
    // A delta takes the kind of its base.
    let is_possible = base.kind == object.kind;
    let delta = is_possible.then(|| delta::encode(&base.data, &object.data));
    if let Some(delta) = delta.flatten() {
        let header = Header::RefDelta { base_id: base.oid };
        write_entry(&mut entry, header, &delta)?;
    }
    Ok(entry)
}

#[cfg(test)]
#[path = "versions_tests.rs"]
mod tests;
