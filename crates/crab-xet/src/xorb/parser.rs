//! Xorb parser for random-access chunk retrieval.
//!
//! [`XorbParser`] reads the serialized xorb format and provides random access
//! to individual chunks by index or range. Each chunk is decompressed according
//! to its per-chunk compression scheme and hash-verified on retrieval.

use bytes::Bytes;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use xet_core_structures::merklehash::{MerkleHash, compute_data_hash, xorb_hash};
use xet_core_structures::xorb_object::Chunk;

use crate::error::{Result, XetError};
use crate::xorb::format::{
    CHUNK_META_ENTRY_SIZE, ChunkMeta, CompressionScheme, FOOTER_SIZE, MAX_XORB_CHUNKS,
    MAX_XORB_SIZE, XORB_MAGIC, XorbHash,
};

/// Byte range of the serialized xorb metadata section.
#[derive(Debug, Clone, Copy)]
pub struct XorbMetadataRegion {
    pub offset: usize,
    pub len: usize,
}

/// Parsed xorb providing random access to chunks.
pub struct XorbParser {
    data: Bytes,
    chunks: Vec<ChunkMeta>,
    hash: XorbHash,
    payload_digest: [u8; 32],
    payload_len: usize,
}

/// Bounded metadata and digests verified from a serialized xorb file.
#[derive(Debug)]
pub struct InspectedXorb {
    pub hash: XorbHash,
    pub payload_digest: [u8; 32],
    pub body_digest: [u8; 32],
    pub size: u64,
    pub chunks: Vec<ChunkMeta>,
}

/// Inspect a xorb file without retaining its compressed payload in memory.
///
/// The footer and bounded metadata are parsed first; the complete body is then
/// streamed once to verify both its raw Blake3 identity and payload digest.
pub fn inspect_file(
    path: &Path,
    maximum_size: u64,
    cancelled: impl Fn() -> bool,
) -> Result<InspectedXorb> {
    let io = |section, source| XetError::ShardReplayIo { section, source };
    let mut file = std::fs::File::open(path).map_err(|error| io("open xorb file", error))?;
    let size = file
        .metadata()
        .map_err(|error| io("stat xorb file", error))?
        .len();
    if size > maximum_size || size < FOOTER_SIZE as u64 {
        return Err(corrupt("xorb file size is outside its admitted bounds"));
    }
    let footer_offset = size - FOOTER_SIZE as u64;
    file.seek(SeekFrom::Start(footer_offset))
        .map_err(|error| io("seek xorb footer", error))?;
    let mut footer = [0; FOOTER_SIZE];
    file.read_exact(&mut footer)
        .map_err(|error| io("read xorb footer", error))?;
    let size_usize = usize::try_from(size).map_err(|_| corrupt("xorb size is not addressable"))?;
    let parsed_footer = parse_xorb_footer(size_usize, &footer)?;
    let mut metadata = vec![0; parsed_footer.region.len];
    file.seek(SeekFrom::Start(parsed_footer.region.offset as u64))
        .map_err(|error| io("seek xorb metadata", error))?;
    file.read_exact(&mut metadata)
        .map_err(|error| io("read xorb metadata", error))?;
    let (chunks, hash) = parse_xorb_metadata(&metadata, &parsed_footer)?;

    file.seek(SeekFrom::Start(0))
        .map_err(|error| io("rewind xorb file", error))?;
    let mut body = blake3::Hasher::new();
    let mut payload = blake3::Hasher::new();
    let mut offset = 0usize;
    let mut buffer = vec![0; 1024 * 1024];
    loop {
        if cancelled() {
            return Err(XetError::Internal("xorb inspection cancelled".to_owned()));
        }
        let read = file
            .read(&mut buffer)
            .map_err(|error| io("read xorb file", error))?;
        if read == 0 {
            break;
        }
        body.update(&buffer[..read]);
        if offset < parsed_footer.region.offset {
            let payload_end = read.min(parsed_footer.region.offset - offset);
            payload.update(&buffer[..payload_end]);
        }
        offset = offset
            .checked_add(read)
            .ok_or_else(|| corrupt("xorb read size overflow"))?;
    }
    if offset != size_usize || payload.finalize().as_bytes() != &parsed_footer.payload_digest {
        return Err(corrupt("serialized xorb digest or size mismatch"));
    }
    for chunk in &chunks {
        if cancelled() {
            return Err(XetError::Internal("xorb inspection cancelled".to_owned()));
        }
        file.seek(SeekFrom::Start(u64::from(chunk.offset)))
            .map_err(|error| io("seek xorb chunk", error))?;
        let mut compressed = vec![0; chunk.compressed_len as usize];
        file.read_exact(&mut compressed)
            .map_err(|error| io("read xorb chunk", error))?;
        verify_compressed_chunk(chunk, &compressed)?;
    }
    Ok(InspectedXorb {
        hash,
        payload_digest: parsed_footer.payload_digest,
        body_digest: *body.finalize().as_bytes(),
        size,
        chunks,
    })
}

