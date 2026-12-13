//! Descriptor-relative I/O for private, disposable cache payloads.

use std::path::Path;

#[cfg(test)]
use tokio::io::AsyncWriteExt as _;

use crate::{CacheError, Result};

#[derive(Clone, Copy)]
pub(crate) struct FileStat {
    pub(crate) size: u64,
    pub(crate) modified_ns: u64,
}

#[derive(Clone, Copy)]
pub(crate) struct EntryStat {
    pub(crate) file: FileStat,
    pub(crate) allocated_bytes: u64,
    pub(crate) is_directory: bool,
}

pub(crate) struct PinnedRoot(platform::Directory);

#[cfg(feature = "xet-chunk-cache")]
mod catalog_directory;
#[cfg(feature = "xet-chunk-cache")]
pub(crate) use catalog_directory::CatalogDirectory;

#[derive(serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub(crate) struct FileIdentity {
    volume: u64,
    file: [u8; 16],
    created: std::time::Duration,
}

impl FileIdentity {
    fn capture(file: &std::fs::File) -> Result<Self> {
        #[cfg(any(unix, windows))]
        {
            let metadata = file.metadata()?;
            #[cfg(unix)]
            let (volume, file) = {
                use std::os::unix::fs::MetadataExt as _;
                (metadata.dev(), u128::from(metadata.ino()).to_le_bytes())
            };
            #[cfg(windows)]
            let (volume, file) = platform::file_identity(file)?;
            // A journal outlives its descriptor. Birth time fences inode/ID
            // reuse after a dead owner; unavailable identity cannot authorize
            // recoverable payload allocation on this filesystem.
            let created = metadata
                .created()?
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(std::io::Error::other)?;
            Ok(Self {
                volume,
                file,
                created,
            })
        }
        #[cfg(not(any(unix, windows)))]
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "cache file identity is unavailable",
        )
        .into())
    }

    pub(crate) fn matches(&self, file: &std::fs::File) -> Result<bool> {
        Ok(*self == Self::capture(file)?)
    }
}

pub(crate) type RemovePayload<'a> = dyn FnMut(
        &Path,
        &mut dyn FnMut(Option<&FileIdentity>) -> Result<Option<u64>>,
    ) -> Result<Option<u64>>
    + 'a;

pub(crate) use platform::Database;

pub(crate) struct DatabaseLease {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    generation: std::sync::Arc<platform::Generation>,
    #[cfg(windows)]
    identity: platform::DatabaseIdentity,
}

impl DatabaseLease {
    pub(crate) fn capture(_database: &Database) -> Self {
        Self {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            generation: _database.generation(),
            #[cfg(windows)]
            identity: _database.identity(),
        }
    }

