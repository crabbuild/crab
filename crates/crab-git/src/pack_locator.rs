//! Bounded verified object ranges derived from standard Git pack indexes.

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use bytes::Bytes;
use sha1::{Digest, Sha1};

const PACK_HEADER_LEN: u64 = 12;
const SHA1_LEN: usize = 20;
const MIN_PACK_LEN: u64 = PACK_HEADER_LEN + SHA1_LEN as u64;
const REVERSE_HEADER_LEN: usize = 12;
const REVERSE_ENTRY_LEN: usize = 4;
const REVERSE_TRAILER_LEN: usize = SHA1_LEN * 2;
const KIND_METADATA_MAGIC: &[u8; 8] = b"CRBKIND1";
const KIND_METADATA_VERSION: u32 = 1;
const KIND_METADATA_EXTERNAL_BASE_VERSION: u32 = 2;
const KIND_METADATA_HEADER_LEN: usize = KIND_METADATA_MAGIC.len() + 4 + 8 + SHA1_LEN;
const KIND_METADATA_TRAILER_LEN: usize = 32;
const KIND_METADATA_EXTERNAL_COUNT_LEN: usize = 8;
const KIND_METADATA_EXTERNAL_ENTRY_LEN: usize = 8 + SHA1_LEN;
const PACK_INDEX_V2_FIXED_BYTES: u64 = 8 + (256 * 4) + (SHA1_LEN as u64 * 2);
const PACK_INDEX_V2_MAX_BYTES_PER_OBJECT: u64 = SHA1_LEN as u64 + 4 + 4 + 8;
const REVERSE_INDEX_FIXED_BYTES: u64 = REVERSE_HEADER_LEN as u64 + REVERSE_TRAILER_LEN as u64;

/// A Git object and its complete packed-entry range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackObjectLocation {
    /// Object ID stored at this pack location.
    pub oid: gix_hash::ObjectId,
    /// Offset of the packed entry header.
    pub pack_offset: u64,
    /// Complete packed entry length, including header, delta base, and zlib bytes.
    pub entry_len: u64,
    /// CRC32 over the complete packed entry.
    pub crc32: u32,
}