impl XorbParser {
    /// Parse a serialized xorb from bytes.
    ///
    /// Reads the footer and chunk metadata index. Does not decompress any chunk
    /// data until explicitly requested.
    pub fn parse(data: Bytes) -> Result<Self> {
        let len = data.len();
        if len < FOOTER_SIZE {
            return Err(corrupt("xorb too small for footer"));
        }
        let footer_start = len - FOOTER_SIZE;
        let footer = &data[footer_start..];
        let parsed_footer = parse_xorb_footer(len, footer)?;
        let metadata = data
            .get(parsed_footer.region.offset..footer_start)
            .ok_or_else(|| corrupt("metadata region size mismatch"))?;

        let (chunks, hash) = parse_xorb_metadata(metadata, &parsed_footer)?;

        Ok(Self {
            data,
            chunks,
            hash,
            payload_digest: parsed_footer.payload_digest,
            payload_len: parsed_footer.region.offset,
        })
    }

    /// Number of chunks in this xorb.
    #[must_use]
    pub fn num_chunks(&self) -> u32 {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "chunk count bounded by xorb size limit, well under u32::MAX"
        )]
        let n = self.chunks.len() as u32;
        n
    }

    /// Content hash of this xorb.
    #[must_use]
    pub fn hash(&self) -> XorbHash {
        self.hash
    }

    /// Digest bound to the exact serialized payload region by the footer.
    #[must_use]
    pub fn payload_digest(&self) -> [u8; 32] {
        self.payload_digest
    }

    /// Verify the serialized payload region against its footer digest.
    pub fn verify_payload_digest(&self) -> Result<()> {
        let actual = blake3::hash(&self.data[..self.payload_len]);
        if actual.as_bytes() != &self.payload_digest {
            return Err(corrupt("serialized payload digest mismatch"));
        }
        Ok(())
    }

    /// Decompress every chunk and verify each chunk hash.
    pub fn verify_all_chunks(&self) -> Result<()> {
        for meta in &self.chunks {
            let _ = self.decompress_chunk(meta)?;
        }
        Ok(())
    }

    /// Get chunk metadata without decompressing.
    pub fn chunk_meta(&self, index: u32) -> Result<&ChunkMeta> {
        self.chunks
            .get(index as usize)
            .ok_or_else(|| XetError::ChunkNotFound {
                hash: format!(
                    "index {index} out of range (num_chunks={})",
                    self.chunks.len()
                ),
            })
    }

    /// Decompress and return a single chunk by index.
    pub fn get_chunk(&self, index: u32) -> Result<Chunk> {
        let meta = self.chunk_meta(index)?;
        self.decompress_chunk(meta)
    }

    /// Decompress and return a range of chunks `[start, end)`.
    pub fn get_chunk_range(&self, start: u32, end: u32) -> Result<Vec<Chunk>> {
        if start > end || end > self.num_chunks() {
            return Err(XetError::ChunkNotFound {
                hash: format!(
                    "range [{start}, {end}) out of bounds (num_chunks={})",
                    self.num_chunks()
                ),
            });
        }
        (start..end).map(|i| self.get_chunk(i)).collect()
    }

    /// Return one contiguous chunk range and xet-core-compatible offsets.
    ///
    /// Raw chunks remain a slice of the serialized xorb allocation. If any
    /// chunk is compressed, the range is decoded into one owned buffer.
    pub fn get_chunk_range_bytes(&self, start: u32, end: u32) -> Result<(Bytes, Vec<u32>)> {
        if start > end || end > self.num_chunks() {
            return Err(XetError::ChunkNotFound {
                hash: format!(
                    "range [{start}, {end}) out of bounds (num_chunks={})",
                    self.num_chunks()
                ),
            });
        }
        if start == end {
            return Ok((Bytes::new(), vec![0]));
        }

        let metas = &self.chunks[start as usize..end as usize];
        let payload_start = metas[0].offset as usize;
        let last = metas
            .last()
            .ok_or_else(|| corrupt("non-empty chunk range has no last chunk"))?;
        let payload_end = last.offset as usize + last.compressed_len as usize;
        decode_chunk_range_bytes(metas, self.data.slice(payload_start..payload_end))
    }

    fn decompress_chunk(&self, meta: &ChunkMeta) -> Result<Chunk> {
        let start = meta.offset as usize;
        let end = start + meta.compressed_len as usize;
        let compressed = self.data.slice(start..end);
        decompress_chunk_bytes(meta, compressed)
    }
}

