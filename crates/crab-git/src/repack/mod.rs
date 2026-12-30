//! Local Git pack consolidation with complete object-graph verification.

mod deduplicate;
mod join;
mod workplace;

pub use join::{JoinSource, JoinedPack, join_packs};
pub use workplace::Workplace;

use std::borrow::Borrow;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::Instant;

use crate::pack::{
    PackError, VerifiedPackIdentity, install_pack_files_from_paths_with_identity,
    verify_and_hash_pack_file,
};
use crate::pack_locator::{
    PackIndexEntry, PackLocationIter, PackLocatorError, write_pack_index_v2,
    write_pack_reverse_index,
};
use deduplicate::{SplitSources, Suppliers, UnionSource};
use sha1::{Digest, Sha1};
use workplace::Watch;

const DEFAULT_REPACK_INDEX_CONCURRENCY: usize = 8;
const MAX_VERIFY_PACKS_PER_COMMAND: usize = 512;

/// A downloaded canonical pack selected by a pinned repository manifest.
#[derive(Debug, Clone)]
pub struct RepackSource {
    /// Blake3 content identifier used by the canonical repository inventory.
    pub canonical_id: String,
    /// Local path containing the complete pack body.
    pub path: PathBuf,
    /// Local path containing the committed Git pack index.
    pub index_path: PathBuf,
    /// Local path containing the committed Git reverse index.
    pub reverse_index_path: PathBuf,
    /// Size committed by the source manifest.
    pub size: u64,
    /// Object count committed by the source manifest.
    pub object_count: u64,
    /// Identity verified while the source pack was streamed, when available.
    ///
    /// This lets the response producer avoid hashing the same immutable pack
    /// body again while installing its already-verified sidecars.
    pub verified_identity: Option<VerifiedPackIdentity>,
}

impl UnionSource for RepackSource {
    type Index = gix_pack::MMap;

    fn id(&self) -> &str {
        &self.canonical_id
    }

    fn size(&self) -> u64 {
        self.size
    }

    fn object_count(&self) -> u64 {
        self.object_count
    }

    fn body(&self) -> Result<impl Read + Seek, RepackError> {
        open_pack(&self.path)
    }

    fn locations(&self) -> Result<PackLocationIter, RepackError> {
        let locations =
            PackLocationIter::open(&self.index_path, &self.reverse_index_path, self.size)?;
        if self.verified_identity.is_some_and(|identity| {
            locations.pack_checksum().as_bytes() != identity.git_sha1.as_slice()
        }) {
            return Err(RepackError::SourceIntegrity {
                pack_id: self.canonical_id.clone(),
                reason: "pack index checksum does not match the verified pack trailer".to_owned(),
            });
        }
        Ok(locations)
    }
}

/// One verified object required to resolve a selected pack's REF_DELTA entry.
#[derive(Debug, Clone)]
pub struct RepackDeltaBase {
    /// Git object ID bound to `kind` and `data`.
    pub oid: gix_hash::ObjectId,
    /// Canonical Git object kind.
    pub kind: gix_object::Kind,
    /// Uncompressed object payload without the Git object header.
    pub data: Vec<u8>,
}

/// One authorized annotated tag that `include-tag` may add to a native fetch.
#[derive(Debug, Clone, Copy)]
pub struct IncludedTag {
    /// Annotated tag object referenced by the visible tag ref.
    pub target: gix_hash::ObjectId,
    /// Final object referenced by the annotated tag chain.
    pub peeled: gix_hash::ObjectId,
}

/// Negotiated inputs that [`repack_native_fetch`] lets Git evaluate.
#[derive(Debug, Clone, Default)]
pub struct NativeFetch {
    /// Authorized wants.
    pub wants: Vec<gix_hash::ObjectId>,
    /// Visible haves whose closures the client already holds.
    pub common_haves: Vec<gix_hash::ObjectId>,
    /// The client's existing shallow boundary.
    pub shallow: Vec<gix_hash::ObjectId>,
    /// A fresh clone's depth; the response declares the boundary Git derives.
    pub deepen: Option<u32>,
    /// A Git filter-spec that reads no object outside the walk.
    pub filter: Option<String>,
    /// Visible annotated tags that `include-tag` may add.
    pub included_tags: Vec<IncludedTag>,
}

/// A verified pack produced by geometric consolidation.
#[derive(Debug)]
pub struct GeometricRepackedPack {
    pack_path: PathBuf,
    index_path: PathBuf,
    reverse_index_path: PathBuf,
    /// Blake3 content identifier of the pack.
    pub pack_id: String,
    /// Raw Blake3 digest used by multipart integrity verification.
    pub pack_hash: [u8; 32],
    /// Pack size.
    pub pack_size: u64,
    /// Raw Blake3 digest of the Git index.
    pub index_hash: [u8; 32],
    /// Git index size.
    pub index_size: u64,
    /// Raw Blake3 digest of the reverse index.
    pub reverse_index_hash: [u8; 32],
    /// Git reverse-index size.
    pub reverse_index_size: u64,
    /// Number of objects in the pack.
    pub object_count: u64,
    /// Git-native SHA-1 checksum of the pack.
    pub git_sha1: String,
    /// Whether the pack body was newly generated by geometric repack.
    pub is_new: bool,
    /// Sparse target-to-base identities for external `REF_DELTA` entries.
    pub external_delta_bases: BTreeMap<gix_hash::ObjectId, gix_hash::ObjectId>,
}

impl GeometricRepackedPack {
    /// Returns the verified pack path.
    #[must_use]
    pub fn pack_path(&self) -> &Path {
        &self.pack_path
    }

    /// Returns the verified Git index path.
    #[must_use]
    pub fn index_path(&self) -> &Path {
        &self.index_path
    }

    /// Returns the verified Git reverse-index path.
    #[must_use]
    pub fn reverse_index_path(&self) -> &Path {
        &self.reverse_index_path
    }

    /// Return external `REF_DELTA` target/base identities in pack-offset order.
    #[must_use]
    pub fn external_delta_bases(&self) -> &BTreeMap<gix_hash::ObjectId, gix_hash::ObjectId> {
        &self.external_delta_bases
    }
}

/// A verified geometric replacement pack set.
#[derive(Debug)]
pub struct GeometricRepackedRepository {
    _workspace: tempfile::TempDir,
    packs: Vec<GeometricRepackedPack>,
}

impl GeometricRepackedRepository {
    /// Returns all packs in the verified replacement inventory.
    #[must_use]
    pub fn packs(&self) -> &[GeometricRepackedPack] {
        &self.packs
    }
}

/// Errors raised while consolidating a complete Git object database.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RepackError {
    /// Filesystem work failed.
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: io::Error,
    },
    /// A source pack failed Git pack validation.
    #[error(transparent)]
    Pack { source: PackError },
    /// A generated or installed pack index failed locator validation.
    #[error(transparent)]
    Locator { source: PackLocatorError },
    /// A source pack no longer matches its manifest commitment.
    #[error("source pack {pack_id} failed its manifest commitment: {reason}")]
    SourceIntegrity { pack_id: String, reason: String },
    /// Repacking an inventory without refs cannot prove repository reachability.
    #[error("cannot repack a repository without refs")]
    EmptyRefs,
    /// A Git subprocess rejected the source or replacement repository.
    #[error("{operation} failed with {status}")]
    Git {
        operation: &'static str,
        status: std::process::ExitStatus,
    },
    /// A selected-object pack contained an object outside the requested set.
    #[error("selected pack {pack_id} failed exact object-set validation: {reason}")]
    SelectedObjectSet { pack_id: String, reason: String },
}

impl From<PackError> for RepackError {
    fn from(source: PackError) -> Self {
        Self::Pack { source }
    }
}

impl From<PackLocatorError> for RepackError {
    fn from(source: PackLocatorError) -> Self {
        Self::Locator { source }
    }
}

#[derive(Clone, Copy)]
enum GeneratedPackValidation {
    Structural,
    Full,
}

/// Return the number of smallest packs that must be rolled up for geometry.
///
/// Counts are interpreted by object count, matching `git repack
/// --geometric`. Zero means the inventory already satisfies the invariant.
#[must_use]
pub fn geometric_repack_cut(object_counts: &[u64], factor: u64) -> usize {
    if factor < 2 || object_counts.len() < 2 {
        return 0;
    }
    let mut counts = object_counts.to_vec();
    counts.sort_unstable_by(|left, right| right.cmp(left));
    if counts
        .windows(2)
        .all(|pair| pair[0] >= pair[1].saturating_mul(factor))
    {
        return 0;
    }
    let prefix_is_geometric = |end: usize| {
        counts[..end]
            .windows(2)
            .all(|pair| pair[0] >= pair[1].saturating_mul(factor))
    };
    let mut rolled_objects = counts[counts.len() - 1];
    for cut in (1..counts.len()).rev() {
        if prefix_is_geometric(cut) && counts[cut - 1] >= rolled_objects.saturating_mul(factor) {
            return counts.len() - cut;
        }
        rolled_objects = rolled_objects.saturating_add(counts[cut - 1]);
    }
    counts.len()
}