/// Read the sorted object dictionary and pack checksum from one authenticated
/// in-memory Git index. This is used by capsule metadata builders to create a
/// source/member admission map without downloading or materializing the pack.
pub fn sorted_object_ids_from_index_bytes(
    bytes: &[u8],
) -> Result<(Vec<gix_hash::ObjectId>, gix_hash::ObjectId), PackLocatorError> {
    let path = PathBuf::from("<memory>.idx");
    if bytes.len() < SHA1_LEN {
        return Err(PackLocatorError::InvalidIndex {
            path,
            reason: "pack index is shorter than its checksum".to_owned(),
        });
    }
    let checksum_start = bytes.len() - SHA1_LEN;
    let actual: [u8; SHA1_LEN] = Sha1::digest(&bytes[..checksum_start]).into();
    if actual.as_slice() != &bytes[checksum_start..] {
        return Err(PackLocatorError::InvalidIndex {
            path,
            reason: "pack index checksum does not match".to_owned(),
        });
    }
    let index = gix_pack::index::File::from_data(
        Bytes::copy_from_slice(bytes),
        PathBuf::from("<memory>.idx"),
        gix_hash::Kind::Sha1,
    )
    .map_err(|source| PackLocatorError::IndexOpen {
        path: PathBuf::from("<memory>.idx"),
        source,
    })?;
    if index.version() != gix_pack::index::Version::V2 {
        return Err(PackLocatorError::UnsupportedIndexVersion {
            path: PathBuf::from("<memory>.idx"),
            version: index.version(),
        });
    }
    let object_count =
        usize::try_from(index.num_objects()).map_err(|_| PackLocatorError::InvalidIndex {
            path: PathBuf::from("<memory>.idx"),
            reason: "pack index object count cannot be represented".to_owned(),
        })?;
    let mut objects = Vec::with_capacity(object_count);
    for position in 0..index.num_objects() {
        objects.push(index.oid_at_index(position).to_owned());
    }
    Ok((objects, index.pack_checksum()))
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct PackIndexEntry {
    pub(crate) oid: gix_hash::ObjectId,
    pub(crate) crc32: u32,
    pub(crate) offset: u64,
}

/// Errors returned while deriving or validating pack object locations.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PackLocatorError {
    /// The pack is too short to contain its header and trailer.
    #[error("git pack length {pack_len} is smaller than the {minimum} byte minimum")]
    InvalidPackLength { pack_len: u64, minimum: u64 },

    /// The pack index could not be opened.
    #[error("failed to open git pack index {path}: {source}")]
    IndexOpen {
        path: PathBuf,
        #[source]
        source: gix_pack::index::init::Error,
    },

    /// The pack index checksum did not match its contents.
    #[error("git pack index checksum failed for {path}: {source}")]
    IndexChecksum {
        path: PathBuf,
        #[source]
        source: gix_pack::index::verify::checksum::Error,
    },

    /// Locator construction requires a version 2 pack index with CRC32 values.
    #[error("git pack index {path} has unsupported version {version:?}")]
    UnsupportedIndexVersion {
        path: PathBuf,
        version: gix_pack::index::Version,
    },

    /// A version 2 index entry did not contain its required CRC32.
    #[error("git pack index {path} has no CRC32 for object {oid}")]
    MissingCrc {
        path: PathBuf,
        oid: gix_hash::ObjectId,
    },

    /// An object offset does not fall inside the pack data region.
    #[error(
        "git pack index {path} contains offset {offset} outside data range {PACK_HEADER_LEN}..{pack_data_end}"
    )]
    InvalidOffset {
        path: PathBuf,
        offset: u64,
        pack_data_end: u64,
    },

    /// Two index entries point to the same packed entry.
    #[error("git pack index {path} contains duplicate pack offset {offset}")]
    DuplicateOffset { path: PathBuf, offset: u64 },

    /// Checked range arithmetic overflowed.
    #[error("git pack range arithmetic overflowed for {path}")]
    Overflow { path: PathBuf },

    /// Reverse-index filesystem I/O failed.
    #[error("git reverse-index I/O failed for {path}")]
    ReverseIndexIo {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// Pack-index filesystem I/O failed.
    #[error("git pack-index I/O failed for {path}: {source}")]
    IndexIo {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// Pack-index bytes could not represent the requested object inventory.
    #[error("invalid git pack index {path}: {reason}")]
    InvalidIndex { path: PathBuf, reason: String },

    /// Reverse-index bytes were structurally invalid or disagreed with the index.
    #[error("invalid git reverse index {path}: {reason}")]
    InvalidReverseIndex { path: PathBuf, reason: String },

    /// The reverse-index checksum did not match its contents.
    #[error("git reverse-index checksum mismatch for {path}")]
    ReverseIndexChecksum { path: PathBuf },

    /// A kind sidecar did not match its immutable pack index.
    #[error("invalid git pack kind metadata: {reason}")]
    InvalidKindMetadata { reason: String },
}

pub(crate) fn write_pack_index_v2(
    entries: &mut [PackIndexEntry],
    index_path: &Path,
    pack_checksum: gix_hash::ObjectId,
) -> Result<(), PackLocatorError> {
    let bytes = encode_pack_index_v2(entries, index_path, pack_checksum)?;
    std::fs::write(index_path, bytes).map_err(|source| PackLocatorError::IndexIo {
        path: index_path.to_owned(),
        source,
    })
}

/// Encode a standard version-2 pack index, sorting `entries` by object ID.
///
/// `index_path` only names the index in errors; nothing is opened.
pub(crate) fn encode_pack_index_v2(
    entries: &mut [PackIndexEntry],
    index_path: &Path,
    pack_checksum: gix_hash::ObjectId,
) -> Result<Vec<u8>, PackLocatorError> {
    entries.sort_unstable_by_key(|entry| entry.oid);
    if entries.windows(2).any(|pair| pair[0].oid == pair[1].oid) {
        return Err(PackLocatorError::InvalidIndex {
            path: index_path.to_owned(),
            reason: "pack index contains duplicate object IDs".to_owned(),
        });
    }

    let mut bytes = Vec::with_capacity(
        8_usize
            .saturating_add(256 * 4)
            .saturating_add(entries.len().saturating_mul(36))
            .saturating_add(40),
    );
    bytes.extend_from_slice(b"\xfftOc");
    bytes.extend_from_slice(&2_u32.to_be_bytes());
    let mut fanout = [0_u32; 256];
    for entry in entries.iter() {
        let bucket = usize::from(entry.oid.as_bytes()[0]);
        fanout[bucket] = fanout[bucket]
            .checked_add(1)
            .ok_or(PackLocatorError::Overflow {
                path: index_path.to_owned(),
            })?;
    }
    let mut cumulative = 0_u32;
    for count in fanout {
        cumulative = cumulative
            .checked_add(count)
            .ok_or(PackLocatorError::Overflow {
                path: index_path.to_owned(),
            })?;
        bytes.extend_from_slice(&cumulative.to_be_bytes());
    }
    for entry in entries.iter() {
        bytes.extend_from_slice(entry.oid.as_bytes());
    }
    for entry in entries.iter() {
        bytes.extend_from_slice(&entry.crc32.to_be_bytes());
    }
    let mut large_offsets = Vec::new();
    for entry in entries.iter() {
        let encoded = if entry.offset > 0x7fff_ffff {
            let position =
                u32::try_from(large_offsets.len()).map_err(|_| PackLocatorError::Overflow {
                    path: index_path.to_owned(),
                })?;
            if position > 0x7fff_ffff {
                return Err(PackLocatorError::Overflow {
                    path: index_path.to_owned(),
                });
            }
            large_offsets.push(entry.offset);
            position | 0x8000_0000
        } else {
            u32::try_from(entry.offset).map_err(|_| PackLocatorError::Overflow {
                path: index_path.to_owned(),
            })?
        };
        bytes.extend_from_slice(&encoded.to_be_bytes());
    }
    for offset in large_offsets {
        bytes.extend_from_slice(&offset.to_be_bytes());
    }
    bytes.extend_from_slice(pack_checksum.as_bytes());
    let index_checksum: [u8; 20] = Sha1::digest(&bytes).into();
    bytes.extend_from_slice(&index_checksum);
    Ok(bytes)
}

/// Encode a standard Git reverse index from offsets in index (object ID) order.
///
/// `offsets[i]` is the pack offset of the object at index position `i`, as
/// written by [`encode_pack_index_v2`]. `label` only names the index in errors.
pub(crate) fn encode_pack_reverse_index(
    offsets: &[u64],
    label: &Path,
    pack_checksum: gix_hash::ObjectId,
) -> Result<Vec<u8>, PackLocatorError> {
    let count = u32::try_from(offsets.len()).map_err(|_| PackLocatorError::Overflow {
        path: label.to_owned(),
    })?;
    let mut positions: Vec<u32> = (0..count).collect();
    positions.sort_unstable_by_key(|position| offsets[*position as usize]);
    let mut previous = None;
    for position in &positions {
        let offset = offsets[*position as usize];
        if offset < PACK_HEADER_LEN {
            return Err(PackLocatorError::InvalidOffset {
                path: label.to_owned(),
                offset,
                pack_data_end: u64::MAX,
            });
        }
        if previous == Some(offset) {
            return Err(PackLocatorError::DuplicateOffset {
                path: label.to_owned(),
                offset,
            });
        }
        previous = Some(offset);
    }
    let mut bytes = Vec::with_capacity(
        REVERSE_HEADER_LEN + positions.len() * REVERSE_ENTRY_LEN + REVERSE_TRAILER_LEN,
    );
    bytes.extend_from_slice(b"RIDX");
    bytes.extend_from_slice(&1_u32.to_be_bytes());
    bytes.extend_from_slice(&1_u32.to_be_bytes());
    for position in positions {
        bytes.extend_from_slice(&position.to_be_bytes());
    }
    bytes.extend_from_slice(pack_checksum.as_bytes());
    let checksum: [u8; 20] = Sha1::digest(&bytes).into();
    bytes.extend_from_slice(&checksum);
    Ok(bytes)
}

/// Iterator over verified locations in increasing pack-offset order.
pub struct PackLocationIter {
    index: gix_pack::index::File,
    reverse: Vec<u8>,
    pack_data_end: u64,
    cursor: u32,
    object_count: u32,
    idx_path: PathBuf,
    rev_path: PathBuf,
}

impl PackLocationIter {
    /// Open and fully validate an index/reverse-index pair for one pack length.
    pub fn open(idx_path: &Path, rev_path: &Path, pack_len: u64) -> Result<Self, PackLocatorError> {
        if pack_len < MIN_PACK_LEN {
            return Err(PackLocatorError::InvalidPackLength {
                pack_len,
                minimum: MIN_PACK_LEN,
            });
        }
        let index = open_index(idx_path)?;
        let reverse =
            std::fs::read(rev_path).map_err(|source| PackLocatorError::ReverseIndexIo {
                path: rev_path.to_owned(),
                source,
            })?;
        let object_count = index.num_objects();
        let pack_data_end =
            pack_len
                .checked_sub(SHA1_LEN as u64)
                .ok_or_else(|| PackLocatorError::Overflow {
                    path: idx_path.to_owned(),
                })?;
        validate_reverse(
            &index,
            idx_path,
            rev_path,
            &reverse,
            object_count,
            pack_data_end,
        )?;
        Ok(Self {
            index,
            reverse,
            pack_data_end,
            cursor: 0,
            object_count,
            idx_path: idx_path.to_owned(),
            rev_path: rev_path.to_owned(),
        })
    }

    /// Git SHA-1 stored in the index for the corresponding pack.
    #[must_use]
    pub fn pack_checksum(&self) -> gix_hash::ObjectId {
        self.index.pack_checksum()
    }

    /// Number of verified objects represented by the pair.
    #[must_use]
    pub fn object_count(&self) -> u64 {
        u64::from(self.object_count)
    }

    /// Compare the pack's sorted index OIDs with an already sorted expected set.
    ///
    /// The expected slice must contain unique object IDs in lexicographic order.
    /// No pack-offset traversal or object-body read is performed.
    #[must_use]
    pub fn matches_sorted_object_ids(&self, expected: &[gix_hash::ObjectId]) -> bool {
        u64::from(self.object_count) == u64::try_from(expected.len()).unwrap_or(u64::MAX)
            && (0..self.object_count)
                .map(|index| self.index.oid_at_index(index).as_bytes())
                .zip(expected)
                .all(|(actual, expected)| actual == expected.as_bytes())
    }

    /// Return object IDs in the index's lexicographic order without reading pack bodies.
    pub fn sorted_object_ids(&self) -> impl Iterator<Item = gix_hash::ObjectId> + '_ {
        (0..self.object_count).map(|index| self.index.oid_at_index(index).to_owned())
    }

    fn location(&self, reverse_position: u32) -> Result<PackObjectLocation, PackLocatorError> {
        let index_position = reverse_position_at(&self.reverse, reverse_position, &self.rev_path)?;
        let pack_offset = self.index.pack_offset_at_index(index_position);
        let entry_end = if reverse_position + 1 == self.object_count {
            self.pack_data_end
        } else {
            let next = reverse_position_at(&self.reverse, reverse_position + 1, &self.rev_path)?;
            self.index.pack_offset_at_index(next)
        };
        let entry_len =
            entry_end
                .checked_sub(pack_offset)
                .ok_or_else(|| PackLocatorError::Overflow {
                    path: self.idx_path.clone(),
                })?;
        let oid = self.index.oid_at_index(index_position).to_owned();
        let crc32 = self.index.crc32_at_index(index_position).ok_or_else(|| {
            PackLocatorError::MissingCrc {
                path: self.idx_path.clone(),
                oid: oid.to_owned(),
            }
        })?;
        Ok(PackObjectLocation {
            oid,
            pack_offset,
            entry_len,
            crc32,
        })
    }
}

