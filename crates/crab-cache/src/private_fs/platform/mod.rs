use std::ffi::{CStr, OsString};
use std::ffi::{CString, OsStr};
use std::fs::{File, OpenOptions};
use std::io;
#[cfg(target_os = "linux")]
use std::io::Seek as _;
use std::os::fd::IntoRawFd as _;
use std::os::fd::{AsRawFd as _, FromRawFd as _};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::ffi::OsStringExt as _;
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use fs4::fs_std::FileExt;

use crate::{CacheError, Result};

mod cleanup;
pub(super) use cleanup::clean;
mod database;
mod scan;
pub(crate) use database::Database;
#[cfg(any(feature = "local-cache", test))]
pub(super) use database::open_database;
pub(super) use database::open_database_at;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) use database::{Generation, open_database_leased, validate_database_generation};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub(super) struct Directory {
    file: File,
    path: PathBuf,
}

impl Directory {
    #[cfg(feature = "local-cache")]
    pub(super) fn identity(&self) -> Result<super::FileIdentity> {
        super::FileIdentity::capture(&self.file)
    }

    fn stat_component(&self, name: &CStr) -> io::Result<libc::stat> {
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: the parent descriptor and NUL-terminated name are live;
        // fstatat initializes stat on success without opening the file.
        let result = unsafe {
            libc::fstatat(
                self.file.as_raw_fd(),
                name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: successful fstatat initialized the output buffer.
        Ok(unsafe { stat.assume_init() })
    }

    pub(super) fn root(path: &Path, create: bool) -> Result<Self> {
        let absolute = std::path::absolute(path)?;
        let name = absolute
            .file_name()
            .ok_or_else(|| unsafe_path(path, "cache root has no name"))?;
        let parent = absolute
            .parent()
            .ok_or_else(|| unsafe_path(path, "cache root has no parent"))?;
        let parent = Self::ambient_parent(parent, create)?;
        parent.child(name, create)
    }

    #[cfg(feature = "xet-chunk-cache")]
    pub(super) fn root_with_private_parent(path: &Path) -> Result<(Self, Option<Self>)> {
        let absolute = std::path::absolute(path)?;
        let name = absolute
            .file_name()
            .ok_or_else(|| unsafe_path(path, "cache root has no name"))?;
        let parent = absolute
            .parent()
            .ok_or_else(|| unsafe_path(path, "cache root has no parent"))?;
        let parent = Self::ambient_parent(parent, false)?;
        let root = parent.child(name, false)?;
        // Standalone range maintenance owns only the private leaf. A
        // private captured parent may own its catalog; never reopen the
        // ambient pathname to find that sibling database after a rename.
        let private = validate_metadata(&parent.file.metadata()?, &parent.path, true).is_ok();
        Ok((root, private.then_some(parent)))
    }

    fn ambient_parent(path: &Path, create: bool) -> Result<Self> {
        // Ambient ancestors can include OS aliases such as macOS /var.
        // Only the configured root and its descendants are cache-owned;
        // pin the ambient directory before creating/opening that root.
        match std::fs::canonicalize(path) {
            Ok(canonical) => Ok(Self {
                file: OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
                    .open(canonical)?,
                path: path.to_owned(),
            }),
            Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
                let parent = path
                    .parent()
                    .ok_or_else(|| unsafe_path(path, "missing ambient parent"))?;
                let name = path
                    .file_name()
                    .ok_or_else(|| unsafe_path(path, "missing directory name"))?;
                Self::ambient_parent(parent, true)?.child(name, true)
            }
            Err(error) => Err(error.into()),
        }
    }

    pub(super) fn child(&self, name: &OsStr, create: bool) -> Result<Self> {
        let path = self.path.join(name);
        let name = component_name(name)?;
        if create {
            // SAFETY: the parent descriptor is live and name is a single
            // NUL-terminated component; mkdirat never follows the leaf.
            let result = unsafe { libc::mkdirat(self.file.as_raw_fd(), name.as_ptr(), 0o700) };
            if result == 0 {
                self.file.sync_all()?;
            } else {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::AlreadyExists {
                    return Err(error.into());
                }
            }
        }
        let file = self.open_component(&name, libc::O_RDONLY | libc::O_DIRECTORY, &path)?;
        validate_metadata(&file.metadata()?, &path, true)?;
        Ok(Self { file, path })
    }

    #[cfg(test)]
    fn parent(root: &Path, path: &Path, create: bool) -> Result<(Self, CString)> {
        let relative = path
            .strip_prefix(root)
            .map_err(|_| unsafe_path(path, "entry is outside cache root"))?;
        Self::root(root, create)?.descendant_parent(relative, create)
    }

    fn descendant_parent(&self, relative: &Path, create: bool) -> Result<(Self, CString)> {
        let path = self.path.join(relative);
        let mut components = relative.components().peekable();
        // dup/try_clone shares flock ownership. Each operation needs a
        // separate open-file description so one guard cannot release a
        // concurrent operation's namespace lock on this pinned root.
        let file = self.open_component(c".", libc::O_RDONLY | libc::O_DIRECTORY, &self.path)?;
        validate_metadata(&file.metadata()?, &self.path, true)?;
        let mut directory = Self {
            file,
            path: self.path.clone(),
        };
        while let Some(component) = components.next() {
            let Component::Normal(name) = component else {
                return Err(unsafe_path(
                    &path,
                    "entry contains an unsafe path component",
                ));
            };
            if components.peek().is_none() {
                return Ok((directory, component_name(name)?));
            }
            directory = directory.child(name, create)?;
        }
        Err(unsafe_path(&path, "entry has no filename"))
    }

    pub(super) fn remove_relative(&self, relative: &Path) -> Result<u64> {
        let (directory, name) = self.descendant_parent(relative, false)?;
        directory.remove_payload(&name, false)
    }

    pub(super) fn open_read(&self, relative: &Path) -> Result<File> {
        let (directory, name) = self.descendant_parent(relative, false)?;
        let path = self.path.join(relative);
        let file = directory.open_component(&name, libc::O_RDONLY, &path)?;
        validate_metadata(&file.metadata()?, &path, false)?;
        if !FileExt::try_lock_shared(&file)? {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "cache entry is being maintained",
            )
            .into());
        }
        Ok(file)
    }

    pub(super) fn remove_read_file(&self, relative: &Path, original: &File) -> Result<Option<u64>> {
        // Release our finished read lease, but retain its descriptor so
        // the inode cannot be reused. Compare under the candidate's
        // exclusive lease and parent lock before authorizing unlink.
        FileExt::unlock(original)?;
        let original = original.metadata()?;
        self.remove_relative_if(relative, false, &mut |candidate| {
            let candidate = candidate.metadata()?;
            Ok(original.dev() == candidate.dev() && original.ino() == candidate.ino())
        })
    }

    pub(super) fn remove_relative_if(
        &self,
        relative: &Path,
        dry_run: bool,
        should_remove: &mut dyn FnMut(&mut File) -> Result<bool>,
    ) -> Result<Option<u64>> {
        let (directory, name) = match self.descendant_parent(relative, false) {
            Ok(parent) => parent,
            Err(CacheError::Io(error)) if !dry_run && error.kind() == io::ErrorKind::NotFound => {
                if !self.confirm_absent(relative)? {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "cache parent changed while confirming absence",
                    )
                    .into());
                }
                return Err(error.into());
            }
            Err(error) => return Err(error),
        };
        directory.remove_payload_if(&name, dry_run, should_remove)
    }

    pub(super) fn confirm_absent(&self, relative: &Path) -> Result<bool> {
        let mut candidate = relative;
        loop {
            let (directory, name) = match self.descendant_parent(candidate, false) {
                Ok(parent) => parent,
                Err(CacheError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                    candidate = candidate.parent().ok_or(error)?;
                    continue;
                }
                Err(error) => return Err(error),
            };
            let _mutation = directory.mutation()?;
            match directory.stat_component(&name) {
                Ok(_) => return Ok(false),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    // Absence only authorizes journal retirement after the
                    // nearest existing parent has persisted that absence.
                    directory.file.sync_all()?;
                    return Ok(true);
                }
                Err(error) => return Err(error.into()),
            }
        }
    }

    pub(super) fn open_lock(&self, relative: &Path) -> Result<File> {
        let (directory, name) = self.descendant_parent(relative, true)?;
        let path = self.path.join(relative);
        let file = directory.open_component(&name, libc::O_RDWR | libc::O_CREAT, &path)?;
        validate_metadata(&file.metadata()?, &path, false)?;
        Ok(file)
    }

    fn open_component(&self, name: &CStr, flags: libc::c_int, path: &Path) -> Result<File> {
        // SAFETY: name is one NUL-terminated component and the owned parent
        // fd stays open. A successful call transfers a new fd to File.
        let fd = unsafe {
            libc::openat(
                self.file.as_raw_fd(),
                name.as_ptr(),
                flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
                0o600 as libc::c_uint,
            )
        };
        if fd < 0 {
            let error = io::Error::last_os_error();
            return match error.raw_os_error() {
                Some(libc::ELOOP | libc::ENOTDIR) => Err(unsafe_path(
                    path,
                    "symlink or non-directory cache component",
                )),
                _ => Err(error.into()),
            };
        }
        // SAFETY: openat returned a fresh fd that no other owner closes.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    fn remove(&self, name: &CString) -> io::Result<()> {
        // SAFETY: the live parent fd and one-component name identify only
        // this entry; flags=0 unlinks a leaf, never a directory or target.
        if unsafe { libc::unlinkat(self.file.as_raw_fd(), name.as_ptr(), 0) } == 0 {
            self.file.sync_all()?;
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn mutation(&self) -> Result<MutationGuard<'_>> {
        // Publication and deletion must serialize on the pinned parent,
        // otherwise an unlink could remove a replacement with a new lease.
        if !FileExt::try_lock_exclusive(&self.file)? {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "cache directory is being maintained",
            )
            .into());
        }
        Ok(MutationGuard(&self.file))
    }

    fn publication(&self) -> Result<MutationGuard<'_>> {
        // Completed fills run on blocking workers. Serialize sibling writes
        // through their fsync/rename instead of discarding valid cache data.
        // Maintenance keeps nonblocking mutation admission.
        FileExt::lock_exclusive(&self.file)?;
        Ok(MutationGuard(&self.file))
    }

    fn remove_payload(&self, name: &CString, dry_run: bool) -> Result<u64> {
        self.remove_payload_if(name, dry_run, &mut |_| Ok(true))?
            .ok_or_else(|| io::Error::other("unconditional cache removal was skipped").into())
    }

    fn remove_payload_if(
        &self,
        name: &CString,
        dry_run: bool,
        should_remove: &mut dyn FnMut(&mut File) -> Result<bool>,
    ) -> Result<Option<u64>> {
        let _mutation = self.mutation()?;
        let path = self.path.join(OsStr::from_bytes(name.as_bytes()));
        let mut file = match self.open_component(name, libc::O_RDONLY, &path) {
            Ok(file) => file,
            Err(CacheError::Io(error)) if !dry_run && error.kind() == io::ErrorKind::NotFound => {
                self.file.sync_all()?;
                return Err(error.into());
            }
            Err(error) => return Err(error),
        };
        let metadata = file.metadata()?;
        validate_metadata(&metadata, &path, false)?;
        if !FileExt::try_lock_exclusive(&file)? {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "cache entry has an active reader",
            )
            .into());
        }
        // Verify the leased descriptor while publication is excluded. A
        // pathname reopen or releasing either lock before unlink could
        // delete a healthy replacement instead of the inspected entry.
        if !should_remove(&mut file)? {
            return Ok(None);
        }
        if !dry_run {
            self.remove(name)?;
        }
        Ok(Some(metadata.len()))
    }
}

