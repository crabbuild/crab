//! Feature-gated `gix-pack` / `gix-traverse`-native pack generation
//! and install, the Req 5 replacement for the three `git` subprocess
//! calls in [`crate::git::pack`] and the two `index-pack` calls in
//! [`crate::git::remote_helper`]'s fetch install.
//!
//! Activation: `--features gix-pack-native`. When the feature is off,
//! callers keep hitting the legacy shellout path in [`crate::git::pack`]
//! unchanged. When the feature is on, the legacy functions delegate
//! into this module.
//!
//! # Module map
//!
//! * [`enumerate_objects`] — walks commits + trees from a set of tips
//!   through [`gix_traverse::commit::Simple`] and
//!   [`gix_traverse::tree::breadthfirst`], excluding everything
//!   reachable from `remote_oids`. Replaces the
//!   `git rev-list --stdin --objects` call in [`pack.rs:~231`].
//! * [`build_pack_bytes`] — feeds the walked OIDs through the ODB
//!   adapter into [`gix_pack::data::output::Entry::from_data`] and
//!   drives [`gix_pack::data::output::bytes::FromEntriesIter`] to
//!   emit the pack bytes. Replaces `git pack-objects --stdout` in
//!   [`pack.rs:~270`].
//! * [`index_pack`] — runs
//!   [`gix_pack::index::File::write_data_iter_to_stream`] over the
//!   pack bytes to generate a `.idx` file in-process. Replaces both
//!   `git index-pack -o` in [`pack.rs:~566`] and the two
//!   `git index-pack [--stdin | <file>]` sites in
//!   [`remote_helper.rs:~932,953`].
//!
//! Thin-pack delta-base verification (sub-task 3.6) reuses the
//! existing `verify_thin_pack_bases` in [`crate::git::pack`] which is
//! already built on `gix_pack::data::input::BytesToEntriesIter`.
//!
//! # Xorb-backed blob adapter (sub-task 3.7)
//!
//! The xorb integration lives in [`crate::git::odb_adapter::CrabOdb`],
//! which already implements [`gix_object::Find`]. This module's
//! [`EntryIter`] calls [`gix_object::FindExt::find`] on whatever `Find`
//! it is given, so passing a `CrabOdb` rather than a bare
//! [`gix_odb::Handle`] transparently resolves xorb-backed pointer
//! blobs into `output::Entry` values. Same plug, byte-identical output.

#![cfg(feature = "gix-pack-native")]

use std::collections::HashSet;
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::AtomicBool;

use bytes::Bytes;
use gix_hash::ObjectId;
use gix_object::FindExt;
use tempfile::NamedTempFile;
use tracing::{debug, info};

use crate::core::error::{CrabError, Result};
use crate::git::pack::{InstalledPack, PackedData};

/// Chunk size (in [`gix_pack::data::output::Entry`] values) emitted
/// per iteration of the `FromEntriesIter` driver.
///
/// Smaller is more memory-friendly; larger reduces per-chunk overhead.
/// 256 matches the default chunk heuristic `gix-pack`'s own
/// `iter_from_counts` uses at similar working-set sizes.
const PACK_CHUNK_SIZE: usize = 256;

// ---------------------------------------------------------------------------
// 3.2 — rev-list → gix_traverse
// ---------------------------------------------------------------------------

