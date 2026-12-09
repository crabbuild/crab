//! Low-dependency Git contracts and repository mechanics for Crab.

pub mod batch;
pub mod delta;
pub mod discover;
#[cfg(feature = "facade")]
pub mod facade;
pub mod fetch_wire;
pub mod filter_attr_cache;
pub mod import_graph;
pub mod incoming_pack;
#[cfg(feature = "facade")]
pub mod index_stat;
pub mod lfs_pointer;
mod object_check;
pub mod odb_adapter;
pub mod pack;
pub mod pack_locator;
pub mod pack_stream;
pub mod pack_writer;
pub mod pointer_detect;
pub mod pointer_intent;
pub mod pointer_ref;
pub mod pre_push;
#[cfg(feature = "process")]
pub mod process;
pub mod push_state;
pub mod receive_plan;
pub mod receive_wire;
pub mod ref_resolve;
pub mod refname;
pub mod reject_reason;
pub mod repack;
pub mod shared_visibility;
pub mod tag;
pub mod url;
pub mod walk;
pub mod worktree;

pub use filter_attr_cache::{FilterAttrCache, FilterEntry, FilterKind, collect_all_entries};
pub use lfs_pointer::{
    LFS_VERSION_URL, LfsExtension, LfsPointer, LfsPointerError, MAX_LFS_POINTER_SIZE,
};
pub use odb_adapter::{CrabOdb, NoopXorbResolver, OdbError, XorbBlobResolver};
pub use pack::{
    IndexedPack, InstalledPack, PackError, index_pack_file, initialize_bare_git_dir,
    install_pack_file_from_path, object_kinds_from_git_dir, verify_pack_sha1,
};
pub use pack_locator::{
    PackKindMetadataIter, PackLocationIter, PackLocatorError, PackObjectLocation,
    decode_pack_kind_metadata, decode_pack_kind_metadata_external_bases,
    decode_pack_kind_metadata_iter, decode_pack_kind_metadata_records,
    decode_pack_kind_metadata_with_external_deltas, encode_pack_kind_metadata,
    encode_pack_kind_metadata_with_external_deltas, max_pack_index_size,
    max_pack_kind_metadata_external_bases, max_pack_kind_metadata_size, pack_kind_metadata_size,
    pack_reverse_index_size, validate_pack_kind_metadata, write_pack_reverse_index,
};
pub use pointer_detect::{PointerKind, classify};
pub use pointer_ref::{PointerRefError, resolve_pointer_commit, resolve_pointer_ref};
pub use push_state::PushState;
pub use refname::{RefNameError, validate_push_refname};
pub use reject_reason::FetchRejectReason;
pub use tag::{AnnotatedTagRef, TagPeelError, annotated_tag_refs_at, peeled_tag_refs_at};
pub use url::{
    AzureStorageTarget, Cloud, CrabUrl, DirectRepository, ManagedRepository, ObjectUrl,
    RepositoryLocator, RepositoryUrl, UrlError, UrlForm, normalize_repository_bucket,
    normalize_repository_prefix,
};
pub use walk::{
    LfsPointerBlob, PointerBlob, ReachableSet, WalkError, walk_reachable, walk_reachable_bounded,
    walk_reachable_by_ref, walk_reachable_by_ref_bounded,
};

/// Create a Git command for physical objects and their unmodified ancestry.
///
/// Requires an explicit Git directory. Local replacements, grafts and shallow
/// boundaries cannot change this view; callers own transport and process lifetime.
#[must_use]
pub fn raw_object_command(git_dir: &std::path::Path) -> std::process::Command {
    let mut command = std::process::Command::new("git");
    command
        .args(["--no-replace-objects", "--git-dir"])
        .arg(git_dir)
        .args(["--shallow-file", ""])
        .env("GIT_GRAFT_FILE", "");
    command
}
