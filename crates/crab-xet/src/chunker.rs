//! Content-defined chunking via gearhash.

use bytes::Bytes;

pub use xet_data::deduplication::Chunk;
pub use xet_data::deduplication::constants::TARGET_CHUNK_SIZE;

use xet_data::deduplication::Chunker;

/// Content-defined chunker backed by gearhash rolling hash.
///
/// Wraps [`xet_data::deduplication::Chunker`] with convenience methods for
/// feeding data incrementally and finalizing the stream.
pub struct GearChunker {
    inner: Chunker,
}

impl Default for GearChunker {
    fn default() -> Self {
        Self::new()
    }
}

impl GearChunker {
    /// Creates a chunker with the default 64 KiB target chunk size.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Chunker::default(),
        }
    }

    /// Feeds a byte slice and returns any complete chunks produced.
    pub fn feed(&mut self, input: &[u8]) -> Vec<Chunk> {
        self.inner.next_block(input, false)
    }

    /// Zero-copy variant of [`feed`](Self::feed) using [`Bytes`].
    pub fn feed_bytes(&mut self, input: &Bytes) -> Vec<Chunk> {
        self.inner.next_block_bytes(input, false)
    }

    /// Flushes any buffered data as a final chunk.
    #[must_use]
    pub fn finalize(mut self) -> Option<Chunk> {
        self.inner.finish()
    }
}

#[cfg(test)]
#[path = "chunker_tests.rs"]
mod tests;
