//! Pathspec-based include/exclude matcher wrapping `gix_pathspec::Search`.
//!
//! This module is the single pathspec/selector compiler used across
//! `crab add`, `crab hydrate`, `crab dehydrate`, and the filter-
//! process classifier. It replaces four hand-rolled glob engines that
//! previously lived in `cmd/add.rs`, `cmd/hydrate/mod.rs`, `cmd/dehydrate.rs`,
//! `git/clean.rs`, `lfs/status.rs`, and `lfs/migrate.rs` — each with
//! subtly different semantics for `*` vs `**`, directory boundaries,
//! and negation.
//!
//! Pathspec magic is supported because `gix_pathspec` understands it
//! natively: `:(exclude)*.tmp`, `:(glob)foo/**`, `:(icase)*.BIN` all
//! parse and match the same way git does. See the user-facing guide
//! at `docs/guides/crab-add.md` for details.
//!
//! The public shape (`PatternFilter::matches(&str) -> bool`,
//! `build_filter(include, exclude) -> Result<PatternFilter>`) is kept
//! identical to the legacy `core::pattern::PatternFilter` so existing
//! callers can switch engines without refactoring.

use std::path::Path;

use bstr::{BStr, ByteSlice};
use gix_pathspec::{Pattern, Search};
use tracing::debug;

use crate::core::error::{CrabError, Result};

/// Compiled pathspec include/exclude filter.
///
/// Holds two `gix_pathspec::Search` instances: one for the include set
/// (a path matches when it matches any include pattern) and one for the
/// exclude set (a path is dropped when it matches any exclude pattern).
/// Empty include set matches nothing; empty exclude set excludes nothing.
///
/// Wrapped in a `std::sync::Mutex` because `gix_pathspec::Search`'s
/// matching method takes `&mut self` (it updates per-pattern attribute
/// caches). Contention is zero on crab's hot paths — matching is
/// called one path at a time from the walker.
pub struct PatternFilter {
    include: Option<std::sync::Mutex<Search>>,
    exclude: Option<std::sync::Mutex<Search>>,
}

impl PatternFilter {
    /// Returns `true` if `path` matches the include set and is not excluded.
    ///
    /// `path` is interpreted as repo-root-relative with `/` separators,
    /// matching git's pathspec convention. Windows callers must convert
    /// backslashes before calling.
    pub fn matches(&self, path: &str) -> bool {
        let bytes: &BStr = path.as_bytes().as_bstr();

        let included = match &self.include {
            Some(mx) => {
                let Ok(mut s) = mx.lock() else {
                    return false;
                };
                matches_any(&mut s, bytes)
            }
            None => false,
        };

        if !included {
            return false;
        }

        if let Some(mx) = &self.exclude {
            let Ok(mut s) = mx.lock() else {
                return false;
            };
            if matches_any(&mut s, bytes) {
                return false;
            }
        }

        true
    }
}

/// Build a [`PatternFilter`] from include and exclude patterns.
///
/// Each pattern string is parsed with `gix_pathspec::parse`, which
/// accepts full git pathspec syntax: plain globs (`*.bin`), `**` for
/// across-separator matching, and magic prefixes (`:(exclude)`,
/// `:(glob)`, `:(icase)`, `:(top)`).
///
/// # Errors
///
/// Returns [`CrabError::InvalidPattern`] if any pattern fails to parse
/// or normalize. The source chain carries the underlying
/// `gix_pathspec::parse::Error` or normalize error for debugging.
pub fn build_filter(include: &[String], exclude: &[String]) -> Result<PatternFilter> {
    Ok(PatternFilter {
        include: build_search(include)?,
        exclude: build_search(exclude)?,
    })
}

fn build_search(patterns: &[String]) -> Result<Option<std::sync::Mutex<Search>>> {
    if patterns.is_empty() {
        return Ok(None);
    }

    let defaults = gix_pathspec::Defaults::default();
    let mut parsed: Vec<Pattern> = Vec::with_capacity(patterns.len());
    for raw in patterns {
        match gix_pathspec::parse(raw.as_bytes(), defaults) {
            Ok(p) => parsed.push(root_as_everything(p, defaults)),
            Err(err) => {
                return Err(CrabError::Configuration {
                    key: raw.clone(),
                    origin: format!("pathspec parse: {err}"),
                });
            }
        }
    }

    let search = Search::from_specs(parsed, None, Path::new("")).map_err(|err| {
        CrabError::Configuration {
            key: patterns.join(","),
            origin: format!("pathspec normalize: {err}"),
        }
    })?;

    debug!(patterns = patterns.len(), "compiled pathspec filter");
    Ok(Some(std::sync::Mutex::new(search)))
}

/// Git reads `.` and `./` as "everything under here". gix keeps the literal
/// `.` as a required path prefix, which only dot files would satisfy, so swap a
/// spec that normalizes to the root for the match-all spec `:`.
fn root_as_everything(pattern: Pattern, defaults: gix_pathspec::Defaults) -> Pattern {
    let mut probe = pattern.clone();
    let names_root = probe.normalize(Path::new(""), Path::new("")).is_ok()
        && probe.is_nil()
        && !probe.is_excluded();
    match gix_pathspec::parse(b":", defaults) {
        Ok(everything) if names_root => everything,
        _ => pattern,
    }
}

/// Run `path` through a pathspec search and report whether any pattern
/// matches. The `attributes` callback is unused by crab's selectors
/// (no `:(attr:...)` support); returning `false` is the standard no-op
/// signal used by the pathspec examples.
fn matches_any(search: &mut Search, path: &BStr) -> bool {
    fn no_attrs(
        _path: &BStr,
        _case: gix_pathspec::attributes::glob::pattern::Case,
        _is_dir: bool,
        _out: &mut gix_pathspec::attributes::search::Outcome,
    ) -> bool {
        false
    }

    match search.pattern_matching_relative_path(path, Some(false), &mut no_attrs) {
        Some(m) => !m.is_excluded(),
        None => false,
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "test assertions")]
#[path = "pathmatch_tests.rs"]
mod tests;
