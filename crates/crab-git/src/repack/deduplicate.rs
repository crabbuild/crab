use std::collections::{BTreeSet, HashMap, HashSet, VecDeque, hash_map::Entry};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

use gix_hash::ObjectId;
use gix_pack::data::entry::Header;
use sha1::{Digest, Sha1};

use super::{RepackError, RepackSource, io_error};
use crate::pack_locator::{PackIndexEntry, PackLocationIter, PackObjectLocation};

/// How many deltas of different sources a union chains to each other. When every
/// push changes a file, its newest version ends the chain that a reader follows
/// step by step. A source can bring a longer chain of its own.
pub(super) const UNION_DEPTH: u32 = 8;

/// Sources that supply an object in place of the first source that holds it.
pub(super) type LaterSources = HashMap<ObjectId, usize>;

pub(super) struct Requirements {
    pub(super) rewrite: bool,
    pub(super) external_bases: BTreeSet<ObjectId>,
    pub(super) later_sources: LaterSources,
}

/// What one source stores for an object.
#[derive(Clone, Copy)]
struct Encoding {
    source: usize,
    base: Option<ObjectId>,
}

pub(super) fn requirements(
    sources: &[RepackSource],
    mut inventory: Option<&mut Vec<ObjectId>>,
) -> Result<Requirements, RepackError> {
    let mut union = Union::default();
    let mut external_bases = BTreeSet::new();
    for (index, source) in sources.iter().enumerate() {
        let locations = source.locations()?;
        let source_objects = locations.sorted_object_ids().collect::<Vec<_>>();
        if let Some(ids) = &mut inventory {
            ids.extend_from_slice(&source_objects);
        }
        let locations = locations.collect::<Result<Vec<_>, _>>()?;
        for entry in entry_headers(&source.canonical_id, &source.path, &locations)? {
            let (location, header) = entry?;
            let base = match header {
                Header::OfsDelta { base_distance } => {
                    let offset =
                        Header::verified_base_pack_offset(location.pack_offset, base_distance)
                            .ok_or_else(|| invalid(source, "OFS_DELTA base distance is invalid"))?;
                    let position = locations
                        .binary_search_by_key(&offset, |entry| entry.pack_offset)
                        .map_err(|_| invalid(source, "OFS_DELTA base is not an indexed entry"))?;
                    Some(locations[position].oid)
                }
                Header::RefDelta { base_id } => {
                    // Native index-pack resolves local REF bases itself. Fetching
                    // their historical bodies would defeat compressed maintenance.
                    if source_objects.binary_search(&base_id).is_err() {
                        external_bases.insert(base_id);
                    }
                    Some(base_id)
                }
                _ => None,
            };
            union.add(
                location.oid,
                Encoding {
                    source: index,
                    base,
                },
            );
        }
    }
    let later_sources = union.later_sources();
    Ok(Requirements {
        rewrite: later_sources.is_none(),
        external_bases,
        later_sources: later_sources.unwrap_or_default(),
    })
}

/// The objects of all sources, before one encoding is chosen for each of them.
#[derive(Default)]
struct Union {
    first: HashMap<ObjectId, Encoding>,
    /// Further encodings of the objects that several sources hold, in their order.
    repeated: HashMap<ObjectId, Vec<Encoding>>,
}

impl Union {
    fn add(&mut self, oid: ObjectId, encoding: Encoding) {
        match self.first.entry(oid) {
            Entry::Vacant(slot) => {
                slot.insert(encoding);
            }
            Entry::Occupied(_) => self.repeated.entry(oid).or_default().push(encoding),
        }
    }

    /// The base of an encoding, unless a pack outside of the union holds it.
    fn base(&self, encoding: &Encoding) -> Option<ObjectId> {
        encoding.base.filter(|base| self.first.contains_key(base))
    }

