//! Decodes the entries of a received pack, each delta soon after its base.

use std::{
    collections::{BTreeSet, HashSet},
    num::NonZeroU32,
    thread,
};

use super::{
    changes::Changes,
    checks::{Checked, Checks, Unchecked},
    kept::{KeptEntry, Reader},
    *,
};

/// Memory for decoded objects whose deltas wait for their turn. An object beyond it
/// moves to the scratch volume, so that long chains of large files need no more.
const MAX_HELD: usize = if cfg!(test) { 64 << 10 } else { 8 << 20 };

/// A pack with this many bytes of full objects and deltas is worth a second thread.
const MIN_SHARED: u64 = if cfg!(test) { 256 << 10 } else { 4 << 20 };

/// One received entry, or an object that the repository supplied as a base.
pub(super) struct Entry {
    pub(super) pack_offset: u64,
    pub(super) crc32: u32,
    /// Where `inflated` has the full object or the delta.
    pub(super) inflated: u64,
    /// Size of the full object or the delta.
    pub(super) size: usize,
    /// The kind of a full object.
    kind: Option<Kind>,
    /// What a delta builds on, once that is known.
    pub(super) base: Option<Link>,
    /// The first delta that builds on this entry, and the next one with the same base.
    child: Option<Link>,
    sibling: Option<Link>,
    pub(super) object: Option<Resolved>,
    /// What this version of a directory changes in `base`.
    changes: Option<Box<Changes>>,
    /// Where `decoded` has the object, if it has it.
    pub(super) decoded: Option<u64>,
}

impl Entry {
    pub(super) fn new(
        pack_offset: u64,
        crc32: u32,
        inflated: u64,
        size: usize,
        kind: Option<Kind>,
    ) -> Self {
        Self {
            pack_offset,
            crc32,
            inflated,
            size,
            kind,
            base: None,
            child: None,
            sibling: None,
            object: None,
            changes: None,
            decoded: None,
        }
    }

    fn resolved(&self) -> Result<Resolved> {
        self.object
            .ok_or(IncomingPackError::Invalid("unresolved entry"))
    }
}

/// Position of an entry, plus one, so that a missing link takes no room.
#[derive(Clone, Copy)]
pub(super) struct Link(NonZeroU32);

impl Link {
    fn to(position: usize) -> Result<Self> {
        let next = u32::try_from(position + 1).ok().and_then(NonZeroU32::new);
        next.map(Self)
            .ok_or(IncomingPackError::Limit("object count"))
    }

    pub(super) fn position(self) -> usize {
        self.0.get() as usize - 1
    }
}

/// How an entry names the object that it builds on.
pub(super) enum Base {
    Entry(Link),
    Oid(ObjectId),
}

/// A decoded object at the end of its delta chain.
#[derive(Clone, Copy)]
pub(super) struct Place {
    entry: usize,
    pub(super) kind: Kind,
    size: usize,
    depth: u32,
    /// Size of all objects in the chain.
    chain: u64,
}

impl Place {
    /// The place of a full object.
    fn full(entry: usize, kind: Kind, size: usize) -> Self {
        Self {
            entry,
            kind,
            size,
            depth: 0,
            chain: size as u64,
        }
    }

    /// The place of an object that builds on this one.
    fn next(&self, entry: usize, size: usize) -> Self {
        Self {
            entry,
            kind: self.kind,
            size,
            depth: self.depth + 1,
            chain: self.chain + size as u64,
        }
    }
}

/// A decoded object whose bytes were checked.
#[derive(Clone, Copy)]
pub(super) struct Resolved {
    pub(super) oid: ObjectId,
    pub(super) size: usize,
    pub(super) depth: u32,
    chain: u64,
    /// The one entry that stands for all with the same object.
    is_first: bool,
}

/// A decoded object that further deltas build on.
struct Held {
    place: Place,
    /// The next one of these deltas.
    delta: Link,
    /// Missing while only `decoded` has the bytes.
    data: Option<Bytes>,
}

type Objects = BTreeMap<ObjectId, IncomingObject>;

