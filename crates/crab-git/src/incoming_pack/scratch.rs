use std::{
    fs::File,
    io::{self, Cursor, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

use bytes::Bytes;

/// The largest file of a receive that stays in memory. An ordinary push then
/// creates no files at all, and a receive holds at most a few of these buffers.
const MAX_BUFFERED: u64 = 1024 * 1024;

/// Admission policy for the simultaneously live bytes in one private workspace.
pub trait ScratchAdmission: Send + Sync {
    /// Admit the new total before growth; rejection must retain the prior admission.
    fn resize(&self, bytes: u64) -> Result<(), ScratchError>;
}

/// Failure admitting private Git files before they grow.
#[derive(Debug, thiserror::Error)]
pub enum ScratchError {
    #[error("Git scratch requires {required} bytes, exceeding {capacity} capacity")]
    Capacity { required: u64, capacity: u64 },
    #[error("Git scratch admission failed")]
    Admission(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("Git scratch I/O failed")]
    Io(#[source] io::Error),
    #[error("Git scratch byte count overflowed")]
    Overflow,
    #[error("Git scratch accounting lock was poisoned")]
    Poisoned,
}

impl ScratchAdmission for u64 {
    fn resize(&self, bytes: u64) -> Result<(), ScratchError> {
        if bytes > *self {
            return Err(ScratchError::Capacity {
                required: bytes,
                capacity: *self,
            });
        }
        Ok(())
    }
}

/// Caller-owned volume and admission shared by quarantine and prepared artifacts.
#[derive(Clone)]
pub struct ScratchSpace {
    root: Arc<PathBuf>,
    state: Arc<State>,
    buffered: u64,
}

struct State {
    bytes: Mutex<u64>,
    admission: Box<dyn ScratchAdmission>,
}

impl ScratchSpace {
    /// Bind an existing private directory to its byte-admission owner.
    pub fn new(directory: &Path, admission: impl ScratchAdmission + 'static) -> Self {
        Self {
            root: Arc::new(directory.to_owned()),
            state: Arc::new(State {
                bytes: Mutex::new(0),
                admission: Box::new(admission),
            }),
            buffered: MAX_BUFFERED,
        }
    }

    /// Keep every byte on disk, as a large push does.
    #[cfg(test)]
    pub(crate) fn on_disk(mut self) -> Self {
        self.buffered = 0;
        self
    }

    /// Return the caller-owned parent directory.
    pub fn path(&self) -> &Path {
        &self.root
    }

    pub(crate) fn anonymous_file(&self) -> io::Result<ScratchFile> {
        // tempfile unlinks immediately on Unix and uses DELETE_ON_CLOSE on
        // Windows. Process death cannot strand decoded read bodies on disk.
        let file = tempfile::tempfile_in(self.path()).map_err(scratch_io)?;
        Ok(self
            .directory(self.path(), "")
            .file(Storage::File { file, path: None }))
    }

    // Verification holds only two transient spools under a transfer permit.
    // Charge even buffered bytes, and spill larger inputs to the same volume.
    pub(super) fn verification_directory(&self) -> ScratchDirectory {
        let mut scratch = self.clone();
        scratch.buffered = 16 << 20;
        scratch.directory(self.path(), "crab-verify-")
    }

    pub(super) fn directory(&self, parent: &Path, prefix: &'static str) -> ScratchDirectory {
        ScratchDirectory(Arc::new(Workspace {
            directory: OnceLock::new(),
            parent: parent.to_owned(),
            prefix,
            charge: Charge {
                space: self.clone(),
                bytes: Mutex::new(0),
            },
        }))
    }
}

struct Charge {
    space: ScratchSpace,
    bytes: Mutex<u64>,
}

impl Charge {
    fn add(&self, added: u64) -> io::Result<()> {
        if added == 0 {
            return Ok(());
        }
        let mut held = self
            .bytes
            .lock()
            .map_err(|_| io::Error::other(ScratchError::Poisoned))?;
        let mut total = self
            .space
            .state
            .bytes
            .lock()
            .map_err(|_| io::Error::other(ScratchError::Poisoned))?;
        let next = total
            .checked_add(added)
            .ok_or_else(|| io::Error::other(ScratchError::Overflow))?;
        self.space
            .state
            .admission
            .resize(next)
            .map_err(io::Error::other)?;
        *held += added;
        *total = next;
        Ok(())
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        let held = match self.bytes.get_mut() {
            Ok(held) => *held,
            Err(poisoned) => *poisoned.into_inner(),
        };
        let mut total = match self.space.state.bytes.lock() {
            Ok(total) => total,
            Err(poisoned) => poisoned.into_inner(),
        };
        *total -= held;
        // The owning directory or anonymous file has already closed. A rejected shrink
        // retains the caller's larger reservation until request cleanup.
        if let Err(error) = self.space.state.admission.resize(*total) {
            tracing::warn!(error = ?error, "Git scratch reservation shrink failed");
        }
    }
}

/// A private directory that exists only while it holds a file.
struct Workspace {
    // Files disappear before their charge.
    directory: OnceLock<tempfile::TempDir>,
    parent: PathBuf,
    prefix: &'static str,
    charge: Charge,
}

impl Workspace {
    fn path(&self) -> io::Result<&Path> {
        if let Some(directory) = self.directory.get() {
            return Ok(directory.path());
        }
        let directory = tempfile::Builder::new()
            .prefix(self.prefix)
            .tempdir_in(&self.parent)
            .map_err(scratch_io)?;
        // The directory of a concurrent caller serves both; this one is then removed.
        Ok(self.directory.get_or_init(|| directory).path())
    }
}

/// Owner of private files and of the charge for their bytes.
#[derive(Clone)]
pub(super) struct ScratchDirectory(Arc<Workspace>);

impl std::fmt::Debug for ScratchDirectory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScratchDirectory")
            .field("directory", &self.0.directory)
            .finish_non_exhaustive()
    }
}

impl ScratchDirectory {
    pub(super) fn space(&self) -> &ScratchSpace {
        &self.0.charge.space
    }

    #[cfg(test)]
    pub(super) fn path(&self) -> io::Result<&Path> {
        self.0.path()
    }

    pub(super) fn create(&self, name: &'static str) -> ScratchFile {
        self.file(Storage::Memory {
            bytes: Cursor::default(),
            name,
        })
    }

    fn file(&self, storage: Storage) -> ScratchFile {
        ScratchFile {
            storage,
            workspace: Arc::clone(&self.0),
            position: 0,
            length: 0,
        }
    }
}

enum Storage {
    Memory {
        bytes: Cursor<Vec<u8>>,
        name: &'static str,
    },
    File {
        file: File,
        /// `None` when the file has no name.
        path: Option<PathBuf>,
    },
}

/// Private bytes: those of a receive reach the disk only once they are many.
pub(crate) struct ScratchFile {
    storage: Storage,
    workspace: Arc<Workspace>,
    position: u64,
    length: u64,
}

impl ScratchFile {
    pub(crate) fn reserve(&mut self, bytes: u64) -> io::Result<()> {
        self.workspace
            .charge
            .add(bytes.saturating_sub(self.length))?;
        self.length = self.length.max(bytes);
        Ok(())
    }

    /// Whether no byte was ever written to a disk.
    pub(super) fn is_in_memory(&self) -> bool {
        self.buffered_bytes().is_some()
    }

    pub(super) fn buffered_bytes(&self) -> Option<&[u8]> {
        match &self.storage {
            Storage::Memory { bytes, .. } => Some(bytes.get_ref()),
            Storage::File { .. } => None,
        }
    }

    /// Returns the number of bytes written, which can be less than reserved.
    pub(crate) fn size(&self) -> io::Result<u64> {
        match &self.storage {
            Storage::Memory { bytes, .. } => Ok(bytes.get_ref().len() as u64),
            Storage::File { file, .. } => {
                file.metadata().map(|file| file.len()).map_err(scratch_io)
            }
        }
    }

    /// Ends writing. The directory must outlive the returned body.
    pub(super) fn finish(self) -> io::Result<ScratchBody> {
        match self.storage {
            Storage::Memory { bytes, .. } => Ok(ScratchBody::Memory(bytes.into_inner().into())),
            Storage::File {
                path: Some(path), ..
            } => Ok(ScratchBody::File(path)),
            Storage::File { path: None, .. } => {
                Err(io::Error::other("anonymous Git scratch has no path"))
            }
        }
    }

    fn move_to_disk(&mut self) -> io::Result<()> {
        let Storage::Memory { bytes, name } = &self.storage else {
            return Ok(());
        };
        let path = self.workspace.path()?.join(name);
        let mut file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(scratch_io)?;
        file.write_all(bytes.get_ref()).map_err(scratch_io)?;
        file.seek(SeekFrom::Start(self.position))
            .map_err(scratch_io)?;
        self.storage = Storage::File {
            file,
            path: Some(path),
        };
        Ok(())
    }
}

impl Write for ScratchFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let end = self
            .position
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| io::Error::other(ScratchError::Overflow))?;
        self.reserve(end)?;
        if end > self.workspace.charge.space.buffered {
            self.move_to_disk()?;
        }
        let count = match &mut self.storage {
            Storage::Memory { bytes: held, .. } => held.write(bytes),
            Storage::File { file, .. } => file.write(bytes),
        }
        .map_err(scratch_io)?;
        self.position += count as u64;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.storage {
            Storage::Memory { .. } => Ok(()),
            Storage::File { file, .. } => file.flush().map_err(scratch_io),
        }
    }
}

