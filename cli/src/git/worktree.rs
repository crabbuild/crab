//! CLI-facing worktree layout adapter.
//!
//! Git discovery, version parsing, and porcelain decoding live in `crab-git`.
//! This module adds only Crab's per-worktree `.crab/` paths while preserving
//! the existing CLI-facing `WorktreeContext` shape.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::core::error::{CrabError, Result};
use crate::read::PointerCandidate;
use crab_types::pointer::Pointer;

pub use crab_git::worktree::{
    GIT_2_39_WORKTREE_SURFACE, GitVersion, GitWorktreeRecord, LATEST_TRACKED_VERSION_GATED_OPTIONS,
    PorcelainField, REQUIRED_COMPATIBILITY_FLOOR, TRACKED_LATEST_MANUAL_VERSION,
    VersionGatedOption, WorktreeCommandSurface, normalize_identity_path,
};

pub fn installed_git_version() -> Result<Option<GitVersion>> {
    crab_git::worktree::installed_git_version().map_err(Into::into)
}

pub fn parse_worktree_list_porcelain(
    input: &[u8],
    nul_terminated: bool,
) -> Result<Vec<GitWorktreeRecord>> {
    crab_git::worktree::parse_worktree_list_porcelain(input, nul_terminated).map_err(Into::into)
}

pub fn linked_identity_map_from_current_repo() -> Result<HashMap<String, String>> {
    crab_git::worktree::linked_identity_map_from_current_repo().map_err(Into::into)
}

pub fn worktree_identity_for_path(path: &Path) -> Result<Option<String>> {
    crab_git::worktree::worktree_identity_for_path(path).map_err(Into::into)
}

/// Retain exact native-shaped Git candidates from `HEAD` and every local ref tip.
///
/// Returns an empty map outside an initialized worktree. Fails if a reachable
/// reference, commit, tree, or blob cannot be read exactly.
pub fn committed_pointers_for_paths(
    repo_root: &Path,
    paths: &[PathBuf],
) -> Result<HashMap<PathBuf, Vec<PointerCandidate>>> {
    let dot_git = repo_root.join(".git");
    let dot_git_metadata = match std::fs::symlink_metadata(&dot_git) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(HashMap::new());
        }
        Err(error) => return Err(CrabError::Io(error)),
    };
    if dot_git_metadata.is_dir() && !dot_git.join("HEAD").try_exists().map_err(CrabError::Io)? {
        return Ok(HashMap::new());
    }
    let repo = gix::open(repo_root)
        .map_err(|error| CrabError::Internal(format!("failed to open Git repository: {error}")))?;
    let mut tree_ids = HashSet::new();
    tree_ids.insert(
        repo.head_tree_id_or_empty()
            .map_err(|error| CrabError::Internal(format!("failed to resolve HEAD tree: {error}")))?
            .detach(),
    );
    let references = repo
        .references()
        .map_err(|error| CrabError::Internal(format!("failed to open Git references: {error}")))?;
    let references = references
        .all()
        .map_err(|error| CrabError::Internal(format!("failed to list Git references: {error}")))?
        .peeled()
        .map_err(|error| CrabError::Internal(format!("failed to peel Git references: {error}")))?;
    for reference in references {
        let reference = match reference {
            Ok(reference) => reference,
            // Removing a remote can leave HEAD pointing at a deleted tracking
            // branch. It contributes no tip. Missing objects and cycles still fail.
            Err(error)
                if matches!(
                    error.downcast_ref::<gix_ref::peel::to_id::Error>(),
                    Some(gix_ref::peel::to_id::Error::FollowToObject(
                        gix_ref::peel::to_object::Error::Follow(
                            gix_ref::file::find::existing::Error::NotFound {name}
                        )
                    )) if name.starts_with("refs/remotes")
                ) =>
            {
                continue;
            }
            Err(error) => {
                return Err(CrabError::Internal(format!(
                    "failed to read Git reference: {error}"
                )));
            }
        };
        let object = reference.id().object().map_err(|error| {
            CrabError::Internal(format!(
                "failed to read Git reference {}: {error}",
                reference.name()
            ))
        })?;
        match object.kind {
            gix_object::Kind::Commit => {
                tree_ids.insert(
                    object
                        .into_commit()
                        .tree_id()
                        .map_err(|error| {
                            CrabError::Internal(format!(
                                "failed to read commit tree for {}: {error}",
                                reference.name()
                            ))
                        })?
                        .detach(),
                );
            }
            gix_object::Kind::Tree => {
                tree_ids.insert(object.id);
            }
            _ => {}
        }
    }
    let mut pointers = HashMap::with_capacity(paths.len());

    for tree_id in tree_ids {
        let tree = repo.find_tree(tree_id).map_err(|error| {
            CrabError::Internal(format!("failed to read committed Git tree: {error}"))
        })?;
        for path in paths {
            let Some(entry) = tree.lookup_entry_by_path(path).map_err(|error| {
                CrabError::Internal(format!(
                    "failed to read committed Git path {}: {error}",
                    path.display()
                ))
            })?
            else {
                continue;
            };
            if !entry.mode().is_blob() {
                continue;
            }
            let blob = repo.find_blob(entry.object_id()).map_err(|error| {
                CrabError::Internal(format!(
                    "failed to read committed Git blob for {}: {error}",
                    path.display()
                ))
            })?;
            if let Some(candidate) = PointerCandidate::from_bytes(path.clone(), &blob.data)? {
                if candidate.oid != entry.object_id() {
                    return Err(CrabError::Internal(
                        "committed Git blob identity mismatch".into(),
                    ));
                }
                let path_pointers = pointers.entry(path.clone()).or_insert_with(Vec::new);
                if !path_pointers
                    .iter()
                    .any(|existing: &PointerCandidate| existing.oid == candidate.oid)
                {
                    path_pointers.push(candidate);
                }
            }
        }
    }
    Ok(pointers)
}

