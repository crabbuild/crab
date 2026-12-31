use super::{Compression, SOURCE_LIMIT};
use std::io::{BufRead, BufReader, Read};

/// Decompressed bytes left for one Split. Readers wrap the stop in their own
/// error types, so callers ask `check` for the cause after a read.
pub struct Budget {
    remaining: u64,
    exceeded: bool,
}

impl Budget {
    pub fn new(bytes: u64) -> Self {
        Self {
            remaining: bytes,
            exceeded: false,
        }
    }

    pub fn check(&self) -> Result<(), &'static str> {
        if self.exceeded {
            return Err(SOURCE_LIMIT);
        }
        Ok(())
    }
}

/// Opens one staged Data_File, decompressing it as its suffix declares and
/// charging the decompressed bytes to `budget`.
pub fn open(
    file: std::fs::File,
    compression: Compression,
    budget: &mut Budget,
) -> std::io::Result<impl BufRead + '_> {
    let file = BufReader::new(file);
    // Multi-member decoders match Python `gzip` and `bz2`, which read
    // concatenated streams; `zstd` decodes every frame by default.
    let inner: Box<dyn Read> = match compression {
        Compression::None => Box::new(file),
        Compression::Gzip => Box::new(flate2::bufread::MultiGzDecoder::new(file)),
        Compression::Zstd => Box::new(zstd::Decoder::with_buffer(file)?),
        Compression::Bzip2 => Box::new(bzip2::bufread::MultiBzDecoder::new(file)),
    };
    Ok(BufReader::new(Limited { inner, budget }))
}

struct Limited<'a> {
    inner: Box<dyn Read>,
    budget: &'a mut Budget,
}

impl Read for Limited<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        // Ask for at most one byte past the budget, so a decompression bomb
        // stops at the limit instead of expanding into memory or disk.
        let wanted = usize::try_from(self.budget.remaining.saturating_add(1))
            .map_or(buffer.len(), |limit| limit.min(buffer.len()));
        let read = self.inner.read(&mut buffer[..wanted])?;
        let Some(remaining) = self.budget.remaining.checked_sub(read as u64) else {
            self.budget.exceeded = true;
            return Err(std::io::Error::other(SOURCE_LIMIT));
        };
        self.budget.remaining = remaining;
        Ok(read)
    }
}
