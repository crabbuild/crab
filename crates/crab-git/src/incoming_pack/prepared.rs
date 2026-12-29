//! Pack artifacts derived from bounded decoded objects and explicit bases.

use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap, HashSet},
    io::{self, BufWriter, Cursor, Read, Seek, SeekFrom, Write},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

use bytes::{Buf, Bytes};
use flate2::{Compression, read::ZlibEncoder};
use gix_hash::ObjectId;
use sha1::{Digest, Sha1};

use super::{
    Decoded, IncomingObject, IncomingPack, IncomingPackError, KeptPack, ScratchBody, object_id,
    scratch::{ScratchDirectory, ScratchReader},
};
use crate::{
    PackLocatorError, encode_pack_kind_metadata_with_external_deltas,
    pack_locator::{PackIndexEntry, encode_pack_index_v2, encode_pack_reverse_index},
};

type Result<T> = std::result::Result<T, PreparePackError>;

/// Failures preparing private pack artifacts; canonical storage is never changed.
#[derive(Debug, thiserror::Error)]
pub enum PreparePackError {
    #[error("pack preparation I/O failed")]
    Io(#[from] io::Error),
    #[error("normalized pack exceeds its byte limit")]
    Limit,
    #[error("pack preparation cancelled")]
    Cancelled,
    #[error("normalized pack locator validation failed")]
    Locator(#[from] PackLocatorError),
    #[error("cannot allocate {requested} bytes while preparing a normalized pack")]
    Allocation {
        requested: usize,
        #[source]
        source: std::collections::TryReserveError,
    },
    #[error("normalized pack disagrees with quarantine: {0}")]
    Mismatch(&'static str),
    #[error("received object read failed")]
    Received(#[from] IncomingPackError),
}

/// Verified logical base for one generated cross-pack REF_DELTA entry.
///
/// `identity_verified` is set only when the immutable bytes came from a
/// [`super::GeneratedObject`]; raw bytes are checked when the pack is prepared.
#[derive(Clone, Debug)]
pub struct ExternalDeltaBase {
    oid: ObjectId,
    kind: gix_object::Kind,
    data: Bytes,
    depth: u32,
    identity_verified: bool,
}

impl ExternalDeltaBase {
    /// Retain raw decoded bytes and their known delta depth for preparation-time verification.
    #[must_use]
    pub fn new(oid: ObjectId, kind: gix_object::Kind, data: Vec<u8>, depth: u32) -> Self {
        Self {
            oid,
            kind,
            data: data.into(),
            depth,
            identity_verified: false,
        }
    }

    /// Retain an immutable generated object whose identity is already bound to its bytes.
    #[must_use]
    pub fn from_generated_object(object: super::GeneratedObject, depth: u32) -> Self {
        Self {
            oid: object.oid,
            kind: object.kind,
            data: object.data,
            depth,
            identity_verified: true,
        }
    }
}

/// Pack, standard indexes and Crab kind sidecar in private storage.
///
/// Preparation proves identities and index consistency, not graph connectivity,
/// pointer payloads or publication.
#[derive(Debug)]
pub struct PreparedPack {
    _directory: ScratchDirectory,
    body: ScratchBody,
    index: Bytes,
    reverse_index: Bytes,
    kinds: Bytes,
    size: u64,
    object_count: u32,
    git_sha1: ObjectId,
    content_hash: blake3::Hash,
    delta_depths: BTreeMap<ObjectId, u32>,
    external_delta_count: u32,
    external_delta_bases: Vec<ObjectId>,
}

struct WrittenPack {
    directory: ScratchDirectory,
    body: ScratchBody,
    size: u64,
    git_sha1: ObjectId,
    index_entries: Vec<PackIndexEntry>,
    delta_depths: BTreeMap<ObjectId, u32>,
    external_delta_count: u32,
    external_delta_bases: HashMap<ObjectId, ObjectId>,
}

impl PreparedPack {
    /// Returns the complete pack. A file remains until this owner is dropped.
    #[must_use]
    pub fn body(&self) -> &ScratchBody {
        &self.body
    }

    /// Returns the standard Git v2 pack index.
    #[must_use]
    pub fn index(&self) -> &Bytes {
        &self.index
    }

    /// Returns the standard Git reverse index.
    #[must_use]
    pub fn reverse_index(&self) -> &Bytes {
        &self.reverse_index
    }

    /// Returns the checksummed Crab object-kind sidecar.
    #[must_use]
    pub fn kinds(&self) -> &Bytes {
        &self.kinds
    }

    /// Returns the complete pack size including its SHA-1 trailer.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Returns the indexed target object count; external delta bases are excluded.
    #[must_use]
    pub fn object_count(&self) -> u32 {
        self.object_count
    }

    /// Returns the Git SHA-1 pack trailer.
    #[must_use]
    pub fn git_sha1(&self) -> ObjectId {
        self.git_sha1
    }

    /// Returns the Blake3 identity of the complete pack, including its trailer.
    #[must_use]
    pub fn content_hash(&self) -> blake3::Hash {
        self.content_hash
    }

    /// Returns the verified delta depth used for one packed object.
    #[must_use]
    pub fn delta_depth(&self, oid: &ObjectId) -> Option<u32> {
        self.delta_depths.get(oid).copied()
    }

    /// Returns the number of entries that reference bases outside this pack.
    #[must_use]
    pub fn external_delta_count(&self) -> u32 {
        self.external_delta_count
    }

    /// Returns the unique base IDs required by external `REF_DELTA` entries.
    #[must_use]
    pub fn external_delta_bases(&self) -> &[ObjectId] {
        &self.external_delta_bases
    }
}

#[cfg(test)]
impl PreparedPack {
    /// Writes the pack and its sidecars as Git names them. Returns the pack's path.
    pub(crate) fn write_files(&self, directory: &Path) -> std::path::PathBuf {
        let pack = directory.join(format!("pack-{}.pack", self.git_sha1));
        for (extension, bytes) in [
            ("pack", &self.body.read().unwrap()),
            ("idx", &self.index),
            ("rev", &self.reverse_index),
            ("kinds", &self.kinds),
        ] {
            std::fs::write(pack.with_extension(extension), bytes).unwrap();
        }
        pack
    }
}

impl IncomingPack {
    /// Prepares artifacts without Git, an object database or storage writes.
    ///
    /// Returns `None` if there is nothing to store. A received pack keeps its entries as
    /// they came. Its deltas can refer to objects outside it, which
    /// [`PreparedPack::external_delta_bases`] lists. A base follows the entries in full
    /// instead if reads would otherwise apply too many deltas, if the object that it
    /// builds on came again with this pack, or if the lookup did not tell how it is
    /// stored. Of a pack that cannot stay as it is, each object that the client sent
    /// becomes a full zlib entry in OID order, as each generated one does.
    /// `max_pack_bytes` bounds the output, not the input.
    /// Use a blocking worker and an existing temporary volume directory. Peak
    /// additional disk is two bounded packs; the sidecars stay in memory. Indexing
    /// uses one worker and allocations bounded by quarantine's object count and
    /// maximum object size. Cancellation is checked during streaming.
    pub fn prepare(
        &self,
        directory: &Path,
        max_pack_bytes: u64,
        cancelled: &AtomicBool,
    ) -> Result<Option<PreparedPack>> {
        self.prepare_inner(
            directory,
            max_pack_bytes,
            cancelled,
            &BTreeMap::new(),
            &BTreeMap::new(),
            0,
            0,
        )
    }

    /// Prepares a self-contained pack with bounded deltas between generated objects.
    ///
    /// Every `(object, base)` pair is only used when both objects are present,
    /// have the same kind, fit `max_delta_object_bytes`, and keep the resulting
    /// chain within `max_delta_depth`. Other objects remain full entries. The
    /// prepared pack is independently indexed and identity-checked exactly like
    /// [`Self::prepare`]. Callers must supply relationships derived while
    /// constructing trusted objects, rather than similarity guesses.
    pub fn prepare_with_delta_bases(
        &self,
        directory: &Path,
        max_pack_bytes: u64,
        cancelled: &AtomicBool,
        delta_bases: &BTreeMap<ObjectId, ObjectId>,
        max_delta_depth: u32,
        max_delta_object_bytes: usize,
    ) -> Result<Option<PreparedPack>> {
        self.prepare_inner(
            directory,
            max_pack_bytes,
            cancelled,
            delta_bases,
            &BTreeMap::new(),
            max_delta_depth,
            max_delta_object_bytes,
        )
    }

    /// Prepares a pack with bounded in-pack OFS_DELTA and cross-pack REF_DELTA entries.
    ///
    /// Raw external bases have their identity checked during preparation. A base
    /// retained from [`super::GeneratedObject`] carries that immutable identity
    /// proof across packs. The resulting pack may require those base object IDs
    /// from the surrounding Git object database.
    /// All target identities and standard sidecars remain independently checked.
    pub fn prepare_with_external_delta_bases(
        &self,
        directory: &Path,
        max_pack_bytes: u64,
        cancelled: &AtomicBool,
        delta_bases: &BTreeMap<ObjectId, ObjectId>,
        external_delta_bases: &BTreeMap<ObjectId, ExternalDeltaBase>,
        max_delta_depth: u32,
        max_delta_object_bytes: usize,
    ) -> Result<Option<PreparedPack>> {
        self.prepare_inner(
            directory,
            max_pack_bytes,
            cancelled,
            delta_bases,
            external_delta_bases,
            max_delta_depth,
            max_delta_object_bytes,
        )
    }

    fn prepare_inner(
        &self,
        directory: &Path,
        max_pack_bytes: u64,
        cancelled: &AtomicBool,
        delta_bases: &BTreeMap<ObjectId, ObjectId>,
        external_delta_bases: &BTreeMap<ObjectId, ExternalDeltaBase>,
        max_delta_depth: u32,
        max_delta_object_bytes: usize,
    ) -> Result<Option<PreparedPack>> {
        check(cancelled)?;
        let object_count = self.stored_count()?;
        if object_count == 0 {
            return Ok(None);
        }
        let directory = self
            .directory
            .space()
            .directory(directory, "crab-prepared-");
        let started = Instant::now();
        let WrittenPack {
            directory,
            body,
            size,
            git_sha1,
            mut index_entries,
            delta_depths,
            external_delta_count,
            external_delta_bases: external_delta_map,
        } = match &self.decoded {
            Decoded::Kept(kept) => self.complete(kept, directory, max_pack_bytes, cancelled)?,
            _ => self.write_normalized(
                directory,
                max_pack_bytes,
                cancelled,
                delta_bases,
                external_delta_bases,
                max_delta_depth,
                max_delta_object_bytes,
            )?,
        };
        tracing::info!(
            phase = "encode",
            objects = object_count,
            bytes = size,
            kept = matches!(self.decoded, Decoded::Kept(_)),
            elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
            "Git preparation phase completed"
        );

        check(cancelled)?;
        let started = Instant::now();
        let external_delta_bases = external_delta_map
            .values()
            .copied()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        // Entries still stand in pack order, as the kind sidecar needs them.
        let mut metadata = Vec::with_capacity(index_entries.len());
        for entry in &index_entries {
            let object = self
                .objects
                .get(&entry.oid)
                .ok_or(PreparePackError::Mismatch("unknown indexed object"))?;
            metadata.push((object.kind, external_delta_map.get(&entry.oid).copied()));
        }
        let kinds = encode_pack_kind_metadata_with_external_deltas(git_sha1, &metadata)?;
        let label = Path::new("prepared pack index");
        let index = encode_pack_index_v2(&mut index_entries, label, git_sha1)?;
        if !index_entries
            .iter()
            .map(|entry| &entry.oid)
            .eq(self.stored())
        {
            return Err(PreparePackError::Mismatch("indexed object identities"));
        }
        let offsets = index_entries
            .iter()
            .map(|entry| entry.offset)
            .collect::<Vec<_>>();
        let reverse_index = encode_pack_reverse_index(&offsets, label, git_sha1)?;
        tracing::info!(
            phase = "sidecars",
            objects = object_count,
            elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
            "Git preparation phase completed"
        );
        let started = Instant::now();
        let mut content_hash = blake3::Hasher::new();
        let mut file = body.open()?;
        let mut buffer = [0; 64 * 1024];
        loop {
            check(cancelled)?;
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            content_hash.update(&buffer[..count]);
        }
        tracing::info!(
            phase = "content_hash",
            bytes = size,
            elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
            "Git preparation phase completed"
        );
        Ok(Some(PreparedPack {
            _directory: directory,
            body,
            index: index.into(),
            reverse_index: reverse_index.into(),
            kinds: kinds.into(),
            size,
            object_count,
            git_sha1,
            content_hash: content_hash.finalize(),
            delta_depths,
            external_delta_count,
            external_delta_bases,
        }))
    }

    /// Adds the objects to a client's pack that it lacks. Its entries stay as they came.
    fn complete(
        &self,
        kept: &KeptPack,
        directory: ScratchDirectory,
        max_pack_bytes: u64,
        cancelled: &AtomicBool,
    ) -> Result<WrittenPack> {
        let mut index_entries = Vec::with_capacity(self.objects.len());
        let mut delta_depths = BTreeMap::new();
        let mut external_delta_bases = HashMap::new();
        for entry in kept.received() {
            index_entries.push(PackIndexEntry {
                oid: entry.oid,
                crc32: entry.crc32,
                offset: entry.offset,
            });
            delta_depths.insert(entry.oid, kept.depth(entry));
            external_delta_bases.extend(kept.outside_base(entry).map(|base| (entry.oid, base)));
        }
        let external_delta_count = u32::try_from(external_delta_bases.len())
            .map_err(|_| PreparePackError::Mismatch("object count"))?;
        let pack = &kept.pack;
        let mut missing = kept.missing().peekable();
        if missing.peek().is_none() {
            if pack.size > max_pack_bytes {
                return Err(PreparePackError::Limit);
            }
            return Ok(WrittenPack {
                directory: pack.directory.clone(),
                body: pack.body.clone(),
                size: pack.size,
                git_sha1: pack.checksum,
                index_entries,
                delta_depths,
                external_delta_count,
                external_delta_bases,
            });
        }
        let max_body = max_pack_bytes
            .checked_sub(20)
            .ok_or(PreparePackError::Limit)?;
        let mut out = BufWriter::new(directory.create("completed.pack"));
        let mut checksum = Sha1::new();
        let mut size = 0;
        let mut header = self.pack_header()?;
        write_chunk(&mut out, &mut checksum, &mut size, max_body, &header)?;
        let mut body = pack.body.open()?;
        body.seek(SeekFrom::Start(size))?;
        let mut body = body.take(pack.size - size - 20);
        let mut buffer = [0; 64 * 1024];
        loop {
            check(cancelled)?;
            let count = body.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            write_chunk(
                &mut out,
                &mut checksum,
                &mut size,
                max_body,
                &buffer[..count],
            )?;
        }
        if body.limit() != 0 {
            return Err(PreparePackError::Mismatch("truncated received pack"));
        }
        let mut decoded = self.decoded_objects()?;
        for oid in missing.map(|entry| entry.oid) {
            check(cancelled)?;
            let object = self
                .objects
                .get(&oid)
                .ok_or(PreparePackError::Mismatch("thin base disappeared"))?;
            let offset = size;
            header.clear();
            full_header(object.kind).write_to(object.size as u64, &mut header)?;
            let mut entry_crc = crc32fast::Hasher::new();
            write_entry_chunk(
                &mut out,
                &mut checksum,
                &mut entry_crc,
                &mut size,
                max_body,
                &header,
            )?;
            write_object(
                &mut decoded,
                object,
                cancelled,
                &mut out,
                &mut checksum,
                &mut entry_crc,
                &mut size,
                max_body,
            )?;
            index_entries.push(PackIndexEntry {
                oid,
                crc32: entry_crc.finalize(),
                offset,
            });
            delta_depths.insert(oid, 0);
        }
        let git_sha1 = ObjectId::from(<[u8; 20]>::from(checksum.finalize()));
        out.write_all(git_sha1.as_bytes())?;
        let out = out.into_inner().map_err(io::IntoInnerError::into_error)?;
        Ok(WrittenPack {
            directory,
            body: out.finish()?,
            size: size + 20,
            git_sha1,
            index_entries,
            delta_depths,
            external_delta_count,
            external_delta_bases,
        })
    }

    /// The IDs of the objects that a prepared pack holds.
    ///
    /// The repository has the bases that it supplied. A kept pack needs its own copy of
    /// some of them.
    fn stored(&self) -> impl Iterator<Item = &ObjectId> {
        let stored = self
            .objects
            .iter()
            .filter(|(_, object)| match &self.decoded {
                Decoded::Kept(kept) => !kept.is_outside(object.offset as usize),
                _ => !object.base,
            });
        stored.map(|(oid, _)| oid)
    }

    fn stored_count(&self) -> Result<u32> {
        u32::try_from(self.stored().count()).map_err(|_| PreparePackError::Mismatch("object count"))
    }

    fn pack_header(&self) -> Result<Vec<u8>> {
        let mut header = b"PACK\0\0\0\x02".to_vec();
        header.extend_from_slice(&self.stored_count()?.to_be_bytes());
        Ok(header)
    }

    fn decoded_objects(&self) -> Result<DecodedObjects<'_>> {
        Ok(match &self.decoded {
            Decoded::Generated(objects) => DecodedObjects::Generated(objects),
            Decoded::Received(body) => DecodedObjects::Spool(body.open()?),
            Decoded::Kept(pack) => DecodedObjects::Kept(pack),
        })
    }

    fn write_normalized(
        &self,
        directory: ScratchDirectory,
        max_pack_bytes: u64,
        cancelled: &AtomicBool,
        delta_bases: &BTreeMap<ObjectId, ObjectId>,
        external_delta_bases: &BTreeMap<ObjectId, ExternalDeltaBase>,
        max_delta_depth: u32,
        max_delta_object_bytes: usize,
    ) -> Result<WrittenPack> {
        let max_body = max_pack_bytes
            .checked_sub(20)
            .ok_or(PreparePackError::Limit)?;
        let mut out = BufWriter::new(directory.create("normalized.pack"));
        let mut checksum = Sha1::new();
        let mut size = 0;
        let mut header = self.pack_header()?;
        write_chunk(&mut out, &mut checksum, &mut size, max_body, &header)?;
        let mut decoded = self.decoded_objects()?;
        let mut written = HashMap::<ObjectId, (u64, u32)>::with_capacity(self.objects.len());
        let mut index_entries = Vec::with_capacity(self.objects.len());
        let mut external_delta_count = 0_u32;
        let mut written_external_delta_bases = HashMap::new();
        for oid in ordered_objects(&self.objects, delta_bases) {
            check(cancelled)?;
            let object = self
                .objects
                .get(&oid)
                .ok_or(PreparePackError::Mismatch("ordered object disappeared"))?;
            if object.base {
                continue;
            }
            let entry_offset = size;
            let delta = prepare_delta(
                &mut decoded,
                object,
                delta_bases,
                external_delta_bases,
                &self.objects,
                &written,
                max_delta_depth,
                max_delta_object_bytes,
            )?;
            header.clear();
            let depth = if let Some(delta) = &delta {
                match delta.base {
                    PreparedDeltaBase::Offset(base_offset) => {
                        gix_pack::data::entry::Header::OfsDelta {
                            base_distance: entry_offset
                                .checked_sub(base_offset)
                                .ok_or(PreparePackError::Mismatch("delta base order"))?,
                        }
                        .write_to(delta.bytes.len() as u64, &mut header)?;
                    }
                    PreparedDeltaBase::Oid(base_id) => {
                        gix_pack::data::entry::Header::RefDelta { base_id }
                            .write_to(delta.bytes.len() as u64, &mut header)?;
                        external_delta_count = external_delta_count.saturating_add(1);
                        written_external_delta_bases.insert(oid, base_id);
                    }
                }
                delta.depth
            } else {
                full_header(object.kind).write_to(object.size as u64, &mut header)?;
                0
            };
            let mut entry_crc = crc32fast::Hasher::new();
            write_entry_chunk(
                &mut out,
                &mut checksum,
                &mut entry_crc,
                &mut size,
                max_body,
                &header,
            )?;
            match delta {
                Some(delta) => {
                    write_compressed(
                        Cursor::new(delta.bytes),
                        compression(object.kind),
                        cancelled,
                        &mut out,
                        &mut checksum,
                        &mut entry_crc,
                        &mut size,
                        max_body,
                    )?;
                }
                None => write_object(
                    &mut decoded,
                    object,
                    cancelled,
                    &mut out,
                    &mut checksum,
                    &mut entry_crc,
                    &mut size,
                    max_body,
                )?,
            }
            index_entries.push(PackIndexEntry {
                oid,
                crc32: entry_crc.finalize(),
                offset: entry_offset,
            });
            written.insert(oid, (entry_offset, depth));
        }
        let git_sha1 = ObjectId::from(<[u8; 20]>::from(checksum.finalize()));
        out.write_all(git_sha1.as_bytes())?;
        let out = out.into_inner().map_err(io::IntoInnerError::into_error)?;
        Ok(WrittenPack {
            directory,
            body: out.finish()?,
            size: size + 20,
            git_sha1,
            index_entries,
            delta_depths: written
                .into_iter()
                .map(|(oid, (_, depth))| (oid, depth))
                .collect(),
            external_delta_count,
            external_delta_bases: written_external_delta_bases,
        })
    }
}

enum DecodedObjects<'a> {
    Spool(Box<dyn ScratchReader>),
    Kept(&'a KeptPack),
    Generated(&'a BTreeMap<ObjectId, Bytes>),
}

impl DecodedObjects<'_> {
    fn reader(&mut self, object: &super::IncomingObject) -> Result<ObjectReader<'_>> {
        match self {
            Self::Spool(file) => {
                file.seek(SeekFrom::Start(object.offset))?;
                Ok(ObjectReader::Spool(file.take(object.size as u64)))
            }
            Self::Kept(pack) => {
                let data = pack.read(object.offset as usize, object.kind)?;
                Ok(ObjectReader::Kept(data.reader()))
            }
            Self::Generated(objects) => {
                Ok(ObjectReader::Generated(generated_bytes(objects, object)?))
            }
        }
    }
}

enum ObjectReader<'a> {
    Spool(io::Take<&'a mut Box<dyn ScratchReader>>),
    Kept(bytes::buf::Reader<Bytes>),
    Generated(&'a [u8]),
}

impl ObjectReader<'_> {
    fn remaining(&self) -> u64 {
        match self {
            Self::Spool(reader) => reader.limit(),
            Self::Kept(reader) => reader.get_ref().len() as u64,
            Self::Generated(bytes) => bytes.len() as u64,
        }
    }
}

impl Read for ObjectReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Spool(reader) => reader.read(buffer),
            Self::Kept(reader) => reader.read(buffer),
            Self::Generated(bytes) => bytes.read(buffer),
        }
    }
}