struct ParsedXorbFooter {
    num_chunks: u32,
    region: XorbMetadataRegion,
    payload_digest: [u8; 32],
}

/// Return the metadata region described by a serialized xorb footer.
pub fn xorb_metadata_region(data_len: usize, footer: &[u8]) -> Result<XorbMetadataRegion> {
    parse_xorb_footer(data_len, footer).map(|footer| footer.region)
}

/// Read the serialized-payload digest bound into a xorb footer.
pub fn xorb_payload_digest_from_footer(data_len: usize, footer: &[u8]) -> Result<[u8; 32]> {
    parse_xorb_footer(data_len, footer).map(|footer| footer.payload_digest)
}

/// Compute the xorb hash from a footer and metadata slice.
pub fn xorb_hash_from_metadata(
    data_len: usize,
    footer: &[u8],
    metadata: &[u8],
) -> Result<XorbHash> {
    let footer = parse_xorb_footer(data_len, footer)?;
    let (_, hash) = parse_xorb_metadata(metadata, &footer)?;
    Ok(hash)
}

/// Decode chunk metadata and xorb hash from a footer and metadata slice.
pub fn xorb_chunks_from_metadata(
    data_len: usize,
    footer: &[u8],
    metadata: &[u8],
) -> Result<(Vec<ChunkMeta>, XorbHash)> {
    let footer = parse_xorb_footer(data_len, footer)?;
    parse_xorb_metadata(metadata, &footer)
}

/// Verify a compressed chunk payload against its metadata.
pub fn verify_compressed_chunk(meta: &ChunkMeta, compressed: &[u8]) -> Result<()> {
    let _ = decompress_chunk_data(meta, compressed)?;
    Ok(())
}

/// Decode one contiguous serialized chunk-payload range.
///
/// `payload` starts at `metas[0].offset` in the complete xorb. Raw ranges are
/// returned without copying; compressed ranges are decoded into owned bytes.
pub fn decode_chunk_range_bytes(metas: &[ChunkMeta], payload: Bytes) -> Result<(Bytes, Vec<u32>)> {
    if metas.is_empty() {
        if payload.is_empty() {
            return Ok((Bytes::new(), vec![0]));
        }
        return Err(corrupt("empty chunk range has payload bytes"));
    }

    let payload_start = metas[0].offset as usize;
    let mut expected_offset = payload_start;
    let mut decoded_size = 0u32;
    for meta in metas {
        decoded_size = extend_decoded_size(decoded_size, meta.uncompressed_len)?;
        if meta.offset as usize != expected_offset {
            return Err(corrupt("chunk range payloads are not contiguous"));
        }
        expected_offset = expected_offset
            .checked_add(meta.compressed_len as usize)
            .ok_or_else(|| corrupt("chunk range payload length overflow"))?;
    }
    if expected_offset - payload_start != payload.len() {
        return Err(corrupt("chunk range payload length mismatch"));
    }

    if metas
        .iter()
        .all(|meta| meta.scheme == CompressionScheme::None)
    {
        let mut offsets = Vec::with_capacity(metas.len() + 1);
        for meta in metas {
            let start = meta.offset as usize - payload_start;
            let end = start + meta.compressed_len as usize;
            let chunk = decompress_chunk_bytes(meta, payload.slice(start..end))?;
            #[expect(
                clippy::cast_possible_truncation,
                reason = "validated decoded range fits u32 offsets"
            )]
            offsets.push(start as u32);
            drop(chunk);
        }
        #[expect(
            clippy::cast_possible_truncation,
            reason = "validated decoded range fits u32 offsets"
        )]
        offsets.push(payload.len() as u32);
        return Ok((payload, offsets));
    }

    // Metadata is untrusted. Grow only after a decoded chunk has passed both
    // length and hash checks, rather than reserving its advertised total.
    let mut data = Vec::new();
    let mut offsets = Vec::with_capacity(metas.len() + 1);
    for meta in metas {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "validated decoded range fits u32 offsets"
        )]
        offsets.push(data.len() as u32);
        let start = meta.offset as usize - payload_start;
        let end = start + meta.compressed_len as usize;
        let chunk = decompress_chunk_bytes(meta, payload.slice(start..end))?;
        data.extend_from_slice(&chunk.data);
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "validated decoded range fits u32 offsets"
    )]
    offsets.push(data.len() as u32);
    Ok((Bytes::from(data), offsets))
}