/// Return the smallest suffix worth coalescing during background maintenance.
///
/// `weights` are sorted internally in descending order, normally using
/// verified compressed pack bytes. The smallest tier is promoted only after it
/// has accumulated enough weight to be comparable with its next tier, and the
/// largest pack is left untouched whenever a lower-tier promotion is possible.
/// Every lower tier is inspected, so a stable tiny tail cannot hide a collision
/// between larger packs accumulated since the previous maintenance pass.
/// Two packs are consolidated only when the smaller pack has reached the next
/// tier; a tiny tail must not rewrite the repository-sized pack.
#[must_use]
pub fn incremental_repack_cut(weights: &[u64], factor: u64) -> usize {
    if factor < 2 || weights.len() < 2 {
        return 0;
    }
    let mut weights = weights.to_vec();
    weights.sort_unstable_by(|left, right| right.cmp(left));

    incremental_repack_cut_in_order(&weights, factor)
}

/// Return the smallest chronological suffix worth coalescing.
///
/// Unlike [`incremental_repack_cut`], this preserves the caller's source
/// order. Layered checkpoints use publication order so replacing a suffix
/// cannot reorder duplicate-object precedence while still applying the same
/// geometric promotion rule to compressed-byte weights.
#[must_use]
pub fn incremental_repack_cut_in_order(weights: &[u64], factor: u64) -> usize {
    if factor < 2 || weights.len() < 2 {
        return 0;
    }

    if weights.len() == 2 {
        return if weights[1].saturating_mul(factor) > weights[0] {
            2
        } else {
            0
        };
    }

    let Some(mut start) = (1..weights.len() - 1)
        .find(|index| weights[*index] < weights[*index + 1].saturating_mul(factor))
    else {
        return 0;
    };
    let mut selected_weight = weights[start..]
        .iter()
        .copied()
        .fold(0_u64, u64::saturating_add);
    while start > 1 && selected_weight.saturating_mul(factor) > weights[start - 1] {
        start -= 1;
        selected_weight = selected_weight.saturating_add(weights[start]);
    }
    weights.len() - start
}

/// Consolidates source packs using Git's geometric pack policy.
pub fn repack_repository_geometric(
    sources: &[RepackSource],
    refs: &BTreeSet<String>,
) -> Result<GeometricRepackedRepository, RepackError> {
    repack_repository(sources, refs, RepositoryRepackMode::Geometric)
}

/// Consolidates every object reachable from the supplied refs into one pack.
pub fn repack_repository_complete(
    sources: &[RepackSource],
    refs: &BTreeSet<String>,
) -> Result<GeometricRepackedRepository, RepackError> {
    repack_repository(sources, refs, RepositoryRepackMode::Complete)
}

#[derive(Clone, Copy)]
enum RepositoryRepackMode {
    Geometric,
    Complete,
}

fn repack_repository(
    sources: &[RepackSource],
    refs: &BTreeSet<String>,
    mode: RepositoryRepackMode,
) -> Result<GeometricRepackedRepository, RepackError> {
    if refs.is_empty() {
        return Err(RepackError::EmptyRefs);
    }
    let workspace =
        tempfile::tempdir().map_err(|source| io_error("create repack workspace", source))?;
    let source_git = workspace.path().join("source.git");
    initialize_bare_repository(&source_git)?;
    let pack_dir = source_git.join("objects/pack");
    let concurrency = std::thread::available_parallelism()
        .map_or(DEFAULT_REPACK_INDEX_CONCURRENCY, |parallelism| {
            parallelism.get().min(DEFAULT_REPACK_INDEX_CONCURRENCY)
        });
    let _ = install_source_packs(&pack_dir, sources, concurrency, false)?;
    pin_refs_and_fsck(&source_git, refs, "validate source repository")?;
    let mut command = Command::new("git");
    command
        .arg(format!("--git-dir={}", source_git.display()))
        .arg("repack")
        .arg("-q")
        .arg("-d");
    match mode {
        RepositoryRepackMode::Geometric => {
            command.arg("-g").arg("2");
        }
        RepositoryRepackMode::Complete => {
            command.arg("-a");
        }
    }
    command.arg("--depth=64");
    run_git(&mut command, "repack source repository")?;

    let source_ids = sources
        .iter()
        .map(|source| source.canonical_id.as_str())
        .collect::<BTreeSet<_>>();
    let mut pack_paths = Vec::new();
    for entry in std::fs::read_dir(&pack_dir)
        .map_err(|source| io_error(format!("read {}", pack_dir.display()), source))?
    {
        let path = entry
            .map_err(|source| io_error(format!("read entry in {}", pack_dir.display()), source))?
            .path();
        if path
            .extension()
            .is_some_and(|extension| extension == "pack")
        {
            pack_paths.push(path);
        }
    }
    pack_paths.sort_unstable();
    if pack_paths.is_empty() {
        return Err(RepackError::SourceIntegrity {
            pack_id: "geometric-repack".to_owned(),
            reason: "repository repack produced no pack files".to_owned(),
        });
    }

    let mut packs = Vec::with_capacity(pack_paths.len());
    for pack_path in pack_paths {
        let index_path = pack_path.with_extension("idx");
        let reverse_index_path = pack_path.with_extension("rev");
        if !reverse_index_path.is_file() {
            write_pack_reverse_index(&index_path, &reverse_index_path)?;
        }
        if !index_path.is_file() || !reverse_index_path.is_file() {
            return Err(RepackError::SourceIntegrity {
                pack_id: pack_path.display().to_string(),
                reason: "geometric repack did not produce complete pack indexes".to_owned(),
            });
        }
        let pack_size = std::fs::metadata(&pack_path)
            .map_err(|source| io_error(format!("stat {}", pack_path.display()), source))?
            .len();
        let locations = PackLocationIter::open(&index_path, &reverse_index_path, pack_size)?;
        let object_count = locations.object_count();
        let git_sha1 = locations.pack_checksum().to_string();
        run_git(
            Command::new("git")
                .arg("verify-pack")
                .arg("-v")
                .arg(&index_path)
                .stdout(Stdio::null()),
            "verify repacked pack",
        )?;
        let (pack_hash, hashed_pack_size) = hash_file(&pack_path)?;
        if hashed_pack_size != pack_size {
            return Err(RepackError::SourceIntegrity {
                pack_id: pack_path.display().to_string(),
                reason: "pack changed during geometric validation".to_owned(),
            });
        }
        let pack_id = blake3::Hash::from_bytes(pack_hash).to_hex().to_string();
        let (index_hash, index_size) = hash_file(&index_path)?;
        let (reverse_index_hash, reverse_index_size) = hash_file(&reverse_index_path)?;
        packs.push(GeometricRepackedPack {
            pack_path,
            index_path,
            reverse_index_path,
            pack_id: pack_id.clone(),
            pack_hash,
            pack_size,
            index_hash,
            index_size,
            reverse_index_hash,
            reverse_index_size,
            object_count,
            git_sha1,
            is_new: !source_ids.contains(pack_id.as_str()),
            external_delta_bases: BTreeMap::new(),
        });
    }

    let replacement_paths = packs
        .iter()
        .map(|pack| {
            (
                pack.pack_path.as_path(),
                pack.index_path.as_path(),
                pack.reverse_index_path.as_path(),
            )
        })
        .collect::<Vec<_>>();
    validate_replacement_packs(workspace.path(), refs, &replacement_paths)?;
    Ok(GeometricRepackedRepository {
        _workspace: workspace,
        packs,
    })
}

/// Consolidate exactly the supplied packs while preserving their object set.
///
/// This is the object-store maintenance primitive: callers select the
/// geometric roll-up suffix and leave stable large packs remote. Git consumes
/// the exact OID union from the verified source indexes without walking commit
/// trees for packing hints. The generated pack must preserve that exact union.
pub fn consolidate_pack_suffix(
    sources: &[RepackSource],
) -> Result<GeometricRepackedRepository, RepackError> {
    let concurrency = std::thread::available_parallelism()
        .map_or(DEFAULT_REPACK_INDEX_CONCURRENCY, |parallelism| {
            parallelism.get().min(DEFAULT_REPACK_INDEX_CONCURRENCY)
        });
    consolidate_pack_suffix_with_options(sources, &[], concurrency, ConsolidationValidation::Full)
}

/// Consolidate selected packs with bounded local index parallelism.
///
/// A zero `index_concurrency` value is treated as one. The source bodies are
/// independent files, so indexing them concurrently shortens the local
/// installation phase without changing the order used by Git pack-objects.
pub fn consolidate_pack_suffix_with_concurrency(
    sources: &[RepackSource],
    index_concurrency: usize,
) -> Result<GeometricRepackedRepository, RepackError> {
    consolidate_pack_suffix_with_options(
        sources,
        &[],
        index_concurrency,
        ConsolidationValidation::Full,
    )
}