fn generated_bytes<'a>(
    objects: &'a BTreeMap<ObjectId, Bytes>,
    object: &super::IncomingObject,
) -> Result<&'a [u8]> {
    let bytes = objects
        .get(&object.oid)
        .filter(|bytes| bytes.len() == object.size)
        .ok_or(PreparePackError::Mismatch("generated object size"))?;
    // The verified clone keeps the allocation alive. Immutable Bytes with the
    // same start and length are exactly the bytes bound to the checked Git ID;
    // replacing the payload must fail even if its decoded size is unchanged.
    if let Some(verified) = &object.verified_data
        && (verified.as_ptr() != bytes.as_ptr() || verified.len() != bytes.len())
    {
        return Err(PreparePackError::Mismatch(
            "generated object identity binding",
        ));
    }
    Ok(bytes)
}

#[derive(Clone, Copy)]
enum PreparedDeltaBase {
    Offset(u64),
    Oid(ObjectId),
}

struct PreparedDelta {
    base: PreparedDeltaBase,
    depth: u32,
    bytes: Vec<u8>,
}

fn full_header(kind: gix_object::Kind) -> gix_pack::data::entry::Header {
    match kind {
        gix_object::Kind::Commit => gix_pack::data::entry::Header::Commit,
        gix_object::Kind::Tree => gix_pack::data::entry::Header::Tree,
        gix_object::Kind::Blob => gix_pack::data::entry::Header::Blob,
        gix_object::Kind::Tag => gix_pack::data::entry::Header::Tag,
    }
}

