//! Remote workspace discovery.
//!
//! Scans a directory tree for git repositories (directories or files
//! named `.git`), respecting depth limits and exclude patterns. This
//! mirrors the logic in `services/workspace-discovery.ts` so the
//! remote agent produces identical results to local discovery.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::fs;
use tracing::warn;

use crate::Result;

// ── Types ────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct DiscoverReposParams {
    pub root_path: String,
    pub max_depth: u32,
    #[serde(default)]
    pub exclude_patterns: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiscoveredRepo {
    pub absolute_path: String,
    pub relative_path: String,
    pub name: String,
}

// ── Public entry point ───────────────────────────────────────────

/// Discover git repositories under `root_path`, up to `max_depth`
/// levels deep, skipping directories whose names match any of the
/// `exclude_patterns`.
pub async fn discover_repos(params: DiscoverReposParams) -> Result<Value> {
    let root = PathBuf::from(&params.root_path);
    let mut repos = Vec::new();

    scan_directory(
        &root,
        &root,
        0,
        params.max_depth,
        &params.exclude_patterns,
        &mut repos,
    )
    .await;

    Ok(json!({ "repos": repos }))
}

// ── Recursive scanner ────────────────────────────────────────────

async fn scan_directory(
    current: &Path,
    root: &Path,
    depth: u32,
    max_depth: u32,
    exclude_patterns: &[String],
    results: &mut Vec<DiscoveredRepo>,
) {
    if depth > max_depth {
        return;
    }

    let mut entries = match fs::read_dir(current).await {
        Ok(entries) => entries,
        Err(e) => {
            // Permission denied or other read errors — skip gracefully.
            warn!(path = %current.display(), error = %e, "skipping inaccessible directory");
            return;
        }
    };

    // First pass: check if this directory contains a `.git` entry
    // (directory or file — git worktrees use a `.git` file).
    let mut children: Vec<(String, bool)> = Vec::new();
    let mut has_git = false;

    loop {
        let entry = match entries.next_entry().await {
            Ok(Some(entry)) => entry,
            Ok(None) => break,
            Err(e) => {
                warn!(path = %current.display(), error = %e, "error reading directory entry");
                continue;
            }
        };

        let name = entry.file_name().to_string_lossy().into_owned();

        if name == ".git" {
            // Accept both directory and file (worktree `.git` pointer files).
            has_git = true;
        }

        // Determine if this entry is a directory. `file_type()` may
        // fail on broken symlinks — treat those as non-directories.
        let is_dir = match entry.file_type().await {
            Ok(ft) => ft.is_dir(),
            Err(_) => false,
        };

        if is_dir && name != ".git" {
            children.push((name, is_dir));
        }
    }

    // If this directory is a git repo (and not the root itself),
    // record it and stop recursing — repos are leaf nodes.
    if has_git && current != root {
        let absolute_path = current.to_string_lossy().into_owned();
        let relative_path = current
            .strip_prefix(root)
            .unwrap_or(current)
            .to_string_lossy()
            .into_owned();
        let name = current
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();

        results.push(DiscoveredRepo {
            absolute_path,
            relative_path,
            name,
        });
        return;
    }

    // Recurse into child directories that aren't excluded.
    for (child_name, _) in children {
        if is_excluded(&child_name, exclude_patterns) {
            continue;
        }
        let child_path = current.join(&child_name);
        Box::pin(scan_directory(
            &child_path,
            root,
            depth + 1,
            max_depth,
            exclude_patterns,
            results,
        ))
        .await;
    }
}

/// Check if a directory name matches any of the exclude patterns.
/// Uses simple glob-style matching: a pattern without wildcards
/// matches the exact directory name; patterns with `*` or `?` use
/// basic glob semantics.
fn is_excluded(dir_name: &str, patterns: &[String]) -> bool {
    for pattern in patterns {
        if pattern_matches(pattern, dir_name) {
            return true;
        }
    }
    false
}

/// Minimal glob match supporting `*` (any sequence) and `?` (single
/// char). For the workspace discovery use case, patterns are almost
/// always plain names like `node_modules` or `target`, so exact match
/// is the fast path.
fn pattern_matches(pattern: &str, name: &str) -> bool {
    if !pattern.contains('*') && !pattern.contains('?') {
        return pattern == name;
    }
    glob_match(pattern.as_bytes(), name.as_bytes())
}

fn glob_match(pattern: &[u8], name: &[u8]) -> bool {
    let mut pi = 0;
    let mut ni = 0;
    let mut star_pi = usize::MAX;
    let mut star_ni = 0;

    while ni < name.len() {
        if pi < pattern.len() && (pattern[pi] == b'?' || pattern[pi] == name[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < pattern.len() && pattern[pi] == b'*' {
            star_pi = pi;
            star_ni = ni;
            pi += 1;
        } else if star_pi != usize::MAX {
            pi = star_pi + 1;
            star_ni += 1;
            ni = star_ni;
        } else {
            return false;
        }
    }

    while pi < pattern.len() && pattern[pi] == b'*' {
        pi += 1;
    }

    pi == pattern.len()
}

#[cfg(test)]
#[path = "workspace_discovery_tests.rs"]
mod tests;
