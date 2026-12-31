//! Detect stage for `crab import`.
//!
//! Before enumerate or ingest runs, we need to decide whether the
//! source prefix behaves as a *flat* (non-versioned) bucket, a
//! *versioned* bucket, or a *single-snapshot* target addressed by
//! `--at`. Downstream stages branch on this decision:
//!
//! - Flat → one commit reflecting the current state.
//! - Versioned → window-planned history with one commit per bucket.
//! - `SingleSnapshot { at }` → exactly one commit capturing the
//!   live version of each key at the given epoch-second timestamp.
//!
//! Detection rules follow requirement I1a:
//!
//! 1. `--at <ts>` wins unconditionally — the user asked for a
//!    specific instant, so we do not probe versioning. `--at`
//!    works against flat buckets too (the bucket's current state
//!    *is* the state at `at` in that case).
//! 2. `--versions off` forces `SourceMode::Flat` without sampling
//!    — useful when the user knows the bucket is versioned but
//!    only wants the live state.
//! 3. `--versions auto` (the default) samples up to 1 000 keys via
//!    [`VersionedList::sample`] and classifies via
//!    [`VersionSample::is_versioned`] (duplicates-per-key OR any
//!    delete-marker). If the sample itself fails (e.g. the
//!    backend's versioned-listing is unavailable), we fall back
//!    to `Flat` — the bucket is indistinguishable from flat for
//!    import purposes.
//! 4. `--versions on` requires versioning. If the sample shows a
//!    flat bucket we raise [`CrabError::ImportVersioningUnavailable`]
//!    so the user can correct their flags before we start work. A
//!    sample-level error in `on` mode surfaces verbatim rather
//!    than being hidden — it is typically more actionable than a
//!    "flat" fallback when the user explicitly asked for
//!    versioned import.
//!
//! The [`SourceMode`] returned here also converts to and from the
//! journal's [`SourceModeTag`] so the coordinator can record the
//! decision in the resume plan.

use tokio_util::sync::CancellationToken;
use tracing::{debug, info};

use crate::cmd::import::VersionsMode;
use crate::core::error::{CrabError, Result, check_cancelled};
use crate::import::journal::SourceModeTag;
use crate::import::versions::{VersionedList, VersionedListImpl};

/// How the detect stage classified the source prefix.
///
/// `Debug + Clone + PartialEq + Eq` makes this convenient to
/// assert against in tests and to pass through the coordinator
/// struct without fighting lifetimes. `SingleSnapshot { at }`
/// stores the caller-provided timestamp as epoch seconds so it
/// lines up with [`crate::import::journal::PlanInputs::snapshot_at`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceMode {
    /// Flat (non-versioned) bucket. One commit will reflect the
    /// current state.
    Flat,
    /// Versioned bucket — duplicates or delete markers observed.
    /// Enumerate + assemble produce one commit per time window.
    Versioned,
    /// Single-snapshot import at the given epoch-second timestamp.
    SingleSnapshot { at: i64 },
}

impl SourceMode {
    /// Convert to the stable integer tag used in the resume
    /// journal's `plan.source_mode` column.
    ///
    /// The journal drops the `at` payload in [`SourceModeTag`];
    /// callers that need to persist the timestamp write it to
    /// `PlanInputs::snapshot_at` separately.
    #[must_use]
    pub fn tag(&self) -> SourceModeTag {
        match self {
            Self::Flat => SourceModeTag::Flat,
            Self::Versioned => SourceModeTag::Versioned,
            Self::SingleSnapshot { .. } => SourceModeTag::SingleSnapshot,
        }
    }

    /// Build a [`SourceMode`] from a journal tag and (optional)
    /// snapshot timestamp. Returns an error only if the tag is
    /// `SingleSnapshot` but no timestamp was provided — the two
    /// fields must agree or the plan is malformed.
    pub fn from_tag(tag: SourceModeTag, snapshot_at: Option<i64>) -> Result<Self> {
        match (tag, snapshot_at) {
            (SourceModeTag::Flat, _) => Ok(Self::Flat),
            (SourceModeTag::Versioned, _) => Ok(Self::Versioned),
            (SourceModeTag::SingleSnapshot, Some(at)) => Ok(Self::SingleSnapshot { at }),
            (SourceModeTag::SingleSnapshot, None) => Err(CrabError::Internal(
                "SourceMode::from_tag: SingleSnapshot tag without snapshot_at".into(),
            )),
        }
    }
}

/// Subset of `ImportArgs` that the detect stage actually reads.
///
/// Carrying a focused struct keeps the signature testable — call
/// sites assemble one of these from their full `ImportArgs` (or
/// their test fixture) and pass it in. `source_url` is used only
/// for the [`CrabError::ImportVersioningUnavailable`] message;
/// keep it in sync with whatever the user typed on the CLI so the
/// hint points at the right bucket.
#[derive(Debug, Clone)]
pub struct DetectArgs<'a> {
    /// `--versions on|off|auto` — drives the detection branch.
    pub versions: VersionsMode,
    /// `--at <rfc3339>` parsed to epoch seconds. When set, wins
    /// over `versions` and sampling.
    pub at: Option<i64>,
    /// User-facing source URL for error messages.
    pub source_url: &'a str,
}

