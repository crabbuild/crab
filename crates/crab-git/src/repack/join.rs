//! Joining small packs in memory.

use std::collections::{BTreeSet, HashMap};
use std::io::{Cursor, Read, Seek};
use std::path::Path;

use bytes::Bytes;
use gix_hash::ObjectId;
use sha1::{Digest as _, Sha1};

use super::RepackError;
use super::deduplicate::{Union, UnionSource, Use, invalid, visit_entries, write_body};
use crate::pack::VerifiedPackIdentity;
use crate::pack_locator::{
    PackLocationIter, decode_pack_kind_metadata_records, encode_pack_index_v2,
    encode_pack_kind_metadata_with_external_deltas, encode_pack_reverse_index,
};

const CHECKSUM_LEN: usize = 20;

/// A pack in memory and what its committed descriptor says about it.
pub struct JoinSource<'a> {
    /// Names the pack in errors.
    pub id: &'a str,
    /// Hex SHA-1 trailer of the pack.
    pub git_checksum: &'a str,
    /// Number of entries.
    pub object_count: u64,
    /// Complete pack body.
    pub pack: &'a Bytes,
    /// Version 2 pack index.
    pub index: &'a Bytes,
    /// Reverse index.
    pub reverse_index: &'a Bytes,
    /// Kind sidecar.
    pub kinds: &'a Bytes,
}

/// The one pack that [`join_packs`] returns, with its sidecars.
#[derive(Debug, Clone)]
pub struct JoinedPack {
    /// Complete pack body.
    pub pack: Bytes,
    /// Version 2 pack index.
    pub index: Bytes,
    /// Reverse index.
    pub reverse_index: Bytes,
    /// Kind sidecar.
    pub kinds: Bytes,
    /// Checksums of the body.
    pub identity: VerifiedPackIdentity,
    /// Number of entries.
    pub object_count: u64,
    /// What its deltas build on and only other packs hold.
    pub external_delta_bases: BTreeSet<ObjectId>,
}

impl UnionSource for JoinSource<'_> {
    type Index = Bytes;

    fn id(&self) -> &str {
        self.id
    }

    fn size(&self) -> u64 {
        self.pack.len() as u64
    }

    fn object_count(&self) -> u64 {
        self.object_count
    }

    fn locations(&self) -> Result<PackLocationIter<Bytes>, RepackError> {
        let (index, reverse_index) = (self.index.clone(), self.reverse_index.clone());
        Ok(PackLocationIter::from_bytes(
            index,
            reverse_index,
            self.size(),
        )?)
    }

    fn body(&self) -> Result<impl Read + Seek, RepackError> {
        Ok(Cursor::new(self.pack))
    }
}