impl Iterator for PackLocationIter {
    type Item = Result<PackObjectLocation, PackLocatorError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.cursor == self.object_count {
            return None;
        }
        let cursor = self.cursor;
        self.cursor += 1;
        Some(self.location(cursor))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = (self.object_count - self.cursor) as usize;
        (remaining, Some(remaining))
    }
}

impl ExactSizeIterator for PackLocationIter {}

/// Return the maximum byte size of a valid SHA-1 Git pack-index v2 file.
///
/// The bound includes one eight-byte large-offset slot per object, which is
/// the largest representation permitted by the v2 index format. Callers can
/// use it before downloading an index whose expected object count is known.
#[must_use]
pub fn max_pack_index_size(object_count: u64) -> Option<u64> {
    PACK_INDEX_V2_FIXED_BYTES
        .checked_add(object_count.checked_mul(PACK_INDEX_V2_MAX_BYTES_PER_OBJECT)?)
}

/// Return the exact byte size of Crab's verified reverse-index format.
#[must_use]
pub fn pack_reverse_index_size(object_count: u64) -> Option<u64> {
    REVERSE_INDEX_FIXED_BYTES.checked_add(object_count.checked_mul(REVERSE_ENTRY_LEN as u64)?)
}

/// Return the exact byte size of Crab's checksummed object-kind sidecar.
#[must_use]
pub fn pack_kind_metadata_size(object_count: u64) -> Option<u64> {
    (KIND_METADATA_HEADER_LEN as u64)
        .checked_add(object_count)?
        .checked_add(KIND_METADATA_TRAILER_LEN as u64)
}

/// Return the maximum byte size of a valid object-kind sidecar.
#[must_use]
pub fn max_pack_kind_metadata_size(object_count: u64) -> Option<u64> {
    (KIND_METADATA_HEADER_LEN as u64)
        .checked_add(object_count)?
        .checked_add(KIND_METADATA_EXTERNAL_COUNT_LEN as u64)?
        .checked_add(object_count.checked_mul(KIND_METADATA_EXTERNAL_ENTRY_LEN as u64)?)?
        .checked_add(KIND_METADATA_TRAILER_LEN as u64)
}

/// Return the most external delta bases a kind sidecar of `len` bytes can hold.
///
/// Exact for a valid sidecar; zero for one without external bases.
#[must_use]
pub fn max_pack_kind_metadata_external_bases(len: u64, object_count: u64) -> u64 {
    let fixed = (KIND_METADATA_HEADER_LEN
        + KIND_METADATA_EXTERNAL_COUNT_LEN
        + KIND_METADATA_TRAILER_LEN) as u64;
    len.saturating_sub(fixed.saturating_add(object_count)) / KIND_METADATA_EXTERNAL_ENTRY_LEN as u64
}

/// Encode one compact, checksummed object-kind sidecar.
///
/// Entries are ordered by increasing pack offset, matching
/// [`PackLocationIter`]. The sidecar is deliberately separate from the JSON
/// pack metadata so normal fetches never download a repository-sized kind
/// table; generation owners read it only when they must rebuild locator rows.
pub fn encode_pack_kind_metadata(
    pack_checksum: gix_hash::ObjectId,
    kinds: &[gix_object::Kind],
) -> Result<Vec<u8>, PackLocatorError> {
    encode_pack_kind_metadata_v1(pack_checksum, kinds)
}

/// Encode kinds plus sparse identities for bases that live outside this pack.
pub fn encode_pack_kind_metadata_with_external_deltas(
    pack_checksum: gix_hash::ObjectId,
    entries: &[(gix_object::Kind, Option<gix_hash::ObjectId>)],
) -> Result<Vec<u8>, PackLocatorError> {
    if entries.iter().all(|(_, base)| base.is_none()) {
        return encode_pack_kind_metadata_v1(
            pack_checksum,
            &entries.iter().map(|(kind, _)| *kind).collect::<Vec<_>>(),
        );
    }
    validate_kind_metadata_checksum(pack_checksum)?;
    let object_count = u64::try_from(entries.len()).map_err(|_| PackLocatorError::Overflow {
        path: PathBuf::from("pack kind metadata"),
    })?;
    let external_count = u64::try_from(entries.iter().filter(|(_, base)| base.is_some()).count())
        .map_err(|_| PackLocatorError::Overflow {
        path: PathBuf::from("pack kind metadata"),
    })?;
    let capacity = (KIND_METADATA_HEADER_LEN as u64)
        .checked_add(object_count)
        .and_then(|size| size.checked_add(KIND_METADATA_EXTERNAL_COUNT_LEN as u64))
        .and_then(|size| {
            size.checked_add(external_count.checked_mul(KIND_METADATA_EXTERNAL_ENTRY_LEN as u64)?)
        })
        .and_then(|size| size.checked_add(KIND_METADATA_TRAILER_LEN as u64))
        .ok_or_else(|| PackLocatorError::Overflow {
            path: PathBuf::from("pack kind metadata"),
        })?;
    let mut bytes =
        Vec::with_capacity(
            usize::try_from(capacity).map_err(|_| PackLocatorError::Overflow {
                path: PathBuf::from("pack kind metadata"),
            })?,
        );
    encode_kind_metadata_header(
        &mut bytes,
        KIND_METADATA_EXTERNAL_BASE_VERSION,
        object_count,
        pack_checksum,
    );
    bytes.extend(entries.iter().map(|(kind, _)| kind_code(*kind)));
    bytes.extend_from_slice(&external_count.to_le_bytes());
    for (index, (_, base)) in entries.iter().enumerate() {
        let Some(base) = base else {
            continue;
        };
        let index = u64::try_from(index).map_err(|_| PackLocatorError::Overflow {
            path: PathBuf::from("pack kind metadata"),
        })?;
        bytes.extend_from_slice(&index.to_le_bytes());
        bytes.extend_from_slice(base.as_bytes());
    }
    append_kind_metadata_digest(&mut bytes);
    Ok(bytes)
}