pub(super) struct Quarantine<C> {
    pub(super) entries: Vec<Entry>,
    pub(super) inflated: BufWriter<ScratchFile>,
    /// Decoded objects: those of a small pack, the bases that the repository
    /// supplied, and what [`MAX_HELD`] has no room for.
    pub(super) decoded: ScratchFile,
    /// Size of all different objects, and up to which size `decoded` takes them.
    decoded_bytes: u64,
    max_decoded: u64,
    pub(super) objects: Objects,
    /// The deltas whose base has not come up yet. Each links to the next.
    pub(super) waiting: HashMap<ObjectId, Link>,
    /// The chain that is being decoded. Memory has no bytes of its first `moved` objects.
    held: Vec<Held>,
    held_bytes: usize,
    moved: usize,
    /// The longest chain since the last supplied base came.
    deepest: u32,
    /// How the repository stores each supplied base, if the pack may refer to it.
    stored: Vec<Option<Vec<ObjectId>>>,
    findings: Findings,
    limits: ReceiveLimits,
    pub(super) inflated_bytes: u64,
    pub(super) cancelled: C,
}

impl<C: Fn() -> bool> Quarantine<C> {
    pub(super) fn new(directory: &ScratchDirectory, limits: ReceiveLimits, cancelled: C) -> Self {
        Self {
            entries: Vec::new(),
            inflated: BufWriter::with_capacity(64 * 1024, directory.create("inflated")),
            decoded: directory.create("objects"),
            decoded_bytes: 0,
            max_decoded: MAX_DECODED,
            objects: BTreeMap::new(),
            waiting: HashMap::new(),
            held: Vec::new(),
            held_bytes: 0,
            moved: 0,
            deepest: 0,
            stored: Vec::new(),
            findings: Findings::new(),
            limits,
            inflated_bytes: 0,
            cancelled,
        }
    }

    pub(super) fn check(&self) -> Result<()> {
        check(&self.cancelled)
    }

    pub(super) fn charge(&mut self, bytes: u64) -> Result<()> {
        self.inflated_bytes = self
            .inflated_bytes
            .checked_add(bytes)
            .filter(|total| *total <= self.limits.max_inflated_bytes)
            .ok_or(IncomingPackError::Limit("total inflated bytes"))?;
        Ok(())
    }

    /// Finds the entry that starts at an offset of the pack.
    pub(super) fn entry_at(&self, offset: u64) -> Option<Link> {
        let entry = self
            .entries
            .binary_search_by_key(&offset, |entry| entry.pack_offset);
        Link::to(entry.ok()?).ok()
    }

    /// Adds an entry, and a delta also to those of its base.
    pub(super) fn add(&mut self, mut entry: Entry, base: Option<Base>) -> Result<()> {
        let link = Link::to(self.entries.len())?;
        match base {
            Some(Base::Entry(base)) => {
                entry.base = Some(base);
                entry.sibling = self.entries[base.position()].child.replace(link);
            }
            Some(Base::Oid(oid)) => entry.sibling = self.waiting.insert(oid, link),
            None => {}
        }
        self.entries.push(entry);
        Ok(())
    }

    /// Verify the whole authorized set without preparing objects for publication.
    pub(super) fn verify_ids(&mut self, selected: &[ObjectId]) -> Result<()> {
        let invalid = || IncomingPackError::Invalid("unexpected response objects");
        let mut missing: HashSet<_> = selected.iter().copied().collect();
        if missing.len() != selected.len() {
            return Err(invalid());
        }
        // A buffered pack of full objects needs neither a second decoded
        // spool nor a receive graph. A single delta requires the full resolver,
        // including forward references and its depth and work budgets.
        if let Some(bytes) = self.inflated.get_ref().buffered_bytes()
            && self.entries.iter().all(|entry| entry.kind.is_some())
        {
            let mut rest = bytes;
            for entry in &self.entries {
                self.check()?;
                let (data, tail) = rest.split_at_checked(entry.size).ok_or_else(invalid)?;
                let kind = entry.kind.ok_or_else(invalid)?;
                if !missing.remove(&object_id(kind, data)) {
                    return Err(invalid());
                }
                rest = tail;
            }
            if !rest.is_empty() {
                return Err(invalid());
            }
        } else {
            self.decode_all()?;
            if let Some(oid) = self.waiting.keys().next() {
                return Err(IncomingPackError::MissingBase(*oid));
            }
            for oid in self.objects.keys() {
                if !missing.remove(oid) {
                    return Err(invalid());
                }
            }
        }
        // The resolver folds repeated IDs. The caller also checks the raw count.
        if !missing.is_empty() {
            return Err(invalid());
        }
        Ok(())
    }

