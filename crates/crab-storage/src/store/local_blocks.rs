//! Copies of immutable objects on the local disk, for reads that wait for each other.

use std::{
    collections::HashMap,
    fs::File,
    io,
    ops::Range,
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
    time::Duration,
};

use bytes::Bytes;
use futures_util::future::{BoxFuture, try_join_all};
use object_store::{ObjectStore, path::Path};
use tokio::{
    sync::{OnceCell, OwnedSemaphorePermit, Semaphore},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

use super::Store;
use crate::{ReadAdmission, Result, StorageError};

/// A small read brings its neighbours along, because later ones want those.
const BLOCK_BYTES: u64 = 256 * 1024;

/// Each part of a block has a checksum of its own, so that a small read checks little.
const PART_BYTES: usize = 4 * 1024;

/// Longer reads load no blocks. A clone would otherwise replace what small reads need.
const LOADED_BYTES: u64 = 1024 * 1024;

/// Blocks that one request brings at most, for callers that ask for more than they read
/// now.
const LONGEST_LOAD: u64 = 32;

/// Blocks that all loads hold in memory together. A read that finds no room for its
/// own asks the origin for nothing but its range.
const LOADING_BLOCKS: usize = 64;

/// Longest wait of a reader for a load ahead, which has more than it needs.
const LOAD_AHEAD_TIMEOUT: Duration = Duration::from_secs(10);

/// Bounded copies of immutable objects in one local file.
///
/// Attach them to a long-lived service store with [`Store::with_local_blocks`]; clones
/// share them. Only [`Store::range_get_immutable`] and what builds on it use them. A copy
/// proves neither that the origin still has the object nor that anyone may see it. One
/// that is missing or damaged costs a read of the origin and nothing else.
#[derive(Clone)]
pub struct LocalBlocks(Arc<Blocks>);

struct Blocks {
    file: File,
    slots: Mutex<Slots>,
    /// Loads that other readers can still join, by their first block and their length.
    loads: Mutex<HashMap<(Key, u64), Weak<Load>>>,
    loading: Arc<Semaphore>,
    /// Room of its own for what nobody waits for, so that readers keep theirs.
    loading_ahead: Arc<Semaphore>,
}

/// What one request brings, once it is here.
type Load = OnceCell<Bytes>;

/// Names the store, its transport target and the path.
type Object = [u8; 32];

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    object: Object,
    number: u64,
}

struct Slots {
    /// Where the file has each block.
    index: HashMap<Key, usize>,
    /// The block of each slot, or nothing while the slot is empty or written.
    blocks: Vec<Option<Block>>,
    empty: Vec<usize>,
    maximum: usize,
    /// Where the search for the next block to replace goes on.
    hand: usize,
    /// How often bytes of the origin failed a check. No load from before that is kept.
    rejections: u64,
}

struct Block {
    key: Key,
    length: usize,
    checksums: Arc<[u32]>,
    /// Whether anyone read it since the search last came by.
    is_recent: bool,
}

/// What a read needs of one block.
struct Piece {
    slot: usize,
    /// Whole parts that cover the wanted bytes.
    range: Range<usize>,
    checksums: Arc<[u32]>,
}

/// Neighbouring blocks of one object. Only the last one can be short.
struct Loaded {
    first: Key,
    bytes: Bytes,
    /// [`Slots::rejections`] before the read.
    rejections: u64,
}

impl LocalBlocks {
    /// Keep at most `capacity` bytes in `file`, whatever it holds now.
    #[must_use]
    pub fn new(file: File, capacity: u64) -> Self {
        Self(Arc::new(Blocks {
            file,
            slots: Mutex::new(Slots {
                index: HashMap::new(),
                blocks: Vec::new(),
                empty: Vec::new(),
                maximum: usize::try_from(capacity / BLOCK_BYTES).unwrap_or(usize::MAX),
                hand: 0,
                rejections: 0,
            }),
            loads: Mutex::default(),
            loading: Arc::new(Semaphore::new(LOADING_BLOCKS)),
            loading_ahead: Arc::new(Semaphore::new(LOADING_BLOCKS)),
        }))
    }