fn encode_pack_kind_metadata_v1(
    pack_checksum: gix_hash::ObjectId,
    kinds: &[gix_object::Kind],
) -> Result<Vec<u8>, PackLocatorError> {
    validate_kind_metadata_checksum(pack_checksum)?;
    let object_count = u64::try_from(kinds.len()).map_err(|_| PackLocatorError::Overflow {
        path: PathBuf::from("pack kind metadata"),
    })?;
    let capacity = usize::try_from(pack_kind_metadata_size(object_count).ok_or_else(|| {
        PackLocatorError::Overflow {
            path: PathBuf::from("pack kind metadata"),
        }
    })?)
    .map_err(|_| PackLocatorError::Overflow {
        path: PathBuf::from("pack kind metadata"),
    })?;
    let mut bytes = Vec::with_capacity(capacity);
    encode_kind_metadata_header(
        &mut bytes,
        KIND_METADATA_VERSION,
        object_count,
        pack_checksum,
    );
    for kind in kinds {
        bytes.push(kind_code(*kind));
    }
    append_kind_metadata_digest(&mut bytes);
    Ok(bytes)
}

fn validate_kind_metadata_checksum(
    pack_checksum: gix_hash::ObjectId,
) -> Result<(), PackLocatorError> {
    if pack_checksum.as_bytes().len() != SHA1_LEN {
        return Err(PackLocatorError::InvalidKindMetadata {
            reason: "kind metadata supports only SHA-1 pack checksums".to_owned(),
        });
    }
    Ok(())
}

fn encode_kind_metadata_header(
    bytes: &mut Vec<u8>,
    version: u32,
    object_count: u64,
    pack_checksum: gix_hash::ObjectId,
) {
    bytes.extend_from_slice(KIND_METADATA_MAGIC);
    bytes.extend_from_slice(&version.to_le_bytes());
    bytes.extend_from_slice(&object_count.to_le_bytes());
    bytes.extend_from_slice(pack_checksum.as_bytes());
}

fn append_kind_metadata_digest(bytes: &mut Vec<u8>) {
    let digest = blake3::hash(bytes);
    bytes.extend_from_slice(digest.as_bytes());
}

/// Decode and bind one kind sidecar to its verified pack locations.
///
/// The returned pairs retain pack-offset order. The sidecar checksum, object
/// count, and Git pack checksum must all agree with the supplied index pair.
pub fn decode_pack_kind_metadata(
    bytes: &[u8],
    locations: PackLocationIter,
) -> Result<Vec<(gix_hash::ObjectId, gix_object::Kind)>, PackLocatorError> {
    decode_pack_kind_metadata_iter(bytes, locations)?.collect()
}

/// Decode a kind sidecar into a bounded-memory pack-offset iterator.
pub fn decode_pack_kind_metadata_iter(
    bytes: &[u8],
    locations: PackLocationIter,
) -> Result<PackKindMetadataIter, PackLocatorError> {
    let pack_checksum = locations.pack_checksum();
    let object_count = locations.object_count();
    let kinds = decode_pack_kind_metadata_payload(bytes, pack_checksum, object_count)?
        .into_iter()
        .map(|(kind, _)| kind)
        .collect::<Vec<_>>();
    Ok(PackKindMetadataIter {
        locations,
        kinds: kinds.into_iter(),
    })
}

/// Decode object kinds and cross-pack base identities in pack-offset order.
pub fn decode_pack_kind_metadata_with_external_deltas(
    bytes: &[u8],
    locations: PackLocationIter,
) -> Result<
    Vec<(
        gix_hash::ObjectId,
        gix_object::Kind,
        Option<gix_hash::ObjectId>,
    )>,
    PackLocatorError,
> {
    let pack_checksum = locations.pack_checksum();
    let object_count = locations.object_count();
    let metadata = decode_pack_kind_metadata_payload(bytes, pack_checksum, object_count)?;
    locations
        .zip(metadata)
        .map(|(location, (kind, external_delta_base))| {
            location.and_then(|location| {
                if external_delta_base == Some(location.oid) {
                    return Err(PackLocatorError::InvalidKindMetadata {
                        reason: format!(
                            "object {} uses itself as an external delta base",
                            location.oid
                        ),
                    });
                }
                Ok((location.oid, kind, external_delta_base))
            })
        })
        .collect()
}

/// Decode sidecar records in increasing pack-offset order.
pub fn decode_pack_kind_metadata_records(
    bytes: &[u8],
    pack_checksum: gix_hash::ObjectId,
    object_count: u64,
) -> Result<Vec<(gix_object::Kind, Option<gix_hash::ObjectId>)>, PackLocatorError> {
    decode_pack_kind_metadata_payload(bytes, pack_checksum, object_count)
}

/// Decode only the cross-pack delta bases of one kind sidecar.
///
/// Returns `(position, base)` pairs sorted by unique position, where positions
/// count objects in increasing pack-offset order. The sidecar is validated as
/// completely as [`decode_pack_kind_metadata_records`], but memory scales with
/// the external bases instead of the object count.
pub fn decode_pack_kind_metadata_external_bases(
    bytes: &[u8],
    pack_checksum: gix_hash::ObjectId,
    object_count: u64,
) -> Result<Vec<(u64, gix_hash::ObjectId)>, PackLocatorError> {
    parse_pack_kind_metadata(bytes, pack_checksum, object_count).map(|view| view.external_bases)
}

/// Validate one kind sidecar against a pack checksum and object count.
pub fn validate_pack_kind_metadata(
    bytes: &[u8],
    pack_checksum: gix_hash::ObjectId,
    object_count: u64,
) -> Result<(), PackLocatorError> {
    decode_pack_kind_metadata_payload(bytes, pack_checksum, object_count).map(|_| ())
}

fn decode_pack_kind_metadata_payload(
    bytes: &[u8],
    pack_checksum: gix_hash::ObjectId,
    object_count: u64,
) -> Result<Vec<(gix_object::Kind, Option<gix_hash::ObjectId>)>, PackLocatorError> {
    let view = parse_pack_kind_metadata(bytes, pack_checksum, object_count)?;
    let mut metadata = view
        .kinds
        .iter()
        .map(|code| decode_kind_code(*code).map(|kind| (kind, None)))
        .collect::<Result<Vec<_>, _>>()?;
    for (position, base) in view.external_bases {
        let entry = usize::try_from(position)
            .ok()
            .and_then(|position| metadata.get_mut(position))
            .ok_or_else(|| PackLocatorError::InvalidKindMetadata {
                reason: "external delta object index exceeds object count".to_owned(),
            })?;
        entry.1 = Some(base);
    }
    Ok(metadata)
}

/// A checksummed kind sidecar whose kind codes and external bases are valid.
struct PackKindMetadataView<'a> {
    kinds: &'a [u8],
    /// Sorted by unique position in increasing pack-offset order.
    external_bases: Vec<(u64, gix_hash::ObjectId)>,
}

