//! Bounded streaming construction of self-contained Git packs.

use std::io::{self, Read, Write};

use gix_object::Kind;

/// Failures constructing a private pack; callers discard output after any error.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("pack construction I/O failed")]
    Io(#[from] io::Error),
    #[error("pack checksum rejected")]
    Hash(#[from] gix_hash::hasher::Error),
    #[error("pack exceeds its output byte limit")]
    Limit,
    #[error("pack construction cancelled")]
    Cancelled,
    #[error("pack object count exceeds the Git format")]
    ObjectCount,
    #[error("object contains more bytes than its declared size")]
    ObjectSize,
    #[error("base pack header, length or checksum is invalid")]
    BasePack,
}

struct Output<W> {
    writer: W,
    hash: gix_hash::Hasher,
    written: u64,
    maximum: u64,
    limit_hit: bool,
}

impl<W: Write> Write for Output<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() as u64 > self.maximum.saturating_sub(self.written) {
            self.limit_hit = true;
            return Err(io::Error::other("pack output byte limit"));
        }
        let written = self.writer.write(bytes)?;
        self.hash.update(&bytes[..written]);
        self.written += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

/// Stream full Git objects into a checksummed pack without retaining compressed output.
///
/// Each input provides kind, exact byte length and a reader ending at that length.
/// The output limit includes headers and the trailer. Cancellation is checked
/// between 64 KiB input chunks; callers provide I/O deadlines and discard partial
/// output on any error. Call on a blocking worker and keep output private until
/// success. Input ownership, graph validation and publication remain with callers.
pub fn write_pack<W, R, I, C>(
    writer: W,
    objects: I,
    maximum: u64,
    cancelled: C,
) -> Result<(), Error>
where
    W: Write,
    R: Read,
    I: ExactSizeIterator<Item = io::Result<(Kind, u64, R)>>,
    C: Fn() -> bool,
{
    write(writer, None, objects, maximum, cancelled)
}

/// Append full objects to the entries of a self-contained SHA-1 Git pack.
///
/// The base reader starts at its header and has the given complete length.
/// Base entries keep their positions so offset deltas remain valid. The base
/// envelope and checksum are verified while copying. The caller supplies a
/// structurally verified base pack and discards output on error.
pub fn append_objects<W, R, I, C>(
    writer: W,
    base: &mut impl Read,
    base_size: u64,
    objects: I,
    maximum: u64,
    cancelled: C,
) -> Result<(), Error>
where
    W: Write,
    R: Read,
    I: ExactSizeIterator<Item = io::Result<(Kind, u64, R)>>,
    C: Fn() -> bool,
{
    write(writer, Some((base, base_size)), objects, maximum, cancelled)
}

fn write<W, R, I, C>(
    writer: W,
    base: Option<(&mut dyn Read, u64)>,
    objects: I,
    maximum: u64,
    cancelled: C,
) -> Result<(), Error>
where
    W: Write,
    R: Read,
    I: ExactSizeIterator<Item = io::Result<(Kind, u64, R)>>,
    C: Fn() -> bool,
{
    let count = u32::try_from(objects.len()).map_err(|_| Error::ObjectCount)?;
    let mut output = Output {
        writer,
        hash: gix_hash::hasher(gix_hash::Kind::Sha1),
        written: 0,
        maximum,
        limit_hit: false,
    };
    let result = (|| {
        check(&cancelled)?;
        let mut buffer = [0; 64 * 1024];
        if let Some((base, size)) = base {
            copy_base(&mut output, base, size, count, &mut buffer, &cancelled)?;
        } else {
            output.write_all(b"PACK\0\0\0\x02")?;
            output.write_all(&count.to_be_bytes())?;
        }
        write_entries(&mut output, objects, &mut buffer, &cancelled)?;
        check(&cancelled)?;
        let checksum = output.hash.clone().try_finalize()?;
        output.write_all(checksum.as_bytes())?;
        output.flush()?;
        Ok(())
    })();
    // Only our own budget rejection sets this flag. Backend I/O errors retain
    // their original source even when they occur near the configured boundary.
    if output.limit_hit {
        Err(Error::Limit)
    } else {
        result
    }
}

fn write_entries<R: Read>(
    output: &mut impl Write,
    objects: impl Iterator<Item = io::Result<(Kind, u64, R)>>,
    buffer: &mut [u8],
    cancelled: &impl Fn() -> bool,
) -> Result<(), Error> {
    for object in objects {
        check(cancelled)?;
        let (kind, size, mut reader) = object?;
        let header = match kind {
            Kind::Commit => gix_pack::data::entry::Header::Commit,
            Kind::Tree => gix_pack::data::entry::Header::Tree,
            Kind::Blob => gix_pack::data::entry::Header::Blob,
            Kind::Tag => gix_pack::data::entry::Header::Tag,
        };
        header.write_to(size, &mut *output)?;
        let mut encoder =
            flate2::write::ZlibEncoder::new(&mut *output, flate2::Compression::default());
        let mut remaining = size;
        while remaining != 0 {
            check(cancelled)?;
            let length = remaining.min(buffer.len() as u64) as usize;
            reader.read_exact(&mut buffer[..length])?;
            encoder.write_all(&buffer[..length])?;
            remaining -= length as u64;
        }
        check(cancelled)?;
        match reader.read_exact(&mut buffer[..1]) {
            Ok(()) => return Err(Error::ObjectSize),
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {}
            Err(error) => return Err(error.into()),
        }
        encoder.finish()?;
    }
    Ok(())
}

/// Encode independent full entries in order using up to four bounded groups.
///
/// Accepts in-memory objects only. Each worker may buffer up to `maximum`
/// bytes. The complete pack, including the trailer, must fit that same limit.
/// Call from a blocking worker. Small inputs use the serial streaming writer.
pub fn pack_slices(
    objects: &[(Kind, &[u8])],
    maximum: u64,
    cancelled: impl Fn() -> bool + Sync,
) -> Result<Vec<u8>, Error> {
    fn entries<'a>(
        group: &'a [(Kind, &'a [u8])],
    ) -> impl ExactSizeIterator<Item = io::Result<(Kind, u64, &'a [u8])>> {
        group
            .iter()
            .map(|&(kind, bytes)| Ok((kind, bytes.len() as u64, bytes)))
    }
    let count = u32::try_from(objects.len()).map_err(|_| Error::ObjectCount)?;
    let total = objects
        .iter()
        .fold(0usize, |sum, (_, data)| sum.saturating_add(data.len()));
    let mut pack = Vec::new();
    if total < 2 * 1024 * 1024 || objects.len() < 2 {
        write_pack(&mut pack, entries(objects), maximum, cancelled)?;
        return Ok(pack);
    }
    // Split by input bytes, never inside an entry. Independent compressors
    // produce the same bytes as the serial writer, even for uneven blobs.
    let threshold = total.div_ceil(4);
    let mut groups = Vec::new();
    let mut start = 0;
    let mut size = 0usize;
    for (i, (_, data)) in objects.iter().enumerate() {
        size = size.saturating_add(data.len());
        // Keep trailing empty objects in the final group.
        if (size >= threshold && groups.len() < 3) || i + 1 == objects.len() {
            groups.push(&objects[start..=i]);
            start = i + 1;
            size = 0;
        }
    }
    if maximum < 32 {
        return Err(Error::Limit);
    }
    pack.extend_from_slice(b"PACK\0\0\0\x02");
    pack.extend_from_slice(&count.to_be_bytes());
    let encode = |group: &[(Kind, &[u8])]| {
        let mut output = Output {
            writer: Vec::new(),
            hash: gix_hash::hasher(gix_hash::Kind::Sha1),
            written: 0,
            maximum: maximum - 32,
            limit_hit: false,
        };
        let result = write_entries(&mut output, entries(group), &mut [0; 64 * 1024], &cancelled);
        if output.limit_hit {
            return Err(Error::Limit);
        }
        result?;
        Ok(output.writer)
    };
    std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for group in &groups[1..] {
            workers.push(std::thread::Builder::new().spawn_scoped(scope, || encode(group))?);
        }
        let mut append = |chunk: Vec<u8>| {
            if chunk.len() as u64 > maximum - 20 - pack.len() as u64 {
                return Err(Error::Limit);
            }
            pack.extend_from_slice(&chunk);
            Ok(())
        };
        append(encode(groups[0])?)?;
        for worker in workers {
            append(
                worker
                    .join()
                    .map_err(|_| io::Error::other("pack encoder panicked"))??,
            )?;
        }
        Ok::<_, Error>(())
    })?;
    check(&cancelled)?;
    let mut hash = gix_hash::hasher(gix_hash::Kind::Sha1);
    hash.update(&pack);
    pack.extend_from_slice(hash.try_finalize()?.as_bytes());
    Ok(pack)
}

