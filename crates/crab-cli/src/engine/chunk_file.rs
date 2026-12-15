//! Per-file async chunker driver.
//!
//! Reads from an [`AsyncRead`] source in 128 KiB buffers, then offloads
//! the CPU-bound gearhash CDC work to [`tokio::task::spawn_blocking`].
//! A running BLAKE3 file hash is computed over the raw bytes so callers
//! get both the chunk list and the content-addressed file identity in a
//! single pass.

use tokio::io::{AsyncRead, AsyncReadExt};

use crate::core::error::Result;
use crab_xet::chunker::{Chunk, GearChunker};
use crab_xet::hash::MerkleHash;

/// Read buffer size: 128 KiB.
const READ_BUF_SIZE: usize = 128 * 1024;

/// Result of chunking an entire file stream.
pub struct ChunkResult {
    /// Content-defined chunks produced by gearhash CDC.
    pub chunks: Vec<Chunk>,
    /// Raw BLAKE3 hash over the complete file contents.
    pub file_hash: MerkleHash,
    /// Total bytes read from the source.
    pub total_bytes: u64,
}

/// Chunks an entire async byte stream, returning chunks and a file hash.
///
/// Reads from `reader` in 128 KiB buffers, accumulates the raw bytes,
/// then offloads gearhash CDC and blake3 hashing to
/// [`tokio::task::spawn_blocking`] so the tokio runtime stays
/// responsive.
///
/// # Errors
///
/// Returns [`CrabError::Io`] on read failure and
/// [`CrabError::Internal`] if the blocking task panics.
pub async fn chunk_file<R: AsyncRead + Unpin + Send + 'static>(
    mut reader: R,
) -> Result<ChunkResult> {
    // Accumulate all bytes on the async side — IO-bound work stays on
    // the runtime.  A typical large file is tens of MiB; holding it in
    // memory is fine and avoids the complexity of shuttling GearChunker
    // state in and out of spawn_blocking.
    let mut data = Vec::new();
    let mut buf = vec![0u8; READ_BUF_SIZE];

    loop {
        let n = reader.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&buf[..n]);
    }

    let total_bytes = data.len() as u64;

    // CPU-bound: gearhash chunking + BLAKE3 file hash.
    let result = tokio::task::spawn_blocking(move || {
        let file_hash = MerkleHash::from(*blake3::hash(&data).as_bytes());

        let mut chunker = GearChunker::new();
        let mut chunks = Vec::new();

        for block in data.chunks(READ_BUF_SIZE) {
            chunks.extend(chunker.feed(block));
        }
        if let Some(last) = chunker.finalize() {
            chunks.push(last);
        }

        ChunkResult {
            chunks,
            file_hash,
            total_bytes,
        }
    })
    .await
    .map_err(|e| crate::core::error::CrabError::Internal(e.to_string()))?;

    Ok(result)
}

#[cfg(test)]
#[path = "chunk_file_tests.rs"]
mod tests;