/// Consolidate canonical packs already admitted by Crab publication.
///
/// The immutable body identity and committed index pair are revalidated, but
/// object inflation is not repeated. Publication must have quarantined and
/// hash-verified every object before placing the pack in the manifest.
pub fn consolidate_committed_pack_suffix_with_concurrency(
    sources: &[RepackSource],
    index_concurrency: usize,
) -> Result<GeometricRepackedRepository, RepackError> {
    consolidate_committed_pack_suffix_with_delta_bases(sources, &[], index_concurrency)
}

/// Consolidate committed packs with verified REF_DELTA bases.
///
/// Bases are installed only as temporary loose objects. They make thin-pack
/// repair independent of selected-pack order but are not added to the selected
/// object universe or replacement unless already present in `sources`.
pub fn consolidate_committed_pack_suffix_with_delta_bases(
    sources: &[RepackSource],
    delta_bases: &[RepackDeltaBase],
    index_concurrency: usize,
) -> Result<GeometricRepackedRepository, RepackError> {
    consolidate_pack_suffix_with_options(
        sources,
        delta_bases,
        index_concurrency,
        ConsolidationValidation::Committed,
    )
}

#[derive(Clone, Copy)]
enum ConsolidationValidation {
    Full,
    Committed,
}

fn consolidate_pack_suffix_with_options(
    sources: &[RepackSource],
    delta_bases: &[RepackDeltaBase],
    index_concurrency: usize,
    validation: ConsolidationValidation,
) -> Result<GeometricRepackedRepository, RepackError> {
    // Several physical sources can deduplicate to one canonical pack. Keep
    // that pack on the same verified construction path as a larger union.
    if sources.is_empty() {
        return Err(RepackError::SourceIntegrity {
            pack_id: "geometric-repack".to_owned(),
            reason: "geometric consolidation requires at least one source pack".to_owned(),
        });
    }
    let mut source_ids = BTreeSet::new();
    for source in sources {
        if !source_ids.insert(source.canonical_id.as_str()) {
            return Err(RepackError::SourceIntegrity {
                pack_id: source.canonical_id.clone(),
                reason: "duplicate source pack id".to_owned(),
            });
        }
    }
    if matches!(validation, ConsolidationValidation::Committed) {
        // The dependency walk opens and validates both indexes for every
        // source. Capture their exact inventory there, before verifying the
        // independent body/sidecar contract and the generated union below.
        let mut object_ids = Vec::new();
        let requirements = deduplicate::requirements(sources, Some(&mut object_ids))?;
        if !requirements.rewrite {
            // Object admission is already committed. Revalidate the same body
            // and sidecar contracts without installing another scratch Git DB.
            verify_committed_sources(sources)?;
            object_ids.sort_unstable();
            object_ids.dedup();
            return concatenate_verified_sources(sources, &object_ids, &requirements.suppliers);
        }
    }

    let workspace =
        tempfile::tempdir().map_err(|source| io_error("create repack workspace", source))?;
    let source_git = workspace.path().join("source.git");
    initialize_bare_repository(&source_git)?;
    let pack_dir = source_git.join("objects/pack");
    let install_started = Instant::now();
    let (mut source_oids, source_indexes) =
        install_source_packs(&pack_dir, sources, index_concurrency, true)?;
    tracing::debug!(
        source_pack_count = sources.len(),
        index_concurrency = index_concurrency.max(1).min(sources.len()),
        elapsed_ms = install_started.elapsed().as_millis() as u64,
        "installed source packs for consolidation"
    );
    // Selected suffixes may reference stable packs outside this operation;
    // validate each selected pack's own body and index without requiring a
    // complete repository graph.
    if matches!(validation, ConsolidationValidation::Full) {
        let verify_started = Instant::now();
        for index_batch in source_indexes.chunks(MAX_VERIFY_PACKS_PER_COMMAND) {
            let mut verify = Command::new("git");
            verify
                .arg("verify-pack")
                .arg("--")
                .args(index_batch)
                .stdout(Stdio::null());
            run_git(&mut verify, "verify consolidated source packs")?;
        }
        tracing::debug!(
            source_pack_count = source_indexes.len(),
            elapsed_ms = verify_started.elapsed().as_millis() as u64,
            "verified consolidated source packs"
        );
    }
    source_oids.sort_unstable();
    // Even disjoint OID sets can refer cyclically to older representations
    // outside this suffix. Such aliases need verified anchors and a rewrite.
    let source_objects_are_disjoint = !source_oids.windows(2).any(|pair| pair[0] == pair[1])
        && !deduplicate::requirements(sources, None)?.rewrite;
    source_oids.dedup();
    let expected_oids = source_oids
        .into_iter()
        .map(gix_hash::ObjectId::from)
        .collect::<Vec<_>>();

    // Complete packs with disjoint object sets can be joined without Git's
    // expensive delta search. OFS_DELTA distances and entry CRCs remain valid
    // when an entire source body moves by one constant offset. The source-body
    // verification above plus the rebuilt index and exact OID comparison prove
    // the replacement object universe without reinflating every growing tree.
    if source_objects_are_disjoint {
        return concatenate_verified_sources(sources, &expected_oids, &Suppliers::new());
    }

    let pack_generation_started = Instant::now();
    let generated_git = if delta_bases.is_empty() {
        source_git
    } else {
        let resolved_git = workspace.path().join("resolved.git");
        initialize_bare_repository(&resolved_git)?;
        resolve_pack_delta_bases(&resolved_git, sources, delta_bases)?;
        resolved_git
    };
    // --stdin-packs performs a revision/tree walk for name hints even though
    // the verified indexes already prove the selected universe. Exact OIDs
    // avoid that work and exclude temporary external bases from the output.
    let object_list = workspace.path().join("selected-objects.txt");
    let mut input = File::create(&object_list)
        .map_err(|source| io_error(format!("create {}", object_list.display()), source))?;
    for oid in &expected_oids {
        writeln!(input, "{oid}")
            .map_err(|source| io_error(format!("write {}", object_list.display()), source))?;
    }
    drop(input);
    let generated_pack_dir = generated_git.join("objects/pack");
    let output_prefix = generated_pack_dir.join("pack-crab-rollup");
    run_git(
        &mut pack_objects(&generated_git, &object_list, &output_prefix, false)?,
        "consolidate selected Git objects",
    )?;
    tracing::debug!(
        source_pack_count = sources.len(),
        elapsed_ms = pack_generation_started.elapsed().as_millis() as u64,
        "consolidated selected Git packs"
    );
    let pack_path = std::fs::read_dir(&generated_pack_dir)
        .map_err(|source| io_error(format!("read {}", generated_pack_dir.display()), source))?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.starts_with("pack-crab-rollup-") && name.ends_with(".pack")
                })
        })
        .ok_or_else(|| RepackError::SourceIntegrity {
            pack_id: "geometric-repack".to_owned(),
            reason: "selected-pack consolidation produced no pack".to_owned(),
        })?;
    let generated_validation = match validation {
        ConsolidationValidation::Full => GeneratedPackValidation::Full,
        ConsolidationValidation::Committed => GeneratedPackValidation::Structural,
    };
    let mut generated =
        verified_generated_pack(pack_path, generated_validation, Some(&expected_oids), None)?;
    if !delta_bases.is_empty() {
        generated.external_delta_bases = generated_external_delta_bases(
            generated.pack_path(),
            generated.index_path(),
            generated.reverse_index_path(),
            generated.pack_size,
        )?;
    }
    Ok(GeometricRepackedRepository {
        _workspace: workspace,
        packs: vec![generated],
    })
}

/// Check the bodies and indexes of packs whose objects were verified before.
fn verify_committed_sources(sources: &[RepackSource]) -> Result<(), RepackError> {
    for source in sources {
        let verification = source.verified_identity.map_or(
            crate::pack::PackInstallVerification::Unverified,
            crate::pack::PackInstallVerification::Body,
        );
        crate::pack::verify_pack_file_artifacts(
            &source.path,
            &source.index_path,
            &source.reverse_index_path,
            &source.canonical_id,
            source.size,
            source.object_count,
            verification,
        )?;
    }
    Ok(())
}

fn concatenate_verified_sources(
    sources: &[RepackSource],
    expected_oids: &[gix_hash::ObjectId],
    suppliers: &Suppliers,
) -> Result<GeometricRepackedRepository, RepackError> {
    let workspace =
        tempfile::tempdir().map_err(|source| io_error("create concatenation workspace", source))?;
    let path = workspace.path().join("complete-pack-concatenated.pack");
    let joined = concatenate_sources(sources, suppliers, &path)?;
    let checksum = gix_hash::ObjectId::from(joined.identity.git_sha1);
    let index_path = path.with_extension("idx");
    if let Some(mut index) = joined.index {
        write_pack_index_v2(&mut index, &index_path, checksum)?;
    } else {
        write_concatenated_pack_index(sources, &index_path, checksum)?;
    }
    // The writer just hashed and flushed this private output. Transfer its
    // workspace directly instead of copying and rehashing the complete body.
    let mut generated = verified_generated_pack(
        path,
        GeneratedPackValidation::Structural,
        Some(expected_oids),
        Some(joined.identity),
    )?;
    // A thin union can retain dependencies on the stable prefix even when
    // callers correctly avoid inflating unused base bodies. Derive the exact
    // dependency bindings from authenticated index/header ranges every time.
    generated.external_delta_bases = generated_external_delta_bases(
        generated.pack_path(),
        generated.index_path(),
        generated.reverse_index_path(),
        generated.pack_size,
    )?;
    Ok(GeometricRepackedRepository {
        _workspace: workspace,
        packs: vec![generated],
    })
}

