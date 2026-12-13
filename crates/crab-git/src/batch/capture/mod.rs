use super::*;
use crate::incoming_pack::{ScratchSpace, scratch::ScratchFile};
use std::io::SeekFrom;
use std::ops::Range;

mod checkout;
pub use checkout::{Checkout, CheckoutEol, copy_local_checkout};

const BLOCK_BYTES: usize = 1024 * 1024;

/// Verified immutable bytes owned by an admitted anonymous file.
///
/// Later ranges authenticate copied blocks against the complete Git identity
/// verified at capture. Retain the scratch admission until this owner drops;
/// callers serialize access and supervise cancellation and delivery.
pub struct CapturedBlob {
    oid: String,
    file: ScratchFile,
    blocks: Vec<blake3::Hash>,
    size: u64,
    origin: Origin,
}

pub(super) struct Origin {
    path: PathBuf,
    metadata: std::fs::Metadata,
}

impl Origin {
    pub(super) fn new(path: &Path, file: &File) -> io::Result<Self> {
        Ok(Self {
            path: path.to_owned(),
            metadata: file.metadata()?,
        })
    }

    fn unchanged(&self) -> io::Result<bool> {
        let current = match self.path.metadata() {
            Ok(current) => current,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        let same = current.is_file()
            && current.len() == self.metadata.len()
            && current.modified().ok() == self.metadata.modified().ok()
            && current.created().ok() == self.metadata.created().ok();
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Ok(same
                && current.dev() == self.metadata.dev()
                && current.ino() == self.metadata.ino()
                && current.ctime() == self.metadata.ctime()
                && current.ctime_nsec() == self.metadata.ctime_nsec())
        }
        #[cfg(not(unix))]
        Ok(same)
    }
}

/// Copy a local loose or packed blob through the canonical identity verifier.
///
/// Only local absence returns false; found corruption and I/O errors propagate.
/// Output is untrusted until success. Scratch is created only for delta decoding.
pub fn copy_local_blob(
    objects: &Path,
    oid: &str,
    size: u64,
    output: &mut impl Write,
    scratch: impl FnOnce() -> io::Result<ScratchSpace>,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<bool> {
    copy_observed(objects, oid, size, output, scratch, cancelled).map(|origin| origin.is_some())
}

fn copy_observed(
    objects: &Path,
    oid: &str,
    size: u64,
    output: &mut impl Write,
    scratch: impl FnOnce() -> io::Result<ScratchSpace>,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<Option<Origin>> {
    if let Some((file, path)) = open_loose_at(objects, oid, cancelled)? {
        let origin = Origin::new(&path, &file)?;
        copy_loose_blob(file, oid, size, output, cancelled)?;
        return Ok(Some(origin));
    }
    packed::copy_observed(objects, oid, size, output, scratch, cancelled)
}

/// Capture a complete local blob with one Git checksum and bounded block proofs.
///
/// Scratch admission precedes every growth, including delta bases/programs.
/// Only absence returns None. Failure drops the anonymous file and its charge.
pub fn capture_blob(
    objects: &Path,
    oid: &str,
    size: u64,
    scratch: &ScratchSpace,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<Option<CapturedBlob>> {
    let mut file = scratch.anonymous_file()?;
    // Admit the known full capture before allocating proof storage or decoding
    // any delta base. All writers share this reservation until the file closes.
    file.reserve(size)?;
    let count = usize::try_from(size.div_ceil(BLOCK_BYTES as u64)).map_err(io::Error::other)?;
    let mut blocks = Vec::new();
    blocks.try_reserve_exact(count).map_err(io::Error::other)?;
    let mut output = Capture {
        file,
        blocks,
        block: blake3::Hasher::new(),
        block_bytes: 0,
    };
    let Some(origin) = copy_observed(
        objects,
        oid,
        size,
        &mut output,
        || Ok(scratch.clone()),
        cancelled,
    )?
    else {
        return Ok(None);
    };
    if output.block_bytes != 0 {
        output.blocks.push(output.block.finalize());
    }
    check_cancelled(cancelled)?;
    Ok(Some(CapturedBlob {
        oid: oid.to_owned(),
        file: output.file,
        blocks: output.blocks,
        size,
        origin,
    }))
}

struct Capture {
    file: ScratchFile,
    blocks: Vec<blake3::Hash>,
    block: blake3::Hasher,
    block_bytes: usize,
}

impl Write for Capture {
    fn write(&mut self, mut bytes: &[u8]) -> io::Result<usize> {
        self.file.write_all(bytes)?;
        let length = bytes.len();
        while !bytes.is_empty() {
            let count = bytes.len().min(BLOCK_BYTES - self.block_bytes);
            self.block.update(&bytes[..count]);
            self.block_bytes += count;
            bytes = &bytes[count..];
            if self.block_bytes == BLOCK_BYTES {
                self.blocks.push(self.block.finalize());
                self.block.reset();
                self.block_bytes = 0;
            }
        }
        Ok(length)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl CapturedBlob {
    /// Invalidate a capture when its observed physical source changes.
    ///
    /// Metadata can reject reuse but never authenticates returned bytes. Each
    /// returned block must still match the verified anonymous capture's proof.
    pub fn source_unchanged(&self) -> io::Result<bool> {
        self.origin.unchanged()
    }

    /// Copy authenticated selected bytes without reconstructing the Git object.
    ///
    /// The range must lie within the captured size. Reject changed/truncated
    /// owned bytes and cancellation; discard output on any returned error.
    pub fn copy_range(
        &mut self,
        range: Range<u64>,
        output: &mut impl Write,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<()> {
        check_cancelled(cancelled)?;
        if range.start > range.end || range.end > self.size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Git capture range exceeds its size",
            ));
        }
        if self.file.metadata()?.len() != self.size {
            return Err(invalid("Git capture differs from verified size"));
        }
        if range.is_empty() {
            return check_cancelled(cancelled);
        }
        let mut buffer = vec![0; BLOCK_BYTES];
        let mut offset = range.start / BLOCK_BYTES as u64 * BLOCK_BYTES as u64;
        self.file.seek(SeekFrom::Start(offset))?;
        while offset < range.end {
            let length = (self.size - offset).min(BLOCK_BYTES as u64) as usize;
            let mut read = 0;
            while read < length {
                check_cancelled(cancelled)?;
                let count = self.file.read(&mut buffer[read..length])?;
                if count == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "incomplete Git capture",
                    ));
                }
                read += count;
            }
            if self.blocks.get((offset / BLOCK_BYTES as u64) as usize)
                != Some(&blake3::hash(&buffer[..length]))
            {
                return Err(invalid("Git capture block checksum differs"));
            }
            let from = range.start.saturating_sub(offset) as usize;
            let to = (range.end - offset).min(length as u64) as usize;
            output.write_all(&buffer[from..to])?;
            offset += length as u64;
        }
        check_cancelled(cancelled)
    }
}

#[cfg(test)]
mod tests;