fn ordered_objects(
    objects: &BTreeMap<ObjectId, super::IncomingObject>,
    delta_bases: &BTreeMap<ObjectId, ObjectId>,
) -> Vec<ObjectId> {
    let mut ordered = Vec::with_capacity(objects.len());
    let mut complete = HashSet::with_capacity(objects.len());
    let mut visiting = HashSet::new();
    for oid in objects.keys().copied() {
        let mut stack = vec![(oid, false)];
        while let Some((current, finish)) = stack.pop() {
            if complete.contains(&current) {
                continue;
            }
            if finish {
                visiting.remove(&current);
                complete.insert(current);
                ordered.push(current);
                continue;
            }
            if !visiting.insert(current) {
                continue;
            }
            stack.push((current, true));
            if let Some(base) = delta_bases
                .get(&current)
                .filter(|base| objects.contains_key(*base))
                .copied()
                && !complete.contains(&base)
                && !visiting.contains(&base)
            {
                stack.push((base, false));
            }
        }
    }
    ordered
}

fn prepare_delta(
    decoded: &mut DecodedObjects<'_>,
    object: &super::IncomingObject,
    delta_bases: &BTreeMap<ObjectId, ObjectId>,
    external_delta_bases: &BTreeMap<ObjectId, ExternalDeltaBase>,
    objects: &BTreeMap<ObjectId, super::IncomingObject>,
    written: &HashMap<ObjectId, (u64, u32)>,
    max_delta_depth: u32,
    max_delta_object_bytes: usize,
) -> Result<Option<PreparedDelta>> {
    if max_delta_depth == 0 || object.size > max_delta_object_bytes {
        return Ok(None);
    }
    let Some(base_oid) = delta_bases.get(&object.oid) else {
        return Ok(None);
    };
    let (base_bytes, base, base_depth) = if let Some(base) = objects.get(base_oid) {
        let Some((base_offset, base_depth)) = written.get(base_oid).copied() else {
            return Ok(None);
        };
        if base.kind != object.kind
            || base.size > max_delta_object_bytes
            || base_depth >= max_delta_depth
        {
            return Ok(None);
        }
        (
            read_object_bytes(decoded, base)?,
            PreparedDeltaBase::Offset(base_offset),
            base_depth,
        )
    } else {
        let Some(base) = external_delta_bases.get(&object.oid) else {
            return Ok(None);
        };
        if base.oid != *base_oid
            || base.kind != object.kind
            || base.data.len() > max_delta_object_bytes
            || base.depth >= max_delta_depth
            || (!base.identity_verified && object_id(base.kind, &base.data) != base.oid)
        {
            return Ok(None);
        }
        (
            Cow::Borrowed(base.data.as_ref()),
            PreparedDeltaBase::Oid(base.oid),
            base.depth,
        )
    };
    let object_bytes = read_object_bytes(decoded, object)?;
    let encoded = if object.prefix_delta_base == Some(*base_oid) {
        append_prefix_delta(base_bytes.len(), &object_bytes)?
    } else {
        prefix_suffix_delta(&base_bytes, &object_bytes)?
    };
    let Some(bytes) = encoded else {
        return Ok(None);
    };
    Ok(Some(PreparedDelta {
        base,
        depth: base_depth + 1,
        bytes,
    }))
}

