//! Git pack-format helpers.
//!
//! This Module owns low-level Git pack wire-format validation. Fetch pipelines,
//! object-store transport, and CLI error presentation live above this Interface.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

use sha1::{Digest, Sha1};

/// SHA-1 trailer length in Git pack files.
pub const PACK_SHA1_LEN: usize = 20;

/// Checksums computed while a complete immutable pack is streamed.
///
/// A caller may carry this identity into a later local install to avoid
/// reading the same pack body again. The source bytes must remain private and
/// unchanged between verification and install.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifiedPackIdentity {
    /// Git's SHA-1 over the pack header and entries, excluding the trailer.
    pub git_sha1: [u8; PACK_SHA1_LEN],
    /// Crab's Blake3 content identity over the complete pack, including trailer.
    pub content_hash: [u8; 32],
}

/// Result alias for Git pack validation.
pub type Result<T> = std::result::Result<T, PackError>;

/// Errors returned while validating Git pack bytes.
#[derive(thiserror::Error, Debug)]
#[non_exhaustive]
pub enum PackError {
    /// A pack is too short to contain the mandatory trailing SHA-1.
    #[error("git pack too short for SHA-1 trailer: {len} bytes")]
    TooShort { len: usize },

    /// The trailing SHA-1 did not match the preceding bytes.
    #[error("git pack SHA-1 mismatch: expected {expected}, computed {computed}")]
    Sha1Mismatch { expected: String, computed: String },

    /// Pack bytes exceeded the caller's intake size cap.
    #[error("git pack too large: {size} bytes exceeds limit {limit}")]
    PackTooLarge { size: u64, limit: u64 },

    /// Caller-provided canonical pack name cannot be used as a pack filename.
    #[error("invalid canonical pack name: {name:?}")]
    InvalidCanonicalName { name: String },

    /// Pack file is not a valid Git pack.
    #[error("invalid git pack file {path}: {reason}")]
    InvalidPackFile { path: PathBuf, reason: String },

    /// Filesystem I/O failed while handling a pack.
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },

    /// `git index-pack` exited unsuccessfully.
    #[error("git index-pack failed for pack-{git_sha1}: {stderr}")]
    IndexPackFailed { git_sha1: String, stderr: String },

    /// `git index-pack` succeeded but did not create the requested index.
    #[error("git index-pack succeeded but produced no index at {path}")]
    IndexMissing { path: PathBuf },

    /// Gitoxide could not rebuild a pack index from an immutable pack body.
    #[error("gitoxide pack indexing failed")]
    BundleIndex {
        #[source]
        source: gix_pack::bundle::write::Error,
    },

    /// Pack indexing was stopped by the caller.
    #[error("git pack indexing cancelled")]
    Cancelled,

    /// A temporary bare Git object database could not be initialized.
    #[error("failed to initialize bare git object database {path}: {detail}")]
    BareRepositoryInit { path: PathBuf, detail: String },

    /// Generated index reports a different pack hash than the pack trailer.
    #[error("pack hash mismatch: trailer says {trailer}, index says {index}")]
    PackHashMismatch { trailer: String, index: String },

    /// Pack index could not be opened for validation.
    #[error("failed to open idx {path} for hash check: {reason}")]
    IndexOpenFailed { path: PathBuf, reason: String },

    /// Pack index checksum did not match its content.
    #[error("pack index checksum failed for {path}: {reason}")]
    IndexChecksumFailed { path: PathBuf, reason: String },

    /// Pack reverse-index generation or validation failed.
    #[error(transparent)]
    ReverseIndex {
        source: crate::pack_locator::PackLocatorError,
    },

    /// A pack sidecar exceeded the bound implied by its object count.
    #[error("git pack sidecar {path} is too large: {size} bytes exceeds limit {limit}")]
    SidecarTooLarge {
        /// Sidecar path that exceeded its bound.
        path: PathBuf,
        /// Observed sidecar size.
        size: u64,
        /// Maximum permitted sidecar size.
        limit: u64,
    },

    /// The object-count-derived sidecar bound could not be represented.
    #[error("git pack sidecar size bound overflowed for {path}")]
    SidecarSizeOverflow {
        /// Sidecar path whose bound overflowed.
        path: PathBuf,
    },

    /// The pack content did not match its canonical storage identifier.
    #[error("git pack content hash mismatch: expected {expected}, computed {computed}")]
    ContentHashMismatch {
        /// Canonical content identifier supplied by the caller.
        expected: String,
        /// Content identifier computed from the pack bytes.
        computed: String,
    },

    /// Git could not return validated object kinds for a local object database.
    #[error("git object-kind query failed for {path}: {detail}")]
    ObjectKindQuery { path: PathBuf, detail: String },
}

impl From<crate::pack_locator::PackLocatorError> for PackError {
    fn from(source: crate::pack_locator::PackLocatorError) -> Self {
        Self::ReverseIndex { source }
    }
}

/// Verify the trailing SHA-1 checksum of a Git pack.
///
/// Git packs end with a 20-byte SHA-1 computed over all preceding bytes.
///
/// # Errors
///
/// Returns [`PackError::TooShort`] when the input cannot hold a trailer, or
/// [`PackError::Sha1Mismatch`] when the trailer does not match the content.
pub fn verify_pack_sha1(pack_bytes: &[u8]) -> Result<()> {
    if pack_bytes.len() < PACK_SHA1_LEN {
        return Err(PackError::TooShort {
            len: pack_bytes.len(),
        });
    }

    let (content, expected_hash) = pack_bytes.split_at(pack_bytes.len() - PACK_SHA1_LEN);

    let mut hasher = Sha1::new();
    hasher.update(content);
    let computed = hasher.finalize();

    if computed.as_slice() != expected_hash {
        return Err(PackError::Sha1Mismatch {
            expected: to_hex(expected_hash),
            computed: to_hex(computed.as_slice()),
        });
    }

    Ok(())
}