fn parse_pack_kind_metadata(
    bytes: &[u8],
    pack_checksum: gix_hash::ObjectId,
    object_count: u64,
) -> Result<PackKindMetadataView<'_>, PackLocatorError> {
    if bytes.len() < KIND_METADATA_HEADER_LEN + KIND_METADATA_TRAILER_LEN {
        return Err(PackLocatorError::InvalidKindMetadata {
            reason: "sidecar is truncated".to_owned(),
        });
    }
    if bytes.get(..KIND_METADATA_MAGIC.len()) != Some(KIND_METADATA_MAGIC) {
        return Err(PackLocatorError::InvalidKindMetadata {
            reason: "missing signature".to_owned(),
        });
    }
    let version_start = KIND_METADATA_MAGIC.len();
    let version =
        read_u32_le(bytes, version_start).ok_or_else(|| PackLocatorError::InvalidKindMetadata {
            reason: "truncated version".to_owned(),
        })?;
    if version != KIND_METADATA_VERSION && version != KIND_METADATA_EXTERNAL_BASE_VERSION {
        return Err(PackLocatorError::InvalidKindMetadata {
            reason: format!("unsupported version {version}"),
        });
    }
    let count_start = version_start + 4;
    let encoded_object_count =
        read_u64_le(bytes, count_start).ok_or_else(|| PackLocatorError::InvalidKindMetadata {
            reason: "truncated object count".to_owned(),
        })?;
    if encoded_object_count != object_count {
        return Err(PackLocatorError::InvalidKindMetadata {
            reason: format!(
                "object count {} does not match expected {object_count}",
                encoded_object_count
            ),
        });
    }
    let object_count =
        usize::try_from(object_count).map_err(|_| PackLocatorError::InvalidKindMetadata {
            reason: "object count does not fit in usize".to_owned(),
        })?;
    let checksum_start = count_start + 8;
    let checksum_end = checksum_start + SHA1_LEN;
    if bytes.get(checksum_start..checksum_end) != Some(pack_checksum.as_bytes()) {
        return Err(PackLocatorError::InvalidKindMetadata {
            reason: "pack checksum does not match expected checksum".to_owned(),
        });
    }
    let digest_start = bytes.len() - KIND_METADATA_TRAILER_LEN;
    if blake3::hash(&bytes[..digest_start]).as_bytes() != &bytes[digest_start..] {
        return Err(PackLocatorError::InvalidKindMetadata {
            reason: "sidecar checksum mismatch".to_owned(),
        });
    }
    let kind_start = checksum_end;
    let kind_end = kind_start.checked_add(object_count).ok_or_else(|| {
        PackLocatorError::InvalidKindMetadata {
            reason: "kind payload length overflowed".to_owned(),
        }
    })?;
    let kind_bytes =
        bytes
            .get(kind_start..kind_end)
            .ok_or_else(|| PackLocatorError::InvalidKindMetadata {
                reason: "kind payload is truncated".to_owned(),
            })?;
    // Validate codes in place: per-object records would make external-base
    // readers allocate memory proportional to the whole pack.
    for code in kind_bytes {
        decode_kind_code(*code)?;
    }
    if version == KIND_METADATA_VERSION {
        if kind_end != digest_start {
            return Err(PackLocatorError::InvalidKindMetadata {
                reason: "version 1 sidecar has trailing payload".to_owned(),
            });
        }
        return Ok(PackKindMetadataView {
            kinds: kind_bytes,
            external_bases: Vec::new(),
        });
    }

    let external_count =
        read_u64_le(bytes, kind_end).ok_or_else(|| PackLocatorError::InvalidKindMetadata {
            reason: "external delta count is truncated".to_owned(),
        })?;
    let external_count =
        usize::try_from(external_count).map_err(|_| PackLocatorError::InvalidKindMetadata {
            reason: "external delta count does not fit in memory".to_owned(),
        })?;
    if external_count > object_count {
        return Err(PackLocatorError::InvalidKindMetadata {
            reason: "external delta count exceeds object count".to_owned(),
        });
    }
    let records_start = kind_end + KIND_METADATA_EXTERNAL_COUNT_LEN;
    let records_len = external_count
        .checked_mul(KIND_METADATA_EXTERNAL_ENTRY_LEN)
        .ok_or_else(|| PackLocatorError::InvalidKindMetadata {
            reason: "external delta payload length overflowed".to_owned(),
        })?;
    if records_start.checked_add(records_len) != Some(digest_start) {
        return Err(PackLocatorError::InvalidKindMetadata {
            reason: "external delta payload length does not match its count".to_owned(),
        });
    }
    let mut external_bases = Vec::with_capacity(external_count);
    for record in bytes[records_start..digest_start]
        .as_chunks::<KIND_METADATA_EXTERNAL_ENTRY_LEN>()
        .0
    {
        let index =
            read_u64_le(record, 0).ok_or_else(|| PackLocatorError::InvalidKindMetadata {
                reason: "external delta object index is truncated".to_owned(),
            })?;
        if index >= object_count as u64 {
            return Err(PackLocatorError::InvalidKindMetadata {
                reason: "external delta object index exceeds object count".to_owned(),
            });
        }
        let base = <[u8; SHA1_LEN]>::try_from(&record[8..]).map_err(|_| {
            PackLocatorError::InvalidKindMetadata {
                reason: "external delta base identity is truncated".to_owned(),
            }
        })?;
        external_bases.push((index, gix_hash::ObjectId::from(base)));
    }
    external_bases.sort_unstable_by_key(|(index, _)| *index);
    if external_bases.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return Err(PackLocatorError::InvalidKindMetadata {
            reason: "external delta object index is duplicated".to_owned(),
        });
    }
    Ok(PackKindMetadataView {
        kinds: kind_bytes,
        external_bases,
    })
}

/// Iterator over object IDs and kinds in increasing pack-offset order.
pub struct PackKindMetadataIter {
    locations: PackLocationIter,
    kinds: std::vec::IntoIter<gix_object::Kind>,
}

impl Iterator for PackKindMetadataIter {
    type Item = Result<(gix_hash::ObjectId, gix_object::Kind), PackLocatorError>;

    fn next(&mut self) -> Option<Self::Item> {
        let kind = self.kinds.next()?;
        let location = self.locations.next()?;
        Some(location.map(|location| (location.oid, kind)))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.kinds.size_hint()
    }
}

impl ExactSizeIterator for PackKindMetadataIter {}

fn kind_code(kind: gix_object::Kind) -> u8 {
    match kind {
        gix_object::Kind::Commit => 1,
        gix_object::Kind::Tree => 2,
        gix_object::Kind::Blob => 3,
        gix_object::Kind::Tag => 4,
    }
}

fn decode_kind_code(code: u8) -> Result<gix_object::Kind, PackLocatorError> {
    match code {
        1 => Ok(gix_object::Kind::Commit),
        2 => Ok(gix_object::Kind::Tree),
        3 => Ok(gix_object::Kind::Blob),
        4 => Ok(gix_object::Kind::Tag),
        other => Err(PackLocatorError::InvalidKindMetadata {
            reason: format!("unsupported object kind code {other}"),
        }),
    }
}

fn read_u32_le(bytes: &[u8], start: usize) -> Option<u32> {
    bytes
        .get(start..start.checked_add(4)?)
        .and_then(|value| value.try_into().ok())
        .map(u32::from_le_bytes)
}

fn read_u64_le(bytes: &[u8], start: usize) -> Option<u64> {
    bytes
        .get(start..start.checked_add(8)?)
        .and_then(|value| value.try_into().ok())
        .map(u64::from_le_bytes)
}