fn read_object_bytes<'a>(
    decoded: &mut DecodedObjects<'a>,
    object: &super::IncomingObject,
) -> Result<Cow<'a, [u8]>> {
    // Generated inputs already own their bounded decoded bytes. Borrow them for
    // delta construction; untrusted quarantines keep their file-backed bounds.
    let bytes = match decoded {
        DecodedObjects::Generated(objects) => {
            let bytes = generated_bytes(objects, object)?;
            if object.verified_data.is_some() {
                return Ok(Cow::Borrowed(bytes));
            }
            Cow::Borrowed(bytes)
        }
        DecodedObjects::Kept(pack) => {
            return Ok(Cow::Owned(
                pack.read(object.offset as usize, object.kind)?.into(),
            ));
        }
        DecodedObjects::Spool(file) => {
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(object.size).map_err(|source| {
                PreparePackError::Allocation {
                    requested: object.size,
                    source,
                }
            })?;
            bytes.resize(object.size, 0);
            file.seek(SeekFrom::Start(object.offset))?;
            file.read_exact(&mut bytes)?;
            Cow::Owned(bytes)
        }
    };
    if object_id(object.kind, &bytes) != object.oid {
        return Err(PreparePackError::Mismatch("indexed object identities"));
    }
    Ok(bytes)
}