    /// Choose where the first encoding of an object would make a chain too long.
    /// Returns `None` if the first encodings form a cycle.
    ///
    /// The first source of an object wins otherwise. A thin push brings the version
    /// that it changed in full, so that rule alone chains all pushes to the first.
    fn later_sources(&self) -> Option<LaterSources> {
        let mut children = HashMap::<_, Vec<_>>::new();
        let mut pending = VecDeque::new();
        for (oid, encoding) in &self.first {
            match self.base(encoding) {
                Some(base) => children.entry(base).or_default().push(*oid),
                None => pending.push_back((*oid, 0)),
            }
        }
        // Equal unions have equal results, whatever the order of a map.
        pending.make_contiguous().sort_unstable();
        let mut shortest = None;
        // Objects whose whole chain is the shortest one, with its length.
        let mut shortened = HashMap::new();
        let mut later = LaterSources::new();
        let mut resolved = 0;
        while let Some((oid, mut depth)) = pending.pop_front() {
            resolved += 1;
            if depth > UNION_DEPTH && !self.repeated.is_empty() {
                let shortest = shortest.get_or_insert_with(|| self.shortest_chains());
                self.shorten(oid, shortest, &mut shortened, &mut later);
            }
            if let Some(shortened) = shortened.get(&oid) {
                depth = *shortened;
            }
            let mut children = children.remove(&oid).unwrap_or_default();
            children.sort_unstable();
            pending.extend(children.into_iter().map(|child| (child, depth + 1)));
        }
        (resolved == self.first.len()).then_some(later)
    }

    /// Count the deltas between each object and a full one, if every encoding is
    /// usable. A chain that leaves the union ends there.
    fn shortest_chains(&self) -> HashMap<ObjectId, u32> {
        let mut children = HashMap::<_, Vec<_>>::new();
        let mut depths = HashMap::with_capacity(self.first.len());
        let mut pending = VecDeque::new();
        let repeated = self.repeated.iter();
        let repeated =
            repeated.flat_map(|(oid, later)| later.iter().map(move |later| (oid, later)));
        for (oid, encoding) in self.first.iter().chain(repeated) {
            match self.base(encoding) {
                Some(base) => children.entry(base).or_default().push(*oid),
                None => {
                    if depths.insert(*oid, 0).is_none() {
                        pending.push_back((*oid, 0));
                    }
                }
            }
        }
        while let Some((oid, depth)) = pending.pop_front() {
            for child in children.remove(&oid).into_iter().flatten() {
                if let Entry::Vacant(slot) = depths.entry(child) {
                    slot.insert(depth + 1);
                    pending.push_back((child, depth + 1));
                }
            }
        }
        depths
    }

    /// Take the shortest chain of `oid`. All objects in it change together, so no
    /// chain gets longer by this and none can close a cycle.
    fn shorten(
        &self,
        oid: ObjectId,
        shortest: &HashMap<ObjectId, u32>,
        shortened: &mut HashMap<ObjectId, u32>,
        later: &mut LaterSources,
    ) {
        let mut next = Some(oid);
        while let Some(oid) = next.take() {
            let Some(depth) = shortest.get(&oid) else {
                return;
            };
            if shortened.insert(oid, *depth).is_some() {
                return;
            }
            let first = self.first.get(&oid);
            let repeated = self.repeated.get(&oid).into_iter().flatten();
            for (position, encoding) in first.into_iter().chain(repeated).enumerate() {
                let base = self.base(encoding);
                let length = base.map_or(Some(0), |base| shortest.get(&base).map(|base| base + 1));
                if length == Some(*depth) {
                    if position > 0 {
                        later.insert(oid, encoding.source);
                    }
                    next = base;
                    break;
                }
            }
        }
    }
}