    pub(crate) fn open(
        &self,
        root: &PinnedRoot,
        relative: &Path,
        busy_timeout: std::time::Duration,
    ) -> Result<Database> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        return platform::open_database_leased(&root.0, relative, &self.generation, busy_timeout);
        #[cfg(windows)]
        return platform::open_database_leased(&root.0, relative, self.identity, busy_timeout);
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        root.open_database(relative, DatabaseMode::ReadWrite, busy_timeout)
    }

    pub(crate) fn validate(&self, _root: &PinnedRoot, relative: &Path) -> Result<()> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        return platform::validate_database_generation(&_root.0, relative, &self.generation);
        #[cfg(windows)]
        return platform::validate_database_generation(&_root.0, relative, self.identity);
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        Err(CacheError::UnsafeRoot {
            path: relative.display().to_string(),
            reason: "private database generation ownership is unavailable on this platform".into(),
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DatabaseMode {
    ReadOnly,
    ReadWrite,
    Create,
}

#[cfg(any(feature = "local-cache", test))]
pub(crate) fn open_database(
    root: &Path,
    path: &Path,
    mode: DatabaseMode,
    busy_timeout: std::time::Duration,
) -> Result<Database> {
    platform::open_database(root, path, mode, busy_timeout)
}

impl PinnedRoot {
    #[cfg(feature = "local-cache")]
    pub(crate) fn fingerprint(&self) -> Result<[u8; 32]> {
        #[cfg(any(unix, windows))]
        {
            use sha2::{Digest as _, Sha256};

            let identity = self.0.identity()?;
            let mut digest = Sha256::new();
            digest.update(b"crab cache root v1");
            digest.update(identity.volume.to_le_bytes());
            digest.update(identity.file);
            digest.update(identity.created.as_secs().to_le_bytes());
            digest.update(identity.created.subsec_nanos().to_le_bytes());
            Ok(digest.finalize().into())
        }
        #[cfg(not(any(unix, windows)))]
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "cache root identity is unavailable",
        )
        .into())
    }

    #[cfg(feature = "local-cache")]
    pub(crate) fn with_subdirectory<T: Default>(
        &self,
        relative: &Path,
        operation: impl FnOnce(&Self) -> Result<T>,
    ) -> Result<T> {
        if relative.as_os_str().is_empty() {
            return operation(self);
        }
        match self.subdirectory(relative, false) {
            Ok(directory) => operation(&directory),
            Err(CacheError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(T::default())
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) fn subdirectory(&self, relative: &Path, create: bool) -> Result<Self> {
        #[cfg(any(unix, windows))]
        {
            // Descend from the captured owner. Reopening an ambient namespace
            // after a parent move could bind its files to a different catalog.
            let mut directory = None;
            for component in relative.components() {
                let std::path::Component::Normal(name) = component else {
                    return Err(CacheError::UnsafeRoot {
                        path: relative.display().to_string(),
                        reason: "cache scope contains an unsafe component".into(),
                    });
                };
                let parent = directory.as_ref().unwrap_or(&self.0);
                directory = Some(parent.child(name, create)?);
            }
            directory.map(Self).ok_or_else(|| CacheError::UnsafeRoot {
                path: relative.display().to_string(),
                reason: "cache subdirectory has no component".into(),
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (relative, create);
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "private cache directories require Unix or Windows",
            )
            .into())
        }
    }

    pub(crate) fn clean(
        &self,
        dry_run: bool,
        cancel: &tokio_util::sync::CancellationToken,
        remove: &mut RemovePayload<'_>,
    ) -> Result<crate::CacheCleanReport> {
        platform::clean(&self.0, dry_run, cancel, remove)
    }

    #[cfg(feature = "xet-chunk-cache")]
    pub(crate) fn open_with_private_parent(path: &Path) -> Result<(Self, Option<Self>)> {
        platform::Directory::root_with_private_parent(path)
            .map(|(root, parent)| (Self(root), parent.map(Self)))
    }

    pub(crate) fn open(root: &Path) -> Result<Self> {
        platform::Directory::root(root, false).map(Self)
    }

    pub(crate) fn create(root: &Path) -> Result<Self> {
        platform::Directory::root(root, true).map(Self)
    }

    pub(crate) fn open_database(
        &self,
        relative: &Path,
        mode: DatabaseMode,
        busy_timeout: std::time::Duration,
    ) -> Result<Database> {
        platform::open_database_at(&self.0, relative, mode, busy_timeout)
    }

    pub(crate) fn pending_file(&self, relative: &Path) -> Result<PendingFile> {
        platform::TemporaryFile::new_at(&self.0, relative).map(PendingFile)
    }

    pub(crate) fn visit_files(
        &self,
        visitor: &mut dyn FnMut(&Path, FileStat) -> Result<()>,
    ) -> Result<()> {
        self.0.visit_files(visitor)
    }

    pub(crate) fn visit_selected_files(
        &self,
        select: &dyn Fn(&Path) -> Result<bool>,
        visitor: &mut dyn FnMut(&Path, FileStat) -> Result<()>,
    ) -> Result<()> {
        self.0.visit_selected_files(select, visitor)
    }

    pub(crate) fn inspect_entries(
        &self,
        visitor: &mut dyn FnMut(&Path, Result<EntryStat>) -> Result<()>,
    ) -> Result<()> {
        self.0.inspect_entries(visitor)
    }

    pub(crate) fn remove_file_if(
        &self,
        relative: &Path,
        dry_run: bool,
        should_remove: &mut dyn FnMut(&mut std::fs::File) -> Result<bool>,
    ) -> Result<Option<u64>> {
        self.0.remove_relative_if(relative, dry_run, should_remove)
    }

    pub(crate) fn remove_file(&self, relative: &Path) -> Result<u64> {
        self.0.remove_relative(relative)
    }

    pub(crate) fn open_read(&self, relative: &Path) -> Result<std::fs::File> {
        self.0.open_read(relative)
    }

    pub(crate) fn confirm_absent(&self, relative: &Path) -> Result<bool> {
        self.0.confirm_absent(relative)
    }

    pub(crate) fn remove_read_file(
        &self,
        relative: &Path,
        original: &std::fs::File,
    ) -> Result<Option<u64>> {
        self.0.remove_read_file(relative, original)
    }

    pub(crate) fn open_lock(&self, relative: &Path) -> Result<std::fs::File> {
        self.0.open_lock(relative)
    }
}

pub(crate) async fn run_blocking<T, F>(
    cancel: &tokio_util::sync::CancellationToken,
    work: F,
) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce(&tokio_util::sync::CancellationToken) -> Result<T> + Send + 'static,
{
    let cancel = cancel.child_token();
    let _cancel_on_drop = cancel.clone().drop_guard();
    tokio::task::spawn_blocking(move || {
        check_cancelled(&cancel)?;
        let result = work(&cancel)?;
        check_cancelled(&cancel)?;
        Ok(result)
    })
    .await
    .map_err(|error| CacheError::Io(std::io::Error::other(error)))?
}

pub(crate) async fn with_pinned_root<T, F>(
    root: &Path,
    cancel: &tokio_util::sync::CancellationToken,
    work: F,
) -> Result<T>
where
    T: Default + Send + 'static,
    F: FnOnce(&PinnedRoot, &tokio_util::sync::CancellationToken) -> Result<T> + Send + 'static,
{
    let root = root.to_owned();
    run_blocking(cancel, move |cancel| {
        let root = match PinnedRoot::open(&root) {
            Ok(root) => root,
            Err(CacheError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(T::default());
            }
            Err(error) => return Err(error),
        };
        work(&root, cancel)
    })
    .await
}

pub(crate) fn check_cancelled(cancel: &tokio_util::sync::CancellationToken) -> Result<()> {
    if cancel.is_cancelled() {
        Err(CacheError::Cancelled)
    } else {
        Ok(())
    }
}

pub(crate) fn ensure_directory(path: &Path) -> Result<()> {
    platform::check_directory(path, true)
}

pub(crate) fn directory_is_safe(path: &Path) -> bool {
    match platform::check_directory(path, false) {
        Ok(()) => true,
        Err(CacheError::Io(error)) => error.kind() == std::io::ErrorKind::NotFound,
        Err(_) => false,
    }
}

/// Inspect at most `limit` names through a pinned private directory.
#[cfg(feature = "xet-chunk-cache")]
pub(crate) async fn entry_names(
    root: &Path,
    path: &Path,
    limit: usize,
) -> Result<Vec<std::ffi::OsString>> {
    let root = root.to_owned();
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || platform::entry_names(&root, &path, limit))
        .await
        .map_err(|error| CacheError::Io(std::io::Error::other(error)))?
}

/// Open and lease the same file descriptor that the reader will consume.
#[cfg(any(feature = "local-cache", test))]
pub(crate) async fn open_read(root: &Path, path: &Path) -> Result<tokio::fs::File> {
    let root = root.to_owned();
    let path = path.to_owned();
    let result = tokio::task::spawn_blocking(move || platform::open_read(&root, &path))
        .await
        .map_err(|error| CacheError::Io(std::io::Error::other(error)))?;
    result.map(tokio::fs::File::from_std)
}

#[cfg(feature = "local-cache")]
pub(crate) fn read_bounded_sync(root: &Path, path: &Path, max_bytes: u64) -> Result<Vec<u8>> {
    use std::io::Read as _;
    let file = platform::open_read(root, path)?;
    if file.metadata()?.len() > max_bytes {
        return Err(CacheError::CorruptObject {
            path: path.display().to_string(),
            reason: format!("cache entry exceeds {max_bytes} bytes"),
        });
    }
    let mut data = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut data)?;
    if data.len() as u64 > max_bytes {
        return Err(CacheError::CorruptObject {
            path: path.display().to_string(),
            reason: format!("cache entry grew beyond {max_bytes} bytes"),
        });
    }
    Ok(data)
}

