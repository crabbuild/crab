//! Git repository discovery helpers.
//!
//! This Module owns pure Git discovery and common-dir resolution. Crab-specific
//! paths such as `.crab/` stay in the CLI/product crate.

use std::path::{Path, PathBuf};

/// Discover the `.git` directory from the current working directory.
#[must_use]
pub fn discover_git_dir() -> PathBuf {
    discover_git_dir_from(Path::new("."))
}

/// Like [`discover_git_dir`] but starts from an explicit directory.
///
/// A nonempty `GIT_DIR` overrides discovery and retains its native OS path,
/// including non-Unicode values. The override is not checked for existence.
///
/// Discovery falls back to `.git` when the start path is not inside a Git
/// repository, matching the historical CLI helper used by `crab init`-style
/// flows.
#[must_use]
pub fn discover_git_dir_from(start: &Path) -> PathBuf {
    if let Some(git_dir) = std::env::var_os("GIT_DIR")
        && !git_dir.is_empty()
    {
        return PathBuf::from(git_dir);
    }

    match gix_discover::upwards(start) {
        Ok((repo_path, _trust)) => {
            let (git_dir, _work_tree) = repo_path.into_repository_and_work_tree_directories();
            git_dir
        }
        Err(_) => PathBuf::from(".git"),
    }
}

/// Resolve the main worktree root directory from the current directory.
#[must_use]
pub fn main_worktree_root() -> Option<PathBuf> {
    main_worktree_root_from(Path::new("."))
}

/// Resolve the main worktree root directory from an explicit start path.
#[must_use]
pub fn main_worktree_root_from(start: &Path) -> Option<PathBuf> {
    let git_dir = discover_git_dir_from(start);
    let common_dir = resolve_common_dir(&git_dir);
    common_dir.parent().map(Path::to_path_buf)
}

/// Resolve the current worktree root directory from the current directory.
#[must_use]
pub fn current_worktree_root() -> Option<PathBuf> {
    match gix_discover::upwards(Path::new(".")) {
        Ok((repo_path, _trust)) => {
            let (_git_dir, work_tree) = repo_path.into_repository_and_work_tree_directories();
            work_tree.map(|p| p.to_path_buf())
        }
        Err(_) => None,
    }
}

/// Resolve the common directory for a Git directory.
///
/// For linked worktrees, `git_dir` contains a `commondir` file whose content is
/// a relative path to the shared `.git` directory. Normal repositories return
/// `git_dir` unchanged.
#[must_use]
pub fn resolve_common_dir(git_dir: &Path) -> PathBuf {
    let commondir_file = git_dir.join("commondir");
    if let Ok(content) = std::fs::read_to_string(&commondir_file) {
        let relative = content.trim();
        if !relative.is_empty() {
            let resolved = git_dir.join(relative);
            if let Ok(canonical) = resolved.canonicalize() {
                return canonical;
            }
            return resolved;
        }
    }
    git_dir.to_path_buf()
}

#[cfg(test)]
#[path = "discover_tests.rs"]
mod tests;
