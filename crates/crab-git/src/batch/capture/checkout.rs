use super::*;
use std::io::{BufRead, BufReader, BufWriter};

/// Checkout line-ending behavior after Git resolves attributes and configuration.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CheckoutEol {
    /// Keep the input's line endings.
    #[default]
    Preserve,
    /// Expand bare LF while preserving existing CRLF.
    CrLf,
    /// Expand only complete bodies that meet Git's automatic text rules.
    AutoCrLf,
}

/// Built-in checkout conversions over a verified raw blob.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Checkout {
    /// Resolved checkout line-ending policy.
    pub eol: CheckoutEol,
    /// Expand Git identifiers using the captured raw object's identity.
    pub ident: bool,
}

/// Copy verified local checkout bytes without capturing linear conversions.
///
/// Linear EOL conversion streams through the raw identity verifier. Ident and
/// automatic text rules use an authenticated seekable capture. Only absence
/// returns false; discard output on error and retain joined publication ownership.
pub fn copy_local_checkout(
    objects: &Path,
    oid: &str,
    size: u64,
    output: &mut impl Write,
    checkout: Checkout,
    scratch: impl FnOnce() -> io::Result<ScratchSpace>,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<bool> {
    if checkout == Checkout::default() {
        return copy_local_blob(objects, oid, size, output, scratch, cancelled);
    }
    if checkout.ident || checkout.eol == CheckoutEol::AutoCrLf {
        let scratch = scratch()?;
        let Some(mut captured) = capture_blob(objects, oid, size, &scratch, cancelled)? else {
            return Ok(false);
        };
        captured.copy_checkout(checkout, output, cancelled)?;
        return Ok(true);
    }
    // Forced EOL needs no global scan or replay. Authenticate the same input
    // while writing converted temporary bytes; full EOF still gates publication.
    let mut buffered = BufWriter::with_capacity(64 * 1024, output);
    let mut converted = LineEndings {
        output: &mut buffered,
        crlf: true,
        previous_cr: false,
    };
    let found = copy_local_blob(objects, oid, size, &mut converted, scratch, cancelled)?;
    buffered.flush()?;
    check_cancelled(cancelled)?;
    Ok(found)
}

impl CapturedBlob {
    fn copy_checkout(
        &mut self,
        checkout: Checkout,
        output: &mut impl Write,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<()> {
        // Empty captures still authenticate their owned file length.
        self.copy_range(0..0, &mut io::sink(), cancelled)?;
        let oid = self.oid.clone();
        let mut input = BufReader::with_capacity(64 * 1024, Reader::new(self, cancelled)?);
        let ident = checkout.ident.then_some(oid.as_str());
        let crlf = match checkout.eol {
            CheckoutEol::Preserve => false,
            CheckoutEol::CrLf => true,
            CheckoutEol::AutoCrLf => {
                let mut stats = Stats::default();
                copy_ident(&mut input, &mut stats, ident, cancelled)?;
                input.rewind()?;
                stats.convert()
            }
        };
        let mut buffered = BufWriter::with_capacity(64 * 1024, output);
        let mut converted = LineEndings {
            output: &mut buffered,
            crlf,
            previous_cr: false,
        };
        copy_ident(&mut input, &mut converted, ident, cancelled)?;
        buffered.flush()?;
        check_cancelled(cancelled)
    }
}

struct Reader<'a> {
    blob: &'a mut CapturedBlob,
    cancelled: &'a dyn Fn() -> bool,
    position: u64,
    block: Option<u64>,
    bytes: Vec<u8>,
}

impl<'a> Reader<'a> {
    fn new(blob: &'a mut CapturedBlob, cancelled: &'a dyn Fn() -> bool) -> io::Result<Self> {
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(BLOCK_BYTES)
            .map_err(io::Error::other)?;
        Ok(Self {
            blob,
            cancelled,
            position: 0,
            block: None,
            bytes,
        })
    }
}

impl Read for Reader<'_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        check_cancelled(self.cancelled)?;
        if output.is_empty() || self.position == self.blob.size {
            return Ok(0);
        }
        let block = self.position / BLOCK_BYTES as u64;
        if self.block != Some(block) {
            self.bytes.clear();
            let start = block * BLOCK_BYTES as u64;
            let end = self.blob.size.min(start + BLOCK_BYTES as u64);
            self.blob
                .copy_range(start..end, &mut self.bytes, self.cancelled)?;
            self.block = Some(block);
        }
        let offset = (self.position % BLOCK_BYTES as u64) as usize;
        let count = output.len().min(self.bytes.len() - offset);
        output[..count].copy_from_slice(&self.bytes[offset..offset + count]);
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for Reader<'_> {
    fn seek(&mut self, offset: SeekFrom) -> io::Result<u64> {
        let position = match offset {
            SeekFrom::Start(position) => Some(position),
            SeekFrom::Current(offset) => self.position.checked_add_signed(offset),
            SeekFrom::End(offset) => self.blob.size.checked_add_signed(offset),
        }
        .filter(|position| *position <= self.blob.size)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "checkout seek exceeds captured blob",
            )
        })?;
        self.position = position;
        Ok(position)
    }
}

