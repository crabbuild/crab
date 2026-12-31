//! Glob-based include/exclude pattern filter for hydrate and dehydrate commands.
//!
//! Historically this module built a [`PatternFilter`] on top of
//! `globset`. When the `gix-pathmatch` feature is enabled, construction
//! and matching are delegated to [`crate::core::pathmatch`] — a thin
//! wrapper over `gix_pathspec::Search` that honors git's pathspec
//! semantics (including `:(exclude)`, `:(glob)`, `:(icase)` magic). The
//! public API (`PatternFilter::matches(&str) -> bool`,
//! `build_filter(include, exclude) -> Result<PatternFilter>`) is the
//! same in both modes, so call sites remain unchanged.
//!
//! Patterns use `.gitattributes` glob syntax: `*` matches within a path
//! component, `**` matches across path components, `?` matches a single
//! character. The [`PatternFilter`] applies an include set minus an exclude
//! set to determine whether a path should be processed.

use std::path::{Component, Path};

use crate::git::worktree::WorktreeContext;

#[cfg(feature = "gix-pathmatch")]
pub use crate::core::pathmatch::{PatternFilter, build_filter};

#[cfg(not(feature = "gix-pathmatch"))]
pub use legacy::{PatternFilter, build_filter};

#[cfg(not(feature = "gix-pathmatch"))]
mod legacy {
    use globset::{Glob, GlobSet, GlobSetBuilder};

    use crate::core::error::Result;

    /// Compiled include/exclude glob filter.
    ///
    /// A path matches when it is in the include set and not in the exclude set.
    /// An empty include set matches nothing; an empty exclude set excludes nothing.
    pub struct PatternFilter {
        include: GlobSet,
        exclude: GlobSet,
    }

    impl PatternFilter {
        /// Returns `true` if `path` matches the include set and is not excluded.
        pub fn matches(&self, path: &str) -> bool {
            self.include.is_match(path) && !self.exclude.is_match(path)
        }
    }

    /// Build a [`PatternFilter`] from include and exclude glob patterns.
    ///
    /// Each pattern string uses `.gitattributes` glob syntax (`*`, `**`, `?`).
    ///
    /// # Errors
    ///
    /// Returns [`CrabError::InvalidPattern`] if any pattern has invalid syntax.
    pub fn build_filter(include: &[String], exclude: &[String]) -> Result<PatternFilter> {
        let mut inc = GlobSetBuilder::new();
        for p in include {
            inc.add(Glob::new(p)?);
        }
        let mut exc = GlobSetBuilder::new();
        for p in exclude {
            exc.add(Glob::new(p)?);
        }
        Ok(PatternFilter {
            include: inc.build()?,
            exclude: exc.build()?,
        })
    }
}

/// Scope `.` and `./` typed on the command line to the current directory, as Git
/// does. Other patterns stay relative to the repository root, so nothing changes
/// at the root or outside a worktree.
///
/// # Errors
///
/// Returns an error when the current directory cannot be read.
pub fn scope_current_directory(patterns: Vec<String>) -> crate::core::error::Result<Vec<String>> {
    if !patterns.iter().any(|pattern| is_current_directory(pattern)) {
        return Ok(patterns);
    }
    let cwd = std::env::current_dir()?;
    let Ok(context) = WorktreeContext::resolve_from_path(&cwd) else {
        return Ok(patterns);
    };
    Ok(scope_below(patterns, &context.current_worktree_root, &cwd))
}

fn is_current_directory(pattern: &str) -> bool {
    matches!(pattern, "." | "./")
}

fn scope_below(patterns: Vec<String>, root: &Path, cwd: &Path) -> Vec<String> {
    let (Ok(root), Ok(cwd)) = (std::fs::canonicalize(root), std::fs::canonicalize(cwd)) else {
        return patterns;
    };
    let below = cwd
        .strip_prefix(&root)
        .into_iter()
        .flat_map(Path::components)
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name.to_string_lossy()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/");
    if below.is_empty() {
        return patterns;
    }
    // `:(literal)` keeps a directory name such as `run[1]` from acting as a glob.
    let scoped = format!(":(literal){below}");
    patterns
        .into_iter()
        .map(|pattern| {
            if is_current_directory(&pattern) {
                scoped.clone()
            } else {
                pattern
            }
        })
        .collect()
}

#[cfg(all(test, feature = "gix-pathmatch"))]
#[expect(clippy::unwrap_used, reason = "test assertions")]
mod scope_tests {
    use super::*;

    #[test]
    fn current_directory_in_a_subdirectory_selects_only_that_subtree() {
        let root = tempfile::tempdir().unwrap();
        let below = root.path().join("data/run[1]");
        std::fs::create_dir_all(&below).unwrap();
        let patterns = scope_below(vec![".".to_owned()], root.path(), &below);
        let filter = build_filter(&patterns, &[]).unwrap();
        assert!(filter.matches("data/run[1]/model.bin"));
        assert!(!filter.matches("data/run1/model.bin"));
        assert!(!filter.matches("model.bin"));
    }

    #[test]
    fn current_directory_at_the_root_is_left_as_typed() {
        let root = tempfile::tempdir().unwrap();
        let patterns = scope_below(vec![".".to_owned()], root.path(), root.path());
        assert_eq!(patterns, ["."]);
    }
}

#[cfg(test)]
#[cfg(not(feature = "gix-pathmatch"))]
#[allow(clippy::unwrap_used, reason = "test assertions")]
#[path = "pattern_tests.rs"]
mod tests;