    /// Bytes that the file can still grow by.
    #[must_use]
    pub fn room(&self) -> u64 {
        let slots = lock(&self.0.slots);
        (slots.maximum - slots.blocks.len()) as u64 * BLOCK_BYTES
    }
}

impl Blocks {
    /// Read `range` from the file if all of it is there and undamaged.
    async fn read(self: &Arc<Self>, object: Object, range: &Range<u64>) -> Option<Bytes> {
        let pieces = lock(&self.slots).find(object, range)?;
        let start = (range.start % PART_BYTES as u64) as usize;
        let wanted = start..start + (range.end - range.start) as usize;
        let blocks = Arc::clone(self);
        let read = tokio::task::spawn_blocking(move || blocks.read_pieces(&pieces, wanted));
        let bytes = read.await.ok().flatten();
        if bytes.is_none() {
            lock(&self.slots).remove(object, range);
        }
        bytes
    }

    fn read_pieces(&self, pieces: &[Piece], wanted: Range<usize>) -> Option<Bytes> {
        let length = pieces.iter().map(|piece| piece.range.len()).sum();
        let mut bytes = vec![0; length];
        let mut rest = bytes.as_mut_slice();
        for Piece {
            slot,
            range,
            checksums,
        } in pieces
        {
            let (piece, later) = rest.split_at_mut(range.len());
            rest = later;
            let offset = *slot as u64 * BLOCK_BYTES + range.start as u64;
            read_exact_at(&self.file, piece, offset).ok()?;
            // Another block can have taken the slot since. The checksums tell that too.
            let expected = &checksums[range.start / PART_BYTES..];
            let mut parts = piece.chunks(PART_BYTES).zip(expected);
            if !parts.all(|(part, expected)| crc32fast::hash(part) == *expected) {
                return None;
            }
        }
        // A cache may keep the answer, and must not hold more than it counts.
        bytes.truncate(wanted.end);
        bytes.drain(..wanted.start);
        bytes.shrink_to_fit();
        Some(bytes.into())
    }

    /// Write blocks on a thread that may block. `held` lives as long as their memory.
    fn keep(self: &Arc<Self>, loaded: Loaded, held: impl Send + 'static) -> JoinHandle<()> {
        let blocks = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            blocks.write(&loaded);
            drop((loaded, held));
        })
    }

    fn write(&self, loaded: &Loaded) {
        let bodies = loaded.bytes.chunks(BLOCK_BYTES as usize);
        for (number, body) in (loaded.first.number..).zip(bodies) {
            let key = Key {
                number,
                ..loaded.first
            };
            let Some(slot) = lock(&self.slots).claim(&key) else {
                continue;
            };
            let written = write_all_at(&self.file, body, slot as u64 * BLOCK_BYTES);
            let block = written.is_ok().then(|| Block {
                key,
                length: body.len(),
                checksums: body.chunks(PART_BYTES).map(crc32fast::hash).collect(),
                is_recent: false,
            });
            lock(&self.slots).fill(slot, block, loaded.rejections);
        }
    }

    /// Join a load that brings `count` blocks from `first` on, or begin one. Tells which
    /// blocks it brings.
    fn load(&self, first: Key, count: u64) -> (Key, u64, Arc<Load>) {
        let mut loads = lock(&self.loads);
        let running = loads.iter().filter_map(|(&(start, length), load)| {
            let is_inside = start.object == first.object
                && start.number <= first.number
                && first.number + count <= start.number + length;
            let load = is_inside.then(|| load.upgrade())??;
            Some((start, length, load))
        });
        if let Some(load) = running.min_by_key(|(_, length, _)| *length) {
            return load;
        }
        loads.retain(|_, load| load.strong_count() > 0);
        let load = Arc::default();
        loads.insert((first, count), Arc::downgrade(&load));
        (first, count, load)
    }
}