struct MutationGuard<'a>(&'a File);

impl Drop for MutationGuard<'_> {
    fn drop(&mut self) {
        let _ = FileExt::unlock(self.0);
    }
}

fn component_name(name: &OsStr) -> Result<CString> {
    let path = Path::new(name);
    if path.components().count() != 1
        || !matches!(path.components().next(), Some(Component::Normal(_)))
    {
        return Err(unsafe_path(path, "expected one normal path component"));
    }
    CString::new(name.as_bytes())
        .map_err(|error| CacheError::Io(io::Error::new(io::ErrorKind::InvalidInput, error)))
}

fn unsafe_path(path: &Path, reason: &str) -> CacheError {
    CacheError::UnsafeRoot {
        path: path.display().to_string(),
        reason: reason.to_owned(),
    }
}

fn validate_metadata(metadata: &std::fs::Metadata, path: &Path, directory: bool) -> Result<()> {
    validate_permissions(metadata.mode(), metadata.uid(), path)?;
    if (directory && !metadata.is_dir())
        || (!directory && (!metadata.is_file() || metadata.nlink() != 1))
    {
        return Err(unsafe_path(
            path,
            "entry is a special file or has another hard link",
        ));
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn copy_on_write_unavailable(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::EOPNOTSUPP | libc::ENOTTY | libc::EXDEV | libc::EINVAL)
    )
}