/// Replace a cache entry atomically without resolving its parent again.
#[cfg(test)]
pub(crate) async fn atomic_write(root: &Path, path: &Path, data: &[u8]) -> Result<()> {
    PendingFile::new(root, path).await?.write(data).await
}

/// One unpublished entry whose cleanup and publication share a pinned parent.
pub(crate) struct PendingFile(platform::TemporaryFile);

impl PendingFile {
    pub(crate) fn record(&self, destination: &Path) -> Result<(std::path::PathBuf, FileIdentity)> {
        self.0.sync_identity()?;
        Ok((
            destination.with_file_name(self.0.name()?),
            FileIdentity::capture(self.0.file())?,
        ))
    }

    #[cfg(test)]
    pub(crate) async fn new(root: &Path, path: &Path) -> Result<Self> {
        let root = root.to_owned();
        let path = path.to_owned();
        tokio::task::spawn_blocking(move || platform::TemporaryFile::new(&root, &path).map(Self))
            .await
            .map_err(|error| CacheError::Io(std::io::Error::other(error)))?
    }

    pub(crate) fn file(&self) -> Result<tokio::fs::File> {
        Ok(tokio::fs::File::from_std(self.0.file().try_clone()?))
    }

    #[cfg(unix)]
    pub(crate) fn copy_on_write_from(&mut self, source_file: &std::fs::File) -> Result<bool> {
        self.0.copy_on_write_from(source_file)
    }