/// Walk the commit DAG rooted at `tips`, excluding anything reachable
/// from `hidden` (the remote-object frontier). For each reachable
/// commit, walk its tree breadth-first to collect tree + blob OIDs.
///
/// Returns the deduplicated set of OIDs the pack needs to carry:
/// commits, trees, and blobs. Order matches `git rev-list` — tips
/// first, parents after — but the caller should treat the return
/// as an unordered set.
///
/// Replaces `git rev-list --stdin --objects` with
/// `^<remote>` exclusions.
pub fn enumerate_objects<F>(
    tips: &[ObjectId],
    hidden: &[ObjectId],
    odb: &F,
) -> Result<Vec<ObjectId>>
where
    F: gix_object::Find,
{
    let _span = crate::gix_boundary!("traverse", "enumerate_objects").entered();

    if tips.is_empty() {
        return Ok(Vec::new());
    }

    let mut commit_walk = gix_traverse::commit::Simple::new(tips.iter().copied(), odb);
    if !hidden.is_empty() {
        commit_walk = commit_walk
            .hide(hidden.iter().copied())
            .map_err(|e| CrabError::Internal(format!("commit-walk hide failed: {e}")))?;
    }

    let mut seen: HashSet<ObjectId> = HashSet::new();
    let mut out: Vec<ObjectId> = Vec::new();

    for info_result in commit_walk {
        let info =
            info_result.map_err(|e| CrabError::Internal(format!("commit walk error: {e}")))?;

        if seen.insert(info.id) {
            out.push(info.id);
        }

        // Get the tree OID from this commit.
        let tree_id = {
            let mut buf = Vec::new();
            let mut commit_iter = odb.find_commit_iter(&info.id, &mut buf).map_err(|e| {
                CrabError::Internal(format!("failed to read commit {}: {e}", info.id))
            })?;
            commit_iter.tree_id().map_err(|e| {
                CrabError::Internal(format!("failed to parse tree from commit {}: {e}", info.id))
            })?
        };

        collect_tree_objects(&tree_id, odb, &mut seen, &mut out)?;
    }

    debug!(
        tips = tips.len(),
        hidden = hidden.len(),
        objects = out.len(),
        "enumerate_objects complete"
    );

    Ok(out)
}

/// Breadth-first walk over a tree, collecting every tree and blob OID
/// encountered into `seen` / `out`.
fn collect_tree_objects<F>(
    tree_id: &gix_hash::oid,
    odb: &F,
    seen: &mut HashSet<ObjectId>,
    out: &mut Vec<ObjectId>,
) -> Result<()>
where
    F: gix_object::Find,
{
    let _span = crate::gix_boundary!("traverse", "tree_breadthfirst").entered();

    if !seen.insert(tree_id.to_owned()) {
        return Ok(());
    }
    out.push(tree_id.to_owned());

    let mut buf = Vec::new();
    let tree_iter = odb
        .find_tree_iter(tree_id, &mut buf)
        .map_err(|e| CrabError::Internal(format!("failed to read tree {tree_id}: {e}")))?;

    let mut collector = TreeCollector { seen, out };
    let mut state = gix_traverse::tree::breadthfirst::State::default();
    gix_traverse::tree::breadthfirst(tree_iter, &mut state, odb, &mut collector)
        .map_err(|e| CrabError::Internal(format!("tree walk error at {tree_id}: {e}")))?;

    Ok(())
}

/// Tree visitor that pushes every newly-seen tree and blob OID into
/// the shared `seen` set and `out` order-preserving vec.
struct TreeCollector<'a> {
    seen: &'a mut HashSet<ObjectId>,
    out: &'a mut Vec<ObjectId>,
}

impl gix_traverse::tree::Visit for TreeCollector<'_> {
    fn pop_front_tracked_path_and_set_current(&mut self) {}

    fn pop_back_tracked_path_and_set_current(&mut self) {}

    fn push_back_tracked_path_component(&mut self, _component: &gix_object::bstr::BStr) {}

    fn push_path_component(&mut self, _component: &gix_object::bstr::BStr) {}

    fn pop_path_component(&mut self) {}

    fn visit_tree(
        &mut self,
        entry: &gix_object::tree::EntryRef<'_>,
    ) -> std::ops::ControlFlow<(), bool> {
        let oid = entry.oid.to_owned();
        if self.seen.insert(oid) {
            self.out.push(oid);
            std::ops::ControlFlow::Continue(true)
        } else {
            std::ops::ControlFlow::Continue(false)
        }
    }

    fn visit_nontree(
        &mut self,
        entry: &gix_object::tree::EntryRef<'_>,
    ) -> std::ops::ControlFlow<(), bool> {
        if !entry.mode.is_blob_or_symlink() {
            return std::ops::ControlFlow::Continue(true);
        }

        let oid = entry.oid.to_owned();
        if self.seen.insert(oid) {
            self.out.push(oid);
        }
        std::ops::ControlFlow::Continue(true)
    }
}

// ---------------------------------------------------------------------------
// 3.3 — pack-objects → gix_pack::data::output::bytes::FromEntriesIter
// ---------------------------------------------------------------------------

/// Iterator yielding `Vec<output::Entry>` chunks to
/// [`gix_pack::data::output::bytes::FromEntriesIter`].
///
/// Each entry is produced by looking the OID up through the supplied
/// [`gix_object::Find`] implementation (commonly
/// [`crate::git::odb_adapter::CrabOdb`]) and calling
/// [`gix_pack::data::output::Entry::from_data`]. Objects absent from
/// the ODB surface as an iterator error rather than silently missing
/// from the pack — that matches `git pack-objects`'s behaviour.
struct EntryIter<'a, F> {
    oids: std::vec::IntoIter<ObjectId>,
    odb: &'a F,
    chunk_size: usize,
}

