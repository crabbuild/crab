//! Joining small packs in memory.

use std::collections::HashMap;
use std::collections::hash_map::Entry as Known;
use std::path::Path;

use bytes::Bytes;
use sha1::{Digest as _, Sha1};

use super::RepackError;
use crate::pack::VerifiedPackIdentity;
use crate::pack_locator::{
    PackIndexEntry, PackLocationIter, decode_pack_kind_metadata_records, encode_pack_index_v2,
    encode_pack_kind_metadata, encode_pack_reverse_index,
};

const HEADER_LEN: usize = 12;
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

/// The one pack that [`PackJoin::finish`] returns, with its sidecars.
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
}

/// Joins small packs of complete objects into one, in memory.
///
/// A merge of many small packs then writes the files of one pack instead of
/// those of each. Entries keep their compressed bytes.
pub struct PackJoin {
    // Room for the header, which needs the final count, and the entries.
    pack: Vec<u8>,
    index: Vec<PackIndexEntry>,
    // In pack order, as the sidecar lists them.
    kinds: Vec<gix_object::Kind>,
    known: HashMap<gix_hash::ObjectId, gix_object::Kind>,
}

impl Default for PackJoin {
    fn default() -> Self {
        Self {
            pack: vec![0; HEADER_LEN],
            index: Vec::new(),
            kinds: Vec::new(),
            known: HashMap::new(),
        }
    }
}

impl PackJoin {
    /// Add the objects of a pack, unless one of its entries is a delta.
    ///
    /// Returns whether the pack was added. It is verified against its index,
    /// its sidecars and its descriptor first. An object that an earlier pack
    /// holds is not added again. Discard the join after an error.
    pub fn add(&mut self, source: &JoinSource<'_>) -> Result<bool, RepackError> {
        let invalid = |reason: &str| RepackError::SourceIntegrity {
            pack_id: source.id.to_owned(),
            reason: reason.to_owned(),
        };
        let locations = PackLocationIter::from_bytes(
            source.index.clone(),
            source.reverse_index.clone(),
            source.pack.len() as u64,
        )?;
        let checksum = locations.pack_checksum();
        let count = locations.object_count();
        if count != source.object_count || checksum.to_string() != source.git_checksum {
            return Err(invalid("pack descriptor does not match its index"));
        }
        let (content, trailer) = source
            .pack
            .split_at(source.pack.len().saturating_sub(CHECKSUM_LEN));
        if trailer != checksum.as_bytes() || Sha1::digest(content).as_slice() != trailer {
            return Err(invalid("pack checksum does not match its index"));
        }
        let count = u32::try_from(count).map_err(|_| invalid("pack holds too many objects"))?;
        let versions = [2_u32, 3].map(|version| header(version, count));
        if !versions.iter().any(|header| content.starts_with(header)) {
            return Err(invalid("pack header does not match its index"));
        }
        let kinds = decode_pack_kind_metadata_records(source.kinds, checksum, u64::from(count))?;
        let mut objects = Vec::with_capacity(kinds.len());
        let mut end = HEADER_LEN as u64;
        for (location, (kind, _)) in locations.zip(kinds) {
            let location = location?;
            if location.pack_offset != end {
                return Err(invalid("pack index omits an entry"));
            }
            end += location.entry_len;
            let entry = content
                .get(location.pack_offset as usize..end as usize)
                .ok_or_else(|| invalid("pack entry exceeds its pack"))?;
            let stored = gix_pack::data::Entry::from_bytes(entry, location.pack_offset, 20)
                .map_err(|_| invalid("pack entry has an invalid header"))?
                .header
                .as_kind();
            let Some(stored) = stored else {
                return Ok(false);
            };
            if stored != kind || crc32fast::hash(entry) != location.crc32 {
                return Err(invalid("pack entry does not match its index"));
            }
            objects.push((location, kind, entry));
        }
        if end != content.len() as u64 {
            return Err(invalid("pack index omits an entry"));
        }
        for (location, kind, entry) in objects {
            match self.known.entry(location.oid) {
                Known::Occupied(known) if *known.get() == kind => {}
                Known::Occupied(_) => return Err(invalid("packs disagree about an object's kind")),
                Known::Vacant(slot) => {
                    slot.insert(kind);
                    self.index.push(PackIndexEntry {
                        oid: location.oid,
                        crc32: location.crc32,
                        offset: self.pack.len() as u64,
                    });
                    self.kinds.push(kind);
                    self.pack.extend_from_slice(entry);
                }
            }
        }
        Ok(true)
    }

    /// Return the joined pack, or `None` if no object was added.
    pub fn finish(mut self) -> Result<Option<JoinedPack>, RepackError> {
        if self.index.is_empty() {
            return Ok(None);
        }
        let count = u32::try_from(self.index.len()).map_err(|_| RepackError::SourceIntegrity {
            pack_id: "joined-pack".to_owned(),
            reason: "joined object count exceeds Git's pack limit".to_owned(),
        })?;
        let mut pack = self.pack;
        pack[..HEADER_LEN].copy_from_slice(&header(2, count));
        let git_sha1: [u8; CHECKSUM_LEN] = Sha1::digest(&pack).into();
        pack.extend_from_slice(&git_sha1);
        let checksum = gix_hash::ObjectId::from(git_sha1);
        let label = Path::new("<joined>.idx");
        let index = encode_pack_index_v2(&mut self.index, label, checksum)?;
        let offsets = self
            .index
            .iter()
            .map(|entry| entry.offset)
            .collect::<Vec<_>>();
        Ok(Some(JoinedPack {
            identity: VerifiedPackIdentity {
                git_sha1,
                content_hash: *blake3::hash(&pack).as_bytes(),
            },
            pack: pack.into(),
            index: index.into(),
            reverse_index: encode_pack_reverse_index(&offsets, label, checksum)?.into(),
            kinds: encode_pack_kind_metadata(checksum, &self.kinds)?.into(),
            object_count: u64::from(count),
        }))
    }
}

fn header(version: u32, count: u32) -> [u8; HEADER_LEN] {
    let mut header = [0; HEADER_LEN];
    header[..4].copy_from_slice(b"PACK");
    header[4..8].copy_from_slice(&version.to_be_bytes());
    header[8..].copy_from_slice(&count.to_be_bytes());
    header
}

#[cfg(test)]
#[path = "join_tests.rs"]
mod tests;