/// Join packs with deltas whose bases can be in other packs, as one at `output_path`.
///
/// Git looks for the base of a delta only in the pack of that delta. Beside the packs
/// with the indexes `complete`, which lack no base, Git can add copies of the bases that
/// the new pack needs. Returns the objects that it has then, or `None` if the `complete`
/// packs hold all objects already.
///
/// # Errors
///
/// Fails if a source is damaged, if a base is in no pack, or if some objects are only
/// deltas of each other.
pub fn join_thin_packs(
    complete: &[impl Borrow<PackLocationIter>],
    thin: &[RepackSource],
    output_path: &Path,
) -> Result<Option<BTreeSet<gix_hash::ObjectId>>, RepackError> {
    let Some(union) = deduplicate::thin_union(complete, thin)? else {
        return Ok(None);
    };
    verify_committed_sources(thin)?;
    concatenate_sources(thin, &union.suppliers, output_path)?;
    Ok(Some(union.objects))
}

struct Concatenated {
    identity: VerifiedPackIdentity,
    /// Where the entries are, unless each source keeps its own order of them.
    index: Option<Vec<PackIndexEntry>>,
}

/// Join verified packs in a new file without inflating or recompressing their entries.
///
/// Disjoint bodies retain their relative OFS_DELTA offsets. Overlapping sources
/// retain each OID once; bodies that lose entries convert OFS_DELTA links to
/// REF_DELTA links.
fn concatenate_sources(
    sources: &[RepackSource],
    suppliers: &Suppliers,
    output_path: &Path,
) -> Result<Concatenated, RepackError> {
    if sources.is_empty() {
        return Err(RepackError::SourceIntegrity {
            pack_id: "complete-pack-concatenation".to_owned(),
            reason: "complete-pack concatenation requires at least one source pack".to_owned(),
        });
    }

    let output =
        File::create(output_path).map_err(|source| io_error("create concatenated pack", source))?;
    let mut output = std::io::BufWriter::with_capacity(1024 * 1024, output);
    let mut source_ids = BTreeSet::new();
    let mut total_objects = 0_u64;
    for source in sources {
        if !source_ids.insert(source.canonical_id.as_str()) {
            return Err(RepackError::SourceIntegrity {
                pack_id: source.canonical_id.clone(),
                reason: "duplicate source pack id".to_owned(),
            });
        }
        let mut input = File::open(&source.path)
            .map_err(|error| io_error(format!("open {}", source.path.display()), error))?;
        let mut header = [0_u8; 12];
        input
            .read_exact(&mut header)
            .map_err(|error| io_error(format!("read {} header", source.path.display()), error))?;
        let version =
            u32::from_be_bytes(header[4..8].try_into().map_err(|_| RepackError::Pack {
                source: PackError::InvalidPackFile {
                    path: source.path.clone(),
                    reason: "source pack header has an invalid version".to_owned(),
                },
            })?);
        if &header[..4] != b"PACK" || !matches!(version, 2 | 3) {
            return Err(RepackError::Pack {
                source: PackError::InvalidPackFile {
                    path: source.path.clone(),
                    reason: "source pack has an unsupported header".to_owned(),
                },
            });
        }
        let object_count = u64::from(u32::from_be_bytes(header[8..12].try_into().map_err(
            |_| RepackError::Pack {
                source: PackError::InvalidPackFile {
                    path: source.path.clone(),
                    reason: "source pack header has an invalid object count".to_owned(),
                },
            },
        )?));
        if object_count != source.object_count {
            return Err(RepackError::SourceIntegrity {
                pack_id: source.canonical_id.clone(),
                reason: format!(
                    "pack header has {object_count} objects but manifest records {}",
                    source.object_count
                ),
            });
        }
        total_objects = total_objects.checked_add(object_count).ok_or_else(|| {
            RepackError::SourceIntegrity {
                pack_id: source.canonical_id.clone(),
                reason: "concatenated pack object count overflows u32".to_owned(),
            }
        })?;
    }
    let mut object_ids = source_pack_inventory_object_ids(sources)?;
    if object_ids.len() as u64 != total_objects {
        return Err(RepackError::SourceIntegrity {
            pack_id: "complete-pack-concatenation".to_owned(),
            reason: "source index counts do not match their pack headers".to_owned(),
        });
    }
    object_ids.dedup();
    object_ids.retain(|oid| suppliers.get(oid) != Some(&None));
    let is_complete = object_ids.len() as u64 == total_objects;
    total_objects = object_ids.len() as u64;
    drop(object_ids);
    let total_objects_u32 =
        u32::try_from(total_objects).map_err(|_| RepackError::SourceIntegrity {
            pack_id: "complete-pack-concatenation".to_owned(),
            reason: "concatenated pack object count exceeds Git's pack limit".to_owned(),
        })?;
    let mut pack_header = [0_u8; 12];
    pack_header[..4].copy_from_slice(b"PACK");
    pack_header[4..8].copy_from_slice(&2_u32.to_be_bytes());
    pack_header[8..].copy_from_slice(&total_objects_u32.to_be_bytes());
    output
        .write_all(&pack_header)
        .map_err(|source| io_error("write concatenated pack header", source))?;

    let mut pack_sha1 = Sha1::new();
    pack_sha1.update(pack_header);
    let mut content_hasher = blake3::Hasher::new();
    content_hasher.update(&pack_header);
    let mut index = None;
    if !is_complete {
        let entries = deduplicate::write_body(
            sources,
            &mut output,
            &mut pack_sha1,
            &mut content_hasher,
            suppliers,
        )?;
        let written = entries.len() as u64;
        index = Some(entries);
        if written != total_objects {
            return Err(RepackError::SourceIntegrity {
                pack_id: "complete-pack-concatenation".to_owned(),
                reason: "deduplicated body count does not match its index union".to_owned(),
            });
        }
    } else {
        let mut buffer = vec![0_u8; 1024 * 1024];
        for source in sources {
            let mut input = File::open(&source.path)
                .map_err(|error| io_error(format!("open {}", source.path.display()), error))?;
            let source_size = source.size;
            let body_size = source_size
                .checked_sub(32)
                .ok_or_else(|| RepackError::Pack {
                    source: PackError::InvalidPackFile {
                        path: source.path.clone(),
                        reason: "source pack is too short for header and checksum".to_owned(),
                    },
                })?;
            input
                .seek(std::io::SeekFrom::Start(12))
                .map_err(|error| io_error(format!("seek {} body", source.path.display()), error))?;
            let mut remaining = body_size;
            while remaining > 0 {
                let read_len = remaining.min(buffer.len() as u64) as usize;
                input.read_exact(&mut buffer[..read_len]).map_err(|error| {
                    io_error(format!("read {} body", source.path.display()), error)
                })?;
                output
                    .write_all(&buffer[..read_len])
                    .map_err(|source| io_error("write concatenated pack body", source))?;
                pack_sha1.update(&buffer[..read_len]);
                content_hasher.update(&buffer[..read_len]);
                remaining -= read_len as u64;
            }
        }
    }
    let checksum: [u8; 20] = pack_sha1.finalize().into();
    content_hasher.update(&checksum);
    output
        .write_all(&checksum)
        .and_then(|_| output.flush())
        .map_err(|source| io_error("finish concatenated pack", source))?;
    drop(output);

    Ok(Concatenated {
        identity: VerifiedPackIdentity {
            git_sha1: checksum,
            content_hash: *content_hasher.finalize().as_bytes(),
        },
        index,
    })
}