    /// Decodes every full object with all that builds on it.
    pub(super) fn decode_all(&mut self) -> Result<()> {
        // A delta that waits for its base by ID needs the ID of every object at once.
        if self.inflated_bytes < MIN_SHARED || !self.waiting.is_empty() {
            return self.decode_full(Checks::default());
        }
        thread::scope(|scope| self.decode_full(Checks::shared(scope)?))
    }

    fn decode_full(&mut self, mut checks: Checks) -> Result<()> {
        for index in 0..self.entries.len() {
            let Entry { kind, size, .. } = self.entries[index];
            if let Some(kind) = kind {
                let place = Place::full(index, kind, size);
                let data = self.read(place)?;
                self.decode(place, data, &mut checks)?;
            }
        }
        self.record(checks.finish())
    }

    /// Lists the commits outside the pack that received history continues.
    pub(super) fn continued_commits(&self) -> Vec<ObjectId> {
        let history = self
            .objects
            .values()
            .filter_map(|object| match &object.parsed {
                Parsed::Retained(node) if node.kind != Kind::Tree => Some(node.links()),
                _ => None,
            });
        let commits = history
            .flatten()
            .filter_map(|(oid, kind)| (kind == Kind::Commit).then_some(oid))
            .filter(|oid| !self.objects.contains_key(oid));
        commits.collect::<BTreeSet<_>>().into_iter().collect()
    }

    /// Decodes what builds on an object that the repository has.
    pub(super) fn decode_from(&mut self, oid: ObjectId, base: StoredBase) -> Result<()> {
        let StoredBase {
            object: base,
            chain,
        } = base;
        if base.data.len() > self.limits.max_object_bytes {
            return Err(IncomingPackError::Limit("external base size"));
        }
        self.charge(base.data.len() as u64)?;
        if object_id(base.kind, &base.data) != oid {
            return Err(IncomingPackError::Invalid(
                "external base identity mismatch",
            ));
        }
        let place = Place::full(self.entries.len(), base.kind, base.data.len());
        self.add(Entry::new(0, 0, 0, place.size, Some(base.kind)), None)?;
        // The pack doesn't have these bytes.
        self.spool(place.entry, &base.data)?;
        self.deepest = 0;
        self.decode(place, base.data.into(), &mut Checks::default())?;
        let received = self.deepest as usize;
        self.stored
            .push(chain.filter(|chain| chain.len() + received <= MAX_STORED_DEPTH));
        if let Some(object) = self.objects.get_mut(&oid) {
            object.base = true;
        }
        Ok(())
    }

    /// Whether the received pack can be stored as it came.
    ///
    /// The first `count` entries are the client's, and the last of them ends at `end`.
    /// Other packs would have to work around some entries, so their objects are written
    /// again in full. That can take ten times the room or more.
    pub(super) fn can_keep(&self, count: usize, end: u64) -> bool {
        let max_chain = MAX_KEPT_CHAIN.saturating_mul(self.limits.max_object_bytes as u64);
        let received = &self.entries[..count];
        let ends = received.iter().skip(1).map(|entry| entry.pack_offset);
        received.iter().zip(ends.chain([end])).all(|(entry, end)| {
            // Empty blocks can blow up the smallest object beyond what reads allow.
            let is_padded = end - entry.pack_offset > longest_entry(entry.size as u64);
            // The repository can supply an object as a base, although the pack has it
            // too. Both can then be deltas of each other, which nobody can read from the
            // pack alone. The recorded depths don't show it.
            !is_padded
                && entry.object.is_some_and(|object| {
                    object.is_first && object.depth <= MAX_KEPT_DEPTH && object.chain <= max_chain
                })
        })
    }

