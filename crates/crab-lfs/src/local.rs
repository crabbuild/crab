//! Local LFS storage selection and verified preparation snapshots.

use crab_git::lfs_pointer::hex_encode;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

/// Incrementally stages one LFS object in the cache filesystem.
pub struct ObjectWriter {
    temp: NamedTempFile,
    hasher: Sha256,
    size: u64,
}

impl ObjectWriter {
    /// Creates a temporary object beside the final LFS cache.
    pub fn new(lfs_dir: &Path) -> crate::Result<Self> {
        let temp_dir = lfs_dir.join("tmp");
        std::fs::create_dir_all(&temp_dir).map_err(crate::LfsError::from)?;
        let temp = tempfile::Builder::new()
            .prefix("crab-lfs-")
            .tempfile_in(temp_dir)
            .map_err(crate::LfsError::from)?;
        Ok(Self {
            temp,
            hasher: Sha256::new(),
            size: 0,
        })
    }

    /// Finalizes the temporary object and its SHA-256 metadata.
    pub fn finish(mut self) -> crate::Result<StagedObject> {
        self.temp
            .as_file_mut()
            .flush()
            .map_err(crate::LfsError::from)?;
        self.temp
            .as_file()
            .sync_all()
            .map_err(crate::LfsError::from)?;
        Ok(StagedObject {
            temp: self.temp,
            oid: self.hasher.finalize().into(),
            size: self.size,
        })
    }
}

impl Write for ObjectWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let written = self.temp.write(buf)?;
        self.hasher.update(&buf[..written]);
        self.size = self
            .size
            .checked_add(written as u64)
            .ok_or_else(|| std::io::Error::other("LFS object size overflow"))?;
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.temp.flush()
    }
}

/// A fully hashed temporary LFS object awaiting atomic installation.
pub struct StagedObject {
    temp: NamedTempFile,
    oid: [u8; 32],
    size: u64,
}

impl StagedObject {
    /// SHA-256 identity of the staged payload.
    #[must_use]
    pub fn oid(&self) -> &[u8; 32] {
        &self.oid
    }

    /// Exact byte length of the staged payload.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Owned temporary payload path, valid until installation or drop.
    #[must_use]
    pub fn path(&self) -> &Path {
        self.temp.path()
    }

    /// Re-hashes a completed temporary file after an extension transform.
    pub fn from_temp(temp: NamedTempFile) -> crate::Result<Self> {
        let (oid, size) = hash_file(temp.path())?;
        Ok(Self { temp, oid, size })
    }

    /// Atomically installs the object under its content-addressed cache path.
    pub fn install(self, lfs_dir: &Path) -> crate::Result<PathBuf> {
        let target = object_path(lfs_dir, &self.oid);
        if target.is_file() && verify_file(&target, &self.oid, self.size).is_ok() {
            return Ok(target);
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(crate::LfsError::from)?;
        }

        match self.temp.persist(&target) {
            Ok(_) => {}
            Err(error) => {
                if target.is_file() && verify_file(&target, &self.oid, self.size).is_ok() {
                    return Ok(target);
                }
                return Err(error.error.into());
            }
        }
        verify_file(&target, &self.oid, self.size)?;
        Ok(target)
    }
}

/// Verify exact SHA-256 identity and size without retaining payload bytes.
pub fn verify_file(path: &Path, oid: &[u8; 32], size: u64) -> crate::Result<()> {
    let (actual, actual_size) = hash_file(path)?;
    if actual != *oid || actual_size != size {
        return Err(crate::LfsError::ObjectCorrupt {
            oid: hex_encode(oid),
        });
    }
    Ok(())
}

fn hash_file(path: &Path) -> crate::Result<([u8; 32], u64)> {
    let mut file = File::open(path).map_err(crate::LfsError::from)?;
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(crate::LfsError::from)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        size = size
            .checked_add(read as u64)
            .ok_or_else(|| std::io::Error::other("LFS object size overflow"))?;
    }
    Ok((hasher.finalize().into(), size))
}

/// Resolve the existing LFS storage keys and environment override.
#[must_use]
pub fn storage_override(
    storage: Option<&str>,
    lfsdir: Option<&str>,
    environment: Option<&str>,
) -> Option<PathBuf> {
    environment.or(storage).or(lfsdir).map(PathBuf::from)
}

