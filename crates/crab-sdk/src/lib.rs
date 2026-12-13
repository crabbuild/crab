#![cfg_attr(
    all(feature = "local", feature = "service"),
    doc = include_str!("../README.md")
)]
#![cfg_attr(
    not(all(feature = "local", feature = "service")),
    doc = "Asynchronous Rust client for remote, local, and managed Crab repository workflows."
)]

#[cfg(feature = "remote")]
mod archive;
mod builder;
#[cfg(feature = "remote")]
mod client;
#[cfg(feature = "remote")]
mod content;
mod error;
#[cfg(feature = "local")]
#[path = "local/mod.rs"]
mod local_impl;
#[cfg(feature = "service")]
#[path = "managed.rs"]
mod managed_impl;
#[cfg(feature = "publish")]
mod mutation;
#[cfg(feature = "remote")]
mod operation_options;
#[cfg(feature = "remote")]
mod progress;
#[cfg(feature = "remote")]
mod read_limits;
#[cfg(feature = "remote")]
mod read_types;
#[cfg(feature = "remote")]
mod remote_error;
#[cfg(feature = "remote")]
mod repository;
#[cfg(feature = "remote")]
mod request;
#[cfg(feature = "remote")]
mod runtime;
mod store_options;
#[cfg(feature = "remote")]
mod stream;
mod value;

#[cfg(feature = "local")]
#[path = "api/local.rs"]
pub mod local;
#[cfg(feature = "service")]
#[path = "api/managed.rs"]
pub mod managed;
#[cfg(feature = "remote")]
#[path = "api/operation.rs"]
pub mod operation;
#[cfg(feature = "remote")]
#[path = "api/remote.rs"]
pub mod remote;
#[cfg(feature = "results")]
#[path = "api/results.rs"]
pub mod results;
#[path = "api/storage.rs"]
pub mod storage;

pub use builder::ClientBuilder;
#[cfg(feature = "remote")]
pub use client::Client;
pub use error::{Error, ErrorKind, Result};
#[cfg(feature = "publish")]
pub use mutation::WritePolicy;
#[cfg(feature = "remote")]
pub use repository::{OpenOptions, Repository, RepositoryMode};
pub use value::{GitPath, HashAlgorithm, ObjectId, RepositoryLocator, Revision};

// Internal paths stay concise while the only public paths are the task
// namespaces above.
#[cfg(feature = "remote")]
pub(crate) use archive::{ArchiveStream, ContentMode};
#[cfg(feature = "remote")]
pub(crate) use client::ReadOptions;
#[cfg(all(feature = "publish", test))]
pub(crate) use client::RepositoryCapability;
#[cfg(feature = "files")]
pub(crate) use content::ContentCache;
#[cfg(feature = "remote")]
pub(crate) use content::ContentStream;
#[cfg(feature = "remote")]
pub(crate) use error::OperationId;
#[cfg(feature = "local")]
pub(crate) use local_impl::{LocalExecutionPolicy, LocalRepository, LocalTools};
#[cfg(feature = "service")]
pub(crate) use managed_impl::ManagedOptions;
#[cfg(any(feature = "local", all(feature = "publish", test)))]
pub(crate) use mutation::CommitIdentity;
#[cfg(feature = "publish")]
pub(crate) use mutation::{
    CommitOptions, CommitReceipt, FileEdit, MutationOutcome, Readiness, RecoveryToken, RefBatch,
    RefRejection, RefUpdate,
};
#[cfg(all(feature = "remote", test))]
pub(crate) use operation_options::Cancellation;
#[cfg(feature = "remote")]
pub(crate) use operation_options::OperationOptions;
#[cfg(all(feature = "remote", test))]
pub(crate) use progress::ProgressEvent;
#[cfg(feature = "remote")]
pub(crate) use progress::{Progress, ProgressUpdate};
#[cfg(feature = "remote")]
pub(crate) use read_limits::ReadLimits;
#[cfg(feature = "publish")]
pub(crate) use read_types::EntryMode;
#[cfg(feature = "remote")]
pub(crate) use read_types::{Blame, Commit, Diff, HistoryTraversal, Page, PageRequest, TreeEntry};
#[cfg(feature = "remote")]
pub(crate) use request::Request;
pub(crate) use store_options::DirectStoreOptions;