/// Validate a Git pack index and return the checksum of its corresponding pack.
///
/// # Errors
///
/// Returns [`PackError::IndexOpenFailed`] for malformed index structure and
/// [`PackError::IndexChecksumFailed`] when the index's trailing checksum does
/// not match its content.
pub fn verify_pack_index_file(idx_path: &Path) -> Result<String> {
    use std::sync::atomic::AtomicBool;

    let idx = gix_pack::index::File::at(idx_path, gix_hash::Kind::Sha1).map_err(|error| {
        PackError::IndexOpenFailed {
            path: idx_path.to_owned(),
            reason: error.to_string(),
        }
    })?;
    let mut progress = gix_features::progress::Discard;
    idx.verify_checksum(&mut progress, &AtomicBool::new(false))
        .map_err(|error| PackError::IndexChecksumFailed {
            path: idx_path.to_owned(),
            reason: error.to_string(),
        })?;
    Ok(idx.pack_checksum().to_hex().to_string())
}

/// Initialize a directory as an isolated bare Git object database.
///
/// Callers that install packs into a temporary directory must initialize the
/// repository metadata before invoking Git commands such as `cat-file`.
///
/// # Errors
///
/// Returns [`PackError::Io`] when Git cannot be started or
/// [`PackError::BareRepositoryInit`] when Git rejects the directory.
pub fn initialize_bare_git_dir(path: &Path) -> Result<()> {
    let output = Command::new("git")
        .args(["init", "--bare", "--quiet"])
        .arg(path)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .output()
        .map_err(|source| {
            io_error(
                format!("initialize {} as a bare git repository", path.display()),
                source,
            )
        })?;
    if output.status.success() {
        return Ok(());
    }
    Err(PackError::BareRepositoryInit {
        path: path.to_owned(),
        detail: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    })
}

/// Extracts the canonical Crab pack id from a remote pack object filename.
///
/// Returns `None` unless `file_name` is exactly `pack-{id}.pack` and `{id}`
/// is a 64-character hex content hash.
#[must_use]
pub fn canonical_pack_id_from_object_filename(file_name: &str) -> Option<&str> {
    let hash = file_name
        .strip_prefix("pack-")
        .and_then(|rest| rest.strip_suffix(".pack"))?;
    if valid_content_hash(hash) {
        Some(hash)
    } else {
        None
    }
}

/// Outcome of a local pack install.
#[derive(Debug)]
pub struct InstalledPack {
    /// The Git-native pack name: the pack's trailing SHA-1 in hex.
    pub git_sha1: String,
    /// Final `.pack` path, named by the caller's canonical pack id.
    pub pack_path: PathBuf,
    /// Final `.idx` path, named by the caller's canonical pack id.
    pub idx_path: PathBuf,
    /// Final required `.rev` path, named by the caller's canonical pack id.
    pub rev_path: PathBuf,
}

/// Verified pack body and locally rebuilt Git locator sidecars.
#[derive(Debug)]
pub struct IndexedPack {
    /// The generated Git v2 pack index.
    pub index_path: PathBuf,
    /// The generated Git reverse index.
    pub reverse_path: PathBuf,
    /// The BLAKE3 identity of the complete pack body.
    pub content_hash: [u8; 32],
}

/// Install an already-downloaded pack file into a local Git pack directory.
///
/// The pack is installed as `pack-{canonical_name}.pack` with a matching
/// `pack-{canonical_name}.idx`. The input may live on another filesystem; it
/// is copied into a pack-dir tempfile before indexing so final installation
/// still uses `rename` and never exposes a partially copied pack.
///
/// # Errors
///
/// Returns [`PackError::PackTooLarge`] when `max_input_size` is non-zero and
/// the input exceeds it, [`PackError::InvalidCanonicalName`] for unsafe pack
/// ids, [`PackError::InvalidPackFile`] or [`PackError::Sha1Mismatch`] for
/// malformed pack bytes, and [`PackError::IndexPackFailed`] for indexing
/// failures. Object bodies are not semantically checked here; publishers apply
/// [`crate::receive_plan::check_object`].
pub fn install_pack_file_from_path(
    pack_dir: &Path,
    pack_tmp_path: &Path,
    canonical_name: &str,
    max_input_size: u64,
) -> Result<InstalledPack> {
    install_pack_file_from_path_with_indexer(
        pack_dir,
        pack_tmp_path,
        canonical_name,
        max_input_size,
        None,
        native_index_pack,
    )
}

/// Install a thin pack whose external delta bases are already present locally.
///
/// Git repairs the pack with `index-pack --fix-thin` while reading it from
/// stdin, then Crab atomically installs the repaired pack and its sidecars
/// under `canonical_name`. The owning repository is derived from
/// `pack_dir` (`<git-dir>/objects/pack`) so base lookup cannot use ambient
/// process state.
pub fn install_thin_pack_file_from_path(
    pack_dir: &Path,
    pack_tmp_path: &Path,
    canonical_name: &str,
    max_input_size: u64,
) -> Result<InstalledPack> {
    install_thin_pack_file_from_path_with_indexer(
        pack_dir,
        pack_tmp_path,
        canonical_name,
        max_input_size,
        native_index_pack,
    )
}

/// Repair and install a thin pack with caller-owned indexing process supervision.
///
/// The indexer must execute the supplied command, consume its input and stop and
/// reap its child before returning. External-base, repaired identity and sidecar
/// checks remain owned here.
pub fn install_thin_pack_file_from_path_with_indexer(
    pack_dir: &Path,
    pack_tmp_path: &Path,
    canonical_name: &str,
    max_input_size: u64,
    mut indexer: impl FnMut(Command, Option<std::fs::File>) -> Result<std::process::Output>,
) -> Result<InstalledPack> {
    install_thin_pack(
        pack_dir,
        pack_tmp_path,
        Some(canonical_name),
        max_input_size,
        None,
        &mut indexer,
    )
}

/// Repair a thin pack and install it under its repaired Blake3 content identity.
///
/// Only the installed packs `complete` supply external bases. Git adds a copy of every
/// base that it finds, so what else `pack_dir` holds would change the repaired bytes.
/// `expected_objects` includes the source objects and the declared external bases.
/// Existing repaired artifacts are verified before an idempotent return.
pub fn install_thin_pack_with_content_identity(
    pack_dir: &Path,
    pack_tmp_path: &Path,
    complete: &[PathBuf],
    max_input_size: u64,
    expected_objects: &std::collections::BTreeSet<gix_hash::ObjectId>,
) -> Result<InstalledPack> {
    install_thin_pack(
        pack_dir,
        pack_tmp_path,
        None,
        max_input_size,
        Some((complete, expected_objects)),
        &mut native_index_pack,
    )
}