// The complete body and paired index are already verified by the owner.
// Dependency discovery must not inflate every historical object's zlib stream.
pub(super) fn entry_headers<'a>(
    pack_id: &'a str,
    path: &'a Path,
    locations: &'a [PackObjectLocation],
) -> Result<
    impl Iterator<Item = Result<(&'a PackObjectLocation, Header), RepackError>> + 'a,
    RepackError,
> {
    let file = File::open(path).map_err(|error| io_error("open dependency source", error))?;
    let mut input = BufReader::with_capacity(1024 * 1024, file);
    let mut current = 0_u64;
    let mut prefix = [0_u8; 64];
    let invalid = move |reason| RepackError::SourceIntegrity {
        pack_id: pack_id.to_owned(),
        reason,
    };
    Ok(locations.iter().map(move |location| {
        let skip = location
            .pack_offset
            .checked_sub(current)
            .and_then(|value| i64::try_from(value).ok())
            .ok_or_else(|| invalid("dependency entry offsets are invalid".to_owned()))?;
        input
            .seek_relative(skip)
            .map_err(|error| io_error("seek dependency entry header", error))?;
        let length = location.entry_len.min(prefix.len() as u64) as usize;
        input
            .read_exact(&mut prefix[..length])
            .map_err(|error| io_error("read dependency entry header", error))?;
        current = location.pack_offset + length as u64;
        let entry = gix_pack::data::Entry::from_bytes(&prefix[..length], location.pack_offset, 20)
            .map_err(|error| invalid(format!("invalid entry header: {error}")))?;
        if entry.data_offset - location.pack_offset >= location.entry_len {
            return Err(invalid(
                "entry header exceeds its committed range".to_owned(),
            ));
        }
        Ok((location, entry.header))
    }))
}

pub(super) fn write_body(
    sources: &[RepackSource],
    output: &mut impl Write,
    sha1: &mut Sha1,
    content: &mut blake3::Hasher,
    committed: bool,
    later_sources: &LaterSources,
) -> Result<(u64, Option<Vec<PackIndexEntry>>), RepackError> {
    let mut output = HashedWriter {
        output,
        sha1,
        content,
        written: 12,
    };
    let mut index = committed.then(Vec::new);
    let mut emitted = HashSet::new();
    let mut buffer = vec![0_u8; 1024 * 1024];
    for (position, source) in sources.iter().enumerate() {
        let is_supplied = |oid: &ObjectId, emitted: &HashSet<ObjectId>| {
            later_sources
                .get(oid)
                .map_or(!emitted.contains(oid), |later| *later == position)
        };
        let locations =
            PackLocationIter::open(&source.index_path, &source.reverse_index_path, source.size)?;
        if locations.object_count() != source.object_count {
            return Err(invalid(
                source,
                "index object count differs from pack header",
            ));
        }
        let source_objects = locations.sorted_object_ids().collect::<Vec<_>>();
        if source_objects.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(invalid(
                source,
                "source index object IDs are not strictly ordered",
            ));
        }
        // An intact source body moves by one constant offset. Preserve its
        // headers as well as its payloads so OFS links remain valid and compact.
        let preserve_offsets = source_objects.iter().all(|oid| is_supplied(oid, &emitted));
        let checksum = locations.pack_checksum();
        let locations = locations.collect::<Result<Vec<_>, _>>()?;
        if locations
            .first()
            .is_some_and(|entry| entry.pack_offset != 12)
        {
            return Err(invalid(source, "source index omits the first packed entry"));
        }
        let file =
            File::open(&source.path).map_err(|error| io_error("open pack union source", error))?;
        let mut input = BufReader::with_capacity(1024 * 1024, file);
        input
            .seek(SeekFrom::Start(source.size - 20))
            .map_err(|error| io_error("seek pack union checksum", error))?;
        let mut trailer = [0_u8; 20];
        input
            .read_exact(&mut trailer)
            .map_err(|error| io_error("read pack union checksum", error))?;
        if checksum.as_bytes() != trailer {
            return Err(invalid(source, "source index and pack checksums differ"));
        }
        input
            .seek(SeekFrom::Start(12))
            .map_err(|error| io_error("seek pack union body", error))?;
        for location in &locations {
            let prefix_len = location.entry_len.min(64) as usize;
            input
                .read_exact(&mut buffer[..prefix_len])
                .map_err(|error| io_error("read pack union entry header", error))?;
            let entry =
                gix_pack::data::Entry::from_bytes(&buffer[..prefix_len], location.pack_offset, 20)
                    .map_err(|error| invalid(source, format!("invalid entry header: {error}")))?;
            let header_len = entry.data_offset - location.pack_offset;
            if header_len >= location.entry_len || header_len > prefix_len as u64 {
                return Err(invalid(source, "entry header exceeds its committed range"));
            }
            // Ordinary response unions require locally closed sources. The
            // committed owner additionally proves the chosen dependency graph
            // acyclic and authenticates bases outside the selected inventory.
            let header = if committed {
                relocated_header(source, &locations, location, entry.header)?
            } else {
                closed_header(source, &locations, &source_objects, location, entry.header)?
            };
            let emit = is_supplied(&location.oid, &emitted) && emitted.insert(location.oid);
            let mut crc = crc32fast::Hasher::new();
            let mut output_crc = crc32fast::Hasher::new();
            let offset = output.written;
            crc.update(&buffer[..prefix_len]);
            if emit {
                if preserve_offsets {
                    write_entry(&mut output, &mut output_crc, &buffer[..prefix_len])
                        .map_err(|error| io_error("write intact pack union entry", error))?;
                } else {
                    let mut encoded = [0_u8; 64];
                    let length = {
                        let mut cursor = std::io::Cursor::new(encoded.as_mut_slice());
                        header
                            .write_to(entry.decompressed_size, &mut cursor)
                            .map_err(|error| io_error("encode pack union entry header", error))?;
                        cursor.position() as usize
                    };
                    write_entry(&mut output, &mut output_crc, &encoded[..length])
                        .and_then(|()| {
                            write_entry(
                                &mut output,
                                &mut output_crc,
                                &buffer[header_len as usize..prefix_len],
                            )
                        })
                        .map_err(|error| io_error("write pack union entry header", error))?;
                }
            }
            let mut remaining = location.entry_len - prefix_len as u64;
            while remaining > 0 {
                let length = remaining.min(buffer.len() as u64) as usize;
                input
                    .read_exact(&mut buffer[..length])
                    .map_err(|error| io_error("read pack union entry body", error))?;
                crc.update(&buffer[..length]);
                if emit {
                    write_entry(&mut output, &mut output_crc, &buffer[..length])
                        .map_err(|error| io_error("write pack union entry body", error))?;
                }
                remaining -= length as u64;
            }
            if crc.finalize() != location.crc32 {
                return Err(invalid(
                    source,
                    "entry CRC does not match its committed index",
                ));
            }
            if emit && let Some(index) = &mut index {
                index.push(PackIndexEntry {
                    oid: location.oid,
                    offset,
                    crc32: output_crc.finalize(),
                });
            }
        }
    }
    Ok((emitted.len() as u64, index))
}