fn write_concatenated_pack_index(
    sources: &[RepackSource],
    index_path: &Path,
    pack_checksum: gix_hash::ObjectId,
) -> Result<(), RepackError> {
    let object_count = sources.iter().try_fold(0_u64, |total, source| {
        total
            .checked_add(source.object_count)
            .ok_or_else(|| RepackError::SourceIntegrity {
                pack_id: "complete-pack-concatenation".to_owned(),
                reason: "concatenated index object count overflow".to_owned(),
            })
    })?;
    let capacity = usize::try_from(object_count).map_err(|_| RepackError::SourceIntegrity {
        pack_id: "complete-pack-concatenation".to_owned(),
        reason: "concatenated index object count exceeds platform capacity".to_owned(),
    })?;
    let mut entries = Vec::with_capacity(capacity);
    let mut body_offset = 12_u64;
    for source in sources {
        let locations =
            PackLocationIter::open(&source.index_path, &source.reverse_index_path, source.size)?;
        for location in locations {
            let location = location?;
            let relative = location.pack_offset.checked_sub(12).ok_or_else(|| {
                RepackError::SourceIntegrity {
                    pack_id: source.canonical_id.clone(),
                    reason: "source object precedes its pack body".to_owned(),
                }
            })?;
            let offset =
                body_offset
                    .checked_add(relative)
                    .ok_or_else(|| RepackError::SourceIntegrity {
                        pack_id: source.canonical_id.clone(),
                        reason: "concatenated pack offset overflow".to_owned(),
                    })?;
            entries.push(PackIndexEntry {
                oid: location.oid,
                crc32: location.crc32,
                offset,
            });
        }
        let body_size =
            source
                .size
                .checked_sub(32)
                .ok_or_else(|| RepackError::SourceIntegrity {
                    pack_id: source.canonical_id.clone(),
                    reason: "source pack is too short for header and checksum".to_owned(),
                })?;
        body_offset =
            body_offset
                .checked_add(body_size)
                .ok_or_else(|| RepackError::SourceIntegrity {
                    pack_id: source.canonical_id.clone(),
                    reason: "concatenated pack length overflow".to_owned(),
                })?;
    }
    write_pack_index_v2(&mut entries, index_path, pack_checksum).map_err(RepackError::from)
}

struct InstalledSourcePack {
    index_path: PathBuf,
    oids: Vec<[u8; 20]>,
}

fn install_source_packs(
    pack_dir: &Path,
    sources: &[RepackSource],
    index_concurrency: usize,
    collect_oids: bool,
) -> Result<(Vec<[u8; 20]>, Vec<PathBuf>), RepackError> {
    if sources.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let batch_size = index_concurrency.max(1).min(sources.len());
    let mut source_oids = Vec::new();
    let mut source_indexes = Vec::with_capacity(sources.len());
    for batch in sources.chunks(batch_size) {
        let results = std::thread::scope(|scope| {
            let handles = batch
                .iter()
                .map(|source| {
                    scope.spawn(move || install_source_pack(pack_dir, source, collect_oids))
                })
                .collect::<Vec<_>>();
            handles
                .into_iter()
                .map(|handle| handle.join())
                .collect::<Vec<_>>()
        });
        for (source, result) in batch.iter().zip(results) {
            let installed = match result {
                Ok(Ok(installed)) => installed,
                Ok(Err(error)) => return Err(error),
                Err(_) => {
                    return Err(RepackError::SourceIntegrity {
                        pack_id: source.canonical_id.clone(),
                        reason: "source pack installation worker panicked".to_owned(),
                    });
                }
            };
            source_oids.extend(installed.oids);
            source_indexes.push(installed.index_path);
        }
    }
    Ok((source_oids, source_indexes))
}

fn install_source_pack(
    pack_dir: &Path,
    source: &RepackSource,
    collect_oids: bool,
) -> Result<InstalledSourcePack, RepackError> {
    let installed = install_pack_files_from_paths_with_identity(
        pack_dir,
        &source.path,
        &source.index_path,
        &source.reverse_index_path,
        &source.canonical_id,
        source.size,
        source.object_count,
        source.verified_identity,
    )?;
    let oids =
        if collect_oids {
            let mut locations =
                PackLocationIter::open(&installed.idx_path, &installed.rev_path, source.size)?;
            let mut oids = Vec::new();
            for location in &mut locations {
                let location = location?;
                let oid = location.oid.as_bytes().try_into().map_err(|_| {
                    RepackError::SourceIntegrity {
                        pack_id: source.canonical_id.clone(),
                        reason: "selected pack contains a non-SHA1 object".to_owned(),
                    }
                })?;
                oids.push(oid);
            }
            oids
        } else {
            Vec::new()
        };
    Ok(InstalledSourcePack {
        index_path: installed.idx_path,
        oids,
    })
}

/// Check whether source pack indexes cover exactly the requested object set.
///
/// Repeated OIDs are allowed because separate packs may contain the same object.
/// Response writers must deduplicate those entries.
pub fn source_pack_inventory_covers_object_ids(
    sources: &[RepackSource],
    selected_oids: &[gix_hash::ObjectId],
) -> Result<bool, RepackError> {
    let selected = normalize_selected_oids(selected_oids, "selected-pack")?;
    let mut source_oids = source_pack_inventory_object_ids(sources)?;
    source_oids.dedup();
    Ok(source_oids == selected)
}

fn source_pack_inventory_object_ids(
    sources: &[RepackSource],
) -> Result<Vec<gix_hash::ObjectId>, RepackError> {
    let mut source_oids = Vec::new();
    for source in sources {
        source_oids.extend(source.locations()?.sorted_object_ids());
    }
    source_oids.sort_unstable();
    Ok(source_oids)
}

/// Inspect whether committed sources can retain their compressed entries.
///
/// This is a strategy decision, not admission: the consolidation owner still
/// verifies every committed body/index identity before producing a replacement.
pub fn supports_compressed_committed_consolidation(
    sources: &[RepackSource],
) -> Result<bool, RepackError> {
    Ok(!deduplicate::requirements(sources, None)?.rewrite)
}

/// Return REF_DELTA bases needed by native selected-pack consolidation.
///
/// Acyclic packs retain their compressed entries, including repeated OIDs.
/// Cyclic selected aliases require native rewriting with verified anchors.
/// Indexed header ranges avoid inflating historical objects during inspection;
/// returned bases make thin-pack repair independent of source order. Source
/// bodies must already match their committed identities.
pub fn selected_pack_ref_delta_base_ids(
    sources: &[RepackSource],
) -> Result<Vec<gix_hash::ObjectId>, RepackError> {
    let requirements = deduplicate::requirements(sources, None)?;
    if !requirements.rewrite {
        return Ok(Vec::new());
    }
    Ok(requirements.external_bases.into_iter().collect())
}

/// Install each source in `source_git` with copies of the verified `bases` that it lacks.
///
/// The caller owns the initialized, empty scratch repository and discards it on
/// error. Source bodies must already match their committed identities. Temporary
/// base objects are not authority to extend a later repack's selected object set.
fn resolve_pack_delta_bases(
    source_git: &Path,
    sources: &[RepackSource],
    bases: &[RepackDeltaBase],
) -> Result<(), RepackError> {
    for source in sources {
        let mut lacking = BTreeSet::new();
        deduplicate::visit_entries(source, |object| {
            lacking.extend(object.outside_base);
            Ok(())
        })?;
        // A merged pack can hold a delta before a base whose own chain leaves the pack.
        // Git before 2.50 fails on it if another source brought the repository that base.
        let alone = tempfile::tempdir_in(source_git)
            .map_err(|source| io_error("create delta base workspace", source))?;
        initialize_bare_repository(alone.path())?;
        let bases = bases.iter().filter(|base| lacking.contains(&base.oid));
        install_delta_bases(alone.path(), bases)?;
        let installed = format!("objects/pack/pack-{}.pack", source.canonical_id);
        run_git(
            complete_thin_pack(alone.path(), &source.path)?.arg(source_git.join(installed)),
            "resolve selected Git pack delta bases",
        )?;
    }
    Ok(())
}

/// Git's command that installs `pack` with a copy of each delta base that it lacks.
fn complete_thin_pack(git_dir: &Path, pack: &Path) -> Result<Command, RepackError> {
    let stdin =
        File::open(pack).map_err(|error| io_error(format!("open {}", pack.display()), error))?;
    let mut command = Command::new("git");
    command.arg(format!("--git-dir={}", git_dir.display()));
    command.args(["index-pack", "--fix-thin", "--stdin"]);
    command.stdin(Stdio::from(stdin)).stdout(Stdio::null());
    Ok(command)
}

fn install_delta_bases<'a>(
    source_git: &Path,
    bases: impl IntoIterator<Item = &'a RepackDeltaBase>,
) -> Result<(), RepackError> {
    let mut verified = BTreeMap::new();
    for base in bases {
        if crate::incoming_pack::object_id(base.kind, &base.data) != base.oid {
            return Err(RepackError::SourceIntegrity {
                pack_id: base.oid.to_string(),
                reason: "external delta base identity mismatch".to_owned(),
            });
        }
        if let Some(existing) = verified.insert(base.oid, (base.kind, base.data.as_slice()))
            && existing != (base.kind, base.data.as_slice())
        {
            return Err(RepackError::SourceIntegrity {
                pack_id: base.oid.to_string(),
                reason: "conflicting external delta bases".to_owned(),
            });
        }
    }
    for (oid, (kind, data)) in verified {
        let hex = oid.to_string();
        let object_dir = source_git.join("objects").join(&hex[..2]);
        std::fs::create_dir_all(&object_dir)
            .map_err(|error| io_error(format!("create {}", object_dir.display()), error))?;
        let object_path = object_dir.join(&hex[2..]);
        let file = File::options()
            .write(true)
            .create_new(true)
            .open(&object_path)
            .map_err(|error| io_error(format!("create {}", object_path.display()), error))?;
        let mut encoder = flate2::write::ZlibEncoder::new(file, flate2::Compression::fast());
        write!(encoder, "{} {}\0", kind, data.len())
            .and_then(|()| encoder.write_all(data))
            .map_err(|error| io_error(format!("write {}", object_path.display()), error))?;
        encoder
            .finish()
            .map_err(|error| io_error(format!("finish {}", object_path.display()), error))?;
    }
    Ok(())
}

