//! A client's pack that is stored as it came. Its deltas are applied when needed.

use std::sync::Mutex;

use lru::LruCache;

use super::{changes::Changes, resolve::Link, *};

/// Memory for the objects of the last reads. Git stores the newest version of a file
/// in full and each older one as a delta, but validation starts with the oldest. What
/// such a read builds on its way is what the next ones ask for.
const MAX_RECENT: usize = if cfg!(test) { 64 << 10 } else { 8 << 20 };

/// How many deltas may lie between two trees. Building both is no slower from then on.
const MAX_STEPS: usize = 64;

/// The file that a client sent.
pub(super) struct ClientPack {
    /// Owns the body.
    pub(super) directory: ScratchDirectory,
    pub(super) body: ScratchBody,
    pub(super) size: u64,
    pub(super) checksum: ObjectId,
}

/// A client's pack that preparation stores instead of writing its objects again.
pub(super) struct KeptPack {
    pub(super) pack: ClientPack,
    /// The client's entries in pack order, each with a different object. The objects
    /// follow that the client left out because the repository has them.
    entries: Vec<KeptEntry>,
    received: usize,
    /// For each of the latter, how many deltas the stored object is made of. `None` for
    /// one of which this pack needs a copy.
    stored: Vec<Option<u32>>,
    reader: Mutex<Reader>,
}

pub(super) struct KeptEntry {
    pub(super) oid: ObjectId,
    /// Place and checksum of the entry in the client's pack.
    pub(super) offset: u64,
    pub(super) crc32: u32,
    pub(super) depth: u32,
    /// Size of the object.
    pub(super) size: usize,
    /// The full object, or the delta that turns `base` into it.
    pub(super) inflated: u64,
    pub(super) inflated_size: usize,
    pub(super) base: Option<Link>,
    /// What this version of a directory changes in `base`.
    pub(super) changes: Option<Box<Changes>>,
}

pub(super) struct Reader {
    /// The full objects and the deltas of all entries.
    pub(super) inflated: ScratchFile,
    /// Some of the objects in full. `offsets` has their places by entry.
    pub(super) decoded: ScratchFile,
    pub(super) offsets: HashMap<usize, u64>,
    recent: LruCache<usize, Bytes>,
    recent_bytes: usize,
    /// How many bytes reads can still build and forget. From then on they store what
    /// they build, so that no order of reads builds an object over and over.
    allowance: u64,
}

impl Reader {
    pub(super) fn new(
        inflated: ScratchFile,
        decoded: ScratchFile,
        offsets: HashMap<usize, u64>,
        allowance: u64,
    ) -> Self {
        Self {
            inflated,
            decoded,
            offsets,
            recent: LruCache::unbounded(),
            recent_bytes: 0,
            allowance,
        }
    }

    /// Checks an object that was built or read from a file, and keeps it at hand.
    fn remember(
        &mut self,
        entries: &[KeptEntry],
        index: usize,
        kind: Kind,
        data: Vec<u8>,
    ) -> Result<Bytes> {
        // Bytes that never left memory are still those of the first check.
        let is_checked = self.inflated.is_in_memory() && self.decoded.is_in_memory();
        if !is_checked && object_id(kind, &data) != entries[index].oid {
            return Err(IncomingPackError::Invalid("object identity mismatch"));
        }
        let data = Bytes::from(data);
        self.allowance = self.allowance.saturating_sub(data.len() as u64);
        self.recent_bytes += data.len();
        self.recent.put(index, data.clone());
        while self.recent_bytes > MAX_RECENT
            && let Some((index, data)) = self.recent.pop_lru()
        {
            self.recent_bytes -= data.len();
            let is_delta = entries[index].base.is_some();
            if self.allowance == 0 && is_delta && !self.offsets.contains_key(&index) {
                let offset = self.decoded.seek(SeekFrom::End(0))?;
                self.decoded.write_all(&data)?;
                self.offsets.insert(index, offset);
            }
        }
        Ok(data)
    }
}

