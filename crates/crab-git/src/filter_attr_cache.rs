//! `.gitattributes` filter cache for LFS/XET dispatch.
//!
//! Parses `.gitattributes` files (root + nested) once per filter session,
//! caches the compiled patterns, and provides [`FilterAttrCache::resolve_filter`]
//! to determine which handler (LFS or Crab/XET) should process a given file path.
//!
//! Resolution follows git's "last matching line wins" semantics for the
//! `filter` attribute. When both `filter=lfs` and `filter=crab` match the
//! same path, the filter from the later line wins.

use std::path::Path;
use std::time::SystemTime;

use bstr::{BStr, ByteSlice as _};

/// The filter handler to use for a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterKind {
    /// Use the LFS handler (SHA-256 + LFS pointer + LFS object store).
    Lfs,
    /// Use the Crab/XET handler (blake3 + CDC + xorb store).
    Crab,
}

/// A single compiled entry from a `.gitattributes` line.
#[derive(Debug, Clone)]
pub struct FilterEntry {
    /// The glob pattern from the `.gitattributes` line.
    pub pattern: String,
    /// Whether this pattern contained a `/` (full-path match) or not (basename match).
    pub has_path_separator: bool,
    /// The filter kind declared on this line, if any.
    pub filter: Option<FilterKind>,
    /// The line number in the original `.gitattributes` file (for debug logging).
    pub line_number: u32,
}

/// Cached `.gitattributes` filter rules for a repository.
///
/// Built once per filter session and shared across all files processed
/// in that session. Rebuilt when `.gitattributes` mtime changes.
pub struct FilterAttrCache {
    /// Compiled entries in `.gitattributes` file order.
    entries: Vec<FilterEntry>,
    compiled_patterns: Vec<Option<gix_glob::Pattern>>,
    /// Mtime of the root `.gitattributes` when last parsed.
    root_mtime: Option<SystemTime>,
}

impl FilterAttrCache {
    /// Build a new cache by parsing `.gitattributes` rooted at `repo_root`.
    ///
    /// Collects the root file and index-tracked nested `.gitattributes` files.
    /// Prefer [`collect_all_entries`] + [`Self::from_entries`] when the caller
    /// also needs raw entries, avoiding duplicate index scans and file reads.
    pub fn from_repo_root(repo_root: &Path) -> Self {
        let (entries, root_mtime) = collect_all_entries(repo_root);
        Self::from_entries(entries, root_mtime)
    }

    /// Build a cache from pre-collected entries.
    ///
    /// Use [`collect_all_entries`] to share the input with other consumers,
    /// such as LFS pattern extraction, without rereading attribute files.
    pub fn from_entries(entries: Vec<FilterEntry>, root_mtime: Option<SystemTime>) -> Self {
        let compiled_patterns = entries
            .iter()
            .map(|entry| gix_glob::Pattern::from_bytes(entry.pattern.as_bytes()))
            .collect();
        Self {
            entries,
            compiled_patterns,
            root_mtime,
        }
    }

    /// Return a reference to the cached entries (for external LFS-pattern
    /// extraction without a second parse).
    pub fn entries(&self) -> &[FilterEntry] {
        &self.entries
    }

    /// Returns `true` if the cache should be rebuilt because `.gitattributes`
    /// has been modified since this cache was created.
    pub fn is_stale(&self, repo_root: &Path) -> bool {
        let ga_path = repo_root.join(".gitattributes");
        let current_mtime = std::fs::metadata(&ga_path)
            .ok()
            .and_then(|m| m.modified().ok());
        self.root_mtime != current_mtime
    }

    /// Resolve which filter handler should process the given file path.
    ///
    /// Iterates through all entries in `.gitattributes` file order. For each
    /// entry whose pattern matches `pathname`, updates the winner. Returns
    /// the filter from the **last** matching line, or `None` if no filter
    /// attribute matches.
    ///
    /// Follows git wildmatch semantics:
    /// - Patterns without `/` match against the basename (any directory).
    /// - Patterns with `/` match against the full relative path.
    pub fn resolve_filter(&self, pathname: &str) -> Option<FilterKind> {
        let mut winner: Option<FilterKind> = None;

        for (entry, pattern) in self.entries.iter().zip(&self.compiled_patterns) {
            if pattern
                .as_ref()
                .is_some_and(|pattern| entry_matches(pattern, pathname))
            {
                winner = entry.filter;
            }
        }

        winner
    }
}

// Entry collection.

/// Collect all `.gitattributes` filter entries from root + nested files.
///
/// Returns the entries in git priority order (root first, nested last —
/// "last match wins") and the mtime of the root `.gitattributes`
/// (for staleness detection).
///
/// The root `.gitattributes` is read from the working tree so the just-run
/// `crab setup` timing works (the file may not be staged yet). Nested
/// `.gitattributes` are discovered via `git ls-files`, which reads git's
/// in-memory index instead of stat-walking the whole working tree. This
/// keeps filter-process startup O(tracked `.gitattributes` files) rather
/// than O(total files) — critical on repos with millions of files where
/// the previous `read_dir` walk could stall for seconds.
///
/// Any `git` failure silently falls back to root-only, matching the
/// best-effort behavior of the `std::fs` reads below.
///
/// Callers that need both a [`FilterAttrCache`] and raw LFS patterns
/// should call this once and feed the result to both consumers, avoiding
/// a redundant second parse. See [`FilterAttrCache::from_entries`].
pub fn collect_all_entries(repo_root: &Path) -> (Vec<FilterEntry>, Option<SystemTime>) {
    let root_ga = repo_root.join(".gitattributes");
    let root_mtime = std::fs::metadata(&root_ga)
        .ok()
        .and_then(|m| m.modified().ok());

    let mut entries = Vec::new();

    // Root .gitattributes.
    collect_entries(&root_ga, &mut entries);

    // Nested .gitattributes from the git index. Cheap (reads the index, not
    // the working tree) and scales with tracked files rather than total.
    for ga_rel in list_tracked_gitattributes(repo_root) {
        // Skip the root file — already parsed above. `git ls-files --full-name`
        // yields repo-root-relative paths, so the root entry is exactly
        // ".gitattributes".
        if ga_rel == ".gitattributes" {
            continue;
        }
        let prefix = parent_dir_as_prefix(&ga_rel);
        let ga_abs = repo_root.join(&ga_rel);
        collect_entries_with_prefix(&ga_abs, &prefix, &mut entries);
    }

    (entries, root_mtime)
}