impl Read for ScratchFile {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let count = match &mut self.storage {
            Storage::Memory { bytes: held, .. } => held.read(bytes),
            Storage::File { file, .. } => file.read(bytes),
        }
        .map_err(scratch_io)?;
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for ScratchFile {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.position = match &mut self.storage {
            Storage::Memory { bytes, .. } => bytes.seek(position),
            Storage::File { file, .. } => file.seek(position),
        }
        .map_err(scratch_io)?;
        Ok(self.position)
    }
}

/// Finished private bytes: in memory while they are few, else in a file that
/// lives as long as their owner.
#[derive(Clone, Debug)]
pub enum ScratchBody {
    Memory(Bytes),
    File(PathBuf),
}

impl ScratchBody {
    /// Reads all bytes. A file blocks the calling thread.
    pub fn read(&self) -> io::Result<Bytes> {
        match self {
            Self::Memory(bytes) => Ok(bytes.clone()),
            Self::File(path) => std::fs::read(path).map(Bytes::from),
        }
    }

    pub(super) fn open(&self) -> io::Result<Box<dyn ScratchReader>> {
        Ok(match self {
            Self::Memory(bytes) => Box::new(Cursor::new(bytes.clone())),
            Self::File(path) => Box::new(File::open(path)?),
        })
    }
}

