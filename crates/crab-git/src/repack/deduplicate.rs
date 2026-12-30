use std::borrow::Borrow;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque, hash_map::Entry};
use std::io::{Read, Seek, SeekFrom, Write};

use gix_hash::ObjectId;
use gix_pack::data::entry::Header;
use sha1::{Digest, Sha1};

use super::{RepackError, RepackSource, io_error};
use crate::incoming_pack::MAX_KEPT_DEPTH;
use crate::pack_locator::{PackIndexEntry, PackLocationIter, PackObjectLocation};

/// A pack that a union reads. Its owner verified the body and the index.
pub(super) trait UnionSource {
    type Index: gix_pack::FileData + Sync;

    /// Names the pack in errors.
    fn id(&self) -> &str;

    /// The length of the complete pack.
    fn size(&self) -> u64;

    fn object_count(&self) -> u64;

    fn locations(&self) -> Result<PackLocationIter<Self::Index>, RepackError>;

    fn body(&self) -> Result<impl Read + Seek, RepackError>;
}

/// What a pack stores for one of its objects.
pub(super) struct StoredObject {
    pub(super) oid: ObjectId,
    /// The kind of an object that is no delta.
    pub(super) kind: Option<gix_object::Kind>,
    /// What a delta builds on.
    pub(super) base: Option<ObjectId>,
    /// The same base, if the pack lacks it.
    pub(super) outside_base: Option<ObjectId>,
}

/// How many deltas of different sources a union chains to each other. When every
/// push changes a file, its newest version ends the chain that a reader follows
/// step by step. A source can bring a longer chain of its own.
pub(super) const UNION_DEPTH: u32 = 8;

/// The sources that supply the objects which their first source does not. The union
/// leaves out an object that has none here.
pub(super) type Suppliers = HashMap<ObjectId, Option<usize>>;

/// What becomes of the pack that a union makes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Use {
    /// Git reads it beside complete packs, which hold every base that it lacks.
    Install,
    /// The repository keeps it, and later merges read it.
    Store,
}

impl Use {
    /// The chain of an encoding that needs no other object of the union.
    fn end(self, encoding: &Encoding) -> Length {
        if encoding.base.is_none() {
            return Length::FULL;
        }
        Length {
            leaves: self == Self::Store,
            deltas: 1,
        }
    }

    /// How many deltas a chain may have that ends in the union.
    fn longest(self) -> u32 {
        match self {
            Self::Install => u32::MAX,
            Self::Store => MAX_KEPT_DEPTH,
        }
    }
}

/// How many deltas lead from an object to a full copy. Chains that end in the union come
/// before all that leave it.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Length {
    leaves: bool,
    deltas: u32,
}

impl Length {
    const FULL: Self = Self {
        leaves: false,
        deltas: 0,
    };
    const SHORT: Self = Self {
        leaves: false,
        deltas: UNION_DEPTH,
    };

    /// The length for a delta of the object.
    fn extended(self) -> Self {
        Self {
            deltas: self.deltas + 1,
            ..self
        }
    }
}

/// The packs of one repository, as Git can use them.
pub(super) struct SplitSources {
    /// Packs that Git reads as they are.
    pub(super) complete: Vec<RepackSource>,
    pub(super) indexes: Vec<PackLocationIter>,
    /// Packs with deltas whose bases only other packs hold.
    pub(super) thin: Vec<RepackSource>,
}

/// How a union of thin packs holds, once each, the objects that no complete pack has.
pub(super) struct ThinUnion {
    pub(super) suppliers: Suppliers,
    /// These objects, and the bases in complete packs that their deltas need.
    pub(super) objects: BTreeSet<ObjectId>,
}

/// What one source stores for an object.
#[derive(Clone, Copy)]
struct Encoding {
    source: usize,
    base: Option<ObjectId>,
}

/// Tell apart the packs that name bases which they lack. Git looks for the base of a
/// delta only in the pack of that delta.
pub(super) fn split_thin(sources: &[RepackSource]) -> Result<SplitSources, RepackError> {
    let mut split = SplitSources {
        complete: Vec::with_capacity(sources.len()),
        indexes: Vec::with_capacity(sources.len()),
        thin: Vec::new(),
    };
    for source in sources {
        let mut is_thin = false;
        let index = visit_entries(source, |object| {
            is_thin |= object.outside_base.is_some();
            Ok(())
        })?;
        if is_thin {
            split.thin.push(source.clone());
        } else {
            split.indexes.push(index);
            split.complete.push(source.clone());
        }
    }
    Ok(split)
}