fn validate_permissions(mode: impl Into<u32>, owner: libc::uid_t, path: &Path) -> Result<()> {
    // SAFETY: geteuid only reads the calling process's effective identity.
    let uid = unsafe { libc::geteuid() };
    if owner != uid || mode.into() & 0o077 != 0 {
        return Err(unsafe_path(
            path,
            "entry is not private to the current user",
        ));
    }
    Ok(())
}

#[cfg(any(feature = "local-cache", test))]
pub(super) fn open_read(root: &Path, path: &Path) -> Result<File> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| unsafe_path(path, "entry is outside cache root"))?;
    Directory::root(root, false)?.open_read(relative)
}

pub(super) fn check_directory(path: &Path, create: bool) -> Result<()> {
    Directory::root(path, create).map(|_| ())
}

#[cfg(feature = "xet-chunk-cache")]
pub(super) fn entry_names(root: &Path, path: &Path, limit: usize) -> Result<Vec<OsString>> {
    let mut directory = Directory::root(root, false)?;
    let relative = path
        .strip_prefix(root)
        .map_err(|_| unsafe_path(path, "directory is outside cache root"))?;
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err(unsafe_path(path, "directory contains an unsafe component"));
        };
        directory = directory.child(name, false)?;
    }
    let mut stream = DirectoryStream::new(&directory)?;
    let mut names = Vec::new();
    while names.len() < limit {
        let Some(name) = stream.next_name()? else {
            break;
        };
        names.push(name);
    }
    Ok(names)
}