/// Size of the detect-stage sample. Matches requirement I1a.
const SAMPLE_LIMIT: usize = 1_000;

/// Classify the source prefix as flat, versioned, or single-
/// snapshot.
///
/// Runs before enumerate + ingest so the pipeline can pick the
/// right listing path and commit plan up front. The `cancel` check
/// happens before the (potentially slow) sample call so a user
/// Ctrl+C between stages never drags us into a cloud round-trip we
/// are about to throw away.
///
/// # Errors
///
/// - [`CrabError::Cancelled`] when `cancel` has already fired.
/// - [`CrabError::ImportVersioningUnavailable`] when
///   `--versions on` was requested but the sample reports a flat
///   bucket.
/// - Any error bubbled from [`VersionedList::sample`] when the
///   user passed `--versions on` and the sample itself failed.
///   In `--versions auto` we swallow the sample error and fall
///   back to flat — see module-level docs.
pub async fn detect_source_mode(
    source: &dyn VersionedList,
    args: &DetectArgs<'_>,
    cancel: &CancellationToken,
) -> Result<SourceMode> {
    check_cancelled(cancel)?;

    // `--at` wins unconditionally. The caller may have passed
    // `--versions off` *and* `--at`; per requirement I1a single-
    // snapshot mode works against both flat and versioned
    // buckets, so `--at` selects `SingleSnapshot` regardless of
    // the versions flag. No probing needed — the at-timestamp
    // pass runs against whatever listing the source exposes.
    if let Some(at) = args.at {
        debug!(at, "detect: --at set, selecting SingleSnapshot");
        return Ok(SourceMode::SingleSnapshot { at });
    }

    match args.versions {
        VersionsMode::Off => {
            // User asserts the bucket is flat (or wants to treat
            // it as flat). Skip sampling — honoring the assertion
            // also saves a potentially slow list round-trip.
            debug!("detect: --versions off, selecting Flat without sampling");
            Ok(SourceMode::Flat)
        }
        VersionsMode::Auto => {
            // Probe the sample. Any error is treated as "cannot
            // confirm versioning" and we fall back to flat, since
            // a bucket we can't enumerate versions on is
            // indistinguishable from a flat bucket for import
            // purposes. Surface the underlying reason at debug
            // level so operators chasing "why didn't it detect
            // versioning?" have a breadcrumb.
            match source.sample(SAMPLE_LIMIT).await {
                Ok(sample) => {
                    let versioned = sample.is_versioned();
                    info!(
                        records = sample.total_versions,
                        unique_keys = sample.unique_keys,
                        delete_markers = sample.has_delete_markers,
                        versioned,
                        "detect: sample classified source"
                    );
                    if versioned {
                        Ok(SourceMode::Versioned)
                    } else {
                        Ok(SourceMode::Flat)
                    }
                }
                Err(err) => {
                    debug!(
                        ?err,
                        "detect: sample failed under --versions auto; falling back to Flat"
                    );
                    Ok(SourceMode::Flat)
                }
            }
        }
        VersionsMode::On => {
            // Strict mode: the user insists on a versioned
            // import. Sampling errors surface verbatim (they are
            // typically "this backend doesn't implement versioned
            // listing yet", which is more useful than a vague
            // "bucket is flat" fallback). A sample that comes
            // back non-versioned is a hard
            // `ImportVersioningUnavailable`.
            let sample = source.sample(SAMPLE_LIMIT).await?;
            if sample.is_versioned() {
                info!(
                    records = sample.total_versions,
                    unique_keys = sample.unique_keys,
                    delete_markers = sample.has_delete_markers,
                    "detect: --versions on confirmed versioned source"
                );
                Ok(SourceMode::Versioned)
            } else {
                Err(CrabError::ImportVersioningUnavailable {
                    url: args.source_url.to_string(),
                })
            }
        }
    }
}

/// Convenience: build [`DetectArgs`] from the coordinator's
/// [`VersionedListImpl`] enum and the import CLI state.
///
/// Kept as a module-level helper so tests can assemble a
/// `DetectArgs` without needing to thread an `ImportArgs` through.
#[allow(dead_code)] // wired up by the coordinator in Task 14
pub async fn detect_for_impl(
    source: &VersionedListImpl,
    args: &DetectArgs<'_>,
    cancel: &CancellationToken,
) -> Result<SourceMode> {
    detect_source_mode(source, args, cancel).await
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test assertions"
)]
#[path = "detect_tests.rs"]
mod tests;
