//! The chunk framing of Xet CAS transfers.
//!
//! Xet clients upload a xorb, and download chunk ranges, as consecutive
//! frames: an 8-byte header naming the compression scheme and both lengths,
//! then the compressed chunk bytes. Crab stores the same compressed bytes and
//! keeps the scheme and lengths in its chunk metadata, so converting either
//! way leaves every chunk, and therefore the xorb hash, unchanged.

use xet_core_structures::merklehash::{MerkleHash, compute_data_hash, xorb_hash};
use xet_core_structures::xorb_object::{
    XORB_CHUNK_HEADER_LENGTH, XorbChunkHeader, parse_chunk_header, write_chunk_header,
};

use crate::error::{Result, XetError};
use crate::xorb::format::{ChunkMeta, MAX_XORB_CHUNKS, MAX_XORB_SIZE, seal};
use crate::xorb::parser::{decode_chunk, verify_compressed_chunk};

/// Builds a Crab xorb from the chunk frames of an uploaded Xet xorb.
///
/// Every chunk must decode within its declared length, and the chunk hashes
/// must produce `expected`. The compressed bytes are kept as sent.
pub fn crab_xorb_from_frames(frames: &[u8], expected: &MerkleHash) -> Result<Vec<u8>> {
    if frames.len() > MAX_XORB_SIZE {
        return Err(invalid("the xorb exceeds the maximum xorb size"));
    }
    let mut chunks = Vec::new();
    let mut payload = Vec::with_capacity(frames.len());
    let mut rest = frames;
    while !rest.is_empty() {
        if chunks.len() == *MAX_XORB_CHUNKS {
            return Err(invalid("the xorb has too many chunks"));
        }
        let (header, body) = rest
            .split_first_chunk::<XORB_CHUNK_HEADER_LENGTH>()
            .ok_or_else(|| invalid("a chunk header is truncated"))?;
        let header = parse_chunk_header(*header)
            .map_err(|error| invalid(format!("a chunk header is invalid: {error}")))?;
        let scheme = header
            .get_compression_scheme()
            .map_err(|error| invalid(format!("a chunk scheme is invalid: {error}")))?;
        let compressed_len = header.get_compressed_length();
        let uncompressed_len = header.get_uncompressed_length();
        let (compressed, next) = body
            .split_at_checked(compressed_len as usize)
            .ok_or_else(|| invalid("a chunk is truncated"))?;
        let hash = compute_data_hash(&decode_chunk(scheme, uncompressed_len, compressed)?);
        chunks.push(ChunkMeta {
            hash,
            // The payload is bounded by MAX_XORB_SIZE, so offsets fit in u32.
            offset: payload.len() as u32,
            compressed_len,
            uncompressed_len,
            scheme,
        });
        payload.extend_from_slice(compressed);
        rest = next;
    }
    if chunks.is_empty() {
        return Err(invalid("the xorb has no chunks"));
    }
    let pairs = chunks
        .iter()
        .map(|chunk| (chunk.hash, u64::from(chunk.uncompressed_len)))
        .collect::<Vec<_>>();
    if xorb_hash(&pairs) != *expected {
        return Err(invalid("the chunks do not hash to the xorb's name"));
    }
    Ok(seal(payload, &chunks).0)
}

/// Frames consecutive chunks of a Crab xorb for an Xet client, verifying
/// each chunk's hash first.
///
/// `payload` holds the compressed bytes of `chunks`, starting at the first
/// chunk's offset.
pub fn frames(chunks: &[ChunkMeta], payload: &[u8]) -> Result<Vec<u8>> {
    let Some(first) = chunks.first() else {
        return Ok(Vec::new());
    };
    let mut framed = Vec::with_capacity(payload.len() + chunks.len() * XORB_CHUNK_HEADER_LENGTH);
    for chunk in chunks {
        // Xet frame headers carry 24-bit lengths.
        if chunk.compressed_len >= 1 << 24 || chunk.uncompressed_len >= 1 << 24 {
            return Err(XetError::Layout {
                field: "Xet chunk frame length".to_owned(),
                value: chunk.compressed_len.max(chunk.uncompressed_len).to_string(),
            });
        }
        let start = chunk
            .offset
            .checked_sub(first.offset)
            .ok_or_else(|| invalid("chunk offsets are out of order"))? as usize;
        let compressed = payload
            .get(start..start + chunk.compressed_len as usize)
            .ok_or_else(|| invalid("a chunk lies outside the payload"))?;
        verify_compressed_chunk(chunk, compressed)?;
        let header =
            XorbChunkHeader::new(chunk.scheme, chunk.compressed_len, chunk.uncompressed_len);
        write_chunk_header(&mut framed, &header).map_err(|source| XetError::ShardReplayIo {
            section: "Xet chunk frames",
            source,
        })?;
        framed.extend_from_slice(compressed);
    }
    Ok(framed)
}

fn invalid(reason: impl Into<String>) -> XetError {
    XetError::CorruptObject {
        path: "uploaded xorb".to_owned(),
        reason: reason.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xorb::builder::{RunId, XorbBuilder};
    use crate::xorb::format::{CHUNK_META_ENTRY_SIZE, FOOTER_SIZE};
    use crate::xorb::parser::XorbParser;

    fn built() -> (Vec<u8>, MerkleHash, Vec<u8>) {
        let mut builder = XorbBuilder::new();
        let mut content = Vec::new();
        for index in 0..6u8 {
            // Repetitive chunks compress; the last ones stay raw.
            let data = if index < 4 {
                vec![index; 9000]
            } else {
                (0..7000u32)
                    .map(|n| (n.wrapping_mul(2654435761) >> 13) as u8 ^ index)
                    .collect()
            };
            let chunk =
                xet_core_structures::xorb_object::Chunk::new(bytes::Bytes::from(data.clone()));
            builder.push(&chunk, RunId(0)).unwrap();
            content.extend_from_slice(&data);
        }
        let xorb = builder.finalize().unwrap().remove(0);
        (xorb.bytes.to_vec(), xorb.hash, content)
    }

    fn framed(parser: &XorbParser, crab: &[u8]) -> Vec<u8> {
        let chunks = (0..parser.num_chunks())
            .map(|index| *parser.chunk_meta(index).unwrap())
            .collect::<Vec<_>>();
        let payload = &crab[..crab.len() - chunks.len() * CHUNK_META_ENTRY_SIZE - FOOTER_SIZE];
        frames(&chunks, payload).unwrap()
    }

    #[test]
    fn frames_round_trip_to_the_same_xorb() {
        let (crab, hash, content) = built();
        let parser = XorbParser::parse(bytes::Bytes::from(crab.clone())).unwrap();
        let framed = framed(&parser, &crab);

        // The upstream decoder reads Crab's frames as the original bytes.
        let (decoded, _) = xet_core_structures::xorb_object::deserialize_chunks(
            &mut std::io::Cursor::new(&framed),
        )
        .unwrap();
        assert_eq!(decoded, content);
        assert_eq!(crab_xorb_from_frames(&framed, &hash).unwrap(), crab);
    }

    #[test]
    fn frames_that_do_not_hash_to_their_name_are_refused() {
        let (crab, _, _) = built();
        let parser = XorbParser::parse(bytes::Bytes::from(crab.clone())).unwrap();
        let framed = framed(&parser, &crab);
        assert!(crab_xorb_from_frames(&framed, &MerkleHash::default()).is_err());
        assert!(crab_xorb_from_frames(&framed[..framed.len() - 1], &parser.hash()).is_err());
    }
}