/// Generate the exact self-contained pack Git's upload-pack sends for one negotiation.
///
/// The source packs are one immutable repository inventory. Git walks the
/// wants and common haves with the client's shallow boundary installed, or
/// with the boundary a fresh clone's depth sets, and applies the filter; the
/// generated index is then compared with that exact revision selection so
/// reused deltas cannot add an unauthorized object. Returns the pack and the
/// boundary a depth clone's response declares, empty without a depth. Source
/// packs must have passed object validation before entering the committed
/// inventory; the generated transfer pack revalidates its pack, index,
/// reverse-index, and exact object-set checksums without inflating every
/// object a second time. No pack is returned if the client lacks nothing.
pub fn repack_native_fetch(
    sources: &[RepackSource],
    fetch: &NativeFetch,
    maximum_objects: usize,
    workplace: Workplace<'_>,
) -> Result<(GeometricRepackedRepository, Vec<gix_hash::ObjectId>), RepackError> {
    let fresh = fetch.common_haves.is_empty() && fetch.shallow.is_empty();
    if sources.is_empty()
        || fetch.wants.is_empty()
        || fetch.deepen.is_some_and(|depth| depth == 0 || !fresh)
    {
        return Err(RepackError::SelectedObjectSet {
            pack_id: "native-fetch".to_owned(),
            reason: "native fetch requires source packs and wants, and deepens only fresh clones"
                .to_owned(),
        });
    }

    let workspace = tempfile::TempDir::new_in(workplace.directory)
        .map_err(|source| io_error("create native-fetch workspace", source))?;
    let source_git = workspace.path().join("source.git");
    initialize_bare_repository(&source_git)?;
    let watch = install_readable_packs(&source_git, workspace.path(), sources, workplace.admit)?;

    let depth_boundary = match fetch.deepen {
        Some(depth) => deepen_boundary(&watch, &source_git, workspace.path(), &fetch.wants, depth)?,
        None => Vec::new(),
    };
    // Git walks no parent of a boundary commit, whether the client already
    // holds that boundary or the requested depth sets it.
    if !fetch.shallow.is_empty() || !depth_boundary.is_empty() {
        let shallow_path = source_git.join("shallow");
        let mut shallow_file = File::create(&shallow_path)
            .map_err(|source| io_error(format!("create {}", shallow_path.display()), source))?;
        for oid in fetch.shallow.iter().chain(&depth_boundary) {
            writeln!(shallow_file, "{oid}")
                .map_err(|source| io_error(format!("write {}", shallow_path.display()), source))?;
        }
    }

    let revisions_path = workspace.path().join("native-fetch-revisions.txt");
    let mut revisions = File::create(&revisions_path)
        .map_err(|source| io_error(format!("create {}", revisions_path.display()), source))?;
    for oid in &fetch.wants {
        writeln!(revisions, "{oid}")
            .map_err(|source| io_error(format!("write {}", revisions_path.display()), source))?;
    }
    for oid in &fetch.common_haves {
        writeln!(revisions, "^{oid}")
            .map_err(|source| io_error(format!("write {}", revisions_path.display()), source))?;
    }
    drop(revisions);

    let object_list = workspace.path().join("native-fetch-objects.txt");
    let revision_input = File::open(&revisions_path)
        .map_err(|source| io_error(format!("open {}", revisions_path.display()), source))?;
    let object_output = File::create(&object_list)
        .map_err(|source| io_error(format!("create {}", object_list.display()), source))?;
    let mut rev_list = Command::new("git");
    rev_list
        .arg(format!("--git-dir={}", source_git.display()))
        .args(["rev-list", "--stdin", "--objects", "--no-object-names"]);
    if let Some(filter) = &fetch.filter {
        rev_list.arg(format!("--filter={filter}"));
    }
    watch.run(
        rev_list
            .stdin(Stdio::from(revision_input))
            .stdout(Stdio::from(object_output)),
        "enumerate native fetch objects",
    )?;
    let selected = read_selected_oids(&object_list, maximum_objects, "native-fetch")?;
    if selected.is_empty() {
        return Ok((
            GeometricRepackedRepository {
                _workspace: workspace,
                packs: Vec::new(),
            },
            depth_boundary,
        ));
    }
    let selected = include_reachable_tag_objects(
        &watch,
        &source_git,
        &object_list,
        selected,
        &fetch.included_tags,
        maximum_objects,
    )?;
    let generated = pack_selected_objects(&watch, &source_git, &object_list, &selected)?;
    Ok((
        GeometricRepackedRepository {
            _workspace: workspace,
            packs: vec![generated],
        },
        depth_boundary,
    ))
}

/// Install `sources` so that Git can read all their objects, and watch what follows.
///
/// Git reads no delta whose base is in another pack, but small pushes are stored that way.
/// All packs with such deltas become one that also has copies of these bases, which takes
/// work for what was pushed lately. Links are enough for the packs of a whole repository.
fn install_readable_packs<'a>(
    source_git: &Path,
    workspace: &'a Path,
    sources: &[RepackSource],
    admit: &'a dyn Fn(u64) -> bool,
) -> Result<Watch<'a>, RepackError> {
    let concurrency = std::thread::available_parallelism()
        .map_or(DEFAULT_REPACK_INDEX_CONCURRENCY, |parallelism| {
            parallelism.get().min(DEFAULT_REPACK_INDEX_CONCURRENCY)
        });
    let SplitSources {
        complete,
        indexes,
        thin,
    } = deduplicate::split_thin(sources)?;
    let pack_dir = source_git.join("objects/pack");
    let _ = install_source_packs(&pack_dir, &complete, concurrency, false)?;
    let watch = Watch::new(workspace, admit)?;
    let bytes = thin.iter().map(|source| source.size).sum();
    watch.ask_for(bytes, "join thin source packs")?;
    let joined = workspace.join("thin-sources.pack");
    if join_thin_packs(&indexes, &thin, &joined)?.is_none() {
        return Ok(watch);
    }
    let mut complete_pack = complete_thin_pack(source_git, &joined)?;
    watch.run(
        complete_pack.arg("--threads=2"),
        "complete thin source packs",
    )?;
    std::fs::remove_file(&joined)
        .map_err(|source| io_error(format!("remove {}", joined.display()), source))?;
    Ok(watch)
}

/// The commits Git's upload-pack marks shallow for a fresh clone at `depth`.
///
/// Git measures depth from each wanted commit, peeling tags and skipping other
/// objects, and gives every commit its shortest distance. The commits at
/// distance `depth - 1` form the boundary, roots included.
fn deepen_boundary(
    watch: &Watch<'_>,
    source_git: &Path,
    workspace: &Path,
    wants: &[gix_hash::ObjectId],
    depth: u32,
) -> Result<Vec<gix_hash::ObjectId>, RepackError> {
    let peel_path = workspace.join("deepen-wants.txt");
    let mut peel = File::create(&peel_path)
        .map_err(|source| io_error(format!("create {}", peel_path.display()), source))?;
    for oid in wants {
        writeln!(peel, "{oid}^{{commit}}")
            .map_err(|source| io_error(format!("write {}", peel_path.display()), source))?;
    }
    drop(peel);
    let peeled_path = workspace.join("deepen-tips.txt");
    watch.run(
        Command::new("git")
            .arg(format!("--git-dir={}", source_git.display()))
            .args(["cat-file", "--batch-check=%(objectname)"])
            .stdin(Stdio::from(File::open(&peel_path).map_err(|source| {
                io_error(format!("open {}", peel_path.display()), source)
            })?))
            .stdout(Stdio::from(File::create(&peeled_path).map_err(
                |source| io_error(format!("create {}", peeled_path.display()), source),
            )?)),
        "peel native fetch wants",
    )?;
    let peeled = std::fs::read_to_string(&peeled_path)
        .map_err(|source| io_error(format!("read {}", peeled_path.display()), source))?;
    // A want that peels to no commit prints "<input> missing" and has no depth.
    let tips = peeled
        .lines()
        .filter(|line| !line.ends_with(" missing"))
        .map(|line| parse_git_oid(line, "native-fetch"))
        .collect::<Result<Vec<_>, _>>()?;
    if tips.is_empty() {
        return Ok(Vec::new());
    }

    let tips_path = workspace.join("deepen-commits.txt");
    std::fs::write(
        &tips_path,
        tips.iter()
            .map(|oid| format!("{oid}\n"))
            .collect::<String>(),
    )
    .map_err(|source| io_error(format!("write {}", tips_path.display()), source))?;
    let graph_path = workspace.join("deepen-graph.txt");
    watch.run(
        Command::new("git")
            .arg(format!("--git-dir={}", source_git.display()))
            .args(["rev-list", "--parents", "--stdin"])
            .stdin(Stdio::from(File::open(&tips_path).map_err(|source| {
                io_error(format!("open {}", tips_path.display()), source)
            })?))
            .stdout(Stdio::from(File::create(&graph_path).map_err(
                |source| io_error(format!("create {}", graph_path.display()), source),
            )?)),
        "list native fetch commit parents",
    )?;
    let graph = std::fs::read_to_string(&graph_path)
        .map_err(|source| io_error(format!("read {}", graph_path.display()), source))?;
    let mut parents = std::collections::HashMap::new();
    for line in graph.lines() {
        let mut oids = line
            .split(' ')
            .map(|oid| parse_git_oid(oid, "native-fetch"));
        if let Some(commit) = oids.next() {
            parents.insert(commit?, oids.collect::<Result<Vec<_>, _>>()?);
        }
    }

    let mut seen = tips
        .iter()
        .copied()
        .collect::<std::collections::HashSet<_>>();
    let mut level = tips;
    for _ in 1..depth {
        let mut next = Vec::new();
        for commit in &level {
            let commit_parents =
                parents
                    .get(commit)
                    .ok_or_else(|| RepackError::SelectedObjectSet {
                        pack_id: "native-fetch".to_owned(),
                        reason: format!("Git listed no parents for commit {commit}"),
                    })?;
            next.extend(
                commit_parents
                    .iter()
                    .copied()
                    .filter(|parent| seen.insert(*parent)),
            );
        }
        if next.is_empty() {
            // The whole history lies within the depth.
            return Ok(Vec::new());
        }
        level = next;
    }
    level.sort_unstable();
    level.dedup();
    Ok(level)
}