/// Choose how to join `thin` packs beside others with the indexes `complete`, or return
/// nothing if those hold all their objects.
pub(super) fn thin_union(
    complete: &[impl Borrow<PackLocationIter>],
    thin: &[RepackSource],
) -> Result<Option<ThinUnion>, RepackError> {
    let is_complete = |oid: &ObjectId| {
        let mut indexes = complete.iter().map(Borrow::<PackLocationIter>::borrow);
        indexes.any(|index| index.holds(oid))
    };
    let mut union = Union::read(thin)?;
    // Git has these already. Without them, the deltas that need them build on complete
    // packs, and two thin packs whose objects build on each other form no circle.
    let mut suppliers = Suppliers::new();
    union.first.retain(|oid, _| {
        let is_known = is_complete(oid);
        if is_known {
            suppliers.insert(*oid, None);
        }
        !is_known
    });
    union
        .repeated
        .retain(|oid, _| union.first.contains_key(oid));
    if union.first.is_empty() {
        return Ok(None);
    }
    let invalid = |reason: &str| RepackError::SourceIntegrity {
        pack_id: "thin-packs".to_owned(),
        reason: reason.to_owned(),
    };
    let chosen = union
        .suppliers(Use::Install)
        .map_err(|_| invalid("some objects are only deltas of each other"))?;
    let mut objects = union.outside_bases(&chosen).collect::<BTreeSet<_>>();
    if !objects.iter().all(is_complete) {
        return Err(invalid("the base of a delta is in no pack"));
    }
    objects.extend(union.first.keys());
    suppliers.extend(chosen);
    Ok(Some(ThinUnion { suppliers, objects }))
}

/// Visit what `source` stores, in the order of its entries.
pub(super) fn visit_entries<S: UnionSource>(
    source: &S,
    mut visit: impl FnMut(StoredObject) -> Result<(), RepackError>,
) -> Result<PackLocationIter<S::Index>, RepackError> {
    let mut index = source.locations()?;
    let locations = index.by_ref().collect::<Result<Vec<_>, _>>()?;
    for entry in entry_headers(source.id(), source.body()?, &locations) {
        let (location, header) = entry?;
        let base = match header {
            Header::OfsDelta { base_distance } => {
                Some(offset_base(source, &locations, location, base_distance)?)
            }
            Header::RefDelta { base_id } => Some(base_id),
            _ => None,
        };
        visit(StoredObject {
            oid: location.oid,
            kind: header.as_kind(),
            base,
            outside_base: base.filter(|base| !index.holds(base)),
        })?;
    }
    Ok(index)
}

/// The objects of all sources, before one encoding is chosen for each of them.
///
/// A push stores a delta only if the chain below it is short. No merge may make that chain
/// longer, or it would grow with each push until nobody can read the object. A base that
/// only other sources hold can be a delta there, too, and a merge cannot tell of what. So
/// a stored union prefers chains that end in it. An object without one keeps its base if
/// all sources name the same. Otherwise the union needs the object in full.
#[derive(Default)]
pub(super) struct Union {
    first: HashMap<ObjectId, Encoding>,
    /// Further encodings of the objects that several sources hold, in their order.
    repeated: HashMap<ObjectId, Vec<Encoding>>,
}

impl Union {
    pub(super) fn read(sources: &[RepackSource]) -> Result<Self, RepackError> {
        let mut union = Self::default();
        for (position, source) in sources.iter().enumerate() {
            visit_entries(source, |object| {
                union.add(object.oid, position, object.base);
                Ok(())
            })?;
        }
        Ok(union)
    }

    pub(super) fn add(&mut self, oid: ObjectId, source: usize, base: Option<ObjectId>) {
        let encoding = Encoding { source, base };
        match self.first.entry(oid) {
            Entry::Vacant(slot) => {
                slot.insert(encoding);
            }
            Entry::Occupied(_) => self.repeated.entry(oid).or_default().push(encoding),
        }
    }

