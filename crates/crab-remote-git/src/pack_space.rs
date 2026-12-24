//! Admission of the local files that response packs need.

use std::{
    io,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use tempfile::{NamedTempFile, TempDir};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::{Error, Result};

/// Longest wait for space that other responses return once their clients have them.
const LONGEST_WAIT: Duration = Duration::from_secs(30);
const RETRY_AFTER: Duration = Duration::from_millis(50);

/// Local disk space that a service shares between response packs and its other files.
///
/// A response takes the space of its files before it writes them, and returns it once
/// they are deleted.
pub trait PackSpace: Send + Sync {
    /// Where the files of responses go.
    fn directory(&self) -> &Path;

    /// Most bytes that all responses may hold together.
    fn capacity(&self) -> u64;

    /// Take `bytes` for one response if they are free now.
    fn try_acquire(&self, bytes: u64) -> bool;

    /// Return bytes that a response took.
    fn release(&self, bytes: u64);
}

/// Disk space of one response, returned when its last clone drops.
#[derive(Clone)]
pub(crate) struct ResponseSpace(Arc<Held>);

struct Held {
    /// `None` leaves the size of responses to the caller, for example in a client.
    space: Option<Arc<dyn PackSpace>>,
    bytes: AtomicU64,
}

impl ResponseSpace {
    pub(crate) fn new(space: Option<Arc<dyn PackSpace>>) -> Self {
        let bytes = AtomicU64::new(0);
        Self(Arc::new(Held { space, bytes }))
    }

    /// Hold at least `bytes` if they are free now.
    ///
    /// # Errors
    ///
    /// Fails when a response of this size can never fit.
    pub(crate) fn try_grow_to(&self, bytes: u64) -> Result<bool> {
        let Some(space) = &self.0.space else {
            return Ok(true);
        };
        let more = bytes.saturating_sub(self.0.bytes.load(Ordering::Acquire));
        if more == 0 {
            return Ok(true);
        }
        if bytes > space.capacity() {
            return Err(Error::LimitExceeded {
                limit: "local disk space for response packs",
                actual: bytes,
                maximum: space.capacity(),
            });
        }
        if !space.try_acquire(more) {
            return Ok(false);
        }
        self.0.bytes.fetch_add(more, Ordering::AcqRel);
        Ok(true)
    }

    /// Hold at least `bytes`, and wait while other files use them.
    ///
    /// # Errors
    ///
    /// Fails when a response of this size can never fit, or when too little became free
    /// for as long as a client is worth keeping.
    pub(crate) async fn grow_to(&self, bytes: u64, cancellation: &CancellationToken) -> Result<()> {
        let deadline = Instant::now() + LONGEST_WAIT;
        while !self.try_grow_to(bytes)? {
            if Instant::now() >= deadline {
                return Err(Error::ResponseSpaceBusy);
            }
            tokio::select! {
                biased;
                () = cancellation.cancelled() => return Err(Error::Cancelled),
                () = tokio::time::sleep(RETRY_AFTER) => {}
            }
        }
        Ok(())
    }

    /// Create a file that this space pays for.
    pub(crate) fn file(&self) -> io::Result<NamedTempFile> {
        match &self.0.space {
            Some(space) => NamedTempFile::new_in(space.directory()),
            None => NamedTempFile::new(),
        }
    }

    /// Create a directory whose files this space pays for.
    pub(crate) fn workspace(&self) -> io::Result<TempDir> {
        match &self.0.space {
            Some(space) => TempDir::new_in(space.directory()),
            None => TempDir::new(),
        }
    }

    /// Keep only what a finished pack of `bytes` needs.
    pub(crate) fn shrink_to(&self, bytes: u64) {
        let held = self.0.bytes.fetch_min(bytes, Ordering::AcqRel);
        self.0.release(held.saturating_sub(bytes));
    }
}

impl Held {
    fn release(&self, bytes: u64) {
        if let Some(space) = &self.space {
            space.release(bytes);
        }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.release(self.bytes.load(Ordering::Acquire));
    }
}

#[cfg(test)]
#[path = "pack_space_tests.rs"]
pub(crate) mod tests;