fn install_thin_pack(
    pack_dir: &Path,
    pack_tmp_path: &Path,
    canonical_name: Option<&str>,
    max_input_size: u64,
    exact: Option<(&[PathBuf], &std::collections::BTreeSet<gix_hash::ObjectId>)>,
    indexer: &mut impl FnMut(Command, Option<std::fs::File>) -> Result<std::process::Output>,
) -> Result<InstalledPack> {
    let size = std::fs::metadata(pack_tmp_path)
        .map_err(|source| io_error(format!("metadata {}", pack_tmp_path.display()), source))?
        .len();
    if max_input_size > 0 && size > max_input_size {
        return Err(PackError::PackTooLarge {
            size,
            limit: max_input_size,
        });
    }
    if let Some(name) = canonical_name
        && !valid_canonical_pack_name(name)
    {
        return Err(PackError::InvalidCanonicalName {
            name: name.to_owned(),
        });
    }

    std::fs::create_dir_all(pack_dir)
        .map_err(|source| io_error(format!("create {}", pack_dir.display()), source))?;
    let objects_dir = pack_dir
        .parent()
        .filter(|objects_dir| {
            objects_dir
                .file_name()
                .is_some_and(|name| name == "objects")
        })
        .ok_or_else(|| PackError::InvalidPackFile {
            path: pack_dir.to_owned(),
            reason: "thin-pack installation requires a Git objects/pack directory".to_owned(),
        })?;
    let workspace = tempfile::Builder::new()
        .prefix(".crab-thin-repaired-")
        .tempdir_in(pack_dir)
        .map_err(|source| io_error("create repaired thin-pack workspace", source))?;
    initialize_bare_git_dir(workspace.path())?;
    let private_objects = workspace.path().join("objects");
    for path in exact.into_iter().flat_map(|(complete, _)| complete) {
        let linked = private_objects
            .join("pack")
            .join(path.file_name().unwrap_or_default());
        for kind in ["idx", "rev", "pack"] {
            install_artifact(&path.with_extension(kind), &linked.with_extension(kind))?;
        }
    }
    let objects_dir = exact.map_or(objects_dir, |_| &private_objects);
    // Native Git must receive a Win32-compatible path rather than an
    // unnecessary verbatim prefix that can hide external delta bases.
    let objects_dir = dunce::canonicalize(objects_dir)
        .map_err(|source| io_error("resolve thin-pack base object directory", source))?;
    let repaired_pack = workspace.path().join("repaired.pack");
    let repaired_idx = repaired_pack.with_extension("idx");
    let repaired_rev = repaired_pack.with_extension("rev");

    let input = std::fs::File::open(pack_tmp_path)
        .map_err(|source| io_error(format!("open {}", pack_tmp_path.display()), source))?;
    let mut index_pack = Command::new("git");
    index_pack
        .arg("--git-dir")
        .arg(workspace.path())
        // The private repository owns command configuration; only this explicit
        // object database may supply bases, including metadata-free read caches.
        .env("GIT_OBJECT_DIRECTORY", objects_dir)
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .arg("index-pack")
        .arg("--fix-thin")
        .arg("--stdin")
        .arg(&repaired_pack);
    let output = indexer(index_pack, Some(input))?;
    if !output.status.success() {
        return Err(PackError::IndexPackFailed {
            git_sha1: canonical_name.unwrap_or("thin").to_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }
    if !repaired_pack.exists() || !repaired_idx.exists() {
        return Err(PackError::IndexMissing { path: repaired_idx });
    }
    let (git_sha1, content_hash, repaired_size) = verify_and_hash_pack_file(&repaired_pack)?;
    let indexed_sha1 = parse_idx_pack_hash(&repaired_idx)?;
    if indexed_sha1 != git_sha1 {
        return Err(PackError::PackHashMismatch {
            trailer: git_sha1,
            index: indexed_sha1,
        });
    }
    if !repaired_rev.exists() {
        crate::pack_locator::write_pack_reverse_index(&repaired_idx, &repaired_rev)?;
    }
    let locations =
        crate::pack_locator::PackLocationIter::open(&repaired_idx, &repaired_rev, repaired_size)?;
    if let Some((_, expected)) = exact {
        let actual = locations
            .map(|entry| entry.map(|entry| entry.oid))
            .collect::<std::result::Result<std::collections::BTreeSet<_>, _>>()?;
        if &actual != expected {
            return Err(PackError::InvalidPackFile {
                path: repaired_pack,
                reason: "repaired pack does not match the authenticated object and base set"
                    .to_owned(),
            });
        }
    }
    let content_name = blake3::Hash::from_bytes(content_hash).to_hex().to_string();
    let canonical_name = canonical_name.unwrap_or(&content_name);
    let final_pack = pack_dir.join(format!("pack-{canonical_name}.pack"));
    let final_idx = pack_dir.join(format!("pack-{canonical_name}.idx"));
    let final_rev = pack_dir.join(format!("pack-{canonical_name}.rev"));

    if final_pack.exists() || final_idx.exists() || final_rev.exists() {
        let same_sidecar = |left: &Path, right: &Path| -> Result<bool> {
            Ok(
                std::fs::read(left).map_err(|source| io_error("read installed sidecar", source))?
                    == std::fs::read(right)
                        .map_err(|source| io_error("read repaired sidecar", source))?,
            )
        };
        if verify_and_hash_pack_file(&final_pack)?.1 != content_hash
            || !same_sidecar(&final_idx, &repaired_idx)?
            || !same_sidecar(&final_rev, &repaired_rev)?
        {
            return Err(PackError::InvalidPackFile {
                path: final_pack,
                reason: "installed repaired pack differs from the verified input".to_owned(),
            });
        }
    } else {
        std::fs::rename(&repaired_idx, &final_idx)
            .map_err(|source| io_error("install repaired index", source))?;
        if let Err(source) = std::fs::rename(&repaired_rev, &final_rev) {
            let _ = std::fs::remove_file(&final_idx);
            return Err(io_error("install repaired reverse index", source));
        }
        if let Err(source) = std::fs::rename(&repaired_pack, &final_pack) {
            let _ = std::fs::remove_file(&final_idx);
            let _ = std::fs::remove_file(&final_rev);
            return Err(io_error("install repaired pack", source));
        }
    }

    Ok(InstalledPack {
        git_sha1,
        pack_path: final_pack,
        idx_path: final_idx,
        rev_path: final_rev,
    })
}

/// Install a pack with caller-owned indexing process supervision.
///
/// A verified identity requires a private, immutable source: no alias may be
/// written, including after installation. Its pathname may be removed afterward.
/// That source may be hard-linked instead of copied. Other
/// sources are copied and checksummed before indexing. The indexer must execute
/// the prepared command, consume any input and reap its child before returning.
pub fn install_pack_file_from_path_with_indexer(
    pack_dir: &Path,
    pack_tmp_path: &Path,
    canonical_name: &str,
    max_input_size: u64,
    verified_identity: Option<VerifiedPackIdentity>,
    mut indexer: impl FnMut(Command, Option<std::fs::File>) -> Result<std::process::Output>,
) -> Result<InstalledPack> {
    let size = std::fs::metadata(pack_tmp_path)
        .map_err(|source| io_error(format!("metadata {}", pack_tmp_path.display()), source))?
        .len();
    if max_input_size > 0 && size > max_input_size {
        return Err(PackError::PackTooLarge {
            size,
            limit: max_input_size,
        });
    }

    if !valid_canonical_pack_name(canonical_name) {
        return Err(PackError::InvalidCanonicalName {
            name: canonical_name.to_owned(),
        });
    }
    if let Some(identity) = verified_identity {
        let computed_content_hash = blake3::Hash::from_bytes(identity.content_hash)
            .to_hex()
            .to_string();
        if !computed_content_hash.eq_ignore_ascii_case(canonical_name) {
            return Err(PackError::ContentHashMismatch {
                expected: canonical_name.to_owned(),
                computed: computed_content_hash,
            });
        }
    }

    let final_pack = pack_dir.join(format!("pack-{canonical_name}.pack"));
    let final_idx = pack_dir.join(format!("pack-{canonical_name}.idx"));
    let final_rev = pack_dir.join(format!("pack-{canonical_name}.rev"));

    if final_pack.exists() && final_idx.exists() {
        let installed_size = std::fs::metadata(&final_pack)
            .map_err(|source| io_error(format!("metadata {}", final_pack.display()), source))?
            .len();
        if !final_rev.exists() {
            crate::pack_locator::write_pack_reverse_index(&final_idx, &final_rev)?;
        }
        crate::pack_locator::PackLocationIter::open(&final_idx, &final_rev, installed_size)?;
        return Ok(InstalledPack {
            git_sha1: verified_identity.map_or_else(
                || verify_pack_file_sha1(pack_tmp_path),
                |identity| Ok(to_hex(&identity.git_sha1)),
            )?,
            pack_path: final_pack,
            idx_path: final_idx,
            rev_path: final_rev,
        });
    }

    std::fs::create_dir_all(pack_dir)
        .map_err(|source| io_error(format!("create {}", pack_dir.display()), source))?;

    let git_sha1 = verified_identity.map_or_else(
        || verify_pack_file_sha1(pack_tmp_path),
        |identity| Ok(to_hex(&identity.git_sha1)),
    )?;
    // Only verified private inputs can share their inode with the installed
    // pack. Borrowed inputs remain isolated from subsequent caller writes.
    let pack_tmp_path = if verified_identity.is_some() {
        stage_source_artifact(pack_dir, pack_tmp_path, ".pack")?
    } else {
        copy_pack_to_install_temp(pack_dir, pack_tmp_path)?.into_temp_path()
    };
    let installed = InstalledPack {
        git_sha1,
        pack_path: final_pack,
        idx_path: final_idx,
        rev_path: final_rev,
    };
    install_pack_file_blocking(pack_dir, pack_tmp_path.as_ref(), installed, &mut indexer)
}

/// Install a pack together with its already-verified Git index sidecars.
///
/// The pack body is content-hash and trailer validated once. The supplied
/// index and reverse-index are checked against the pack before immutable
/// hard-link-or-copy staging and atomic per-file installation. This avoids
/// re-running `git index-pack` when a committed Crab inventory already
/// contains both sidecars.
///
/// # Errors
///
/// Returns [`PackError::SidecarTooLarge`] when either sidecar exceeds the
/// object-count-derived bound, [`PackError::SidecarSizeOverflow`] when that
/// bound cannot be represented, or a validation error when the sidecars do not
/// describe the supplied pack.
pub fn install_pack_files_from_paths(
    pack_dir: &Path,
    pack_tmp_path: &Path,
    index_tmp_path: &Path,
    reverse_index_tmp_path: &Path,
    canonical_name: &str,
    max_input_size: u64,
    expected_object_count: u64,
) -> Result<InstalledPack> {
    install_pack_files_from_paths_with_identity(
        pack_dir,
        pack_tmp_path,
        index_tmp_path,
        reverse_index_tmp_path,
        canonical_name,
        max_input_size,
        expected_object_count,
        None,
    )
}

/// Install an indexed pack whose body identity was verified while downloading.
///
/// The supplied identity avoids a second full scan, while the committed index
/// and reverse index are still checked against the pack trailer and object count.
pub fn install_pack_files_from_paths_with_identity(
    pack_dir: &Path,
    pack_tmp_path: &Path,
    index_tmp_path: &Path,
    reverse_index_tmp_path: &Path,
    canonical_name: &str,
    max_input_size: u64,
    expected_object_count: u64,
    verified_identity: Option<VerifiedPackIdentity>,
) -> Result<InstalledPack> {
    let verification = verified_identity.map_or(
        PackInstallVerification::Unverified,
        PackInstallVerification::Body,
    );
    install_pack_files_from_paths_impl(
        pack_dir,
        pack_tmp_path,
        index_tmp_path,
        reverse_index_tmp_path,
        canonical_name,
        max_input_size,
        expected_object_count,
        verification,
    )
}

/// Install an indexed pack after its sidecar pair has already been validated.
///
/// The caller must pass the same temporary index and reverse-index paths used
/// for the prior validation. This keeps the atomic install path from
/// reopening and revalidating a large sidecar pair that was just checked by
/// the caller, while the pack identity and sidecar bounds remain enforced.
pub fn install_pack_files_from_paths_with_verified_sidecars(
    pack_dir: &Path,
    pack_tmp_path: &Path,
    index_tmp_path: &Path,
    reverse_index_tmp_path: &Path,
    canonical_name: &str,
    max_input_size: u64,
    expected_object_count: u64,
    verified_identity: VerifiedPackIdentity,
) -> Result<InstalledPack> {
    let verification = PackInstallVerification::BodyAndSidecars(verified_identity);
    install_pack_files_from_paths_impl(
        pack_dir,
        pack_tmp_path,
        index_tmp_path,
        reverse_index_tmp_path,
        canonical_name,
        max_input_size,
        expected_object_count,
        verification,
    )
}

// Skipping sidecar validation requires the matching immutable body's identity;
// keep that proof attached instead of admitting independent flags.
pub(crate) enum PackInstallVerification {
    Unverified,
    Body(VerifiedPackIdentity),
    BodyAndSidecars(VerifiedPackIdentity),
}

pub(crate) fn verify_pack_file_artifacts(
    pack_tmp_path: &Path,
    index_tmp_path: &Path,
    reverse_index_tmp_path: &Path,
    canonical_name: &str,
    max_input_size: u64,
    expected_object_count: u64,
    verification: PackInstallVerification,
) -> Result<String> {
    let pack_size = std::fs::metadata(pack_tmp_path)
        .map_err(|source| io_error(format!("metadata {}", pack_tmp_path.display()), source))?
        .len();
    if max_input_size > 0 && pack_size > max_input_size {
        return Err(PackError::PackTooLarge {
            size: pack_size,
            limit: max_input_size,
        });
    }
    if !valid_canonical_pack_name(canonical_name) {
        return Err(PackError::InvalidCanonicalName {
            name: canonical_name.to_owned(),
        });
    }

    let verified_identity = match &verification {
        PackInstallVerification::Unverified => None,
        PackInstallVerification::Body(identity)
        | PackInstallVerification::BodyAndSidecars(identity) => Some(*identity),
    };
    let (git_sha1, content_hash, verified_size) = match verified_identity {
        Some(identity) => (to_hex(&identity.git_sha1), identity.content_hash, pack_size),
        None => verify_and_hash_pack_file(pack_tmp_path)?,
    };
    if verified_size != pack_size {
        return Err(PackError::InvalidPackFile {
            path: pack_tmp_path.to_owned(),
            reason: "pack changed while its size was being verified".to_owned(),
        });
    }
    let computed_content_hash = blake3::Hash::from_bytes(content_hash).to_hex().to_string();
    if !computed_content_hash.eq_ignore_ascii_case(canonical_name) {
        return Err(PackError::ContentHashMismatch {
            expected: canonical_name.to_owned(),
            computed: computed_content_hash,
        });
    }

    let index_limit =
        crate::pack_locator::max_pack_index_size(expected_object_count).ok_or_else(|| {
            PackError::SidecarSizeOverflow {
                path: index_tmp_path.to_owned(),
            }
        })?;
    let index_size = std::fs::metadata(index_tmp_path)
        .map_err(|source| io_error(format!("metadata {}", index_tmp_path.display()), source))?
        .len();
    if index_size > index_limit {
        return Err(PackError::SidecarTooLarge {
            path: index_tmp_path.to_owned(),
            size: index_size,
            limit: index_limit,
        });
    }
    let reverse_limit = crate::pack_locator::pack_reverse_index_size(expected_object_count)
        .ok_or_else(|| PackError::SidecarSizeOverflow {
            path: reverse_index_tmp_path.to_owned(),
        })?;
    let reverse_index_size = std::fs::metadata(reverse_index_tmp_path)
        .map_err(|source| {
            io_error(
                format!("metadata {}", reverse_index_tmp_path.display()),
                source,
            )
        })?
        .len();
    if reverse_index_size > reverse_limit {
        return Err(PackError::SidecarTooLarge {
            path: reverse_index_tmp_path.to_owned(),
            size: reverse_index_size,
            limit: reverse_limit,
        });
    }

    let (indexed_object_count, indexed_sha1) = match verification {
        PackInstallVerification::BodyAndSidecars(identity) => {
            (expected_object_count, to_hex(&identity.git_sha1))
        }
        PackInstallVerification::Unverified | PackInstallVerification::Body(_) => {
            let locations = crate::pack_locator::PackLocationIter::open(
                index_tmp_path,
                reverse_index_tmp_path,
                pack_size,
            )?;
            (
                locations.object_count(),
                locations.pack_checksum().to_string(),
            )
        }
    };
    if indexed_object_count != expected_object_count {
        return Err(PackError::InvalidPackFile {
            path: index_tmp_path.to_owned(),
            reason: format!(
                "index has {} objects but caller expects {expected_object_count}",
                indexed_object_count
            ),
        });
    }
    if indexed_sha1 != git_sha1 {
        return Err(PackError::PackHashMismatch {
            trailer: git_sha1,
            index: indexed_sha1,
        });
    }

    Ok(git_sha1)
}

fn install_pack_files_from_paths_impl(
    pack_dir: &Path,
    pack_tmp_path: &Path,
    index_tmp_path: &Path,
    reverse_index_tmp_path: &Path,
    canonical_name: &str,
    max_input_size: u64,
    expected_object_count: u64,
    verification: PackInstallVerification,
) -> Result<InstalledPack> {
    let git_sha1 = verify_pack_file_artifacts(
        pack_tmp_path,
        index_tmp_path,
        reverse_index_tmp_path,
        canonical_name,
        max_input_size,
        expected_object_count,
        verification,
    )?;
    std::fs::create_dir_all(pack_dir)
        .map_err(|source| io_error(format!("create {}", pack_dir.display()), source))?;
    let final_pack = pack_dir.join(format!("pack-{canonical_name}.pack"));
    let final_idx = pack_dir.join(format!("pack-{canonical_name}.idx"));
    let final_rev = pack_dir.join(format!("pack-{canonical_name}.rev"));
    if final_pack.exists() || final_idx.exists() || final_rev.exists() {
        return Err(PackError::InvalidPackFile {
            path: final_pack,
            reason: "pack installation destination already exists".to_owned(),
        });
    }

    // A hard link publishes a complete immutable file without replacing a
    // competing installer. Publish the pack last and roll back only our links.
    install_artifact(index_tmp_path, &final_idx)?;
    if let Err(error) = install_artifact(reverse_index_tmp_path, &final_rev) {
        let _ = std::fs::remove_file(&final_idx);
        return Err(error);
    }
    if let Err(error) = install_artifact(pack_tmp_path, &final_pack) {
        let _ = std::fs::remove_file(&final_idx);
        let _ = std::fs::remove_file(&final_rev);
        return Err(error);
    }

    Ok(InstalledPack {
        git_sha1,
        pack_path: final_pack,
        idx_path: final_idx,
        rev_path: final_rev,
    })
}

fn install_artifact(source: &Path, destination: &Path) -> Result<()> {
    match std::fs::hard_link(source, destination) {
        Ok(()) => Ok(()),
        Err(error) if needs_copy(&error) => {
            // Cross-device copies must finish in the destination directory
            // before becoming visible at the canonical path.
            let directory = destination
                .parent()
                .ok_or_else(|| io_error(format!("install {}", destination.display()), error))?;
            let staged = copy_pack_to_install_temp(directory, source)?;
            staged.persist_noclobber(destination).map_err(|error| {
                io_error(format!("install {}", destination.display()), error.error)
            })?;
            Ok(())
        }
        Err(error) => Err(io_error(format!("link {}", destination.display()), error)),
    }
}

fn needs_copy(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::CrossesDevices
            | std::io::ErrorKind::Unsupported
            | std::io::ErrorKind::PermissionDenied
    )
}

fn stage_source_artifact(
    pack_dir: &Path,
    source: &Path,
    suffix: &str,
) -> Result<tempfile::TempPath> {
    let staged = tempfile::Builder::new()
        .prefix(".crab-pack-source-")
        .suffix(suffix)
        .tempfile_in(pack_dir)
        .map_err(|source_error| {
            io_error(
                format!("create source artifact tempfile in {}", pack_dir.display()),
                source_error,
            )
        })?;
    let staged_path = staged.into_temp_path();
    std::fs::remove_file(&staged_path).map_err(|source_error| {
        io_error(
            format!("prepare source artifact tempfile {}", staged_path.display()),
            source_error,
        )
    })?;
    match std::fs::hard_link(source, &staged_path) {
        Ok(()) => {}
        Err(source_error) if needs_copy(&source_error) => {
            std::fs::copy(source, &staged_path).map_err(|copy_error| {
                io_error(
                    format!("copy source artifact {}", source.display()),
                    copy_error,
                )
            })?;
        }
        Err(source_error) => {
            return Err(io_error(
                format!("stage source artifact {}", source.display()),
                source_error,
            ));
        }
    }
    Ok(staged_path)
}

fn copy_pack_to_install_temp(pack_dir: &Path, source: &Path) -> Result<tempfile::NamedTempFile> {
    let pack_tmp = tempfile::Builder::new()
        .prefix(".crab-pack-")
        .suffix(".pack")
        .tempfile_in(pack_dir)
        .map_err(|source| {
            io_error(
                format!("create pack tempfile in {}", pack_dir.display()),
                source,
            )
        })?;
    std::fs::copy(source, pack_tmp.path()).map_err(|source| {
        io_error(
            format!("copy pack into {}", pack_tmp.path().display()),
            source,
        )
    })?;
    Ok(pack_tmp)
}

fn valid_canonical_pack_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

fn valid_content_hash(value: &str) -> bool {
    value.len() == 64 && value.chars().all(|c| c.is_ascii_hexdigit())
}

fn install_pack_file_blocking(
    pack_dir: &Path,
    pack_tmp_path: &Path,
    installed: InstalledPack,
    indexer: &mut impl FnMut(Command, Option<std::fs::File>) -> Result<std::process::Output>,
) -> Result<InstalledPack> {
    let git_sha1 = installed.git_sha1.as_str();
    let final_pack = &installed.pack_path;
    let final_idx = &installed.idx_path;
    let final_rev = &installed.rev_path;
    let idx_tmp = tempfile::Builder::new()
        .prefix(".crab-idx-")
        .suffix(".idx")
        .tempfile_in(pack_dir)
        .map_err(|source| {
            io_error(
                format!("create idx tempfile in {}", pack_dir.display()),
                source,
            )
        })?;
    let idx_tmp_path = idx_tmp.path().to_owned();
    let _idx_guard = idx_tmp;
    let _ = std::fs::remove_file(&idx_tmp_path);
    // A cancelled indexer can leave this optional sidecar before returning an
    // error. Retain its cleanup owner until the supervised child has stopped.
    let rev_tmp_path = tempfile::TempPath::try_from_path(idx_tmp_path.with_extension("rev"))
        .map_err(|source| io_error("track temporary pack reverse index", source))?;

    let mut index_pack = Command::new("git");
    if let Some(git_dir) = pack_dir
        .parent()
        .filter(|objects_dir| {
            objects_dir
                .file_name()
                .is_some_and(|name| name == "objects")
        })
        .and_then(Path::parent)
    {
        // Bind indexing to the owning repository's configuration instead
        // of ambient cwd.
        index_pack.arg("--git-dir").arg(git_dir);
    }
    // Git 2.30, the minimum supported version, predates `--rev-index`.
    // Crab writes its own reverse index below, so indexing must not depend
    // on that newer optional Git sidecar.
    index_pack
        .arg("index-pack")
        .arg("-o")
        .arg(&idx_tmp_path)
        .arg(pack_tmp_path);
    let output = indexer(index_pack, None)?;
    if !output.status.success() {
        return Err(PackError::IndexPackFailed {
            git_sha1: git_sha1.to_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }

    if !idx_tmp_path.exists() {
        return Err(PackError::IndexMissing { path: idx_tmp_path });
    }

    match parse_idx_pack_hash(&idx_tmp_path) {
        Ok(reported) if reported == git_sha1 => {}
        Ok(reported) => {
            let _ = std::fs::remove_file(&idx_tmp_path);
            return Err(PackError::PackHashMismatch {
                trailer: git_sha1.to_owned(),
                index: reported,
            });
        }
        Err(PackError::IndexOpenFailed { .. }) => {}
        Err(error) => return Err(error),
    }

    if !rev_tmp_path.exists() {
        crate::pack_locator::write_pack_reverse_index(&idx_tmp_path, &rev_tmp_path)?;
    }
    crate::pack_locator::PackLocationIter::open(
        &idx_tmp_path,
        &rev_tmp_path,
        std::fs::metadata(pack_tmp_path)
            .map_err(|source| io_error(format!("metadata {}", pack_tmp_path.display()), source))?
            .len(),
    )?;

    std::fs::rename(&idx_tmp_path, final_idx)
        .map_err(|source| io_error(format!("rename {}", idx_tmp_path.display()), source))?;

    if let Err(source) = std::fs::rename(&rev_tmp_path, final_rev) {
        let _ = std::fs::remove_file(final_idx);
        return Err(io_error(
            format!("rename {}", rev_tmp_path.display()),
            source,
        ));
    }

    if let Err(source) = std::fs::rename(pack_tmp_path, final_pack) {
        let _ = std::fs::remove_file(final_idx);
        let _ = std::fs::remove_file(final_rev);
        return Err(io_error(
            format!("rename {}", pack_tmp_path.display()),
            source,
        ));
    }

    Ok(installed)
}

fn native_index_pack(
    mut command: Command,
    input: Option<std::fs::File>,
) -> Result<std::process::Output> {
    if let Some(input) = input {
        command.stdin(input);
    }
    command
        .output()
        .map_err(|source| io_error("spawn git index-pack", source))
}

/// Verify a pack file's SHA-1 trailer and return its hexadecimal identity.
fn verify_pack_file_sha1(path: &Path) -> Result<String> {
    verify_pack_file(path, false).map(|(git_sha1, _, _)| git_sha1)
}

pub(crate) fn verify_and_hash_pack_file(path: &Path) -> Result<(String, [u8; 32], u64)> {
    let (git_sha1, content_hash, size) = verify_pack_file(path, true)?;
    let content_hash = content_hash.ok_or_else(|| PackError::InvalidPackFile {
        path: path.to_owned(),
        reason: "pack content hash was not computed".to_owned(),
    })?;
    Ok((git_sha1, content_hash, size))
}

/// Rebuild standard Git locator sidecars from a verified pack body.
///
/// The source pack is never modified. Gitoxide writes a verified copy and its
/// version 2 index below `output_dir`; the returned paths are valid until the
/// caller removes that directory.
///
/// # Errors
///
/// Returns an integrity error when the pack, generated index, object count, or
/// reverse index does not match the supplied expectations. Returns
/// [`PackError::Cancelled`] when `cancelled` is set before or during indexing.
pub fn index_pack_file(
    pack_path: &Path,
    output_dir: &Path,
    expected_size: u64,
    expected_object_count: u64,
    cancelled: &AtomicBool,
) -> Result<IndexedPack> {
    if cancelled.load(Ordering::Acquire) {
        return Err(PackError::Cancelled);
    }
    let (git_sha1, content_hash, size) = verify_and_hash_pack_file(pack_path)?;
    if size != expected_size {
        return Err(PackError::InvalidPackFile {
            path: pack_path.to_owned(),
            reason: format!("pack size is {size} bytes; expected {expected_size} bytes"),
        });
    }
    let mut header = [0_u8; 12];
    let mut header_file = std::fs::File::open(pack_path)
        .map_err(|source| io_error(format!("open {}", pack_path.display()), source))?;
    std::io::Read::read_exact(&mut header_file, &mut header)
        .map_err(|source| io_error(format!("read {}", pack_path.display()), source))?;
    let declared_object_count = u64::from(u32::from_be_bytes([
        header[8], header[9], header[10], header[11],
    ]));
    if declared_object_count != expected_object_count {
        return Err(PackError::InvalidPackFile {
            path: pack_path.to_owned(),
            reason: format!(
                "pack header declares {declared_object_count} objects; expected {expected_object_count}"
            ),
        });
    }
    std::fs::create_dir_all(output_dir)
        .map_err(|source| io_error(format!("create {}", output_dir.display()), source))?;

    let outcome = gix_pack::Bundle::write_to_directory(
        &mut std::io::BufReader::new(
            std::fs::File::open(pack_path)
                .map_err(|source| io_error(format!("open {}", pack_path.display()), source))?,
        ),
        Some(output_dir),
        &mut gix_features::progress::Discard,
        cancelled,
        None::<gix_object::find::Never>,
        gix_pack::bundle::write::Options {
            thread_limit: Some(1),
            iteration_mode: gix_pack::data::input::Mode::Verify,
            index_version: gix_pack::index::Version::V2,
            object_hash: gix_hash::Kind::Sha1,
        },
    )
    .map_err(|source| {
        if cancelled.load(Ordering::Acquire) {
            PackError::Cancelled
        } else {
            PackError::BundleIndex { source }
        }
    })?;
    if cancelled.load(Ordering::Acquire) {
        return Err(PackError::Cancelled);
    }
    let indexed_pack = outcome.data_path.ok_or_else(|| PackError::IndexMissing {
        path: pack_path.to_owned(),
    })?;
    let index_path = outcome.index_path.ok_or_else(|| PackError::IndexMissing {
        path: pack_path.to_owned(),
    })?;
    let object_count = u64::from(outcome.index.num_objects);
    if object_count != expected_object_count || outcome.index.data_hash.to_string() != git_sha1 {
        return Err(PackError::InvalidPackFile {
            path: index_path.clone(),
            reason: format!(
                "generated index identity is {} objects with pack checksum {}; expected {} objects with checksum {}",
                object_count, outcome.index.data_hash, expected_object_count, git_sha1
            ),
        });
    }
    let reverse_path = index_path.with_extension("rev");
    crate::pack_locator::write_pack_reverse_index(&index_path, &reverse_path)?;
    let locations = crate::pack_locator::PackLocationIter::open(
        &index_path,
        &reverse_path,
        std::fs::metadata(&indexed_pack)
            .map_err(|source| io_error(format!("metadata {}", indexed_pack.display()), source))?
            .len(),
    )?;
    if locations.pack_checksum().to_string() != git_sha1
        || locations.object_count() as u64 != expected_object_count
    {
        return Err(PackError::InvalidPackFile {
            path: index_path,
            reason: "generated locator sidecars failed identity validation".to_owned(),
        });
    }
    Ok(IndexedPack {
        index_path,
        reverse_path,
        content_hash,
    })
}

fn verify_pack_file(path: &Path, hash_content: bool) -> Result<(String, Option<[u8; 32]>, u64)> {
    use std::io::{Read, Seek, SeekFrom};

    const HEADER_LEN: u64 = 12;
    const SHA1_LEN_U64: u64 = PACK_SHA1_LEN as u64;

    let mut file = std::fs::File::open(path)
        .map_err(|source| io_error(format!("open {}", path.display()), source))?;
    let len = file
        .metadata()
        .map_err(|source| io_error(format!("metadata {}", path.display()), source))?
        .len();
    if len < SHA1_LEN_U64 + HEADER_LEN {
        return Err(PackError::InvalidPackFile {
            path: path.to_owned(),
            reason: "too short for PACK header and SHA-1 trailer".to_owned(),
        });
    }

    let mut header = [0u8; 4];
    file.read_exact(&mut header)
        .map_err(|source| io_error(format!("read {}", path.display()), source))?;
    if &header != b"PACK" {
        return Err(PackError::InvalidPackFile {
            path: path.to_owned(),
            reason: "missing PACK header".to_owned(),
        });
    }
    file.seek(SeekFrom::Start(0))
        .map_err(|source| io_error(format!("seek {}", path.display()), source))?;

    let mut remaining = len - SHA1_LEN_U64;
    let mut pack_hasher = Sha1::new();
    let mut content_hasher = hash_content.then(blake3::Hasher::new);
    let mut buf = [0u8; 1024 * 1024];
    while remaining > 0 {
        let read_len = remaining.min(buf.len() as u64) as usize;
        file.read_exact(&mut buf[..read_len])
            .map_err(|source| io_error(format!("read {}", path.display()), source))?;
        pack_hasher.update(&buf[..read_len]);
        if let Some(content_hasher) = &mut content_hasher {
            content_hasher.update(&buf[..read_len]);
        }
        remaining -= read_len as u64;
    }

    let mut expected = [0u8; PACK_SHA1_LEN];
    file.read_exact(&mut expected)
        .map_err(|source| io_error(format!("read {}", path.display()), source))?;
    if let Some(content_hasher) = &mut content_hasher {
        content_hasher.update(&expected);
    }
    let computed = pack_hasher.finalize();

    if computed.as_slice() != expected {
        return Err(PackError::Sha1Mismatch {
            expected: to_hex(&expected),
            computed: to_hex(computed.as_slice()),
        });
    }

    Ok((
        to_hex(&expected),
        content_hasher.map(|hasher| *hasher.finalize().as_bytes()),
        len,
    ))
}

fn parse_idx_pack_hash(idx_path: &Path) -> Result<String> {
    verify_pack_index_file(idx_path)
}

fn io_error(context: impl Into<String>, source: std::io::Error) -> PackError {
    PackError::Io {
        context: context.into(),
        source,
    }
}

fn to_hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, byte| {
            use std::fmt::Write;
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// Resolve the canonical kind of each requested object through a local Git
/// object database without materializing object bodies.
pub fn object_kinds_from_git_dir(
    git_dir: &Path,
    object_ids: &[gix_hash::ObjectId],
) -> Result<std::collections::HashMap<gix_hash::ObjectId, gix_object::Kind>> {
    use std::io::Write;
    use std::process::Stdio;

    if object_ids.is_empty() {
        return Ok(std::collections::HashMap::new());
    }

    let mut child = crate::raw_object_command(git_dir)
        .arg("cat-file")
        .arg("--batch-check=%(objectname) %(objecttype)")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|source| PackError::ObjectKindQuery {
            path: git_dir.to_owned(),
            detail: source.to_string(),
        })?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| PackError::ObjectKindQuery {
            path: git_dir.to_owned(),
            detail: "git cat-file did not expose piped stdin".to_owned(),
        })?;
    let requested = object_ids.to_owned();
    let (output, writer_result) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || {
            for oid in &requested {
                writeln!(stdin, "{oid}")?;
            }
            stdin.flush()
        });
        let output = child.wait_with_output();
        (output, writer.join())
    });
    let output = output.map_err(|source| PackError::ObjectKindQuery {
        path: git_dir.to_owned(),
        detail: source.to_string(),
    })?;
    if !output.status.success() {
        return Err(PackError::ObjectKindQuery {
            path: git_dir.to_owned(),
            detail: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }
    let writer_result = writer_result.map_err(|_| PackError::ObjectKindQuery {
        path: git_dir.to_owned(),
        detail: "git cat-file stdin writer thread panicked".to_owned(),
    })?;
    writer_result.map_err(|source| PackError::ObjectKindQuery {
        path: git_dir.to_owned(),
        detail: source.to_string(),
    })?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines = stdout.lines().collect::<Vec<_>>();
    if lines.len() != object_ids.len() {
        return Err(PackError::ObjectKindQuery {
            path: git_dir.to_owned(),
            detail: "git cat-file returned the wrong number of object rows".to_owned(),
        });
    }
    let mut kinds = std::collections::HashMap::with_capacity(object_ids.len());
    for (oid, line) in object_ids.iter().zip(lines) {
        let mut fields = line.split_whitespace();
        let returned = fields
            .next()
            .and_then(|value| gix_hash::ObjectId::from_hex(value.as_bytes()).ok());
        let kind = match fields.next() {
            Some("commit") => gix_object::Kind::Commit,
            Some("tree") => gix_object::Kind::Tree,
            Some("blob") => gix_object::Kind::Blob,
            Some("tag") => gix_object::Kind::Tag,
            Some("missing") => {
                return Err(PackError::ObjectKindQuery {
                    path: git_dir.to_owned(),
                    detail: format!("object {oid} is missing"),
                });
            }
            Some(other) => {
                return Err(PackError::ObjectKindQuery {
                    path: git_dir.to_owned(),
                    detail: format!("object {oid} returned unsupported kind {other:?}"),
                });
            }
            None => {
                return Err(PackError::ObjectKindQuery {
                    path: git_dir.to_owned(),
                    detail: format!("object {oid} returned a malformed response"),
                });
            }
        };
        if returned != Some(*oid) || fields.next().is_some() {
            return Err(PackError::ObjectKindQuery {
                path: git_dir.to_owned(),
                detail: format!("object {oid} returned a mismatched response"),
            });
        }
        kinds.insert(*oid, kind);
    }
    Ok(kinds)
}

#[cfg(test)]
#[path = "pack_tests.rs"]
mod tests;