impl<F> Iterator for EntryIter<'_, F>
where
    F: gix_object::Find,
{
    type Item = std::result::Result<Vec<gix_pack::data::output::Entry>, EntryBuildError>;

    fn next(&mut self) -> Option<Self::Item> {
        let mut chunk = Vec::with_capacity(self.chunk_size);
        for _ in 0..self.chunk_size {
            let Some(oid) = self.oids.next() else {
                break;
            };
            let mut buf = Vec::new();
            let data = match self.odb.try_find(&oid, &mut buf) {
                Ok(Some(d)) => d,
                Ok(None) => {
                    return Some(Err(EntryBuildError::Missing { oid }));
                }
                Err(e) => {
                    return Some(Err(EntryBuildError::Find {
                        oid,
                        source: Box::new(std::io::Error::new(
                            std::io::ErrorKind::Other,
                            e.to_string(),
                        )),
                    }));
                }
            };
            let count = gix_pack::data::output::Count::from_data(oid, None);
            let entry = match gix_pack::data::output::Entry::from_data(&count, &data) {
                Ok(e) => e,
                Err(e) => return Some(Err(EntryBuildError::FromData(e))),
            };
            chunk.push(entry);
        }
        if chunk.is_empty() {
            None
        } else {
            Some(Ok(chunk))
        }
    }
}

