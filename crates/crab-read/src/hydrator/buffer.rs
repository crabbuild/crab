use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use crab_xet::hash::MerkleHash;

use crate::{ReadError, Result};

pub(super) struct ReconstructionBuffer(Arc<Mutex<State>>);

struct State {
    bytes: Option<Vec<u8>>,
    expected: usize,
    exceeded: bool,
}

impl ReconstructionBuffer {
    pub(super) fn new(size: u64) -> Result<Self> {
        let expected = usize::try_from(size)
            .map_err(|source| ReadError::Io(io::Error::new(io::ErrorKind::OutOfMemory, source)))?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(expected)
            .map_err(|source| ReadError::Io(io::Error::new(io::ErrorKind::OutOfMemory, source)))?;
        Ok(Self(Arc::new(Mutex::new(State {
            bytes: Some(bytes),
            expected,
            exceeded: false,
        }))))
    }

    pub(super) fn writer(&self) -> impl Write + Send + 'static {
        BufferWriter(Arc::clone(&self.0))
    }

    pub(super) fn finish(self, outcome: Result<()>, file_hash: &MerkleHash) -> Result<Vec<u8>> {
        let mut state = self
            .0
            .lock()
            .map_err(|_| ReadError::internal("reconstruction buffer poisoned"))?;
        let bytes = state
            .bytes
            .take()
            .ok_or_else(|| ReadError::internal("reconstruction buffer closed"))?;
        // This writer's bound is an integrity failure, not an arbitrary I/O
        // failure. Other source failures retain precedence over short output.
        if state.exceeded {
            return Err(ReadError::CorruptObject {
                path: file_hash.hex(),
                reason: format!(
                    "reconstruction exceeds declared output size of {} bytes",
                    state.expected
                ),
            });
        }
        outcome?;
        if bytes.len() != state.expected {
            return Err(ReadError::CorruptObject {
                path: file_hash.hex(),
                reason: format!(
                    "reconstruction size mismatch: expected {}, got {}",
                    state.expected,
                    bytes.len()
                ),
            });
        }
        Ok(bytes)
    }
}

impl Drop for ReconstructionBuffer {
    fn drop(&mut self) {
        // Background writers can outlive a cancelled reconstruction future.
        // They retain the closed handle, not its potentially large allocation.
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        drop(state.bytes.take());
    }
}

struct BufferWriter(Arc<Mutex<State>>);

impl Write for BufferWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut state = self
            .0
            .lock()
            .map_err(|_| io::Error::other("reconstruction buffer poisoned"))?;
        let State {
            bytes: output,
            expected,
            exceeded,
        } = &mut *state;
        let output = output.as_mut().ok_or_else(|| {
            io::Error::new(io::ErrorKind::BrokenPipe, "reconstruction buffer closed")
        })?;
        if *exceeded || bytes.len() > *expected - output.len() {
            *exceeded = true;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "reconstructed output exceeds declared size",
            ));
        }
        // Capacity was reserved fallibly before reconstruction. This checked
        // append cannot reallocate in response to an oversized source write.
        output.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
#[path = "buffer_tests.rs"]
mod tests;
