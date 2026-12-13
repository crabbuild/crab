//! Mount source detection: determines whether a user-provided input
//! refers to a remote repository (cloud-backed) or a local git repo.
//!
//! [`MountSource`] identifies the origin. Pipeline metadata ownership separately
//! controls Git mutations: some modes clone local sources, while others borrow
//! local metadata and hydrate data from a remote origin.

use std::path::{Path, PathBuf};

use tracing::debug;

use crate::core::error::{CrabError, Result};

/// Remote URL schemes that indicate a cloud-backed repository.
const REMOTE_SCHEMES: &[&str] = &["crab://", "s3://", "gs://", "az://"];

/// Parsed mount source: either a remote URL or a local path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountSource {
    /// A remote repository identified by a cloud URL.
    Remote {
        /// The original URL string (e.g. `crab://bucket/repo`).
        url: String,
    },
    /// A local git repository on the filesystem.
    Local {
        /// Absolute path to the repository root (parent of `.git`
        /// for non-bare repos, or the bare repo directory itself).
        path: PathBuf,
    },
}

/// Extracted bucket and prefix from a remote URL, suitable for
/// constructing a [`crate::StoreLayout`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteComponents {
    /// Cloud storage bucket or container name.
    pub bucket: String,
    /// Repository prefix within the bucket (may be nested, e.g. `org/repo`).
    pub prefix: String,
}

impl MountSource {
    /// Parse a user-provided input string into a [`MountSource`].
    ///
    /// If the input starts with any of the recognized remote schemes
    /// (`crab://`, `s3://`, `gs://`, `az://`), it is treated as a
    /// remote URL. Otherwise it is treated as a local filesystem path
    /// and resolved to an absolute path.
    pub fn parse(input: &str) -> Result<Self> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(CrabError::Configuration {
                key: "mount source cannot be empty".into(),
                origin: String::new(),
            });
        }

        // Check for remote schemes.
        let lower = trimmed.to_ascii_lowercase();
        for scheme in REMOTE_SCHEMES {
            if lower.starts_with(scheme) {
                debug!(url = %trimmed, "detected remote mount source");
                return Ok(MountSource::Remote {
                    url: trimmed.to_owned(),
                });
            }
        }

        // Local path: resolve to absolute.
        let path = Path::new(trimmed);
        let abs_path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir().map_err(CrabError::Io)?.join(path)
        };

        debug!(path = %abs_path.display(), "detected local mount source");
        Ok(MountSource::Local { path: abs_path })
    }

    /// Normalize a mount source before sending it to a process with another working directory.
    pub fn canonical_input(input: &str) -> Result<String> {
        match Self::parse(input)? {
            Self::Remote { url } => Ok(url),
            Self::Local { path } => {
                let path = std::fs::canonicalize(path)?;
                path.to_str()
                    .map(str::to_owned)
                    .ok_or_else(|| CrabError::Configuration {
                        key: "mount source path is not UTF-8".into(),
                        origin: "crab mount".into(),
                    })
            }
        }
    }

    /// Validate a local mount source.
    ///
    /// Checks that the path contains a valid git repository:
    /// - For standard repos: `.git/` directory or `.git` file (worktrees) must exist.
    /// - For bare repos: `objects/` directory must exist at the path.
    ///
    /// Returns the path to the git directory (`.git` for standard repos,
    /// or the bare repo path itself).
    pub fn validate_local(path: &Path) -> Result<PathBuf> {
        let git_dir = path.join(".git");

        if git_dir.is_dir() {
            // Standard repository with .git/ directory.
            debug!(git_dir = %git_dir.display(), "found .git directory");
            return Ok(git_dir);
        }

        if git_dir.is_file() {
            // Worktree: .git is a file containing `gitdir: <path>`.
            debug!(git_file = %git_dir.display(), "found .git file (worktree)");
            return resolve_gitdir_file(&git_dir);
        }

        // Check if this is a bare repository (has objects/ directly).
        let objects_dir = path.join("objects");
        if objects_dir.is_dir() {
            debug!(bare_repo = %path.display(), "found bare repository");
            return Ok(path.to_path_buf());
        }

        Err(CrabError::Configuration {
            key: "not a git repository: no .git/ directory, .git file, or objects/ found".into(),
            origin: path.display().to_string(),
        })
    }

    /// Validate a remote URL and extract bucket/prefix components.
    ///
    /// Ensures the URL has a valid format with a non-empty bucket and
    /// prefix, suitable for constructing a [`crate::StoreLayout`].
    pub fn validate_remote(url: &str) -> Result<RemoteComponents> {
        let parsed = crab_git::RepositoryUrl::parse(url)?;
        let bucket = parsed.bucket.to_ascii_lowercase();
        let prefix = parsed.repo_prefix;

        debug!(
            bucket = %bucket,
            prefix = %prefix,
            "validated remote URL components"
        );

        Ok(RemoteComponents { bucket, prefix })
    }
}

/// Resolve a `.git` file (worktree pointer) to the actual git directory.
fn resolve_gitdir_file(git_file: &Path) -> Result<PathBuf> {
    let content = std::fs::read_to_string(git_file).map_err(CrabError::Io)?;
    let trimmed = content.trim();

    let gitdir_path = trimmed
        .strip_prefix("gitdir: ")
        .ok_or_else(|| CrabError::Configuration {
            key: "invalid .git file: expected 'gitdir: <path>'".into(),
            origin: git_file.display().to_string(),
        })?;

    let resolved = if Path::new(gitdir_path).is_absolute() {
        PathBuf::from(gitdir_path)
    } else {
        // Relative to the directory containing the .git file.
        git_file
            .parent()
            .unwrap_or(Path::new("."))
            .join(gitdir_path)
    };

    if !resolved.is_dir() {
        return Err(CrabError::Configuration {
            key: format!("gitdir target does not exist: {}", resolved.display()),
            origin: git_file.display().to_string(),
        });
    }

    Ok(resolved)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
#[expect(
    clippy::panic,
    reason = "test assertions reject unexpected result variants"
)]
#[path = "source_tests.rs"]
mod tests;