fn parse_xorb_footer(data_len: usize, footer: &[u8]) -> Result<ParsedXorbFooter> {
    if data_len < FOOTER_SIZE {
        return Err(corrupt("xorb too small for footer"));
    }
    if data_len > MAX_XORB_SIZE {
        return Err(corrupt(format!(
            "xorb exceeds maximum size of {MAX_XORB_SIZE} bytes"
        )));
    }
    if footer.len() != FOOTER_SIZE {
        return Err(corrupt("bad footer length"));
    }
    if &footer[FOOTER_SIZE - XORB_MAGIC.len()..] != XORB_MAGIC {
        return Err(corrupt("invalid xorb magic"));
    }

    let num_chunks = u32::from_le_bytes(
        footer[0..4]
            .try_into()
            .map_err(|_| corrupt("bad num_chunks bytes"))?,
    );
    let meta_offset = u64::from_le_bytes(
        footer[4..12]
            .try_into()
            .map_err(|_| corrupt("bad meta_offset bytes"))?,
    );
    let meta_offset =
        usize::try_from(meta_offset).map_err(|_| corrupt("meta_offset does not fit usize"))?;
    let payload_digest = footer[12..44]
        .try_into()
        .map_err(|_| corrupt("bad payload digest bytes"))?;
    let num_chunks_usize =
        usize::try_from(num_chunks).map_err(|_| corrupt("num_chunks does not fit usize"))?;
    if num_chunks_usize > *MAX_XORB_CHUNKS {
        return Err(corrupt(format!(
            "xorb contains {num_chunks_usize} chunks; maximum is {}",
            *MAX_XORB_CHUNKS
        )));
    }
    let metadata_len = num_chunks_usize
        .checked_mul(CHUNK_META_ENTRY_SIZE)
        .ok_or_else(|| corrupt("metadata size overflow"))?;
    let expected_len = meta_offset
        .checked_add(metadata_len)
        .and_then(|len| len.checked_add(FOOTER_SIZE))
        .ok_or_else(|| corrupt("xorb size overflow"))?;
    if expected_len != data_len {
        return Err(corrupt("metadata region size mismatch"));
    }

    Ok(ParsedXorbFooter {
        num_chunks,
        region: XorbMetadataRegion {
            offset: meta_offset,
            len: metadata_len,
        },
        payload_digest,
    })
}

fn parse_xorb_metadata(
    metadata: &[u8],
    footer: &ParsedXorbFooter,
) -> Result<(Vec<ChunkMeta>, XorbHash)> {
    if metadata.len() != footer.region.len {
        return Err(corrupt("metadata slice length mismatch"));
    }

    let num_chunks =
        usize::try_from(footer.num_chunks).map_err(|_| corrupt("num_chunks does not fit usize"))?;
    let mut chunks = Vec::with_capacity(num_chunks);
    let mut hash_pairs = Vec::with_capacity(num_chunks);
    let mut cursor = 0usize;
    let mut expected_payload_offset = 0u64;
    let mut decoded_size = 0u32;
    for _ in 0..num_chunks {
        let hash_bytes: [u8; 32] = metadata[cursor..cursor + 32]
            .try_into()
            .map_err(|_| corrupt("bad chunk hash bytes"))?;
        let hash = MerkleHash::from(hash_bytes);
        cursor += 32;

        let offset = u32::from_le_bytes(
            metadata[cursor..cursor + 4]
                .try_into()
                .map_err(|_| corrupt("bad chunk offset"))?,
        );
        cursor += 4;

        let compressed_len = u32::from_le_bytes(
            metadata[cursor..cursor + 4]
                .try_into()
                .map_err(|_| corrupt("bad compressed_len"))?,
        );
        cursor += 4;

        let uncompressed_len = u32::from_le_bytes(
            metadata[cursor..cursor + 4]
                .try_into()
                .map_err(|_| corrupt("bad uncompressed_len"))?,
        );
        decoded_size = extend_decoded_size(decoded_size, uncompressed_len)?;
        cursor += 4;

        let scheme_byte = metadata[cursor];
        let scheme = CompressionScheme::try_from(scheme_byte)
            .map_err(|_| corrupt("invalid compression scheme byte"))?;
        cursor += 1;

        let chunk_end = (offset as u64).saturating_add(compressed_len as u64);
        if u64::from(offset) != expected_payload_offset || chunk_end > footer.region.offset as u64 {
            return Err(corrupt(
                "chunk payload ranges are not contiguous before metadata",
            ));
        }
        expected_payload_offset = chunk_end;

        hash_pairs.push((hash, u64::from(uncompressed_len)));
        chunks.push(ChunkMeta {
            hash,
            offset,
            compressed_len,
            uncompressed_len,
            scheme,
        });
    }
    if expected_payload_offset != footer.region.offset as u64 {
        return Err(corrupt(
            "chunk payload ranges do not cover the serialized payload region",
        ));
    }

    Ok((chunks, xorb_hash(&hash_pairs)))
}