struct ObjectHashReader<R> {
    inner: R,
    hash: Option<Sha1>,
}

impl<R> ObjectHashReader<R> {
    fn new(inner: R, object: &super::IncomingObject) -> Self {
        let hash = object.verified_data.is_none().then(|| {
            let mut hash = Sha1::new();
            hash.update(gix_object::encode::loose_header(
                object.kind,
                object.size as u64,
            ));
            hash
        });
        Self { inner, hash }
    }

    fn object_id(self) -> Option<ObjectId> {
        self.hash.map(|hash| ObjectId::Sha1(hash.finalize().into()))
    }
}

impl<R: Read> Read for ObjectHashReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        if let Some(hash) = &mut self.hash {
            hash.update(&buffer[..count]);
        }
        Ok(count)
    }
}

fn prefix_suffix_delta(base: &[u8], target: &[u8]) -> Result<Option<Vec<u8>>> {
    // Most bytes in successive trees are unchanged. Compare whole blocks so
    // long common edges use slice equality instead of one branch per byte.
    let prefix_blocks = base
        .as_chunks::<64>()
        .0
        .iter()
        .zip(target.as_chunks::<64>().0)
        .take_while(|(left, right)| left == right)
        .count()
        * 64;
    let prefix = prefix_blocks
        + base[prefix_blocks..]
            .iter()
            .zip(&target[prefix_blocks..])
            .take_while(|(left, right)| left == right)
            .count();
    let base_tail = &base[prefix..];
    let target_tail = &target[prefix..];
    let suffix_blocks = base_tail
        .rchunks_exact(64)
        .zip(target_tail.rchunks_exact(64))
        .take_while(|(left, right)| left == right)
        .count()
        * 64;
    let suffix = suffix_blocks
        + base_tail[..base_tail.len() - suffix_blocks]
            .iter()
            .rev()
            .zip(
                target_tail[..target_tail.len() - suffix_blocks]
                    .iter()
                    .rev(),
            )
            .take_while(|(left, right)| left == right)
            .count();
    let literal = &target[prefix..target.len() - suffix];
    let capacity = literal
        .len()
        .saturating_add(literal.len().div_ceil(127))
        .saturating_add(64);
    let mut delta = Vec::new();
    delta
        .try_reserve_exact(capacity)
        .map_err(|source| PreparePackError::Allocation {
            requested: capacity,
            source,
        })?;
    encode_delta_size(base.len(), &mut delta);
    encode_delta_size(target.len(), &mut delta);
    append_delta_copy(0, prefix, &mut delta)?;
    append_delta_insert(literal, &mut delta);
    append_delta_copy(base.len().saturating_sub(suffix), suffix, &mut delta)?;
    if delta.len().saturating_add(16) >= target.len() {
        return Ok(None);
    }
    Ok(Some(delta))
}