/// Refresh Git index stat entries after Crab replaces worktree file contents.
pub(crate) fn refresh_index_stats(root: &Path, paths: &[PathBuf]) -> Result<usize> {
    if paths.is_empty() {
        return Ok(0);
    }
    let mut updates = HashMap::with_capacity(paths.len());
    for path in paths {
        let rel = path.strip_prefix(root).unwrap_or(path);
        let metadata = gix_index::fs::Metadata::from_path_no_follow(path).map_err(CrabError::Io)?;
        let verified = crate::cmd::stream_stage::VerifiedIndexStat::from_metadata(&metadata)
            .map_err(|error| CrabError::Internal(format!("read worktree file stat: {error}")))?;
        updates.insert(
            index_path_bytes(rel),
            IndexStatUpdate {
                stat: verified.stat,
                expected_pointer: None,
            },
        );
    }

    write_index_stats(root, &updates)
}

/// Refresh only paths that still have the exact stat captured by a verified read.
pub(crate) fn refresh_verified_index_stats(
    root: &Path,
    paths: &[(PathBuf, gix_index::entry::Stat, u64, [u8; 32], u64)],
) -> Result<usize> {
    let mut updates = HashMap::with_capacity(paths.len());
    for (path, verified_stat, verified_len, file_hash, size) in paths {
        let Some(current) = crate::cmd::stream_stage::VerifiedIndexStat::from_path_no_follow(path)
        else {
            continue;
        };
        if current.stat != *verified_stat || current.len != *verified_len {
            continue;
        }
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        // Write the captured stat, not a fresh one: a rewrite after this check
        // then differs from the index instead of being accidentally marked clean.
        updates.insert(
            index_path_bytes(rel),
            IndexStatUpdate {
                stat: *verified_stat,
                expected_pointer: Some((*file_hash, *size)),
            },
        );
    }

    write_index_stats(root, &updates)
}

#[derive(Clone, Copy)]
struct IndexStatUpdate {
    stat: gix_index::entry::Stat,
    expected_pointer: Option<([u8; 32], u64)>,
}

fn write_index_stats(root: &Path, updates: &HashMap<Vec<u8>, IndexStatUpdate>) -> Result<usize> {
    use bstr::ByteSlice;
    if updates.is_empty() {
        return Ok(0);
    }
    let repo = gix::open(root).map_err(|error| CrabError::Io(std::io::Error::other(error)))?;
    let index = repo
        .open_index()
        .map_err(|error| CrabError::Io(std::io::Error::other(error)))?;
    let mut selected = Vec::with_capacity(updates.len());
    for entry in index.entries() {
        let path = entry.path(&index);
        let Some(update) = updates.get(path.as_bytes()) else {
            continue;
        };
        let blob = if let Some((hash, size)) = update.expected_pointer {
            let blob = repo
                .find_blob(entry.id)
                .map_err(|error| CrabError::Io(std::io::Error::other(error)))?;
            let Ok(pointer) = Pointer::parse(&blob.data) else {
                continue;
            };
            if pointer.file_hash != hash || pointer.size != size {
                continue;
            }
            Some(blob.data.clone())
        } else {
            None
        };
        selected.push(crab_git::index_stat::IndexStatUpdate {
            path: gix::path::from_bstr(path).into_owned(),
            stat: update.stat,
            expected_blob: blob.map(crab_git::index_stat::ExpectedBlob::Bytes),
        });
    }
    crab_git::index_stat::refresh(root, &selected)
        .map_err(|error| CrabError::Io(std::io::Error::other(error)))
}

/// Keep freshly published filter output outside Git's racy-stat window.
///
/// Git re-cleans a file when its mtime can alias the index write time. Aging
/// the tempfile before publication preserves change detection through ctime
/// and the remaining stat fields while avoiding a redundant full-file clean.
pub(crate) fn age_filter_output_mtime(file: &std::fs::File) {
    let Some(modified) =
        std::time::SystemTime::now().checked_sub(std::time::Duration::from_secs(2))
    else {
        return;
    };
    if let Err(error) = filetime::set_file_handle_times(
        file,
        None,
        Some(filetime::FileTime::from_system_time(modified)),
    ) {
        tracing::debug!(error = %error, "could not age filter output mtime; Git may re-clean once");
    }
}

