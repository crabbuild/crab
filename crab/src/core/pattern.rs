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

#[cfg(test)]
#[cfg(not(feature = "gix-pathmatch"))]
#[allow(clippy::unwrap_used, reason = "test assertions")]
#[path = "pattern_tests.rs"]
mod tests;