fn copy_ident(
    input: &mut (impl BufRead + Seek),
    output: &mut impl Write,
    oid: Option<&str>,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<()> {
    let Some(oid) = oid else {
        loop {
            // io::copy retries Interrupted; cancellation must leave this owner
            // immediately instead of retrying an explicitly interrupted reader.
            check_cancelled(cancelled)?;
            let bytes = input.fill_buf()?;
            if bytes.is_empty() {
                return Ok(());
            }
            output.write_all(bytes)?;
            let count = bytes.len();
            input.consume(count);
        }
    };
    while copy_to_dollar(input, output, cancelled)? {
        output.write_all(b"$")?;
        let start = input.stream_position()?;
        let mut prefix = [0; 3];
        let mut count = 0;
        while count < prefix.len() {
            let read = input.read(&mut prefix[count..])?;
            if read == 0 {
                break;
            }
            count += read;
        }
        let substitute = count == 3 && prefix == *b"Id$"
            || count == 3 && prefix == *b"Id:" && expanded_ident(input, cancelled)?;
        if substitute {
            write!(output, "Id: {oid} $")?;
        } else {
            // A candidate may span an arbitrary number of bytes. Replay from
            // the owned seekable capture instead of retaining its whole text.
            input.seek(SeekFrom::Start(start))?;
        }
    }
    Ok(())
}

fn copy_to_dollar(
    input: &mut impl BufRead,
    output: &mut impl Write,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<bool> {
    loop {
        check_cancelled(cancelled)?;
        let bytes = input.fill_buf()?;
        if bytes.is_empty() {
            return Ok(false);
        }
        let position = bytes.iter().position(|byte| *byte == b'$');
        let count = position.unwrap_or(bytes.len());
        output.write_all(&bytes[..count])?;
        input.consume(count + usize::from(position.is_some()));
        if position.is_some() {
            return Ok(true);
        }
    }
}

fn expanded_ident(input: &mut impl BufRead, cancelled: &dyn Fn() -> bool) -> io::Result<bool> {
    let mut offset = 0;
    let mut space = false;
    loop {
        check_cancelled(cancelled)?;
        let bytes = input.fill_buf()?;
        if bytes.is_empty() {
            return Ok(false);
        }
        for (index, byte) in bytes.iter().copied().enumerate() {
            if byte == b'$' {
                input.consume(index + 1);
                return Ok(true);
            }
            if byte == b'\n' || space {
                return Ok(false);
            }
            // Git ignores the first byte after ':' and permits a final space.
            space = offset > 0 && byte == b' ';
            offset += 1;
        }
        let count = bytes.len();
        input.consume(count);
    }
}

#[derive(Default)]
struct Stats {
    printable: u64,
    nonprintable: u64,
    nul: bool,
    crlf: bool,
    lone_cr: bool,
    lone_lf: bool,
    previous_cr: bool,
    last: Option<u8>,
}

impl Stats {
    fn convert(&self) -> bool {
        let nonprintable = self.nonprintable - u64::from(self.last == Some(0x1a));
        self.lone_lf
            && !self.crlf
            && !self.lone_cr
            && !self.previous_cr
            && !self.nul
            && (self.printable >> 7) >= nonprintable
    }
}

impl Write for Stats {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        for byte in bytes.iter().copied() {
            self.last = Some(byte);
            if self.previous_cr {
                self.previous_cr = false;
                if byte == b'\n' {
                    self.crlf = true;
                    continue;
                }
                self.lone_cr = true;
            }
            match byte {
                b'\r' => self.previous_cr = true,
                b'\n' => self.lone_lf = true,
                0 => {
                    self.nul = true;
                    self.nonprintable += 1;
                }
                8 | b'\t' | 27 | 12 => self.printable += 1,
                1..=31 | 127 => self.nonprintable += 1,
                _ => self.printable += 1,
            }
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct LineEndings<W> {
    output: W,
    crlf: bool,
    previous_cr: bool,
}

impl<W: Write> Write for LineEndings<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if !self.crlf {
            return self.output.write(bytes);
        }
        let mut start = 0;
        for (index, byte) in bytes.iter().copied().enumerate() {
            if byte == b'\n' && !self.previous_cr {
                self.output.write_all(&bytes[start..index])?;
                self.output.write_all(b"\r\n")?;
                start = index + 1;
            }
            self.previous_cr = byte == b'\r';
        }
        self.output.write_all(&bytes[start..])?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}

#[cfg(test)]
#[path = "checkout_tests.rs"]
mod tests;