    /// All objects, in the order of their IDs.
    pub(super) fn objects(&self) -> Vec<ObjectId> {
        let mut objects = self.first.keys().copied().collect::<Vec<_>>();
        objects.sort_unstable();
        objects
    }

    fn encodings(&self) -> impl Iterator<Item = (&ObjectId, &Encoding)> {
        let repeated = self.repeated.iter();
        let repeated =
            repeated.flat_map(|(oid, later)| later.iter().map(move |later| (oid, later)));
        self.first.iter().chain(repeated)
    }

    /// What the sources store for `oid`, in their order.
    fn encodings_of(&self, oid: &ObjectId) -> impl Iterator<Item = &Encoding> {
        let later = self.repeated.get(oid).into_iter().flatten();
        self.first.get(oid).into_iter().chain(later)
    }

    /// The base of an encoding, unless a pack outside of the union holds it.
    fn base(&self, encoding: &Encoding) -> Option<ObjectId> {
        encoding.base.filter(|base| self.first.contains_key(base))
    }

    /// The bases that the chosen encodings need from outside of the union.
    fn outside_bases(&self, suppliers: &Suppliers) -> impl Iterator<Item = ObjectId> {
        self.first.iter().filter_map(move |(oid, first)| {
            let supplier = suppliers.get(oid).copied().flatten();
            let mut repeated = self.repeated.get(oid).into_iter().flatten();
            let encoding = repeated.find(|encoding| Some(encoding.source) == supplier);
            let base = encoding.unwrap_or(first).base;
            base.filter(|base| !self.first.contains_key(base))
        })
    }

    /// The objects that a stored union needs in full to end its chains of deltas, and to
    /// build on at most `outside_bases` objects of other packs.
    pub(super) fn needs_whole(mut self, outside_bases: usize) -> BTreeSet<ObjectId> {
        let mut whole = BTreeSet::new();
        loop {
            let missing = match self.suppliers(Use::Store) {
                Ok(suppliers) => {
                    let bases = self.outside_bases(&suppliers).collect::<BTreeSet<_>>();
                    bases.into_iter().skip(outside_bases).collect()
                }
                Err(missing) => missing,
            };
            if missing.is_empty() {
                return whole;
            }
            for oid in missing {
                self.add(oid, usize::MAX, None);
                whole.insert(oid);
            }
        }
    }

    /// Choose where the first encoding of an object would close a circle of deltas, lead
    /// out of a stored union or make a chain too long. Fails with the objects that the
    /// union needs in full. It needs no others once a further source has these.
    ///
    /// The first source of an object wins otherwise. A push can bring the version that
    /// it changed in full, so that rule alone chains such pushes to the first.
    pub(super) fn suppliers(&self, purpose: Use) -> Result<Suppliers, Vec<ObjectId>> {
        let mut children = HashMap::<_, Vec<_>>::new();
        let mut pending = VecDeque::new();
        for (oid, encoding) in &self.first {
            match self.base(encoding) {
                Some(base) => children.entry(base).or_default().push(*oid),
                None => pending.push_back((*oid, purpose.end(encoding))),
            }
        }
        // Equal unions have equal results, whatever the order of a map.
        pending.make_contiguous().sort_unstable();
        let mut shortest = None;
        // Objects whose whole chain is the shortest one, with its length.
        let mut shortened = HashMap::new();
        let mut suppliers = Suppliers::new();
        while let Some((oid, mut length)) = pending.pop_front() {
            let has_choice = length > Length::SHORT && !self.repeated.is_empty();
            if has_choice || !length.leaves && length.deltas > purpose.longest() {
                let shortest = match &shortest {
                    Some(shortest) => shortest,
                    None => shortest.insert(self.shortest_chains(purpose)?),
                };
                self.shorten(oid, purpose, shortest, &mut shortened, &mut suppliers);
            }
            if let Some(shortened) = shortened.get(&oid) {
                length = *shortened;
            }
            let mut children = children.remove(&oid).unwrap_or_default();
            children.sort_unstable();
            pending.extend(children.into_iter().map(|child| (child, length.extended())));
        }
        // What is left builds on a circle, or is part of one.
        let mut left = children.into_values().flatten().collect::<Vec<_>>();
        if !left.is_empty() {
            left.sort_unstable();
            let shortest = match shortest {
                Some(shortest) => shortest,
                None => self.shortest_chains(purpose)?,
            };
            for oid in left {
                self.shorten(oid, purpose, &shortest, &mut shortened, &mut suppliers);
            }
        }
        Ok(suppliers)
    }