fn append_prefix_delta(base_bytes: usize, target: &[u8]) -> Result<Option<Vec<u8>>> {
    if base_bytes > target.len() {
        return Ok(None);
    }
    let suffix = &target[base_bytes..];
    let capacity = suffix
        .len()
        .saturating_add(suffix.len().div_ceil(127))
        .saturating_add(64);
    let mut delta = Vec::new();
    delta
        .try_reserve_exact(capacity)
        .map_err(|source| PreparePackError::Allocation {
            requested: capacity,
            source,
        })?;
    encode_delta_size(base_bytes, &mut delta);
    encode_delta_size(target.len(), &mut delta);
    append_delta_copy(0, base_bytes, &mut delta)?;
    append_delta_insert(suffix, &mut delta);
    if delta.len().saturating_add(16) >= target.len() {
        return Ok(None);
    }
    Ok(Some(delta))
}

#[cfg(test)]
#[path = "prepared_tests.rs"]
mod tests;

fn encode_delta_size(mut value: usize, output: &mut Vec<u8>) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        output.push(byte);
        if value == 0 {
            return;
        }
    }
}

fn append_delta_insert(mut bytes: &[u8], output: &mut Vec<u8>) {
    while !bytes.is_empty() {
        let count = bytes.len().min(0x7f);
        output.push(count as u8);
        output.extend_from_slice(&bytes[..count]);
        bytes = &bytes[count..];
    }
}