/// An independent reader of finished private bytes.
pub(super) trait ScratchReader: Read + Seek {}

impl<R: Read + Seek> ScratchReader for R {}

fn scratch_io(source: io::Error) -> io::Error {
    // Distinguish private-file failure from malformed input at the HTTP owner.
    io::Error::other(ScratchError::Io(source))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simultaneous_files_reject_before_growth_and_overwrites_keep_their_charge() {
        for on_disk in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let mut space = ScratchSpace::new(root.path(), 16_u64);
            if on_disk {
                space = space.on_disk();
            }
            let first = space.directory(root.path(), "first-");
            let second = space.directory(root.path(), "second-");
            let mut left = first.create("data");
            let mut right = second.create("data");
            left.write_all(&[1; 8]).unwrap();
            left.rewind().unwrap();
            left.write_all(&[2; 8]).unwrap();
            right.write_all(&[3; 8]).unwrap();
            assert!(right.write_all(&[4]).is_err());
            assert_eq!(right.size().unwrap(), 8);
            drop(right);
            drop(second);
            left.write_all(&[5; 8]).unwrap();
            drop(left);
            drop(first);
            assert_eq!(*space.state.bytes.lock().unwrap(), 0);
            assert_eq!(root.path().read_dir().unwrap().count(), 0);
        }
    }

    #[test]
    fn a_file_that_outgrows_memory_keeps_its_bytes_and_position() {
        let root = tempfile::tempdir().unwrap();
        let space = ScratchSpace::new(root.path(), u64::MAX);
        let directory = space.directory(root.path(), "grown-");
        let mut file = directory.create("data");
        let mut expected = vec![7; MAX_BUFFERED as usize];
        file.write_all(&expected).unwrap();
        assert_eq!(root.path().read_dir().unwrap().count(), 0);

        file.seek(SeekFrom::Start(MAX_BUFFERED - 1)).unwrap();
        file.write_all(&[8; 2]).unwrap();
        assert_eq!(root.path().read_dir().unwrap().count(), 1);
        file.write_all(&[9]).unwrap();
        expected.pop();
        expected.extend_from_slice(&[8, 8, 9]);

        let mut read = Vec::new();
        file.rewind().unwrap();
        file.read_to_end(&mut read).unwrap();
        assert!(read == expected);
        assert!(file.finish().unwrap().read().unwrap() == expected);
        drop(directory);
        assert_eq!(root.path().read_dir().unwrap().count(), 0);
    }

    #[test]
    fn few_bytes_never_reach_the_disk() {
        let root = tempfile::tempdir().unwrap();
        let space = ScratchSpace::new(&root.path().join("missing"), u64::MAX);
        let mut file = space.directory(space.path(), "small-").create("data");
        file.write_all(b"few").unwrap();
        assert_eq!(&file.finish().unwrap().read().unwrap()[..], b"few");
    }
}