/// Join small packs into one that holds each of their objects once, in memory.
///
/// A merge of many small packs then writes the files of one pack instead of those of
/// each. Every pack is verified against its index, its sidecars and its descriptor.
/// Entries keep their compressed bytes, and deltas what they build on, even if no source
/// holds it. Returns `None` if there are no objects, or if the join needs some of them in
/// full that the sources only have as deltas. Other packs of the merge can have these.
pub fn join_packs(sources: &[JoinSource<'_>]) -> Result<Option<JoinedPack>, RepackError> {
    let mut union = Union::default();
    let mut kinds = HashMap::new();
    for (position, source) in sources.iter().enumerate() {
        let mut records = verified_records(source)?.into_iter();
        visit_entries(source, |object| {
            let (kind, _) = records
                .next()
                .filter(|(kind, base)| {
                    object.kind.is_none_or(|stored| stored == *kind) && object.outside_base == *base
                })
                .ok_or_else(|| invalid(source, "pack entry does not match its kind sidecar"))?;
            if *kinds.entry(object.oid).or_insert(kind) != kind {
                return Err(invalid(source, "packs disagree about an object's kind"));
            }
            union.add(object.oid, position, object.base);
            Ok(())
        })?;
    }
    if kinds.is_empty() {
        return Ok(None);
    }
    let Ok(suppliers) = union.suppliers(Use::Store) else {
        return Ok(None);
    };
    let refused = |reason: &str| RepackError::SourceIntegrity {
        pack_id: "joined-pack".to_owned(),
        reason: reason.to_owned(),
    };
    let count = u32::try_from(kinds.len())
        .map_err(|_| refused("joined object count exceeds Git's pack limit"))?;
    let mut pack = Vec::with_capacity(sources.iter().map(|source| source.pack.len()).sum());
    pack.extend_from_slice(&header(2, count));
    let mut sha1 = Sha1::new_with_prefix(&pack);
    let mut content = blake3::Hasher::new();
    content.update(&pack);
    let mut entries = write_body(sources, &mut pack, &mut sha1, &mut content, &suppliers)?;
    if entries.len() != kinds.len() {
        return Err(refused("joined body does not hold every object once"));
    }
    let git_sha1: [u8; CHECKSUM_LEN] = sha1.finalize().into();
    content.update(&git_sha1);
    pack.extend_from_slice(&git_sha1);

    let checksum = ObjectId::from(git_sha1);
    let label = Path::new("<joined>.idx");
    let index = Bytes::from(encode_pack_index_v2(&mut entries, label, checksum)?);
    let offsets = entries.iter().map(|entry| entry.offset).collect::<Vec<_>>();
    let reverse_index = Bytes::from(encode_pack_reverse_index(&offsets, label, checksum)?);
    let pack = Bytes::from(pack);
    let joined = JoinSource {
        id: "joined-pack",
        git_checksum: &checksum.to_string(),
        object_count: u64::from(count),
        pack: &pack,
        index: &index,
        reverse_index: &reverse_index,
        kinds: &Bytes::new(),
    };
    // Read what the pack stores, because the sources alone do not tell which entries it has.
    let mut records = Vec::with_capacity(entries.len());
    visit_entries(&joined, |object| {
        let kind = kinds.get(&object.oid).copied();
        let kind = kind.ok_or_else(|| refused("joined body holds an unknown object"))?;
        records.push((kind, object.outside_base));
        Ok(())
    })?;
    let sidecar = encode_pack_kind_metadata_with_external_deltas(checksum, &records)?;
    Ok(Some(JoinedPack {
        identity: VerifiedPackIdentity {
            git_sha1,
            content_hash: *content.finalize().as_bytes(),
        },
        object_count: u64::from(count),
        kinds: sidecar.into(),
        external_delta_bases: records.into_iter().filter_map(|(_, base)| base).collect(),
        pack,
        index,
        reverse_index,
    }))
}

/// Check a pack against its descriptor. Returns what its sidecar tells about each entry: the
/// kind of the object, and the base that only other packs hold.
fn verified_records(
    source: &JoinSource<'_>,
) -> Result<Vec<(gix_object::Kind, Option<ObjectId>)>, RepackError> {
    let locations = source.locations()?;
    let checksum = locations.pack_checksum();
    let count = source.object_count;
    if locations.object_count() != count || checksum.to_string() != source.git_checksum {
        return Err(invalid(source, "pack descriptor does not match its index"));
    }
    let (content, trailer) = source
        .pack
        .split_at(source.pack.len().saturating_sub(CHECKSUM_LEN));
    if trailer != checksum.as_bytes() || Sha1::digest(content).as_slice() != trailer {
        return Err(invalid(source, "pack checksum does not match its index"));
    }
    let entries =
        u32::try_from(count).map_err(|_| invalid(source, "pack holds too many objects"))?;
    let versions = [2, 3].map(|version| header(version, entries));
    if !versions.iter().any(|header| content.starts_with(header)) {
        return Err(invalid(source, "pack header does not match its index"));
    }
    Ok(decode_pack_kind_metadata_records(
        source.kinds,
        checksum,
        count,
    )?)
}

fn header(version: u32, count: u32) -> [u8; 12] {
    let mut header = [0; 12];
    header[..4].copy_from_slice(b"PACK");
    header[4..8].copy_from_slice(&version.to_be_bytes());
    header[8..].copy_from_slice(&count.to_be_bytes());
    header
}

#[cfg(test)]
#[path = "join_tests.rs"]
mod tests;