struct DirectoryStream(*mut libc::DIR);

impl DirectoryStream {
    fn new(directory: &Directory) -> Result<Self> {
        // A fresh description keeps directory cursors independent across
        // inspections of the same pinned root; dup would share its offset.
        let file =
            directory.open_component(c".", libc::O_RDONLY | libc::O_DIRECTORY, &directory.path)?;
        // SAFETY: fdopendir takes ownership only on success; File retains
        // the descriptor on error, and closedir owns it after success.
        let pointer = unsafe { libc::fdopendir(file.as_raw_fd()) };
        if pointer.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        let _ = file.into_raw_fd();
        Ok(Self(pointer))
    }

    fn next_name(&mut self) -> Result<Option<OsString>> {
        loop {
            errno::set_errno(errno::Errno(0));
            // SAFETY: this worker exclusively owns the live stream. Copy
            // d_name before another call can invalidate the entry pointer.
            let entry = unsafe { libc::readdir(self.0) };
            if entry.is_null() {
                let error = errno::errno().0;
                return if error == 0 {
                    Ok(None)
                } else {
                    Err(io::Error::from_raw_os_error(error).into())
                };
            }
            // SAFETY: readdir returned a live, NUL-terminated d_name.
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
            if name != b"." && name != b".." {
                return Ok(Some(OsString::from_vec(name.to_vec())));
            }
        }
    }
}

impl Drop for DirectoryStream {
    fn drop(&mut self) {
        // SAFETY: this value exclusively owns the fdopendir stream.
        unsafe { libc::closedir(self.0) };
    }
}

#[cfg(test)]
pub(super) fn remove_file(root: &Path, path: &Path) -> Result<u64> {
    let (directory, name) = Directory::parent(root, path, false)?;
    directory.remove_payload(&name, false)
}

pub(super) struct TemporaryFile {
    directory: Directory,
    temporary: CString,
    destination: CString,
    file: File,
    published: bool,
}

impl TemporaryFile {
    #[cfg(test)]
    pub(super) fn new(root: &Path, path: &Path) -> Result<Self> {
        let relative = path
            .strip_prefix(root)
            .map_err(|_| unsafe_path(path, "entry is outside cache root"))?;
        Self::new_at(&Directory::root(root, true)?, relative)
    }

    pub(super) fn new_at(root: &Directory, relative: &Path) -> Result<Self> {
        let (directory, destination) = root.descendant_parent(relative, true)?;
        let path = root.path.join(relative);
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let temporary = component_name(OsStr::new(&format!(
            ".tmp-{}-{sequence}",
            std::process::id()
        )))?;
        let file = directory.open_component(
            &temporary,
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
            &path,
        )?;
        let temporary = Self {
            directory,
            temporary,
            destination,
            file,
            published: false,
        };
        temporary
            .file
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
        Ok(temporary)
    }

    pub(super) fn file(&self) -> &File {
        &self.file
    }

    pub(super) fn sync_identity(&self) -> Result<()> {
        let _mutation = self.directory.publication()?;
        self.check_name()?;
        // Persist the empty inode and name before SQL records their identity.
        // Later payload writes must not outlive that creation metadata.
        self.file.sync_all()?;
        self.directory.file.sync_all()?;
        Ok(())
    }

    pub(super) fn name(&self) -> Result<&OsStr> {
        Ok(OsStr::from_bytes(self.temporary.as_bytes()))
    }