/// Write a standard Git reverse index using only one `u32` per object.
///
/// An existing byte-identical index is retained so repeated generation remains portable.
pub fn write_pack_reverse_index(idx_path: &Path, rev_path: &Path) -> Result<(), PackLocatorError> {
    let index = open_index(idx_path)?;
    let mut positions: Vec<u32> = (0..index.num_objects()).collect();
    positions.sort_unstable_by_key(|position| index.pack_offset_at_index(*position));
    let mut previous = None;
    for position in &positions {
        let offset = index.pack_offset_at_index(*position);
        if offset < PACK_HEADER_LEN {
            return Err(PackLocatorError::InvalidOffset {
                path: idx_path.to_owned(),
                offset,
                pack_data_end: u64::MAX,
            });
        }
        if previous == Some(offset) {
            return Err(PackLocatorError::DuplicateOffset {
                path: idx_path.to_owned(),
                offset,
            });
        }
        previous = Some(offset);
    }

    let parent = rev_path.parent().unwrap_or_else(|| Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|source| {
        PackLocatorError::ReverseIndexIo {
            path: rev_path.to_owned(),
            source,
        }
    })?;
    {
        let mut writer = BufWriter::new(temp.as_file_mut());
        let mut checksum = Sha1::new();
        write_hashed(&mut writer, &mut checksum, b"RIDX", rev_path)?;
        write_hashed(&mut writer, &mut checksum, &1_u32.to_be_bytes(), rev_path)?;
        write_hashed(&mut writer, &mut checksum, &1_u32.to_be_bytes(), rev_path)?;
        for position in positions {
            write_hashed(
                &mut writer,
                &mut checksum,
                &position.to_be_bytes(),
                rev_path,
            )?;
        }
        write_hashed(
            &mut writer,
            &mut checksum,
            index.pack_checksum().as_bytes(),
            rev_path,
        )?;
        writer.write_all(&checksum.finalize()).map_err(|source| {
            PackLocatorError::ReverseIndexIo {
                path: rev_path.to_owned(),
                source,
            }
        })?;
        writer
            .flush()
            .map_err(|source| PackLocatorError::ReverseIndexIo {
                path: rev_path.to_owned(),
                source,
            })?;
    }
    if files_are_identical(rev_path, temp.path()).map_err(|source| {
        PackLocatorError::ReverseIndexIo {
            path: rev_path.to_owned(),
            source,
        }
    })? {
        return Ok(());
    }
    temp.persist(rev_path)
        .map_err(|error| PackLocatorError::ReverseIndexIo {
            path: rev_path.to_owned(),
            source: error.error,
        })?;
    Ok(())
}