    /// Leaves the objects in the client's pack, of which `received` are the entries.
    pub(super) fn keep(self, pack: ClientPack, received: usize) -> Result<(KeptPack, Objects)> {
        let decoded = self.entries.iter().enumerate();
        let decoded = decoded.filter_map(|(index, entry)| Some((index, entry.decoded?)));
        // Twice the size of all objects leaves enough for a repeated read of each.
        let allowance = self.decoded_bytes.saturating_mul(2);
        let inflated = self.inflated.into_inner();
        let inflated = inflated.map_err(io::IntoInnerError::into_error)?;
        let reader = Reader::new(inflated, self.decoded, decoded.collect(), allowance);
        // A client can send an object again, for example with a revert. As a delta of one
        // that itself builds on the object, it would hide the older copy, and a read would
        // go round in a circle.
        let is_received = |oid: &ObjectId| self.objects.get(oid).is_some_and(|object| !object.base);
        let mut outside = 0;
        let stored = self.stored.iter().map(|chain| {
            let chain = chain.as_ref()?;
            let is_usable = outside < MAX_OUTSIDE_BASES && !chain.iter().any(is_received);
            outside += usize::from(is_usable);
            is_usable.then_some(chain.len() as u32)
        });
        let stored = stored.collect::<Vec<_>>();
        let entries = self.entries.into_iter().map(|entry| {
            let object = entry.resolved()?;
            Ok(KeptEntry {
                oid: object.oid,
                offset: entry.pack_offset,
                crc32: entry.crc32,
                depth: object.depth,
                size: object.size,
                inflated: entry.inflated,
                inflated_size: entry.size,
                base: entry.base,
                changes: entry.changes,
            })
        });
        let entries = entries.collect::<Result<_>>()?;
        let pack = KeptPack::new(pack, entries, received, stored, reader);
        Ok((pack, self.objects))
    }

    /// Writes every object in full.
    pub(super) fn spool_all(mut self) -> Result<(ScratchBody, Objects)> {
        let is_left = |entry: &Entry| {
            entry.decoded.is_none() && entry.object.is_some_and(|object| object.is_first)
        };
        if self.entries.iter().any(is_left) {
            // The same work once more needs no further allowance.
            self.inflated_bytes = 0;
            self.max_decoded = u64::MAX;
            self.decode_all()?;
        }
        for entry in &self.entries {
            let object = entry.resolved()?;
            if object.is_first {
                let known = self.objects.get_mut(&object.oid).zip(entry.decoded);
                let (known, offset) = known.ok_or(IncomingPackError::Invalid("lost object"))?;
                known.offset = offset;
            }
        }
        Ok((self.decoded.finish()?, self.objects))
    }

    /// Decodes an object and all that builds on it.
    fn decode(&mut self, root: Place, data: Bytes, checks: &mut Checks) -> Result<()> {
        self.finish(root, data, None, checks)?;
        while let Some(mut base) = self.held.pop() {
            self.check()?;
            self.moved = self.moved.min(self.held.len());
            let data = match base.data.take() {
                Some(data) => {
                    self.held_bytes -= data.len();
                    data
                }
                None => self.read(base.place)?,
            };
            if base.place.depth >= self.limits.max_delta_depth {
                return Err(IncomingPackError::Limit("delta depth"));
            }
            let index = base.delta.position();
            let Entry {
                inflated,
                size,
                sibling,
                ..
            } = self.entries[index];
            let program = read_region(self.inflated.get_mut(), inflated, size)?;
            let program = delta::parse(&program, self.limits.max_object_bytes)?;
            self.charge(program.result_size as u64)?;
            let object = delta::apply(&data, program, &self.cancelled)?;
            let place = base.place.next(index, object.len());
            self.deepest = self.deepest.max(place.depth);
            // The trees of a small pack stay at hand, so nobody needs the changes.
            let is_large = self.decoded_bytes > MAX_DECODED;
            let earlier = (place.kind == Kind::Tree && is_large).then(|| data.clone());
            if let Some(delta) = sibling {
                self.hold(Held {
                    delta,
                    data: Some(data),
                    ..base
                })?;
            }
            self.finish(place, object.into(), earlier, checks)?;
        }
        Ok(())
    }