fn parse_git_oid(value: &str, pack_id: &str) -> Result<gix_hash::ObjectId, RepackError> {
    gix_hash::ObjectId::from_hex(value.as_bytes()).map_err(|error| RepackError::SelectedObjectSet {
        pack_id: pack_id.to_owned(),
        reason: format!("Git returned an invalid object ID: {error}"),
    })
}

fn include_reachable_tag_objects(
    watch: &Watch<'_>,
    source_git: &Path,
    object_list: &Path,
    mut selected: Vec<gix_hash::ObjectId>,
    included_tags: &[IncludedTag],
    maximum_objects: usize,
) -> Result<Vec<gix_hash::ObjectId>, RepackError> {
    let selected_set = selected.iter().copied().collect::<BTreeSet<_>>();
    let included_tags = included_tags
        .iter()
        .filter(|tag| tag.target != tag.peeled && selected_set.contains(&tag.peeled))
        .collect::<Vec<_>>();
    if included_tags.is_empty() {
        return Ok(selected);
    }

    let workspace = object_list
        .parent()
        .ok_or_else(|| RepackError::SelectedObjectSet {
            pack_id: "native-fetch".to_owned(),
            reason: "native fetch object list has no parent directory".to_owned(),
        })?;
    let revisions_path = workspace.join("native-fetch-tag-revisions.txt");
    let mut revisions = File::create(&revisions_path)
        .map_err(|source| io_error(format!("create {}", revisions_path.display()), source))?;
    for tag in included_tags {
        writeln!(revisions, "{}\n^{}", tag.target, tag.peeled)
            .map_err(|source| io_error(format!("write {}", revisions_path.display()), source))?;
    }
    drop(revisions);

    let tag_objects_path = workspace.join("native-fetch-tag-objects.txt");
    let revision_input = File::open(&revisions_path)
        .map_err(|source| io_error(format!("open {}", revisions_path.display()), source))?;
    let object_output = File::create(&tag_objects_path)
        .map_err(|source| io_error(format!("create {}", tag_objects_path.display()), source))?;
    watch.run(
        Command::new("git")
            .arg(format!("--git-dir={}", source_git.display()))
            .args(["rev-list", "--stdin", "--objects", "--no-object-names"])
            .stdin(Stdio::from(revision_input))
            .stdout(Stdio::from(object_output)),
        "enumerate native fetch tag objects",
    )?;
    let remaining = maximum_objects.saturating_sub(selected.len());
    let tag_objects = read_selected_oids(&tag_objects_path, remaining, "native-fetch-tags")?;
    let mut selected_set = selected_set;
    let mut object_list = std::fs::OpenOptions::new()
        .append(true)
        .open(object_list)
        .map_err(|source| io_error("open native fetch object list for tags", source))?;
    for oid in tag_objects {
        if selected_set.insert(oid) {
            writeln!(object_list, "{oid}")
                .map_err(|source| io_error("append native fetch tag object", source))?;
            selected.push(oid);
        }
    }
    normalize_selected_oids(&selected, "native-fetch")
}

fn normalize_selected_oids(
    selected_oids: &[gix_hash::ObjectId],
    pack_id: &str,
) -> Result<Vec<gix_hash::ObjectId>, RepackError> {
    let mut selected = selected_oids.to_vec();
    if selected.is_empty()
        || selected
            .iter()
            .any(|oid| oid.as_bytes().len() != std::mem::size_of::<[u8; 20]>())
    {
        return Err(RepackError::SelectedObjectSet {
            pack_id: pack_id.to_owned(),
            reason: "selected object IDs must be non-empty SHA-1 IDs".to_owned(),
        });
    }
    selected.sort_unstable();
    if selected.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(RepackError::SelectedObjectSet {
            pack_id: pack_id.to_owned(),
            reason: "selected object IDs must be unique".to_owned(),
        });
    }
    Ok(selected)
}

fn read_selected_oids(
    path: &Path,
    maximum_objects: usize,
    pack_id: &str,
) -> Result<Vec<gix_hash::ObjectId>, RepackError> {
    let file =
        File::open(path).map_err(|source| io_error(format!("open {}", path.display()), source))?;
    let mut selected = Vec::new();
    for line in BufReader::new(file).lines() {
        if selected.len() >= maximum_objects {
            return Err(RepackError::SelectedObjectSet {
                pack_id: pack_id.to_owned(),
                reason: format!("selected object count exceeds {maximum_objects}"),
            });
        }
        let line = line.map_err(|source| io_error(format!("read {}", path.display()), source))?;
        let oid = gix_hash::ObjectId::from_hex(line.as_bytes()).map_err(|error| {
            RepackError::SelectedObjectSet {
                pack_id: pack_id.to_owned(),
                reason: format!("Git returned an invalid object ID: {error}"),
            }
        })?;
        selected.push(oid);
    }
    if selected.is_empty() {
        return Ok(selected);
    }
    normalize_selected_oids(&selected, pack_id)
}

/// Git's command that packs the objects of a list into a file that begins with `output`.
///
/// A server builds several responses at once. Each has a fixed number of threads, and
/// limits on the files that these compare: larger ones keep the deltas that they have.
/// Maintenance leaves both to Git.
fn pack_objects(
    git_dir: &Path,
    object_list: &Path,
    output: &Path,
    for_response: bool,
) -> Result<Command, RepackError> {
    let stdin = File::open(object_list)
        .map_err(|source| io_error(format!("open {}", object_list.display()), source))?;
    let mut command = Command::new("git");
    command.arg(format!("--git-dir={}", git_dir.display()));
    if for_response {
        command.args(["-c", "core.bigFileThreshold=32m"]);
    }
    command.args(["pack-objects", "--quiet", "--reuse-delta", "--reuse-object"]);
    command.args(["--delta-base-offset", "--depth=64"]);
    if for_response {
        command.args(["--threads=2", "--window-memory=64m"]);
    }
    command.arg(output);
    command.stdin(Stdio::from(stdin)).stdout(Stdio::null());
    Ok(command)
}

fn pack_selected_objects(
    watch: &Watch<'_>,
    source_git: &Path,
    object_list: &Path,
    selected: &[gix_hash::ObjectId],
) -> Result<GeometricRepackedPack, RepackError> {
    let pack_dir = source_git.join("objects/pack");
    let output_name = "pack-crab-native";
    let output_prefix = pack_dir.join(output_name);
    watch.run(
        &mut pack_objects(source_git, object_list, &output_prefix, true)?,
        "pack selected Git objects",
    )?;
    let output_prefix_name = format!("{output_name}-");
    let pack_path = std::fs::read_dir(&pack_dir)
        .map_err(|source| io_error(format!("read {}", pack_dir.display()), source))?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.starts_with(&output_prefix_name) && name.ends_with(".pack")
                })
        })
        .ok_or_else(|| RepackError::SelectedObjectSet {
            pack_id: "selected-pack".to_owned(),
            reason: "selected-object packing produced no pack".to_owned(),
        })?;
    // Committed source packs were object-validated at publication. The
    // response still checks pack/index identity and the exact object set;
    // the receiving Git client validates object bodies with index-pack.
    let validation = GeneratedPackValidation::Structural;
    verified_generated_pack(pack_path, validation, Some(selected), None)
}