impl Slots {
    /// The pieces that hold `range`, if every block of it is here.
    fn find(&mut self, object: Object, range: &Range<u64>) -> Option<Vec<Piece>> {
        let mut pieces = Vec::new();
        for number in touched(range) {
            let slot = *self.index.get(&Key { object, number })?;
            let block = self.blocks.get_mut(slot)?.as_mut()?;
            let offset = number * BLOCK_BYTES;
            let start = range.start.saturating_sub(offset) as usize;
            let end = (range.end - offset).min(BLOCK_BYTES) as usize;
            if end > block.length {
                return None;
            }
            block.is_recent = true;
            pieces.push(Piece {
                slot,
                range: start / PART_BYTES * PART_BYTES
                    ..end.next_multiple_of(PART_BYTES).min(block.length),
                checksums: Arc::clone(&block.checksums),
            });
        }
        Some(pieces)
    }

    /// Whether so many new blocks leave most of the others alone.
    fn has_place_for(&self, count: u64) -> bool {
        count <= self.maximum as u64 / 4
    }

    /// What one request should bring of `count` blocks: all from the first missing one to
    /// the last, unless most between them are here.
    fn missing(&self, first: Key, count: u64) -> Option<(Key, u64)> {
        let numbers = first.number..first.number + count;
        let is_missing = |&number: &u64| !self.index.contains_key(&Key { number, ..first });
        let missing = numbers.filter(is_missing).collect::<Vec<_>>();
        let (number, last) = (*missing.first()?, missing.last()?);
        let count = last + 1 - number;
        let first = Key { number, ..first };
        (2 * missing.len() as u64 >= count).then_some((first, count))
    }

    /// Take a slot for a block that is not here yet. Whoever takes one fills it.
    fn claim(&mut self, key: &Key) -> Option<usize> {
        if self.index.contains_key(key) {
            return None;
        }
        if let Some(slot) = self.empty.pop() {
            return Some(slot);
        }
        if self.blocks.len() < self.maximum {
            self.blocks.push(None);
            return Some(self.blocks.len() - 1);
        }
        // The first round takes the mark off blocks that were read, so the second one
        // finds a block unless other writers own every slot.
        for _ in 0..2 * self.blocks.len() {
            let slot = self.hand;
            self.hand = (slot + 1) % self.blocks.len();
            if let Some(block) = &mut self.blocks[slot]
                && !std::mem::take(&mut block.is_recent)
            {
                self.index.remove(&block.key);
                self.blocks[slot] = None;
                return Some(slot);
            }
        }
        None
    }

    fn fill(&mut self, slot: usize, block: Option<Block>, rejections: u64) {
        match block {
            Some(block)
                if self.rejections == rejections && !self.index.contains_key(&block.key) =>
            {
                self.index.insert(block.key, slot);
                self.blocks[slot] = Some(block);
            }
            _ => self.empty.push(slot),
        }
    }

    fn remove(&mut self, object: Object, range: &Range<u64>) {
        let numbers = touched(range);
        self.index.retain(|key, slot| {
            let is_kept = key.object != object || !numbers.contains(&key.number);
            if !is_kept {
                self.blocks[*slot] = None;
                self.empty.push(*slot);
            }
            is_kept
        });
    }
}

/// Counts what a load asks of the origin, but not its bytes.
///
/// Every reader pays for its own range. The one that happens to load must not be refused
/// because of the neighbours, which others will want.
pub(super) struct LoadAdmission(pub(super) Arc<dyn ReadAdmission>);

#[async_trait::async_trait]
impl ReadAdmission for LoadAdmission {
    fn cancellation(&self) -> &CancellationToken {
        self.0.cancellation()
    }

    async fn request(&self) -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.0.request().await
    }

    async fn bytes(
        &self,
        _bytes: u64,
    ) -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync>> {
        Ok(())
    }

    async fn received(&self, bytes: u64) {
        self.0.received(bytes).await;
    }
}

