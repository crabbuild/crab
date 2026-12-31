//! Verified, atomic local Git LFS object storage.

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crab_lfs::local::{ObjectWriter, verify_file};
use sha2::{Digest, Sha256};
use tempfile::{Builder, NamedTempFile, TempPath};

use crate::core::error::{CrabError, Result};
use crab_git::lfs_pointer::{LfsPointer, hex_encode};

/// Creates a closed temporary path beneath the local LFS cache.
pub(crate) fn new_temp_path(lfs_dir: &Path) -> Result<TempPath> {
    let temp_dir = lfs_dir.join("tmp");
    std::fs::create_dir_all(&temp_dir).map_err(CrabError::Io)?;
    Builder::new()
        .prefix("crab-lfs-download-")
        .tempfile_in(temp_dir)
        .map(NamedTempFile::into_temp_path)
        .map_err(CrabError::Io)
}

/// Returns the standard local object path beneath `.git/lfs`.
#[must_use]
pub(crate) fn object_path(lfs_dir: &Path, oid: &[u8; 32]) -> PathBuf {
    crab_lfs::local::object_path(lfs_dir, oid)
}

/// Reads and verifies a cached object against both pointer fields.
pub(crate) fn read_pointer(lfs_dir: &Path, pointer: &LfsPointer) -> Result<Option<Vec<u8>>> {
    read(lfs_dir, &pointer.oid, pointer.size)
}

/// Reads and verifies a cached object against its SHA-256 and declared size.
pub(crate) fn read(lfs_dir: &Path, oid: &[u8; 32], size: u64) -> Result<Option<Vec<u8>>> {
    let path = object_path(lfs_dir, oid);
    if !path.is_file() {
        return Ok(None);
    }
    let content = std::fs::read(&path).map_err(CrabError::Io)?;
    verify_bytes(oid, size, &content)?;
    Ok(Some(content))
}

/// Checks a cached object without retaining its bytes in memory.
pub(crate) fn is_valid(lfs_dir: &Path, oid: &[u8; 32], size: u64) -> Result<bool> {
    let path = object_path(lfs_dir, oid);
    if !path.is_file() {
        return Ok(false);
    }
    match verify_file(&path, oid, size) {
        Ok(()) => Ok(true),
        Err(crab_lfs::LfsError::ObjectCorrupt { .. }) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Streams a file while verifying the exact emitted bytes against its pointer.
///
/// Emitted bytes are tentative until this returns successfully. Callers must
/// reject partial output on error; prior path validation cannot prove that a
/// mutable cache still contains those bytes when it is later opened or read.
pub(crate) fn stream_verified(
    path: &Path,
    oid: &[u8; 32],
    expected_size: u64,
    mut emit: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    let mut file = File::open(path).map_err(CrabError::Io)?;
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    let corrupt = || CrabError::LfsObjectCorrupt {
        oid: hex_encode(oid),
    };
    loop {
        let read = file.read(&mut buffer).map_err(CrabError::Io)?;
        if read == 0 {
            break;
        }
        size = size.checked_add(read as u64).ok_or_else(corrupt)?;
        if size > expected_size {
            return Err(corrupt());
        }
        hasher.update(&buffer[..read]);
        emit(&buffer[..read])?;
    }
    let actual: [u8; 32] = hasher.finalize().into();
    if actual != *oid || size != expected_size {
        return Err(corrupt());
    }
    Ok(())
}

/// Atomically installs already-materialized bytes after integrity validation.
pub(crate) fn install_bytes(
    lfs_dir: &Path,
    oid: &[u8; 32],
    size: u64,
    content: &[u8],
) -> Result<PathBuf> {
    verify_bytes(oid, size, content)?;
    let mut writer = ObjectWriter::new(lfs_dir)?;
    writer.write_all(content).map_err(CrabError::Io)?;
    writer.finish()?.install(lfs_dir).map_err(Into::into)
}

/// Atomically installs a file that was verified while it was streamed.
pub(crate) fn install_verified_temp_path(
    lfs_dir: &Path,
    oid: &[u8; 32],
    size: u64,
    temp: TempPath,
) -> Result<PathBuf> {
    let metadata = std::fs::metadata(&temp).map_err(CrabError::Io)?;
    if metadata.len() != size {
        return Err(CrabError::LfsObjectCorrupt {
            oid: hex_encode(oid),
        });
    }

    let target = object_path(lfs_dir, oid);
    if target.is_file() && verify_file(&target, oid, size).is_ok() {
        return Ok(target);
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(CrabError::Io)?;
    }

    match temp.persist(&target) {
        Ok(()) => Ok(target),
        Err(error) => {
            if target.is_file() && verify_file(&target, oid, size).is_ok() {
                return Ok(target);
            }
            Err(CrabError::Io(error.error))
        }
    }
}

/// Verifies materialized bytes against an expected SHA-256 and size.
pub(crate) fn verify_bytes(oid: &[u8; 32], size: u64, content: &[u8]) -> Result<()> {
    let actual: [u8; 32] = Sha256::digest(content).into();
    if actual != *oid || content.len() as u64 != size {
        return Err(CrabError::LfsObjectCorrupt {
            oid: hex_encode(oid),
        });
    }
    Ok(())
}

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;