fn verified_generated_pack(
    pack_path: PathBuf,
    validation: GeneratedPackValidation,
    expected_object_ids: Option<&[gix_hash::ObjectId]>,
    verified_identity: Option<VerifiedPackIdentity>,
) -> Result<GeometricRepackedPack, RepackError> {
    let index_path = pack_path.with_extension("idx");
    let reverse_index_path = pack_path.with_extension("rev");
    if !reverse_index_path.is_file() {
        write_pack_reverse_index(&index_path, &reverse_index_path)?;
    }
    if !index_path.is_file() || !reverse_index_path.is_file() {
        return Err(RepackError::SourceIntegrity {
            pack_id: pack_path.display().to_string(),
            reason: "consolidated pack is missing an index or reverse index".to_owned(),
        });
    }
    let pack_size = std::fs::metadata(&pack_path)
        .map_err(|source| io_error(format!("stat {}", pack_path.display()), source))?
        .len();
    let locations = PackLocationIter::open(&index_path, &reverse_index_path, pack_size)?;
    let object_count = locations.object_count();
    let git_sha1 = locations.pack_checksum().to_string();
    let (pack_hash, hashed_size) = if let Some(identity) = verified_identity {
        if identity.git_sha1.as_ref() != locations.pack_checksum().as_bytes() {
            return Err(RepackError::SourceIntegrity {
                pack_id: pack_path.display().to_string(),
                reason: "verified generated pack identity does not match its index checksum"
                    .to_owned(),
            });
        }
        (identity.content_hash, pack_size)
    } else {
        let (trailer, pack_hash, hashed_size) = verify_and_hash_pack_file(&pack_path)?;
        if trailer != git_sha1 {
            return Err(RepackError::SourceIntegrity {
                pack_id: pack_path.display().to_string(),
                reason: "generated pack index checksum does not match its pack trailer".to_owned(),
            });
        }
        (pack_hash, hashed_size)
    };
    if matches!(validation, GeneratedPackValidation::Full) {
        run_git(
            Command::new("git")
                .arg("verify-pack")
                .arg("-v")
                .arg(&index_path)
                .stdout(Stdio::null()),
            "verify consolidated Git pack",
        )?;
    }
    if hashed_size != pack_size {
        return Err(RepackError::SourceIntegrity {
            pack_id: pack_path.display().to_string(),
            reason: "consolidated pack changed during validation".to_owned(),
        });
    }
    let (index_hash, index_size) = hash_file(&index_path)?;
    let (reverse_index_hash, reverse_index_size) = hash_file(&reverse_index_path)?;
    let pack_id = blake3::Hash::from_bytes(pack_hash).to_hex().to_string();
    if let Some(expected_object_ids) = expected_object_ids {
        // Git v2 indexes store OIDs in lexicographic order. PackLocationIter::open
        // has already validated the index and reverse-index as one pair, so this
        // avoids allocating and sorting every generated OID a second time.
        if !locations.matches_sorted_object_ids(expected_object_ids) {
            return Err(RepackError::SelectedObjectSet {
                pack_id,
                reason: format!(
                    "generated {} objects for {} requested objects",
                    locations.object_count(),
                    expected_object_ids.len()
                ),
            });
        }
    }
    Ok(GeometricRepackedPack {
        pack_path,
        index_path,
        reverse_index_path,
        pack_id,
        pack_hash,
        pack_size,
        index_hash,
        index_size,
        reverse_index_hash,
        reverse_index_size,
        object_count,
        git_sha1,
        is_new: true,
        external_delta_bases: BTreeMap::new(),
    })
}

fn open_pack(path: &Path) -> Result<BufReader<File>, RepackError> {
    let file =
        File::open(path).map_err(|error| io_error(format!("open {}", path.display()), error))?;
    Ok(BufReader::with_capacity(1024 * 1024, file))
}

fn generated_external_delta_bases(
    pack_path: &Path,
    index_path: &Path,
    reverse_index_path: &Path,
    pack_size: u64,
) -> Result<BTreeMap<gix_hash::ObjectId, gix_hash::ObjectId>, RepackError> {
    let locations = PackLocationIter::open(index_path, reverse_index_path, pack_size)?
        .collect::<Result<Vec<_>, _>>()?;
    let object_ids = locations
        .iter()
        .map(|location| location.oid)
        .collect::<BTreeSet<_>>();
    let pack_id = pack_path.display().to_string();
    let mut external = BTreeMap::new();
    for entry in deduplicate::entry_headers(&pack_id, open_pack(pack_path)?, &locations) {
        let (location, header) = entry?;
        let gix_pack::data::entry::Header::RefDelta { base_id } = header else {
            continue;
        };
        // Internal identities are supplied by this pack; only absent bases
        // remain dependencies of the earlier authenticated source inventory.
        if object_ids.contains(&base_id) {
            continue;
        }
        if let Some(previous) = external.insert(location.oid, base_id)
            && previous != base_id
        {
            return Err(RepackError::SourceIntegrity {
                pack_id: pack_id.clone(),
                reason: format!(
                    "generated object {} has conflicting REF_DELTA bases",
                    location.oid
                ),
            });
        }
    }
    Ok(external)
}

fn validate_replacement_packs(
    workspace: &Path,
    refs: &BTreeSet<String>,
    packs: &[(&Path, &Path, &Path)],
) -> Result<(), RepackError> {
    let repository = workspace.join("validation.git");
    initialize_bare_repository(&repository)?;
    let pack_dir = repository.join("objects/pack");
    for (index, (pack_path, index_path, reverse_index_path)) in packs.iter().enumerate() {
        let prefix = format!("pack-replacement-{index}");
        for (source, target) in [
            (*pack_path, pack_dir.join(format!("{prefix}.pack"))),
            (*index_path, pack_dir.join(format!("{prefix}.idx"))),
            (*reverse_index_path, pack_dir.join(format!("{prefix}.rev"))),
        ] {
            std::fs::copy(source, &target)
                .map_err(|error| io_error(format!("copy {}", source.display()), error))?;
        }
    }
    pin_refs_and_fsck(&repository, refs, "validate replacement repository")
}

fn pin_refs_and_fsck(
    repository: &Path,
    refs: &BTreeSet<String>,
    operation: &'static str,
) -> Result<(), RepackError> {
    for (index, oid) in refs.iter().enumerate() {
        // A visible ref may legally target a tag, tree, or blob (for
        // example an annotated tag or a Git-generated namespace). Pinning
        // every object under `refs/heads` makes Git reject valid inventories
        // before fsck can verify them. Temporary tags accept every Git object
        // type while keeping the complete reachable closure visible.
        let name = format!("refs/tags/crab-repack-{index}");
        run_git(
            Command::new("git")
                .arg(format!("--git-dir={}", repository.display()))
                .arg("update-ref")
                .arg(&name)
                .arg(oid),
            operation,
        )?;
    }
    run_git(
        Command::new("git")
            .arg(format!("--git-dir={}", repository.display()))
            .arg("fsck")
            .arg("--strict")
            .arg("--full")
            .arg("--no-reflogs"),
        operation,
    )
}

fn initialize_bare_repository(path: &Path) -> Result<(), RepackError> {
    run_git(
        Command::new("git")
            .arg("init")
            .arg("--bare")
            .arg("--quiet")
            .arg(path),
        "initialize temporary bare repository",
    )
}

fn run_git(command: &mut Command, operation: &'static str) -> Result<(), RepackError> {
    isolate(command);
    let status = command
        .status()
        .map_err(|source| io_error(format!("run {operation}"), source))?;
    finished(status, operation)
}

fn isolate(command: &mut Command) {
    // Every repack subprocess targets an explicit temporary repository or pack.
    // Local repository overrides could redirect object reads or replace the
    // installed shallow boundary, invalidating the pinned-inventory proof.
    for variable in [
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_CONFIG",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_OBJECT_DIRECTORY",
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_IMPLICIT_WORK_TREE",
        "GIT_GRAFT_FILE",
        "GIT_INDEX_FILE",
        "GIT_NO_REPLACE_OBJECTS",
        "GIT_REPLACE_REF_BASE",
        "GIT_PREFIX",
        "GIT_SHALLOW_FILE",
        "GIT_COMMON_DIR",
        "GIT_NAMESPACE",
    ] {
        command.env_remove(variable);
    }
}

fn finished(status: ExitStatus, operation: &'static str) -> Result<(), RepackError> {
    if status.success() {
        Ok(())
    } else {
        Err(RepackError::Git { operation, status })
    }
}

fn hash_file(path: &Path) -> Result<([u8; 32], u64), RepackError> {
    let mut file =
        File::open(path).map_err(|source| io_error(format!("open {}", path.display()), source))?;
    let size = file
        .metadata()
        .map_err(|source| io_error(format!("stat {}", path.display()), source))?
        .len();
    let mut hasher = blake3::Hasher::new();
    io::copy(&mut file, &mut hasher)
        .map_err(|source| io_error(format!("hash {}", path.display()), source))?;
    Ok((*hasher.finalize().as_bytes(), size))
}

fn io_error(context: impl Into<String>, source: io::Error) -> RepackError {
    RepackError::Io {
        context: context.into(),
        source,
    }
}

#[cfg(test)]
mod tests;