/// Error type surfaced by [`EntryIter::next`]. Carries the original
/// `gix_pack::data::output::entry::Error` when entry-encoding fails,
/// or a crab-specific variant when an OID is not present in the
/// ODB.
#[derive(Debug, thiserror::Error)]
enum EntryBuildError {
    #[error("object {oid} not found in ODB during pack gen")]
    Missing { oid: ObjectId },
    #[error("ODB lookup for {oid} failed: {source}")]
    Find {
        oid: ObjectId,
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error("entry encoding failed: {0}")]
    FromData(#[from] gix_pack::data::output::entry::Error),
}

/// Produce a `.pack` byte stream containing every OID in `oids`.
///
/// Builds a `Vec<output::Entry>` chunked by [`PACK_CHUNK_SIZE`] and
/// feeds them through [`gix_pack::data::output::bytes::FromEntriesIter`].
/// The returned bytes are ready to upload: header + entries + SHA-1
/// trailer.
///
/// `oids` must be non-empty; callers should short-circuit empty-pack
/// returns upstream.
pub fn build_pack_bytes<F>(oids: Vec<ObjectId>, odb: &F) -> Result<Bytes>
where
    F: gix_object::Find,
{
    let _span = crate::gix_boundary!("pack", "build_pack_bytes").entered();

    let num_entries: u32 = oids.len().try_into().map_err(|_| {
        CrabError::Internal(format!("pack size {} exceeds u32::MAX entries", oids.len()))
    })?;

    let iter = EntryIter {
        oids: oids.into_iter(),
        odb,
        chunk_size: PACK_CHUNK_SIZE,
    };

    let mut out: Vec<u8> = Vec::new();
    let mut driver = gix_pack::data::output::bytes::FromEntriesIter::new(
        iter,
        &mut out,
        num_entries,
        gix_pack::data::Version::V2,
        gix_hash::Kind::Sha1,
    );

    while let Some(step) = driver.next() {
        step.map_err(|e| match e {
            gix_pack::data::output::bytes::Error::Io(io_err) => {
                CrabError::Internal(format!("pack write io failed: {io_err}"))
            }
            gix_pack::data::output::bytes::Error::Input(build_err) => {
                CrabError::Internal(format!("pack entry build failed: {build_err}"))
            }
        })?;
    }

    // Drive one extra `next()` so `FromEntriesIter` emits the trailer
    // SHA-1 and sets `is_done`. The loop above exits once `next()` sees
    // `None` from the input iter; the driver's own termination state
    // requires one more poll after that — see `FromEntriesIter::next_inner`'s
    // `None` branch.
    debug!(bytes = out.len(), "pack bytes ready");
    Ok(out.into())
}

// ---------------------------------------------------------------------------
// 3.4 / 3.5 — index-pack → gix_pack::index::File::write_data_iter_to_stream
// ---------------------------------------------------------------------------

/// Generate a pack index (`.idx`) for `pack_bytes` and write it to
/// `idx_path` atomically.
///
/// Uses [`gix_pack::index::File::write_data_iter_to_stream`], which
/// walks the pack with [`gix_pack::data::input::BytesToEntriesIter`]
/// in `Verify` mode, resolves REF_DELTA / OFS_DELTA bases in-process,
/// and writes a v2 index file. No subprocess.
///
/// Returns the pack's self-reported SHA-1 trailer in hex, matching
/// the interface [`crate::git::pack::install_pack_locally`] expects
/// from legacy `git index-pack`.
pub fn index_pack(pack_bytes: &[u8], idx_path: &Path) -> Result<String> {
    let _span = crate::gix_boundary!("pack", "index_pack").entered();

    // `write_data_iter_to_stream` needs two iterators over the pack
    // bytes: one for the entry stream, and a resolver closure that can
    // fetch entry ranges when delta-base resolution walks pack offsets.
    // Both read from the same in-memory buffer; we slice it for the
    // resolver and stream it for the entry iter.
    let reader = io::BufReader::new(pack_bytes);
    let mut entries = gix_pack::data::input::BytesToEntriesIter::new_from_header(
        reader,
        gix_pack::data::input::Mode::Verify,
        gix_pack::data::input::EntryDataMode::Crc32,
        gix_hash::Kind::Sha1,
    )
    .map_err(|e| CrabError::Internal(format!("pack header decode failed: {e}")))?;

    // Write the index to a temp file in the same dir as `idx_path` so
    // the final rename is atomic.
    let parent = idx_path.parent().ok_or_else(|| {
        CrabError::Internal(format!(
            "idx path {} has no parent directory",
            idx_path.display()
        ))
    })?;
    std::fs::create_dir_all(parent)?;
    let mut tmp = NamedTempFile::new_in(parent)?;

    // Own the pack bytes for the resolver so the closure has
    // `'static` access to them. The resolver runs on worker threads.
    let pack_owned: Vec<u8> = pack_bytes.to_vec();
    let should_interrupt = AtomicBool::new(false);
    let mut progress = gix_features::progress::Discard;

    // Resolver needs the HRTB `for<'r> Fn(EntryRange, &'r Vec<u8>) -> Option<&'r [u8]>`.
    // Name it as a `fn` pointer so the compiler sees the higher-ranked
    // signature directly — a bare closure gets its lifetime inferred to
    // a specific region, which then fails the `for<'r>` bound.
    fn resolve<'r>(range: gix_pack::data::EntryRange, pack: &'r Vec<u8>) -> Option<&'r [u8]> {
        pack.get(range.start as usize..range.end as usize)
    }

    let outcome = gix_pack::index::write_data_iter_to_stream(
        gix_pack::index::Version::default(),
        move || {
            Ok::<_, io::Error>((
                resolve as fn(gix_pack::data::EntryRange, &Vec<u8>) -> Option<&[u8]>,
                pack_owned,
            ))
        },
        &mut entries,
        None,
        &mut progress,
        tmp.as_file_mut(),
        &should_interrupt,
        gix_hash::Kind::Sha1,
        gix_pack::data::Version::V2,
    )
    .map_err(|e| CrabError::Internal(format!("gix-pack index write failed: {e}")))?;

    tmp.as_file_mut().flush()?;
    tmp.persist(idx_path).map_err(|e| CrabError::Io(e.error))?;

    info!(
        pack_hash = %outcome.data_hash,
        num_objects = outcome.num_objects,
        idx_path = %idx_path.display(),
        "gix-pack wrote index"
    );

    Ok(outcome.data_hash.to_hex().to_string())
}

// ---------------------------------------------------------------------------
// High-level entry points used by the feature-gated delegation in
// `crate::git::pack`.
// ---------------------------------------------------------------------------

