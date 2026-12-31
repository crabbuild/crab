//! Cross-cutting tracing helpers for gitoxide adoption.
//!
//! This module owns the span-naming convention that separates
//! gitoxide time from crab time in flamegraphs. Any crab
//! call site that dispatches into a `gix-*` crate wraps itself
//! in the [`gix_boundary!`] macro so profiling tools can attribute
//! CPU time to the gitoxide side of the adoption frontier.
//!
//! The macro is an enabler: declaring it here lets Phase 1 and
//! Phase 2 adoption PRs retrofit call sites one at a time without
//! each PR inventing its own span-naming scheme. No existing call
//! sites are retrofitted in the Phase 0 task that introduces this
//! module — that work happens per-requirement as each `gix-*` crate
//! comes online.
//!
//! # Example
//!
//! ```ignore
//! // In a call site about to dispatch into `gix_ref`:
//! let _span = crab::core::tracing::gix_boundary!("refs", "rev_parse").entered();
//! let oid = store.try_find_loose(...)?;
//! ```
//!
//! The span is emitted at `debug` level so it stays silent at
//! production log levels (which default to `error`). Flamegraph
//! tooling opts into `debug` explicitly.

/// Re-export of the `gix_boundary!` macro under this module path.
///
/// `#[macro_export]` places the macro at the crate root; this
/// re-export lets callers reach it as
/// `crate::core::tracing::gix_boundary!(...)` / `crab::core::tracing::gix_boundary!(...)`,
/// which is where the rest of `core::tracing` lives.
pub use crate::gix_boundary;

/// Build a `debug_span!` that marks a gitoxide call boundary.
///
/// Invoked as `gix_boundary!("<crate>", "<fn>")` where both arguments
/// are string literals. Expands to a `tracing::debug_span!` with:
///
/// - span name `"gix.<crate>.<fn>"` (built at compile time via `concat!`)
/// - structured fields `gix_crate = "<crate>"` and `gix_fn = "<fn>"`
///
/// The span is emitted at `debug` level so it stays silent at
/// production log levels; flamegraph tooling reads `debug` spans
/// explicitly. Allocating a new name per call is avoided — `concat!`
/// resolves the full string at compile time.
///
/// # Example
///
/// ```ignore
/// let _span = crab::core::tracing::gix_boundary!("refs", "rev_parse").entered();
/// // ...call into gix_ref here...
/// ```
#[macro_export]
macro_rules! gix_boundary {
    ($crate_name:literal, $fn_name:literal) => {
        ::tracing::debug_span!(
            concat!("gix.", $crate_name, ".", $fn_name),
            gix_crate = $crate_name,
            gix_fn = $fn_name,
        )
    };
}

#[cfg(test)]
#[path = "tracing_tests.rs"]
mod tests;