fn append_delta_copy(mut offset: usize, mut size: usize, output: &mut Vec<u8>) -> Result<()> {
    while size > 0 {
        let count = size.min(0x00ff_ffff);
        let encoded_offset = u32::try_from(offset).map_err(|_| PreparePackError::Limit)?;
        let encoded_count = u32::try_from(count).map_err(|_| PreparePackError::Limit)?;
        let mut command = 0x80;
        let mut arguments = Vec::with_capacity(7);
        for (mask, shift) in [(0x01, 0), (0x02, 8), (0x04, 16), (0x08, 24)] {
            let byte = (encoded_offset >> shift) as u8;
            if byte != 0 {
                command |= mask;
                arguments.push(byte);
            }
        }
        for (mask, shift) in [(0x10, 0), (0x20, 8), (0x40, 16)] {
            let byte = (encoded_count >> shift) as u8;
            if byte != 0 {
                command |= mask;
                arguments.push(byte);
            }
        }
        output.push(command);
        output.extend_from_slice(&arguments);
        size -= count;
        offset = offset.checked_add(count).ok_or(PreparePackError::Limit)?;
    }
    Ok(())
}

/// Tree object IDs compress poorly. Favor bounded encoding latency for growing
/// directories; blob compression retains its size policy.
fn compression(kind: gix_object::Kind) -> Compression {
    if kind == gix_object::Kind::Tree {
        Compression::fast()
    } else {
        Compression::default()
    }
}

