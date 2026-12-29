//! Bounded, filesystem-free Git repository reads from Crab object storage.

mod budget;
mod cache;
mod commit_graph;
mod delta_order;
mod error;
mod inventory;
mod metrics;
mod objects;
mod operation;
mod pack;
mod pack_space;
mod path;
mod path_state;
mod reader;
mod refs;
mod repository;
mod resident;
mod revision;
mod runtime;
mod sideband;
mod snapshot;
mod state;
mod traversal;
mod tree_listing;
mod versions;
mod visibility;

pub use budget::BudgetDimension;
pub use crab_metadata::git_visibility::{GitCatalogVisibilityIndex, GitVisibilityIndex};
pub use error::{
    BlameUnsupportedReason, CorruptionStage, CursorError, DeltaCorruption, Error,
    InflatedEntryError, PathError, RepositoryDiagnostic, RepositoryStateError, Result,
    RevisionError,
};
pub use inventory::PackInventory;
pub use metrics::{
    CacheAccess, CacheOutcome, MetricKind, MetricObservation, MetricOutcome, NoopMetrics,
    RemoteGitMetrics,
};
pub use objects::{
    AnnotatedTag, Blob, BlobMetadata, Commit, CommitSummary, ContentClassification, EntryKind,
    EntryMode, Signature, SignatureHeader, TreeEntry,
};
pub use operation::{OperationContext, OperationKind, ShallowClosureSelection};
pub use pack::{
    CompletedClosures, DownloadedPackInventory, GENERATED_PACK_CACHE_VERSION, GeneratedPack,
    GeneratedPackCacheKey, GeneratedPackLease, GeneratedPackLeaseAttempt, GeneratedPackLeaseError,
    GeneratedPackLeaseProvider, GeneratedPackRequestCacheError, GeneratedPackRequestCacheKey,
    PackDownloadProgress, PackFollower,
};
pub use pack_space::PackSpace;
pub use path::GitPath;
pub use reader::{
    RemoteGitObject, RemoteGitObjectMetadata, RemoteGitPackSource, RemoteGitSidecarRange,
    SnapshotLookupSources,
};
pub use refs::{HeadReference, RepositoryRef, RepositoryRefs};
pub use repository::{CapturedRepository, RemoteGitRepository};
pub use repository::{ObjectLimits, OperationLimits, RepositoryIdentity, RepositoryOptions};
pub use resident::ReadReservation;
pub use revision::{ResolvedRevision, Revision};
pub use runtime::{RemoteGitRuntime, RuntimeOptions, RuntimeSnapshot};
pub use sideband::GrowingPack;
pub use snapshot::{
    ArchiveReader, CommitMembership, DirectoryPage, RemoteGitSnapshot, SharedBlame,
};
pub use traversal::{
    ArchiveEntry, ArchiveStream, Blame, BlameRange, ChangeKind, Comparison, Diff,
    DiffClassification, DiffHunk, DirectoryMetadata, HistoryTraversal, Page, PageCursor,
    PageRequest, PathHistoryEntry, Submodule, Symlink, TreeChange,
};
pub use tree_listing::{TreeListingItem, TreeListingPage, TreeListingRequest};
pub use versions::{RELATED_OBJECTS, VersionPair};