fn copy_base(
    output: &mut impl Write,
    base: &mut dyn Read,
    size: u64,
    additional: u32,
    buffer: &mut [u8],
    cancelled: &impl Fn() -> bool,
) -> Result<(), Error> {
    let payload_size = size.checked_sub(12 + 20).ok_or(Error::BasePack)?;
    let mut header = [0; 12];
    base.read_exact(&mut header)?;
    if &header[..4] != b"PACK" || !matches!(header[4..8], [0, 0, 0, 2 | 3]) {
        return Err(Error::BasePack);
    }
    let old_count = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
    let count = old_count
        .checked_add(additional)
        .ok_or(Error::ObjectCount)?;
    let mut hash = gix_hash::hasher(gix_hash::Kind::Sha1);
    hash.update(&header);
    output.write_all(&header[..8])?;
    output.write_all(&count.to_be_bytes())?;
    for offset in (0..payload_size).step_by(buffer.len()) {
        check(cancelled)?;
        let remaining = (payload_size - offset).min(buffer.len() as u64) as usize;
        let bytes = &mut buffer[..remaining];
        base.read_exact(bytes)?;
        hash.update(bytes);
        output.write_all(bytes)?;
    }
    let mut checksum = [0; 20];
    base.read_exact(&mut checksum)?;
    if hash.try_finalize()?.as_bytes() != checksum || base.read(&mut buffer[..1])? != 0 {
        return Err(Error::BasePack);
    }
    Ok(())
}

fn check(cancelled: &impl Fn() -> bool) -> Result<(), Error> {
    if cancelled() {
        return Err(Error::Cancelled);
    }
    Ok(())
}

#[cfg(test)]
#[path = "pack_writer_tests.rs"]
mod tests;