/// Writes the complete data of one object and checks its identity again.
fn write_object(
    decoded: &mut DecodedObjects<'_>,
    object: &IncomingObject,
    cancelled: &AtomicBool,
    out: &mut impl Write,
    checksum: &mut Sha1,
    entry_crc: &mut crc32fast::Hasher,
    size: &mut u64,
    limit: u64,
) -> Result<()> {
    // The reader checks a verified buffer binding before hash elision.
    let source = ObjectHashReader::new(decoded.reader(object)?, object);
    let source = write_compressed(
        source,
        compression(object.kind),
        cancelled,
        out,
        checksum,
        entry_crc,
        size,
        limit,
    )?;
    if source.inner.remaining() != 0 {
        return Err(PreparePackError::Mismatch("truncated object spool"));
    }
    if source.object_id().is_some_and(|oid| oid != object.oid) {
        return Err(PreparePackError::Mismatch("indexed object identities"));
    }
    Ok(())
}

fn write_compressed<R: Read>(
    source: R,
    compression: Compression,
    cancelled: &AtomicBool,
    out: &mut impl Write,
    checksum: &mut Sha1,
    entry_crc: &mut crc32fast::Hasher,
    size: &mut u64,
    limit: u64,
) -> Result<R> {
    let mut encoder = ZlibEncoder::new(
        gix_features::interrupt::Read {
            inner: source,
            should_interrupt: cancelled,
        },
        compression,
    );
    let mut buffer = [0; 64 * 1024];
    loop {
        check(cancelled)?;
        let count = encoder.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        write_entry_chunk(out, checksum, entry_crc, size, limit, &buffer[..count])?;
    }
    Ok(encoder.into_inner().inner)
}

fn write_entry_chunk(
    out: &mut impl Write,
    checksum: &mut Sha1,
    entry_crc: &mut crc32fast::Hasher,
    size: &mut u64,
    limit: u64,
    bytes: &[u8],
) -> Result<()> {
    write_chunk(out, checksum, size, limit, bytes)?;
    entry_crc.update(bytes);
    Ok(())
}

fn check(cancelled: &AtomicBool) -> Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(PreparePackError::Cancelled);
    }
    Ok(())
}

fn write_chunk(
    out: &mut impl Write,
    checksum: &mut Sha1,
    size: &mut u64,
    limit: u64,
    bytes: &[u8],
) -> Result<()> {
    let next = size
        .checked_add(bytes.len() as u64)
        .filter(|next| *next <= limit)
        .ok_or(PreparePackError::Limit)?;
    out.write_all(bytes)?;
    checksum.update(bytes);
    *size = next;
    Ok(())
}