fn files_are_identical(existing_path: &Path, generated_path: &Path) -> std::io::Result<bool> {
    let existing = match File::open(existing_path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    let generated = File::open(generated_path)?;
    let len = existing.metadata()?.len();
    if len != generated.metadata()?.len() {
        return Ok(false);
    }

    let mut existing = BufReader::new(existing);
    let mut generated = BufReader::new(generated);
    let mut existing_chunk = [0_u8; 64 * 1024];
    let mut generated_chunk = [0_u8; 64 * 1024];
    let mut remaining = len;
    while remaining > 0 {
        let chunk_len = existing_chunk
            .len()
            .min(usize::try_from(remaining).unwrap_or(usize::MAX));
        existing.read_exact(&mut existing_chunk[..chunk_len])?;
        generated.read_exact(&mut generated_chunk[..chunk_len])?;
        if existing_chunk[..chunk_len] != generated_chunk[..chunk_len] {
            return Ok(false);
        }
        remaining -= chunk_len as u64;
    }
    Ok(true)
}

fn open_index(idx_path: &Path) -> Result<gix_pack::index::File, PackLocatorError> {
    let index = gix_pack::index::File::at(idx_path, gix_hash::Kind::Sha1).map_err(|source| {
        PackLocatorError::IndexOpen {
            path: idx_path.to_owned(),
            source,
        }
    })?;
    let mut progress = gix_features::progress::Discard;
    index
        .verify_checksum(&mut progress, &AtomicBool::new(false))
        .map_err(|source| PackLocatorError::IndexChecksum {
            path: idx_path.to_owned(),
            source,
        })?;
    if index.version() != gix_pack::index::Version::V2 {
        return Err(PackLocatorError::UnsupportedIndexVersion {
            path: idx_path.to_owned(),
            version: index.version(),
        });
    }
    Ok(index)
}

fn validate_reverse(
    index: &gix_pack::index::File,
    idx_path: &Path,
    rev_path: &Path,
    bytes: &[u8],
    object_count: u32,
    pack_data_end: u64,
) -> Result<(), PackLocatorError> {
    let table_len = usize::try_from(object_count)
        .ok()
        .and_then(|count| count.checked_mul(REVERSE_ENTRY_LEN))
        .ok_or_else(|| PackLocatorError::Overflow {
            path: rev_path.to_owned(),
        })?;
    let expected_len = REVERSE_HEADER_LEN
        .checked_add(table_len)
        .and_then(|len| len.checked_add(REVERSE_TRAILER_LEN))
        .ok_or_else(|| PackLocatorError::Overflow {
            path: rev_path.to_owned(),
        })?;
    if bytes.len() != expected_len {
        return Err(invalid_reverse(
            rev_path,
            format!(
                "length {} does not match expected {expected_len}",
                bytes.len()
            ),
        ));
    }
    if bytes.get(..4) != Some(b"RIDX") {
        return Err(invalid_reverse(rev_path, "missing RIDX signature"));
    }
    if read_u32(bytes, 4, rev_path)? != 1 {
        return Err(invalid_reverse(rev_path, "unsupported version"));
    }
    if read_u32(bytes, 8, rev_path)? != 1 {
        return Err(invalid_reverse(rev_path, "unsupported hash identifier"));
    }

    let checksum_start = expected_len - SHA1_LEN;
    let computed = Sha1::digest(&bytes[..checksum_start]);
    if computed.as_slice() != &bytes[checksum_start..] {
        return Err(PackLocatorError::ReverseIndexChecksum {
            path: rev_path.to_owned(),
        });
    }
    let pack_checksum_start = checksum_start - SHA1_LEN;
    if index.pack_checksum().as_bytes() != &bytes[pack_checksum_start..checksum_start] {
        return Err(invalid_reverse(
            rev_path,
            "pack checksum does not match index",
        ));
    }

    let bitset_len = usize::try_from(object_count)
        .ok()
        .and_then(|count| count.checked_add(7))
        .map(|count| count / 8)
        .ok_or_else(|| PackLocatorError::Overflow {
            path: rev_path.to_owned(),
        })?;
    let mut seen = vec![0_u8; bitset_len];
    let mut previous_offset = None;
    for reverse_position in 0..object_count {
        let index_position = reverse_position_at(bytes, reverse_position, rev_path)?;
        if index_position >= object_count {
            return Err(invalid_reverse(
                rev_path,
                "object position is outside the index",
            ));
        }
        let byte = (index_position / 8) as usize;
        let mask = 1_u8 << (index_position % 8);
        if seen[byte] & mask != 0 {
            return Err(invalid_reverse(
                rev_path,
                "object positions are not a complete permutation",
            ));
        }
        seen[byte] |= mask;

        let offset = index.pack_offset_at_index(index_position);
        if offset < PACK_HEADER_LEN || offset >= pack_data_end {
            return Err(PackLocatorError::InvalidOffset {
                path: idx_path.to_owned(),
                offset,
                pack_data_end,
            });
        }
        if previous_offset.is_some_and(|previous| previous >= offset) {
            return Err(if previous_offset == Some(offset) {
                PackLocatorError::DuplicateOffset {
                    path: idx_path.to_owned(),
                    offset,
                }
            } else {
                invalid_reverse(rev_path, "object positions are not in pack-offset order")
            });
        }
        let oid = index.oid_at_index(index_position).to_owned();
        if index.crc32_at_index(index_position).is_none() {
            return Err(PackLocatorError::MissingCrc {
                path: idx_path.to_owned(),
                oid,
            });
        }
        previous_offset = Some(offset);
    }
    Ok(())
}

fn reverse_position_at(
    bytes: &[u8],
    reverse_position: u32,
    rev_path: &Path,
) -> Result<u32, PackLocatorError> {
    let start = usize::try_from(reverse_position)
        .ok()
        .and_then(|position| position.checked_mul(REVERSE_ENTRY_LEN))
        .and_then(|offset| REVERSE_HEADER_LEN.checked_add(offset))
        .ok_or_else(|| PackLocatorError::Overflow {
            path: rev_path.to_owned(),
        })?;
    read_u32(bytes, start, rev_path)
}

fn read_u32(bytes: &[u8], start: usize, path: &Path) -> Result<u32, PackLocatorError> {
    let end = start
        .checked_add(REVERSE_ENTRY_LEN)
        .ok_or_else(|| PackLocatorError::Overflow {
            path: path.to_owned(),
        })?;
    let value = bytes
        .get(start..end)
        .and_then(|value| value.try_into().ok())
        .ok_or_else(|| invalid_reverse(path, "truncated u32 field"))?;
    Ok(u32::from_be_bytes(value))
}

fn write_hashed(
    writer: &mut impl Write,
    checksum: &mut Sha1,
    bytes: &[u8],
    path: &Path,
) -> Result<(), PackLocatorError> {
    writer
        .write_all(bytes)
        .map_err(|source| PackLocatorError::ReverseIndexIo {
            path: path.to_owned(),
            source,
        })?;
    checksum.update(bytes);
    Ok(())
}

fn invalid_reverse(path: &Path, reason: impl Into<String>) -> PackLocatorError {
    PackLocatorError::InvalidReverseIndex {
        path: path.to_owned(),
        reason: reason.into(),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    use sha1::{Digest, Sha1};

    use super::{
        KIND_METADATA_EXTERNAL_ENTRY_LEN, KIND_METADATA_TRAILER_LEN, PackLocationIter,
        PackLocatorError, decode_pack_kind_metadata, decode_pack_kind_metadata_external_bases,
        decode_pack_kind_metadata_with_external_deltas, encode_pack_kind_metadata,
        encode_pack_kind_metadata_with_external_deltas, max_pack_index_size,
        max_pack_kind_metadata_external_bases, max_pack_kind_metadata_size,
        pack_kind_metadata_size, pack_reverse_index_size, write_pack_reverse_index,
    };

    struct PackFixture {
        _temp: tempfile::TempDir,
        pack: PathBuf,
        idx: PathBuf,
        rev: PathBuf,
    }

    impl PackFixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().expect("temporary pack fixture");
            let git_dir = temp.path().join("repo.git");
            git(&["init", "--bare", path_str(&git_dir)], None);
            let first = hash_object(&git_dir, b"first object\n");
            let second = hash_object(&git_dir, b"second object with more bytes\n");
            let third = hash_object(
                &git_dir,
                b"third object with still more bytes than second\n",
            );
            let object_list = format!("{first}\n{second}\n{third}\n");
            let base = temp.path().join("fixture");
            let output = git(
                &[
                    "--git-dir",
                    path_str(&git_dir),
                    "pack-objects",
                    "--index-version=2",
                    path_str(&base),
                ],
                Some(object_list.as_bytes()),
            );
            let pack_hash = String::from_utf8(output)
                .expect("pack hash is UTF-8")
                .trim()
                .to_owned();
            let pack = temp.path().join(format!("fixture-{pack_hash}.pack"));
            let idx = temp.path().join("fixture.idx");
            git(&["index-pack", "-o", path_str(&idx), path_str(&pack)], None);
            let rev = idx.with_extension("rev");
            write_pack_reverse_index(&idx, &rev).expect("write reverse index");
            assert!(pack.exists());
            assert!(idx.exists());
            assert!(rev.exists());
            Self {
                _temp: temp,
                pack,
                idx,
                rev,
            }
        }

        fn pack_len(&self) -> u64 {
            fs::metadata(&self.pack).expect("pack metadata").len()
        }
    }

    fn path_str(path: &Path) -> &str {
        path.to_str().expect("test paths are UTF-8")
    }

    fn git(args: &[&str], stdin: Option<&[u8]>) -> Vec<u8> {
        let mut child = Command::new("git")
            .args(args)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn git");
        if let Some(input) = stdin {
            child
                .stdin
                .take()
                .expect("piped stdin")
                .write_all(input)
                .expect("write git stdin");
        }
        let output = child.wait_with_output().expect("wait for git");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    fn hash_object(git_dir: &Path, bytes: &[u8]) -> String {
        String::from_utf8(git(
            &[
                "--git-dir",
                path_str(git_dir),
                "hash-object",
                "-w",
                "--stdin",
            ],
            Some(bytes),
        ))
        .expect("object hash is UTF-8")
        .trim()
        .to_owned()
    }

    #[test]
    fn streamed_locations_cover_the_pack_data_region() {
        let fixture = PackFixture::new();
        let locations = PackLocationIter::open(&fixture.idx, &fixture.rev, fixture.pack_len())
            .expect("open locations")
            .collect::<Result<Vec<_>, _>>()
            .expect("stream locations");

        assert_eq!(locations.len(), 3);
        assert!(
            locations
                .windows(2)
                .all(|pair| { pair[0].pack_offset + pair[0].entry_len == pair[1].pack_offset })
        );
        let last = locations.last().expect("last location");
        assert_eq!(last.pack_offset + last.entry_len, fixture.pack_len() - 20);
    }

    #[test]
    fn sorted_index_oids_match_without_reordering_pack_locations() {
        let fixture = PackFixture::new();
        let mut locations = PackLocationIter::open(&fixture.idx, &fixture.rev, fixture.pack_len())
            .expect("open locations");
        let mut expected = locations
            .by_ref()
            .map(|location| location.expect("stream location").oid)
            .collect::<Vec<_>>();
        expected.sort_unstable();

        assert!(locations.matches_sorted_object_ids(&expected));
        expected.swap(0, 1);
        assert!(!locations.matches_sorted_object_ids(&expected));
    }

    #[test]
    fn generated_reverse_index_is_standard_and_verified() {
        let fixture = PackFixture::new();
        let generated = fixture.rev.with_file_name("generated.rev");

        write_pack_reverse_index(&fixture.idx, &generated).expect("write reverse index");
        let generated_locations =
            PackLocationIter::open(&fixture.idx, &generated, fixture.pack_len())
                .expect("open generated reverse index")
                .collect::<Result<Vec<_>, _>>()
                .expect("stream generated locations");
        let git_locations = PackLocationIter::open(&fixture.idx, &fixture.rev, fixture.pack_len())
            .expect("open git reverse index")
            .collect::<Result<Vec<_>, _>>()
            .expect("stream git locations");
        assert_eq!(generated_locations, git_locations);
    }

    #[test]
    fn pack_kind_metadata_round_trips_in_pack_offset_order() {
        let fixture = PackFixture::new();
        let locations = PackLocationIter::open(&fixture.idx, &fixture.rev, fixture.pack_len())
            .expect("open locations");
        let bytes = encode_pack_kind_metadata(
            locations.pack_checksum(),
            &[
                gix_object::Kind::Blob,
                gix_object::Kind::Tree,
                gix_object::Kind::Commit,
            ],
        )
        .expect("encode kind metadata");

        let decoded = decode_pack_kind_metadata(&bytes, locations).expect("decode kind metadata");

        assert_eq!(decoded.len(), 3);
        assert_eq!(decoded[0].1, gix_object::Kind::Blob);
        assert_eq!(decoded[1].1, gix_object::Kind::Tree);
        assert_eq!(decoded[2].1, gix_object::Kind::Commit);
        assert_eq!(pack_kind_metadata_size(3), Some(bytes.len() as u64));
    }

    #[test]
    fn pack_kind_metadata_marks_external_delta_entries() {
        let fixture = PackFixture::new();
        let locations = PackLocationIter::open(&fixture.idx, &fixture.rev, fixture.pack_len())
            .expect("open locations");
        let bytes = encode_pack_kind_metadata_with_external_deltas(
            locations.pack_checksum(),
            &[
                (gix_object::Kind::Blob, None),
                (
                    gix_object::Kind::Tree,
                    Some(gix_hash::ObjectId::from([0x51; 20])),
                ),
                (gix_object::Kind::Commit, None),
            ],
        )
        .expect("encode kind metadata");

        let decoded = decode_pack_kind_metadata_with_external_deltas(&bytes, locations)
            .expect("decode kind metadata");

        assert_eq!(
            decoded
                .iter()
                .map(|(_, kind, external)| (*kind, *external))
                .collect::<Vec<_>>(),
            vec![
                (gix_object::Kind::Blob, None),
                (
                    gix_object::Kind::Tree,
                    Some(gix_hash::ObjectId::from([0x51; 20])),
                ),
                (gix_object::Kind::Commit, None),
            ]
        );
        assert!(bytes.len() as u64 <= max_pack_kind_metadata_size(3).unwrap());
    }

    #[test]
    fn external_base_decoding_returns_sorted_bases_and_rejects_bad_positions() {
        let checksum = gix_hash::ObjectId::from([0x21; 20]);
        let base = |byte| gix_hash::ObjectId::from([byte; 20]);
        let v1 = encode_pack_kind_metadata(checksum, &[gix_object::Kind::Blob; 3]).unwrap();
        let v2 = encode_pack_kind_metadata_with_external_deltas(
            checksum,
            &[
                (gix_object::Kind::Blob, Some(base(0x51))),
                (gix_object::Kind::Tree, None),
                (gix_object::Kind::Blob, Some(base(0x52))),
            ],
        )
        .unwrap();
        // Rewrite the second record's position, then re-seal the sidecar so
        // only the position check can reject it.
        let reposition = |position: u64| {
            let mut bytes = v2.clone();
            let digest_start = bytes.len() - KIND_METADATA_TRAILER_LEN;
            let record = digest_start - KIND_METADATA_EXTERNAL_ENTRY_LEN;
            bytes[record..record + 8].copy_from_slice(&position.to_le_bytes());
            let digest = blake3::hash(&bytes[..digest_start]);
            bytes[digest_start..].copy_from_slice(digest.as_bytes());
            bytes
        };
        for (name, bytes, expected) in [
            ("v1", v1.clone(), Some(vec![])),
            (
                "v2",
                v2.clone(),
                Some(vec![(0, base(0x51)), (2, base(0x52))]),
            ),
            (
                "unsorted",
                reposition(1),
                Some(vec![(0, base(0x51)), (1, base(0x52))]),
            ),
            ("duplicate", reposition(0), None),
            ("out of range", reposition(3), None),
        ] {
            let decoded = decode_pack_kind_metadata_external_bases(&bytes, checksum, 3).ok();
            assert_eq!(decoded, expected, "{name}");
        }
        assert_eq!(
            [&v1, &v2].map(|bytes| max_pack_kind_metadata_external_bases(bytes.len() as u64, 3)),
            [0, 2]
        );
    }

    #[test]
    fn pack_sidecar_bounds_cover_valid_fixture_files_and_overflow_safely() {
        let fixture = PackFixture::new();
        let object_count = 3;
        assert_eq!(
            pack_reverse_index_size(object_count),
            Some(
                fs::metadata(&fixture.rev)
                    .expect("reverse-index metadata")
                    .len()
            )
        );
        assert!(
            fs::metadata(&fixture.idx)
                .expect("pack-index metadata")
                .len() as u64
                <= max_pack_index_size(object_count).expect("pack-index bound")
        );
        assert_eq!(max_pack_index_size(u64::MAX), None);
        assert_eq!(pack_reverse_index_size(u64::MAX), None);
        assert_eq!(pack_kind_metadata_size(u64::MAX), None);
        assert_eq!(max_pack_kind_metadata_size(u64::MAX), None);
    }

    #[test]
    fn pack_kind_metadata_rejects_tampering() {
        let fixture = PackFixture::new();
        let locations = PackLocationIter::open(&fixture.idx, &fixture.rev, fixture.pack_len())
            .expect("open locations");
        let mut bytes =
            encode_pack_kind_metadata(locations.pack_checksum(), &[gix_object::Kind::Blob; 3])
                .expect("encode kind metadata");
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;

        let error = decode_pack_kind_metadata(&bytes, locations)
            .expect_err("tampered kind metadata must fail");

        assert!(matches!(
            error,
            PackLocatorError::InvalidKindMetadata { .. }
        ));
    }

    #[test]
    fn pack_length_before_header_and_trailer_is_rejected() {
        let fixture = PackFixture::new();
        let error = PackLocationIter::open(&fixture.idx, &fixture.rev, 31)
            .err()
            .expect("short pack must fail");
        assert!(matches!(error, PackLocatorError::InvalidPackLength { .. }));
    }

    #[test]
    fn reverse_duplicate_position_is_rejected_with_valid_checksum() {
        let fixture = PackFixture::new();
        let mut bytes = fs::read(&fixture.rev).expect("read rev");
        let duplicate = <[u8; 4]>::try_from(&bytes[12..16]).expect("reverse position");
        bytes[16..20].copy_from_slice(&duplicate);
        let checksum_start = bytes.len() - 20;
        let checksum = Sha1::digest(&bytes[..checksum_start]);
        bytes[checksum_start..].copy_from_slice(&checksum);
        let corrupt_rev = fixture.rev.with_file_name("duplicate.rev");
        fs::write(&corrupt_rev, bytes).expect("write corrupt rev");

        let error = PackLocationIter::open(&fixture.idx, &corrupt_rev, fixture.pack_len())
            .err()
            .expect("duplicate reverse position must fail");
        assert!(matches!(
            error,
            PackLocatorError::InvalidReverseIndex { .. }
        ));
    }

    #[test]
    fn reverse_checksum_mismatch_is_rejected() {
        let fixture = PackFixture::new();
        let mut bytes = fs::read(&fixture.rev).expect("read rev");
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        let corrupt_rev = fixture.rev.with_file_name("checksum.rev");
        fs::write(&corrupt_rev, bytes).expect("write corrupt rev");

        let error = PackLocationIter::open(&fixture.idx, &corrupt_rev, fixture.pack_len())
            .err()
            .expect("corrupt reverse checksum must fail");
        assert!(matches!(
            error,
            PackLocatorError::ReverseIndexChecksum { .. }
        ));
    }
}