#[cfg(unix)]
pub(crate) fn index_path_bytes(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;

    path.as_os_str().as_bytes().to_vec()
}

#[cfg(not(unix))]
pub(crate) fn index_path_bytes(path: &Path) -> Vec<u8> {
    path.to_string_lossy().into_owned().into_bytes()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeContext {
    pub current_worktree_root: PathBuf,
    pub main_worktree_root: PathBuf,
    pub common_git_dir: PathBuf,
    pub per_worktree_git_dir: PathBuf,
    pub shared_crab_dir: PathBuf,
    pub per_worktree_crab_dir: PathBuf,
    pub identity: String,
}

impl WorktreeContext {
    pub fn resolve() -> Result<Self> {
        crab_git::worktree::WorktreeContext::resolve()
            .map(Self::from)
            .map_err(Into::into)
    }

    pub fn resolve_from(start: &Path) -> Result<Self> {
        crab_git::worktree::WorktreeContext::resolve_from(start)
            .map(Self::from)
            .map_err(Into::into)
    }

    /// Resolves the Git worktree containing `start` without consulting Git environment overrides.
    pub fn resolve_from_path(start: &Path) -> Result<Self> {
        crab_git::worktree::WorktreeContext::resolve_from_path(start)
            .map(Self::from)
            .map_err(Into::into)
    }

    #[must_use]
    pub fn index_path(&self) -> PathBuf {
        self.per_worktree_git_dir.join("index")
    }

    #[must_use]
    pub fn objects_dir(&self) -> PathBuf {
        self.common_git_dir.join("objects")
    }

    #[must_use]
    pub fn lfs_objects_dir(&self) -> PathBuf {
        self.common_git_dir.join("lfs").join("objects")
    }

    #[must_use]
    pub fn shared_staging_dir(&self) -> PathBuf {
        self.shared_crab_dir.join("staging")
    }
}

impl From<crab_git::worktree::WorktreeContext> for WorktreeContext {
    fn from(context: crab_git::worktree::WorktreeContext) -> Self {
        let shared_crab_dir = context.main_worktree_root.join(".crab");
        let per_worktree_crab_dir = shared_crab_dir.join("worktrees").join(&context.identity);

        Self {
            current_worktree_root: context.current_worktree_root,
            main_worktree_root: context.main_worktree_root,
            common_git_dir: context.common_git_dir,
            per_worktree_git_dir: context.per_worktree_git_dir,
            shared_crab_dir,
            per_worktree_crab_dir,
            identity: context.identity,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dangling_remote_head_does_not_hide_committed_pointers() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = |args: &[&str]| {
            assert!(
                std::process::Command::new("git")
                    .args(args)
                    .current_dir(root)
                    .status()
                    .unwrap()
                    .success()
            );
        };
        git(&["init", "-q", "-b", "main"]);
        let path = PathBuf::from("model.bin");
        let pointer = Pointer {
            file_hash: [17; 32],
            size: 42,
            shard_hint: None,
        };
        std::fs::write(root.join(&path), pointer.serialize()).unwrap();
        git(&["add", "model.bin"]);
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.test",
            "commit",
            "-qm",
            "pointer",
        ]);
        git(&[
            "symbolic-ref",
            "refs/remotes/old/HEAD",
            "refs/remotes/old/master",
        ]);
        let entries = committed_pointers_for_paths(root, std::slice::from_ref(&path)).unwrap();
        assert_eq!(entries[&path][0].pointer.file_hash, pointer.file_hash);
    }

    #[test]
    fn missing_remote_commit_still_blocks_recipe_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        gix::init(root).unwrap();
        let refs = root.join(".git/refs/remotes/old");
        std::fs::create_dir_all(&refs).unwrap();
        std::fs::write(refs.join("main"), "1".repeat(40)).unwrap();
        assert!(committed_pointers_for_paths(root, &[PathBuf::from("model.bin")]).is_err());
    }

    #[test]
    fn git_context_maps_to_shared_and_per_worktree_crab_paths() {
        let main = PathBuf::from("/repo");
        let context = crab_git::worktree::WorktreeContext {
            current_worktree_root: PathBuf::from("/linked"),
            main_worktree_root: main.clone(),
            common_git_dir: main.join(".git"),
            per_worktree_git_dir: main.join(".git/worktrees/linked-id"),
            identity: "linked-id".to_owned(),
        };

        let mapped = WorktreeContext::from(context);

        assert_eq!(mapped.shared_crab_dir, main.join(".crab"));
        assert_eq!(
            mapped.per_worktree_crab_dir,
            main.join(".crab/worktrees/linked-id")
        );
    }

    #[test]
    fn filter_output_mtime_is_older_than_publication() {
        let directory = tempfile::tempdir().unwrap();
        let file = std::fs::File::create(directory.path().join("output")).unwrap();
        let before = std::time::SystemTime::now();

        age_filter_output_mtime(&file);

        assert!(file.metadata().unwrap().modified().unwrap() < before);
    }
}