impl KeptPack {
    pub(super) fn new(
        pack: ClientPack,
        entries: Vec<KeptEntry>,
        received: usize,
        stored: Vec<Option<u32>>,
        reader: Reader,
    ) -> Self {
        Self {
            pack,
            entries,
            received,
            stored,
            reader: Mutex::new(reader),
        }
    }

    /// The client's entries in pack order.
    pub(super) fn received(&self) -> &[KeptEntry] {
        &self.entries[..self.received]
    }

    /// The objects that the client left out, and that this pack needs a copy of.
    pub(super) fn missing(&self) -> impl Iterator<Item = &KeptEntry> {
        let supplied = self.entries[self.received..].iter().zip(&self.stored);
        supplied.filter_map(|(entry, stored)| stored.is_none().then_some(entry))
    }

    /// Whether this pack leaves an object to the repository, although deltas need it.
    pub(super) fn is_outside(&self, index: usize) -> bool {
        self.stored_depth(index).is_some()
    }

    fn stored_depth(&self, index: usize) -> Option<u32> {
        let supplied = index.checked_sub(self.received)?;
        self.stored.get(supplied).copied().flatten()
    }

    /// The object outside this pack that an entry builds on directly.
    pub(super) fn outside_base(&self, entry: &KeptEntry) -> Option<ObjectId> {
        let base = entry.base?.position();
        self.is_outside(base).then(|| self.entries[base].oid)
    }

    /// How many deltas a read applies for an entry, with those outside this pack.
    pub(super) fn depth(&self, entry: &KeptEntry) -> u32 {
        // Most packs lack nothing, and some have a million objects.
        let mut next = entry.base.filter(|_| !self.stored.is_empty());
        while let Some(base) = next.map(Link::position) {
            if let Some(depth) = self.stored_depth(base) {
                return depth + entry.depth;
            }
            next = self.entries[base].base;
        }
        entry.depth
    }

    /// Tells what turns one tree into another, if the deltas between them do.
    pub(super) fn difference(&self, mut old: usize, mut new: usize) -> Option<Changes> {
        let (mut back, mut forth) = (Vec::new(), Vec::new());
        while old != new {
            if back.len() + forth.len() == MAX_STEPS {
                return None;
            }
            // The deeper one of two different entries is not what both build on.
            let (left, right) = (&self.entries[old], &self.entries[new]);
            if left.depth > right.depth {
                let changes = left.changes.as_ref()?;
                back.push((&*changes.added, &*changes.removed));
                old = left.base?.position();
            } else {
                let changes = right.changes.as_ref()?;
                forth.push((&*changes.removed, &*changes.added));
                new = right.base?.position();
            }
        }
        Some(Changes::along(
            back.into_iter().chain(forth.into_iter().rev()),
        ))
    }

    /// Returns the object of an entry, which is verified since it last left a file.
    pub(super) fn read(&self, mut index: usize, kind: Kind) -> Result<Bytes> {
        let reader = &mut *self
            .reader
            .lock()
            .map_err(|_| io::Error::other(ScratchError::Poisoned))?;
        let mut deltas = Vec::new();
        let mut data = loop {
            if let Some(data) = reader.recent.get(&index) {
                break data.clone();
            }
            let entry = &self.entries[index];
            let data = match (reader.offsets.get(&index), entry.base) {
                (Some(offset), _) => read_region(&mut reader.decoded, *offset, entry.size)?,
                (None, None) => read_region(&mut reader.inflated, entry.inflated, entry.size)?,
                (None, Some(base)) => {
                    deltas.push(index);
                    index = base.position();
                    continue;
                }
            };
            break reader.remember(&self.entries, index, kind, data)?;
        };
        while let Some(index) = deltas.pop() {
            let entry = &self.entries[index];
            let delta = read_region(&mut reader.inflated, entry.inflated, entry.inflated_size)?;
            let object = delta::apply(&data, delta::parse(&delta, entry.size)?, || false)?;
            data = reader.remember(&self.entries, index, kind, object)?;
        }
        Ok(data)
    }
}

#[cfg(test)]
#[path = "kept_tests.rs"]
mod tests;