impl Store {
    /// Answer reads of immutable objects from `blocks` where they have a copy.
    ///
    /// Only paths with a bound transport target take part. CDN routes keep their own
    /// contract, and [`Self::without_cdn_route`] drops the copies for strict origin proofs.
    #[must_use]
    pub fn with_local_blocks(mut self, blocks: LocalBlocks) -> Self {
        // Without room, every load would read neighbours that nobody gets.
        let has_room = lock(&blocks.0.slots).maximum > 0;
        self.local_blocks = has_room.then(|| (blocks, Arc::clone(&self.inner)));
        self
    }

    /// Read `range` of an object whose bytes never change.
    ///
    /// Works like [`Self::range_get`], but a store with [`LocalBlocks`] can answer from a
    /// copy. Verify the bytes, and call [`Self::drop_local_blocks`] if they fail. Never take
    /// an answer as proof that the origin has the object.
    pub fn range_get_immutable<'a>(
        &'a self,
        path: &'a Path,
        range: Range<u64>,
    ) -> BoxFuture<'a, Result<Bytes>> {
        // Boxed like `read_verified`, for the same callers.
        Box::pin(async move {
            if let Some(bytes) = self.retained_range(path, &range).await? {
                return Ok(bytes);
            }
            match self.local_range(path, &range).await? {
                Some(bytes) => Ok(bytes),
                None => self.range_get(path, range).await,
            }
        })
    }

    fn uploaded(&self, path: &Path, bytes: &Bytes) -> Option<(&Arc<Blocks>, Loaded)> {
        let (blocks, _, object) = self.local_copy(path)?;
        let rejections = {
            let slots = lock(&blocks.slots);
            if !slots.has_place_for(bytes.len() as u64 / BLOCK_BYTES) {
                return None;
            }
            slots.rejections
        };
        let loaded = Loaded {
            first: Key { object, number: 0 },
            bytes: bytes.clone(),
            rejections,
        };
        Some((blocks, loaded))
    }

    /// Keep a copy of an immutable body that the origin has just acknowledged at `path`.
    pub async fn retain_local_blocks(&self, path: &Path, bytes: &Bytes) {
        if let Some((blocks, loaded)) = self.uploaded(path, bytes) {
            let _ = blocks.keep(loaded, ()).await;
        }
    }

    pub(super) async fn cache_capsule_blocks(&self, path: &Path, bytes: &Bytes) {
        // A verified small upload can publish its refs without waiting for
        // the disk. Keep large copies under their caller's memory budget.
        if bytes.len() > BLOCK_BYTES as usize {
            return self.retain_local_blocks(path, bytes).await;
        }
        let Some((blocks, mut loaded)) = self.uploaded(path, bytes) else {
            return;
        };
        // Share the read-ahead budget. A slice must not pin a larger allocation
        // after the uploader returns. A missed fill costs a read at most.
        if let Ok(room) = Arc::clone(&blocks.loading_ahead).try_acquire_owned() {
            loaded.bytes = Bytes::copy_from_slice(bytes);
            drop(blocks.keep(loaded, room));
        }
    }

    /// Bring ranges of immutable objects here, before someone reads them in small pieces.
    ///
    /// Such a reader waits for the origin once for every piece that is missing. This takes
    /// one request for each 8 MiB instead. It leaves a few gaps between copies to readers.
    /// Name what matters most first: ranges are left out once they would replace most of
    /// the other copies. The first request that fails or stalls ends all of them. Readers
    /// bring what is missing then, and everything without [`LocalBlocks`].
    pub async fn load_local_blocks(&self, ranges: &[(Path, Range<u64>)]) {
        let Some((LocalBlocks(blocks), origin)) = &self.local_blocks else {
            return;
        };
        let mut loads = Vec::new();
        let mut total = 0;
        for (path, range) in ranges {
            let Some((.., object)) = self.local_copy(path) else {
                continue;
            };
            let numbers = touched(range);
            let count = numbers.end - numbers.start;
            if !lock(&blocks.slots).has_place_for(total + count) {
                continue;
            }
            total += count;
            for number in numbers.clone().step_by(LONGEST_LOAD as usize) {
                let count = LONGEST_LOAD.min(numbers.end - number);
                loads.push((path, Key { object, number }, count));
            }
        }
        let origin = self.loading_from(origin);
        let loads = loads.into_iter().map(|(path, first, count)| {
            let origin = &origin;
            async move {
                // Readers join a load only once it has its room, because it can wait long.
                let room = Arc::clone(&blocks.loading_ahead).acquire_many_owned(count as u32);
                let room = room.await.ok();
                let missing = lock(&blocks.slots).missing(first, count);
                let Some((first, count)) = missing else {
                    return Ok(());
                };
                let load = origin.load_blocks(blocks, path, first, count, || room);
                let loaded = tokio::time::timeout(LOAD_AHEAD_TIMEOUT, load).await;
                loaded.map_err(io::Error::from)??;
                Ok::<_, StorageError>(())
            }
        });
        if let Err(error) = try_join_all(loads).await {
            tracing::debug!(%error, "local copies were not loaded ahead");
        }
    }

    /// Forget copies of `range`, because its bytes failed a check. The next read asks the
    /// origin.
    pub fn drop_local_blocks(&self, path: &Path, range: &Range<u64>) {
        if let Some((blocks, _, object)) = self.local_copy(path) {
            // Loads that run already can have the same bytes.
            lock(&blocks.loads).clear();
            let mut slots = lock(&blocks.slots);
            slots.rejections += 1;
            slots.remove(object, range);
        }
    }

    async fn local_range(&self, path: &Path, range: &Range<u64>) -> Result<Option<Bytes>> {
        let Some((blocks, origin, object)) = self.local_copy(path) else {
            return Ok(None);
        };
        if range.is_empty() {
            return Ok(None);
        }
        self.check_cached_read(path).await?;
        let mut bytes = blocks.read(object, range).await;
        let mut admissions = self.direct_read_admissions.iter();
        let longest = if admissions.any(|admission| admission.wants_copies()) {
            LONGEST_LOAD * BLOCK_BYTES
        } else {
            LOADED_BYTES
        };
        if bytes.is_none() && range.end - range.start <= longest {
            let numbers = touched(range);
            let (number, count) = (numbers.start, numbers.end - numbers.start);
            let room = || {
                let loading = Arc::clone(&blocks.loading);
                loading.try_acquire_many_owned(count as u32).ok()
            };
            // Without these blocks, or if the object ends before the range does, the caller
            // reads the range alone.
            let first = Key { object, number };
            let origin = self.loading_from(origin);
            let loaded = origin.load_blocks(blocks, path, first, count, room).await?;
            let offset = number * BLOCK_BYTES;
            let wanted = (range.start - offset) as usize..(range.end - offset) as usize;
            bytes = loaded.and_then(|loaded| loaded.get(wanted).map(Bytes::copy_from_slice));
        }
        let Some(bytes) = bytes else {
            return Ok(None);
        };
        // Bytes from the disk are work as well. A load has counted only its request.
        for admission in &self.direct_read_admissions {
            if admission.cancellation().is_cancelled() {
                return Err(StorageError::Cancelled);
            }
            let admitted = admission.bytes(bytes.len() as u64).await;
            admitted.map_err(|source| StorageError::ReadRejected { source })?;
        }
        Ok(Some(bytes))
    }

    /// This store as loads use it: they read from `origin`.
    fn loading_from(&self, origin: &Arc<dyn ObjectStore>) -> Self {
        Self {
            inner: Arc::clone(origin),
            // A signed request would go past `origin`. It also refuses a range that the end
            // of the object cuts short, as it does with the last blocks.
            read_wrapped: true,
            ..self.clone()
        }
    }

    /// Read `count` blocks of an object from the origin, and keep them.
    ///
    /// Joins a longer load that has them. Returns nothing if that one fails, or without
    /// `room` in memory for a load of its own.
    async fn load_blocks(
        &self,
        blocks: &Arc<Blocks>,
        path: &Path,
        first: Key,
        count: u64,
        room: impl FnOnce() -> Option<OwnedSemaphorePermit>,
    ) -> Result<Option<Bytes>> {
        let (start, length, load) = blocks.load(first, count);
        // If the reader that loads gives up, the next one that waits takes over. But nobody
        // takes over more than it wants, because that takes longer and needs more room.
        let loaded = load
            .get_or_try_init(|| async {
                let room = (length == count).then(room).flatten().ok_or(None)?;
                let rejections = lock(&blocks.slots).rejections;
                let offset = start.number * BLOCK_BYTES;
                let whole = offset..offset.saturating_add(count * BLOCK_BYTES);
                let bytes = self.range_get(path, whole).await.map_err(Some)?;
                let loaded = Loaded {
                    first: start,
                    bytes: bytes.clone(),
                    rejections,
                };
                // Nobody waits for the local disk. Others can join until it has the blocks.
                drop(blocks.keep(loaded, (room, Arc::clone(&load))));
                Ok::<_, Option<StorageError>>(bytes)
            })
            .await;
        match loaded {
            Ok(bytes) => {
                let before = (first.number - start.number) * BLOCK_BYTES;
                Ok(Some(bytes.slice(bytes.len().min(before as usize)..)))
            }
            Err(None) => Ok(None),
            Err(Some(error)) => Err(error),
        }
    }

    /// The copies that can serve `path`, the origin that fills them, and the name of the
    /// object there.
    fn local_copy(&self, path: &Path) -> Option<(&Arc<Blocks>, &Arc<dyn ObjectStore>, Object)> {
        let (LocalBlocks(blocks), origin) = self.local_blocks.as_ref()?;
        let is_pending = |pending: &crate::PendingObjects| pending.may_hold(path);
        if self.cdn.is_some() || self.pending.as_ref().is_some_and(is_pending) {
            return None;
        }
        // Routed and staged prefixes carry no transport proof.
        let target = self.read_prefix_target_identity(path)?;
        let mut object = blake3::Hasher::new();
        object.update(&self.immutable_cache_identity.to_be_bytes());
        object.update(target);
        object.update(path.as_ref().as_bytes());
        Some((blocks, origin, *object.finalize().as_bytes()))
    }
}