    /// Find the shortest chain of each object, if every encoding is usable. Fails with the
    /// objects that the union needs in full.
    fn shortest_chains(
        &self,
        purpose: Use,
    ) -> Result<HashMap<ObjectId, Length>, Vec<ObjectId>> {
        let mut chains = Chains {
            deltas: HashMap::new(),
            lengths: HashMap::with_capacity(self.first.len()),
            whole: Vec::new(),
            longest: purpose.longest(),
        };
        let mut ends = Vec::new();
        for (oid, encoding) in self.encodings() {
            match self.base(encoding) {
                Some(base) => chains.deltas.entry(base).or_default().push(*oid),
                None => ends.push((purpose.end(encoding), *oid)),
            }
        }
        ends.sort_unstable();
        let leaving = ends.split_off(ends.partition_point(|(length, _)| !length.leaves));
        chains.grow(ends);
        // Chains can rely on each base of an object that has no end here.
        let has_several = |oid: &&ObjectId| {
            let mut bases = self.encodings_of(oid).map(|encoding| encoding.base);
            let first = bases.next();
            bases.any(|base| Some(base) != first)
        };
        let split = self.repeated.keys().filter(has_several);
        for oid in chains.unknown(split) {
            chains.end_at(oid);
        }
        chains.grow(leaving);
        // What is left has one base, and so leads to a circle.
        for mut oid in chains.unknown(self.first.keys()) {
            let mut passed = HashSet::new();
            while !chains.lengths.contains_key(&oid) && passed.insert(oid) {
                let first = self.first.get(&oid);
                oid = first.and_then(|first| self.base(first)).unwrap_or(oid);
            }
            chains.end_at(oid);
        }
        if chains.whole.is_empty() {
            return Ok(chains.lengths);
        }
        chains.whole.sort_unstable();
        Err(chains.whole)
    }

    /// Take the shortest chain of `oid`. All objects in it change together, so no
    /// chain gets longer by this and none can close a cycle.
    fn shorten(
        &self,
        oid: ObjectId,
        purpose: Use,
        shortest: &HashMap<ObjectId, Length>,
        shortened: &mut HashMap<ObjectId, Length>,
        suppliers: &mut Suppliers,
    ) {
        let mut next = Some(oid);
        while let Some(oid) = next.take() {
            let Some(length) = shortest.get(&oid) else {
                return;
            };
            if shortened.insert(oid, *length).is_some() {
                return;
            }
            for (position, encoding) in self.encodings_of(&oid).enumerate() {
                let base = self.base(encoding);
                let offered = match &base {
                    Some(base) => shortest.get(base).map(|base| base.extended()),
                    None => Some(purpose.end(encoding)),
                };
                if offered == Some(*length) {
                    if position > 0 {
                        suppliers.insert(oid, Some(encoding.source));
                    }
                    next = base;
                    break;
                }
            }
        }
    }
}

/// The shortest chains in a union, as far as they are known.
struct Chains {
    /// The deltas of each object whose own chain is not known yet.
    deltas: HashMap<ObjectId, Vec<ObjectId>>,
    lengths: HashMap<ObjectId, Length>,
    /// The objects that the union needs in full.
    whole: Vec<ObjectId>,
    /// How many deltas a chain may have that ends in the union.
    longest: u32,
}

impl Chains {
    /// Follow the deltas of objects whose chains are known. The shortest come first.
    fn grow(&mut self, known: impl IntoIterator<Item = (Length, ObjectId)>) {
        let mut pending = known.into_iter().collect::<VecDeque<_>>();
        while let Some((mut length, oid)) = pending.pop_front() {
            let Entry::Vacant(slot) = self.lengths.entry(oid) else {
                continue;
            };
            if !length.leaves && length.deltas > self.longest {
                self.whole.push(oid);
                length = Length::FULL;
            }
            slot.insert(length);
            let deltas = self.deltas.remove(&oid).into_iter().flatten();
            pending.extend(deltas.map(|delta| (length.extended(), delta)));
        }
    }