/// Resolve a storage override against the common Git directory.
#[must_use]
pub fn storage_dir(common_git_dir: &Path, configured: Option<&Path>) -> PathBuf {
    match configured {
        Some(path) if path.is_absolute() => path.to_owned(),
        Some(path) => common_git_dir.join(path),
        None => common_git_dir.join("lfs"),
    }
}

/// Return one local payload path using Git LFS's SHA-256 fanout.
#[must_use]
pub fn object_path(storage: &Path, oid: &[u8; 32]) -> PathBuf {
    let hex = crab_git::lfs_pointer::hex_encode(oid);
    storage
        .join("objects")
        .join(&hex[..2])
        .join(&hex[2..4])
        .join(hex)
}

/// Resolve the local object directory using Git settings and the existing environment override.
pub fn storage_from_git(git_dir: &Path) -> std::io::Result<PathBuf> {
    let mut values = [None, None];
    for (key, value) in ["lfs.storage", "lfs.lfsdir"].into_iter().zip(&mut values) {
        let output = std::process::Command::new("git")
            .arg("--git-dir")
            .arg(git_dir)
            .args(["config", "--includes", "--null", "--get", key])
            .env_remove("GIT_DIR")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()?;
        if output.status.code() == Some(1) {
            continue;
        }
        if !output.status.success() {
            return Err(std::io::Error::other(format!(
                "Git LFS storage configuration failed: {}",
                output.status
            )));
        }
        let text = String::from_utf8(output.stdout)
            .map_err(|source| std::io::Error::new(std::io::ErrorKind::InvalidData, source))?;
        let text = text.strip_suffix('\0').ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid Git config framing",
            )
        })?;
        *value = Some(text.to_owned());
    }
    let environment = std::env::var("GIT_LFS_DIR").ok();
    let configured = storage_override(
        values[0].as_deref(),
        values[1].as_deref(),
        environment.as_deref(),
    );
    let common = crab_git::discover::resolve_common_dir(git_dir);
    Ok(storage_dir(&common, configured.as_deref()))
}

/// Failure to freeze a local payload for publication.
#[derive(Debug, thiserror::Error)]
pub enum SnapshotError {
    #[error("LFS payload preparation cancelled")]
    Cancelled,
    #[error("LFS payload preparation I/O failed")]
    Io(#[from] std::io::Error),
    #[error("local LFS payload differs from its pointer")]
    Corrupt(#[source] crate::LfsError),
}

/// Copy and verify exact LFS bytes into a new private preparation file.
///
/// The caller owns destination cleanup on every exit path. Returns the Blake3
/// digest used to bind durable recovery bytes; SHA-256 and size must match the
/// Git pointer before success. Neither path is trusted after this snapshot.
pub async fn snapshot(
    source: &Path,
    destination: &Path,
    oid: &[u8; 32],
    size: u64,
    cancel: &CancellationToken,
) -> Result<[u8; 32], SnapshotError> {
    if cancel.is_cancelled() {
        return Err(SnapshotError::Cancelled);
    }
    let mut input = tokio::fs::File::open(source).await?;
    let mut output = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .await?;
    let mut sha256 = Sha256::new();
    let mut blake3 = blake3::Hasher::new();
    let mut written = 0u64;
    let mut buffer = vec![0; 64 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err(SnapshotError::Cancelled);
        }
        let count = input.read(&mut buffer).await?;
        if count == 0 {
            break;
        }
        written = written
            .checked_add(count as u64)
            .filter(|total| *total <= size)
            .ok_or_else(|| corrupt(oid))?;
        let bytes = &buffer[..count];
        sha256.update(bytes);
        blake3.update(bytes);
        output.write_all(bytes).await?;
    }
    if written != size || sha256.finalize().as_slice() != oid {
        return Err(corrupt(oid));
    }
    output.flush().await?;
    if cancel.is_cancelled() {
        return Err(SnapshotError::Cancelled);
    }
    Ok(*blake3.finalize().as_bytes())
}

fn corrupt(oid: &[u8; 32]) -> SnapshotError {
    SnapshotError::Corrupt(crate::LfsError::ObjectCorrupt {
        oid: crab_git::lfs_pointer::hex_encode(oid),
    })
}

#[cfg(test)]
#[path = "local_tests.rs"]
mod tests;