    /// Has a decoded object checked, and holds it if anything builds on it.
    fn finish(
        &mut self,
        place: Place,
        data: Bytes,
        base: Option<Bytes>,
        checks: &mut Checks,
    ) -> Result<()> {
        if self.entries[place.entry].object.is_none() {
            let data = data.clone();
            self.record(checks.add(Unchecked { place, data, base }))?;
        }
        let Entry { child, object, .. } = self.entries[place.entry];
        let is_first = object.is_some_and(|object| object.is_first);
        if is_first && self.decoded_bytes <= self.max_decoded {
            self.spool(place.entry, &data)?;
        }
        let Some(delta) = child else {
            return Ok(());
        };
        self.hold(Held {
            place,
            delta,
            data: Some(data),
        })
    }

    /// Records what the checks of decoded objects found.
    fn record(&mut self, checked: Vec<Checked>) -> Result<()> {
        for Checked {
            place,
            oid,
            node,
            changes,
        } in checked
        {
            let changes = changes.and_then(|changes| self.findings.admit_changes(changes));
            let is_first = !self.objects.contains_key(&oid);
            if is_first {
                if self.objects.len() >= self.limits.max_objects as usize {
                    return Err(IncomingPackError::Limit(
                        "object count including thin bases",
                    ));
                }
                let object = IncomingObject {
                    oid,
                    kind: place.kind,
                    size: place.size,
                    offset: place.entry as u64,
                    prefix_delta_base: None,
                    verified_data: None,
                    base: false,
                    parsed: match node {
                        None => Parsed::Pending,
                        // Validation compares the changes, and rarely needs the tree.
                        Some(_) if changes.is_some() => Parsed::Dropped,
                        Some(node) => self.findings.admit(node),
                    },
                };
                self.objects.insert(oid, object);
                self.decoded_bytes += place.size as u64;
            }
            let entry = &mut self.entries[place.entry];
            entry.changes = changes;
            entry.object = Some(Resolved {
                oid,
                size: place.size,
                depth: place.depth,
                chain: place.chain,
                is_first,
            });
            if let Some(first) = self.waiting.remove(&oid) {
                self.adopt(place.entry, first)?;
            }
        }
        Ok(())
    }

    /// Adds the deltas that waited for an object to those of its entry.
    fn adopt(&mut self, base: usize, first: Link) -> Result<()> {
        let link = Link::to(base)?;
        let mut last = first;
        loop {
            let delta = &mut self.entries[last.position()];
            delta.base = Some(link);
            match delta.sibling {
                Some(next) => last = next,
                None => break,
            }
        }
        self.entries[last.position()].sibling = self.entries[base].child.replace(first);
        Ok(())
    }

    fn hold(&mut self, held: Held) -> Result<()> {
        self.held_bytes += held.data.as_ref().map_or(0, Bytes::len);
        self.held.push(held);
        // The last one is needed next, and the first one after all others.
        while self.held_bytes > MAX_HELD && self.moved + 1 < self.held.len() {
            let first = &mut self.held[self.moved];
            let entry = first.place.entry;
            if let Some(data) = first.data.take() {
                self.spool(entry, &data)?;
                self.held_bytes -= data.len();
            }
            self.moved += 1;
        }
        Ok(())
    }

    /// Writes an object to `decoded` unless it is there.
    fn spool(&mut self, index: usize, data: &[u8]) -> Result<()> {
        if self.entries[index].decoded.is_none() {
            let offset = self.decoded.seek(SeekFrom::End(0))?;
            self.decoded.write_all(data)?;
            self.entries[index].decoded = Some(offset);
        }
        Ok(())
    }

    /// Reads a full or a spooled object.
    fn read(&mut self, place: Place) -> Result<Bytes> {
        let entry = &self.entries[place.entry];
        let data = match entry.decoded {
            Some(offset) => read_region(&mut self.decoded, offset, place.size)?,
            None => read_region(self.inflated.get_mut(), entry.inflated, entry.size)?,
        };
        Ok(data.into())
    }
}