/// The blocks that `range` touches.
fn touched(range: &Range<u64>) -> Range<u64> {
    range.start / BLOCK_BYTES..range.end.div_ceil(BLOCK_BYTES)
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    // No critical section can fail halfway, so the content is always usable.
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(unix)]
fn read_exact_at(file: &File, bytes: &mut [u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, bytes, offset)
}

#[cfg(unix)]
fn write_all_at(file: &File, bytes: &[u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, bytes, offset)
}

#[cfg(windows)]
fn read_exact_at(file: &File, mut bytes: &mut [u8], mut offset: u64) -> io::Result<()> {
    while !bytes.is_empty() {
        let read = std::os::windows::fs::FileExt::seek_read(file, bytes, offset)?;
        if read == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        bytes = &mut bytes[read..];
        offset += read as u64;
    }
    Ok(())
}

#[cfg(windows)]
fn write_all_at(file: &File, mut bytes: &[u8], mut offset: u64) -> io::Result<()> {
    while !bytes.is_empty() {
        let written = std::os::windows::fs::FileExt::seek_write(file, bytes, offset)?;
        if written == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        bytes = &bytes[written..];
        offset += written as u64;
    }
    Ok(())
}

#[cfg(test)]
#[path = "local_blocks_tests.rs"]
mod tests;