fn write_entry(
    output: &mut impl Write,
    crc: &mut crc32fast::Hasher,
    bytes: &[u8],
) -> std::io::Result<()> {
    output.write_all(bytes)?;
    crc.update(bytes);
    Ok(())
}

fn closed_header(
    source: &RepackSource,
    locations: &[PackObjectLocation],
    source_objects: &[gix_hash::ObjectId],
    location: &PackObjectLocation,
    header: Header,
) -> Result<Header, RepackError> {
    if let Header::RefDelta { base_id } = header
        && source_objects.binary_search(&base_id).is_err()
    {
        return Err(invalid(
            source,
            "overlapping structural union requires self-contained sources",
        ));
    }
    relocated_header(source, locations, location, header)
}

fn relocated_header(
    source: &RepackSource,
    locations: &[PackObjectLocation],
    location: &PackObjectLocation,
    header: Header,
) -> Result<Header, RepackError> {
    match header {
        Header::OfsDelta { base_distance } => {
            let offset = Header::verified_base_pack_offset(location.pack_offset, base_distance)
                .ok_or_else(|| invalid(source, "OFS_DELTA base distance is invalid"))?;
            let position = locations
                .binary_search_by_key(&offset, |entry| entry.pack_offset)
                .map_err(|_| invalid(source, "OFS_DELTA base is not an indexed entry"))?;
            Ok(Header::RefDelta {
                base_id: locations[position].oid,
            })
        }
        _ => Ok(header),
    }
}

struct HashedWriter<'a, W> {
    output: &'a mut W,
    sha1: &'a mut Sha1,
    content: &'a mut blake3::Hasher,
    written: u64,
}

impl<W: Write> Write for HashedWriter<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let count = self.output.write(bytes)?;
        self.written = self
            .written
            .checked_add(count as u64)
            .ok_or_else(|| std::io::Error::other("pack union offset overflow"))?;
        self.sha1.update(&bytes[..count]);
        self.content.update(&bytes[..count]);
        Ok(count)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.output.flush()
    }
}

fn invalid(source: &RepackSource, reason: impl Into<String>) -> RepackError {
    RepackError::SourceIntegrity {
        pack_id: source.canonical_id.clone(),
        reason: reason.into(),
    }
}

#[cfg(test)]
#[path = "deduplicate_tests.rs"]
mod tests;