/// Decode one compressed chunk within its declared length, without checking
/// its hash.
pub(crate) fn decode_chunk(
    scheme: CompressionScheme,
    uncompressed_len: u32,
    compressed: &[u8],
) -> Result<std::borrow::Cow<'_, [u8]>> {
    validate_chunk_size(uncompressed_len)?;
    let decompressed = if scheme == CompressionScheme::None {
        std::borrow::Cow::Borrowed(compressed)
    } else {
        let mut output = DecodedChunkBuffer {
            bytes: Vec::new(),
            limit: uncompressed_len as usize,
        };
        // BG4's upstream reader buffers before writing. Decode its LZ4 frame
        // through the same bound first, then regroup the accepted bytes.
        let frame_scheme = if scheme == CompressionScheme::ByteGrouping4LZ4 {
            CompressionScheme::LZ4
        } else {
            scheme
        };
        frame_scheme
            .decompress_from_reader(&mut std::io::Cursor::new(compressed), &mut output)
            .map_err(|source| XetError::Decompress {
                scheme: scheme.into(),
                source,
            })?;
        let bytes = if scheme == CompressionScheme::ByteGrouping4LZ4 {
            xet_core_structures::xorb_object::byte_grouping::bg4::bg4_regroup(&output.bytes)
        } else {
            output.bytes
        };
        std::borrow::Cow::Owned(bytes)
    };
    if decompressed.len() != uncompressed_len as usize {
        return Err(corrupt(format!(
            "decompressed chunk length {} does not match metadata length {}",
            decompressed.len(),
            uncompressed_len,
        )));
    }
    Ok(decompressed)
}

fn decompress_chunk_data<'a>(
    meta: &ChunkMeta,
    compressed: &'a [u8],
) -> Result<std::borrow::Cow<'a, [u8]>> {
    let decompressed = decode_chunk(meta.scheme, meta.uncompressed_len, compressed)?;
    let hash = compute_data_hash(&decompressed);
    if hash != meta.hash {
        return Err(XetError::CorruptObject {
            path: format!("chunk at offset {}", meta.offset),
            reason: format!("hash mismatch: expected {}, got {}", meta.hash, hash),
        });
    }
    Ok(decompressed)
}

struct DecodedChunkBuffer {
    bytes: Vec<u8>,
    limit: usize,
}

impl std::io::Write for DecodedChunkBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self
            .bytes
            .len()
            .checked_add(bytes.len())
            .is_none_or(|len| len > self.limit)
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "decoded chunk exceeds declared length of {} bytes",
                    self.limit
                ),
            ));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn extend_decoded_size(total: u32, chunk_len: u32) -> Result<u32> {
    validate_chunk_size(chunk_len)?;
    total
        .checked_add(chunk_len)
        .ok_or_else(|| corrupt("decoded xorb size exceeds u32 offset layout"))
}

fn validate_chunk_size(uncompressed_len: u32) -> Result<()> {
    if u64::from(uncompressed_len) <= MAX_XORB_SIZE as u64 {
        return Ok(());
    }
    Err(corrupt(format!(
        "chunk is {uncompressed_len} bytes; maximum is {} bytes",
        MAX_XORB_SIZE
    )))
}

fn decompress_chunk_bytes(meta: &ChunkMeta, compressed: Bytes) -> Result<Chunk> {
    let data = match decompress_chunk_data(meta, &compressed)? {
        std::borrow::Cow::Borrowed(_) => compressed,
        std::borrow::Cow::Owned(data) => Bytes::from(data),
    };
    // The shared decoder verified this hash. Preserve the raw Bytes slice
    // without allocating a copy or hashing the decoded chunk a second time.
    Ok(Chunk {
        hash: meta.hash,
        data,
    })
}

fn corrupt(reason: impl AsRef<str>) -> XetError {
    XetError::CorruptObject {
        path: "xorb".to_string(),
        reason: reason.as_ref().to_string(),
    }
}

#[cfg(test)]
#[path = "parser_tests.rs"]
mod tests;