    #[cfg(all(feature = "remote-client", feature = "local-cache"))]
    pub(crate) fn into_unlinked_file(self) -> Result<std::fs::File> {
        self.0.into_unlinked_file()
    }

    pub(crate) fn lease(&self) -> Result<std::fs::File> {
        self.0.lease()
    }

    #[cfg(test)]
    pub(crate) async fn write(self, data: &[u8]) -> Result<()> {
        let mut writer = self.file()?;
        writer.write_all(data).await?;
        writer.flush().await?;
        drop(writer);
        // The guard removes only its own descriptor-relative temporary on
        // cancellation. Rename can publish complete immutable bytes safely
        // even when the caller stops waiting after publication begins.
        self.commit().await
    }

    #[cfg(feature = "local-cache")]
    pub(crate) fn write_body_sync(&self, data: &[u8]) -> Result<()> {
        use std::io::Write as _;
        let mut writer = self.0.file();
        writer.write_all(data)?;
        Ok(())
    }

    pub(crate) fn commit_sync(self) -> Result<()> {
        self.0.commit()
    }

    #[cfg(test)]
    pub(crate) async fn commit(self) -> Result<()> {
        tokio::task::spawn_blocking(move || self.0.commit())
            .await
            .map_err(|error| CacheError::Io(std::io::Error::other(error)))?
    }
}

#[cfg(unix)]
mod platform;

#[cfg(windows)]
#[path = "windows.rs"]
mod platform;

#[cfg(not(any(unix, windows)))]
mod platform {
    use std::fs::File;
    use std::path::Path;

    use crate::{CacheError, Result};

    fn unsupported(path: &Path) -> CacheError {
        CacheError::UnsafeRoot {
            path: path.display().to_string(),
            reason: "private descriptor-relative cache I/O is unavailable on this platform".into(),
        }
    }

    pub(super) struct Directory;

    pub(crate) type Database = rusqlite::Connection;

    #[cfg(any(feature = "local-cache", test))]
    pub(super) fn open_database(
        _root: &Path,
        path: &Path,
        _mode: super::DatabaseMode,
        _busy_timeout: std::time::Duration,
    ) -> Result<rusqlite::Connection> {
        Err(unsupported(path))
    }

    pub(super) fn open_database_at(
        _root: &Directory,
        relative: &Path,
        _mode: super::DatabaseMode,
        _busy_timeout: std::time::Duration,
    ) -> Result<rusqlite::Connection> {
        Err(unsupported(relative))
    }