/// List tracked `.gitattributes` files via `git ls-files`, repo-root-relative.
///
/// Returns an empty vec on any `git` failure (non-zero exit, spawn error,
/// non-UTF8 path) so callers degrade to root-only. Uses NUL-delimited
/// output (`-z`) for path safety.
fn list_tracked_gitattributes(repo_root: &Path) -> Vec<String> {
    // SHELLOUT: `git ls-files` is the established way to enumerate tracked
    // files without walking the working tree (see reset.rs / clone.rs). Runs
    // once at filter-process startup; the index is already in memory.
    let output = match std::process::Command::new("git")
        .args(["ls-files", "--full-name", "-z", "--"])
        .current_dir(repo_root)
        .output()
    {
        Ok(o) => o,
        Err(e) => {
            tracing::debug!(
                error = %e,
                "git ls-files failed; falling back to root-only .gitattributes"
            );
            return Vec::new();
        }
    };

    if !output.status.success() {
        tracing::debug!(
            status = ?output.status.code(),
            "git ls-files exited non-zero; falling back to root-only .gitattributes"
        );
        return Vec::new();
    }

    output
        .stdout
        .split(|b| *b == 0)
        .filter(|entry| !entry.is_empty())
        .filter(|entry| {
            // Basename is ".gitattributes". `ends_with` alone is wrong
            // (matches "foo.gitattributes"); require a preceding '/' or an
            // exact match for the root file.
            matches!(entry.rsplit(|b| *b == b'/').next(), Some(b".gitattributes"))
        })
        .filter_map(|entry| std::str::from_utf8(entry).ok().map(str::to_string))
        .collect()
}

/// Derive the directory prefix for a repo-root-relative `.gitattributes`
/// path. `subdir/foo/.gitattributes` → `"subdir/foo"`; `.gitattributes`
/// (root) → `""`.
fn parent_dir_as_prefix(ga_rel: &str) -> String {
    match ga_rel.rfind('/') {
        Some(idx) => ga_rel[..idx].to_owned(),
        None => String::new(),
    }
}

// Parsing.

/// Collect filter entries from a single `.gitattributes` file.
fn collect_entries(ga_path: &Path, entries: &mut Vec<FilterEntry>) {
    let Ok(content) = std::fs::read(ga_path) else {
        return;
    };
    collect_parsed_entries(&content, "", entries);
}

/// Collect filter entries from a nested `.gitattributes`, prefixing
/// patterns with the subdirectory path.
fn collect_entries_with_prefix(ga_path: &Path, prefix: &str, entries: &mut Vec<FilterEntry>) {
    let Ok(content) = std::fs::read(ga_path) else {
        return;
    };
    collect_parsed_entries(&content, prefix, entries);
}

fn collect_parsed_entries(content: &[u8], prefix: &str, entries: &mut Vec<FilterEntry>) {
    for parsed in gix_attributes::parse(content).filter_map(Result::ok) {
        let (gix_attributes::parse::Kind::Pattern(pattern), assignments, line_number) = parsed
        else {
            continue;
        };
        let Some(filter) = filter_assignment(assignments) else {
            continue;
        };
        let raw_pattern = pattern.to_string();
        let pattern = if prefix.is_empty() {
            raw_pattern
        } else {
            format!("{prefix}/{}", raw_pattern.trim_start_matches('/'))
        };
        entries.push(FilterEntry {
            has_path_separator: pattern.contains('/'),
            pattern,
            filter,
            line_number: u32::try_from(line_number).unwrap_or(u32::MAX),
        });
    }
}

fn filter_assignment<'a>(
    assignments: impl Iterator<
        Item = Result<gix_attributes::AssignmentRef<'a>, gix_attributes::name::Error>,
    >,
) -> Option<Option<FilterKind>> {
    let mut filter = None;
    for assignment in assignments.filter_map(Result::ok) {
        if assignment.name.as_str() != "filter" {
            continue;
        }
        filter = Some(
            match assignment
                .state
                .as_bstr()
                .map(<BStr as AsRef<[u8]>>::as_ref)
            {
                Some(b"lfs") => Some(FilterKind::Lfs),
                Some(b"crab") => Some(FilterKind::Crab),
                Some(_) | None => None,
            },
        );
    }
    filter
}

// Pattern matching.

/// Check whether an entry's pattern matches a file path.
///
/// Follows git wildmatch semantics:
/// - Patterns without `/` match the basename (by prepending `**/` before matching).
/// - Patterns with `/` match the full path.
fn entry_matches(pattern: &gix_glob::Pattern, pathname: &str) -> bool {
    let path = pathname.as_bytes().as_bstr();
    pattern.matches_repo_relative_path(
        path,
        path.rfind_byte(b'/').map(|position| position + 1),
        Some(false),
        gix_glob::pattern::Case::Sensitive,
        gix_glob::wildmatch::Mode::NO_MATCH_SLASH_LITERAL,
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#[path = "filter_attr_cache_tests.rs"]
mod tests;