    /// Those of `objects` whose chains are not known, in the order of their IDs.
    fn unknown<'a>(&self, objects: impl Iterator<Item = &'a ObjectId>) -> Vec<ObjectId> {
        let unknown = objects.filter(|oid| !self.lengths.contains_key(*oid));
        let mut unknown = unknown.copied().collect::<Vec<_>>();
        unknown.sort_unstable();
        unknown
    }

    /// End the chain of `oid` with a full copy, unless it is known.
    fn end_at(&mut self, oid: ObjectId) {
        if !self.lengths.contains_key(&oid) {
            self.whole.push(oid);
            self.grow([(Length::FULL, oid)]);
        }
    }
}

// The complete body and paired index are already verified by the owner.
// Dependency discovery must not inflate every historical object's zlib stream.
pub(super) fn entry_headers<'a>(
    pack_id: &'a str,
    mut input: impl Read + Seek + 'a,
    locations: &'a [PackObjectLocation],
) -> impl Iterator<Item = Result<(&'a PackObjectLocation, Header), RepackError>> + 'a {
    let mut current = 0_u64;
    let mut prefix = [0_u8; 64];
    let invalid = move |reason| RepackError::SourceIntegrity {
        pack_id: pack_id.to_owned(),
        reason,
    };
    locations.iter().map(move |location| {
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
    })
}

pub(super) fn write_body(
    sources: &[impl UnionSource],
    output: &mut impl Write,
    sha1: &mut Sha1,
    content: &mut blake3::Hasher,
    suppliers: &Suppliers,
) -> Result<Vec<PackIndexEntry>, RepackError> {
    let mut output = HashedWriter {
        output,
        sha1,
        content,
        written: 12,
    };
    let mut index = Vec::new();
    let mut emitted = HashSet::new();
    let mut buffer = vec![0_u8; 1024 * 1024];
    for (position, source) in sources.iter().enumerate() {
        let is_supplied = |oid: &ObjectId, emitted: &HashSet<ObjectId>| {
            suppliers
                .get(oid)
                .map_or(!emitted.contains(oid), |source| *source == Some(position))
        };
        let locations = source.locations()?;
        if locations.object_count() != source.object_count() {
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
        let mut input = source.body()?;
        input
            .seek(SeekFrom::Start(source.size() - 20))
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
            // The owner proves the chosen dependency graph acyclic and
            // authenticates bases outside the selected inventory.
            let header = relocated_header(source, &locations, location, entry.header)?;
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
            if emit {
                index.push(PackIndexEntry {
                    oid: location.oid,
                    offset,
                    crc32: output_crc.finalize(),
                });
            }
        }
    }
    Ok(index)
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

fn relocated_header(
    source: &impl UnionSource,
    locations: &[PackObjectLocation],
    location: &PackObjectLocation,
    header: Header,
) -> Result<Header, RepackError> {
    match header {
        Header::OfsDelta { base_distance } => Ok(Header::RefDelta {
            base_id: offset_base(source, locations, location, base_distance)?,
        }),
        _ => Ok(header),
    }
}

/// The object that an OFS_DELTA entry builds on.
fn offset_base(
    source: &impl UnionSource,
    locations: &[PackObjectLocation],
    location: &PackObjectLocation,
    distance: u64,
) -> Result<ObjectId, RepackError> {
    let offset = Header::verified_base_pack_offset(location.pack_offset, distance)
        .ok_or_else(|| invalid(source, "OFS_DELTA base distance is invalid"))?;
    let position = locations
        .binary_search_by_key(&offset, |entry| entry.pack_offset)
        .map_err(|_| invalid(source, "OFS_DELTA base is not an indexed entry"))?;
    Ok(locations[position].oid)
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

pub(super) fn invalid(source: &impl UnionSource, reason: impl Into<String>) -> RepackError {
    RepackError::SourceIntegrity {
        pack_id: source.id().to_owned(),
        reason: reason.into(),
    }
}

#[cfg(test)]
#[path = "deduplicate_tests.rs"]
mod tests;