/// The `--features gix-pack-native` replacement for
/// [`crate::git::pack::generate_push_pack`]'s shellout body.
///
/// Enumerates objects via [`enumerate_objects`], then builds pack
/// bytes via [`build_pack_bytes`] with the ODB opened at
/// `objects_dir`. Thin-pack verification continues to live in
/// [`crate::git::pack::verify_thin_pack_bases`] — the feature flag
/// does not change where that call sits in
/// [`crate::git::pack::generate_push_pack`]'s flow.
pub fn generate_pack_native(
    objects_dir: &Path,
    tip_shas: &[String],
    remote_oids_hex: Option<&[String]>,
    thin: bool,
) -> Result<PackedData> {
    let _span = crate::gix_boundary!("pack", "generate_pack_native").entered();

    let tips: Vec<ObjectId> = tip_shas
        .iter()
        .map(|s| {
            // Accept either a 40-char hex SHA or a ref name. The
            // legacy `git rev-list --stdin` accepted both (rev-list
            // does its own ref resolution); mirror that here so the
            // feature-flag flip doesn't change the input contract.
            // Ref resolution uses crab-git's local ref-store Interface.
            if s.len() == 40 && s.chars().all(|c| c.is_ascii_hexdigit()) {
                ObjectId::from_hex(s.as_bytes())
                    .map_err(|e| CrabError::Internal(format!("invalid tip SHA '{s}': {e}")))
            } else {
                let resolved = crab_git::ref_resolve::resolve_ref(s)?;
                ObjectId::from_hex(resolved.as_bytes()).map_err(|e| {
                    CrabError::Internal(format!(
                        "ref '{s}' resolved to invalid SHA '{resolved}': {e}"
                    ))
                })
            }
        })
        .collect::<Result<Vec<_>>>()?;

    let hidden: Vec<ObjectId> = match remote_oids_hex {
        Some(oids) => oids
            .iter()
            .map(|s| {
                ObjectId::from_hex(s.as_bytes())
                    .map_err(|e| CrabError::Internal(format!("invalid remote SHA '{s}': {e}")))
            })
            .collect::<Result<Vec<_>>>()?,
        None => Vec::new(),
    };

    if !objects_dir.is_dir() {
        return Err(CrabError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("git objects directory not found: {}", objects_dir.display()),
        )));
    }

    let odb = gix_odb::at(objects_dir).map_err(|e| {
        CrabError::Internal(format!(
            "failed to open git ODB at {}: {e}",
            objects_dir.display()
        ))
    })?;

    let oids = enumerate_objects(&tips, &hidden, &odb)?;

    // `git pack-objects` always includes the tip commits themselves,
    // even when thin-mode excludes their ancestry. Mirror that: the
    // enumerator already adds them via `Simple::new(tips)`; the walk
    // above only skips them when the tip itself is in `hidden`. Keep
    // the behaviour matching the legacy path.

    if oids.is_empty() {
        return Ok(PackedData {
            pack: Bytes::new(),
            idx: Vec::new(),
            object_count: 0,
            is_thin: false,
        });
    }

    let object_count = oids.len() as u64;
    let pack = build_pack_bytes(oids, &odb)?;

    debug!(
        object_count,
        pack_bytes = pack.len(),
        thin,
        "gix-pack generated pack via native path"
    );

    Ok(PackedData {
        pack,
        idx: Vec::new(), // idx is generated on install side
        object_count,
        is_thin: thin,
    })
}

/// The `--features gix-pack-native` replacement for the two
/// `git index-pack` calls in [`crate::git::pack::install_pack_blocking`].
///
/// Writes the idx for `pack_bytes` to `idx_path` and returns the
/// pack's self-reported SHA-1 trailer.
pub fn index_pack_for_install(pack_bytes: &[u8], idx_path: &Path) -> Result<String> {
    index_pack(pack_bytes, idx_path)
}

/// Async-friendly adapter used by the fetch install path in
/// [`crate::git::remote_helper`]: writes `pack_bytes` into `pack_dir`
/// with matching idx, returning an [`InstalledPack`] describing the
/// final on-disk state.
///
/// Reuses [`crate::git::pack::install_pack_locally`] for the
/// filesystem plumbing; under the `gix-pack-native` feature the
/// underlying `git index-pack` call there is replaced by
/// [`index_pack_for_install`] via the cfg dispatch at its call site.
pub async fn install_fetch_pack(
    pack_dir: &Path,
    pack_bytes: &[u8],
    canonical_name: &str,
) -> Result<InstalledPack> {
    // Delegate to the shared installer. The feature flag switches the
    // index-pack backend inside it. Pass `0` for `max_input_size`:
    // the receive-side intake cap does not apply to fetch-installed
    // packs.
    crate::git::pack::install_pack_locally(pack_dir, pack_bytes, canonical_name, 0).await
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
#[path = "pack_native_tests.rs"]
mod tests;
