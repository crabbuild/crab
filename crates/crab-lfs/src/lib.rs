//! Git LFS object storage contracts for Crab.
//!
//! This crate owns the object-store layout and integrity checks for Git LFS
//! object bytes. Git LFS pointer parsing stays in `crab-git`; CLI command
//! output, transfer-agent protocol handling, and lifecycle commands stay in
//! higher crates.

pub mod local;
pub mod lock;
pub mod object_store;
mod read_cache;
mod read_session;
pub use read_cache::LfsReadCache;
pub use read_session::LfsReadSession;

pub use lock::{LfsLockError, LfsLockManager, LockAuthority, LockRecord, LockResult};
pub use object_store::{LfsByteStream, LfsError, LfsObjectStore, Result};