    fn check_name(&self) -> Result<()> {
        let path = self.directory.path.join(self.name()?);
        let candidate = self
            .directory
            .open_component(&self.temporary, libc::O_RDONLY, &path)?;
        let metadata = candidate.metadata()?;
        validate_metadata(&metadata, &path, false)?;
        let owned = self.file.metadata()?;
        // Retaining the original descriptor prevents inode reuse. Check
        // its name under the parent lock before rename or cancellation;
        // a substituted file belongs to its replacement owner.
        if owned.dev() != metadata.dev() || owned.ino() != metadata.ino() {
            return Err(unsafe_path(&path, "cache temporary identity changed"));
        }
        Ok(())
    }

    pub(super) fn copy_on_write_from(&mut self, source_file: &File) -> Result<bool> {
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd as _;

            // SAFETY: both descriptors remain open for the ioctl; the
            // destination is this unpublished regular file and FICLONE
            // takes the source descriptor as its third argument.
            let result = unsafe {
                libc::ioctl(
                    self.file.as_raw_fd(),
                    libc::FICLONE as libc::c_ulong,
                    source_file.as_raw_fd(),
                )
            };
            if result == 0 {
                return Ok(true);
            }
            let error = io::Error::last_os_error();
            if !copy_on_write_unavailable(&error) {
                return Err(error.into());
            }
            self.file.set_len(0)?;
            self.file.seek(std::io::SeekFrom::Start(0))?;
            Ok(false)
        }

        #[cfg(target_os = "macos")]
        {
            let _destination_mutation = self.directory.publication()?;
            self.check_name()?;
            self.directory.remove(&self.temporary)?;
            let clone_path = self
                .directory
                .path
                .join(OsStr::from_bytes(self.temporary.as_bytes()));
            // SAFETY: the source descriptor and destination directory stay
            // open; the single-component destination is pinned. fclonefileat
            // creates an independent copy-on-write file, not a hard link.
            let result = unsafe {
                libc::fclonefileat(
                    source_file.as_raw_fd(),
                    self.directory.file.as_raw_fd(),
                    self.temporary.as_ptr(),
                    0,
                )
            };
            if result != 0 {
                let error = io::Error::last_os_error();
                if copy_on_write_unavailable(&error) {
                    return Ok(false);
                }
                return Err(error.into());
            }
            let cloned_file =
                self.directory
                    .open_component(&self.temporary, libc::O_RDWR, &clone_path)?;
            validate_metadata(&cloned_file.metadata()?, &clone_path, false)?;
            self.file = cloned_file;
            Ok(true)
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = source_file;
            Ok(false)
        }
    }

    pub(super) fn lease(&self) -> Result<File> {
        let file = self.file.try_clone()?;
        if !fs4::fs_std::FileExt::try_lock_shared(&file)? {
            return Err(io::Error::new(io::ErrorKind::WouldBlock, "cache payload is busy").into());
        }
        // Payload clones intentionally share this flock: rename and closing
        // the writer retain protection until the reservation is released.
        Ok(file)
    }

    #[cfg(all(feature = "remote-client", feature = "local-cache"))]
    pub(super) fn into_unlinked_file(mut self) -> Result<File> {
        let file = self.file.try_clone()?;
        let _mutation = self.directory.publication()?;
        self.check_name()?;
        self.directory.remove(&self.temporary)?;
        // No pathname may outlive this unpublished stream. Closing its
        // final descriptor also reclaims bytes after cancellation or exit.
        self.published = true;
        Ok(file)
    }

    pub(super) fn commit(mut self) -> Result<()> {
        let _mutation = self.directory.publication()?;
        self.check_name()?;
        self.file.sync_all()?;
        // SAFETY: both single-component names are relative to the same
        // live directory descriptor. renameat replaces the leaf itself,
        // even if a competing process changed it into a symlink.
        let result = unsafe {
            libc::renameat(
                self.directory.file.as_raw_fd(),
                self.temporary.as_ptr(),
                self.directory.file.as_raw_fd(),
                self.destination.as_ptr(),
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error().into());
        }
        self.published = true;
        // Keep recovery authority until rename reaches the captured parent.
        // A failed flush must leave the journal available to the caller.
        self.directory.file.sync_all()?;
        Ok(())
    }
}

impl Drop for TemporaryFile {
    fn drop(&mut self) {
        if !self.published {
            let result = (|| -> Result<()> {
                let _mutation = self.directory.mutation()?;
                self.check_name()?;
                self.directory.remove(&self.temporary)?;
                Ok(())
            })();
            if let Err(error) = result
                && !matches!(&error, CacheError::Io(error) if error.kind() == io::ErrorKind::NotFound)
            {
                tracing::warn!(operation = "release-temporary", %error, "cache temporary retained");
            }
        }
    }
}

#[cfg(test)]
mod tests;