    impl Directory {
        pub(super) fn root(path: &Path, _create: bool) -> Result<Self> {
            Err(unsupported(path))
        }

        pub(super) fn open_read(&self, relative: &Path) -> Result<File> {
            Err(unsupported(relative))
        }

        pub(super) fn confirm_absent(&self, relative: &Path) -> Result<bool> {
            Err(unsupported(relative))
        }

        pub(super) fn remove_read_file(
            &self,
            relative: &Path,
            _original: &File,
        ) -> Result<Option<u64>> {
            Err(unsupported(relative))
        }

        #[cfg(feature = "xet-chunk-cache")]
        pub(super) fn root_with_private_parent(path: &Path) -> Result<(Self, Option<Self>)> {
            Err(unsupported(path))
        }

        pub(super) fn visit_files(
            &self,
            _visitor: &mut dyn FnMut(&Path, super::FileStat) -> Result<()>,
        ) -> Result<()> {
            Err(unsupported(Path::new("cache")))
        }

        pub(super) fn visit_selected_files(
            &self,
            _select: &dyn Fn(&Path) -> Result<bool>,
            _visitor: &mut dyn FnMut(&Path, super::FileStat) -> Result<()>,
        ) -> Result<()> {
            Err(unsupported(Path::new("cache")))
        }

        pub(super) fn inspect_entries(
            &self,
            _visitor: &mut dyn FnMut(&Path, Result<super::EntryStat>) -> Result<()>,
        ) -> Result<()> {
            Err(unsupported(Path::new("cache")))
        }

        pub(super) fn remove_relative_if(
            &self,
            relative: &Path,
            _dry_run: bool,
            _should_remove: &mut dyn FnMut(&mut File) -> Result<bool>,
        ) -> Result<Option<u64>> {
            Err(unsupported(relative))
        }

        pub(super) fn remove_relative(&self, relative: &Path) -> Result<u64> {
            Err(unsupported(relative))
        }

        pub(super) fn open_lock(&self, relative: &Path) -> Result<File> {
            Err(unsupported(relative))
        }
    }

    pub(super) fn clean(
        _root: &Directory,
        _dry_run: bool,
        _cancel: &tokio_util::sync::CancellationToken,
        _remove: &mut super::RemovePayload<'_>,
    ) -> Result<crate::CacheCleanReport> {
        Err(unsupported(Path::new("cache")))
    }

    #[cfg(any(feature = "local-cache", test))]
    pub(super) fn open_read(_root: &Path, path: &Path) -> Result<File> {
        Err(unsupported(path))
    }

    pub(super) fn check_directory(path: &Path, _create: bool) -> Result<()> {
        Err(unsupported(path))
    }

    #[cfg(feature = "xet-chunk-cache")]
    pub(super) fn entry_names(
        _root: &Path,
        path: &Path,
        _limit: usize,
    ) -> Result<Vec<std::ffi::OsString>> {
        Err(unsupported(path))
    }

    #[cfg(test)]
    pub(super) fn remove_file(_root: &Path, path: &Path) -> Result<u64> {
        Err(unsupported(path))
    }

    pub(super) struct TemporaryFile(File);

    impl TemporaryFile {
        #[cfg(test)]
        pub(super) fn new(_root: &Path, path: &Path) -> Result<Self> {
            Err(unsupported(path))
        }

        pub(super) fn new_at(_root: &Directory, relative: &Path) -> Result<Self> {
            Err(unsupported(relative))
        }

        pub(super) fn file(&self) -> &File {
            &self.0
        }

        pub(super) fn sync_identity(&self) -> Result<()> {
            Err(unsupported(Path::new("cache")))
        }

        pub(super) fn name(&self) -> Result<&std::ffi::OsStr> {
            Err(unsupported(Path::new("cache")))
        }

        pub(super) fn lease(&self) -> Result<File> {
            Err(unsupported(Path::new("cache")))
        }

        #[cfg(all(feature = "remote-client", feature = "local-cache"))]
        pub(super) fn into_unlinked_file(self) -> Result<File> {
            Err(unsupported(Path::new("cache")))
        }

        pub(super) fn commit(self) -> Result<()> {
            Err(unsupported(Path::new("cache")))
        }
    }
}
