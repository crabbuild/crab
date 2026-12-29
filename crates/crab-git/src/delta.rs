//! Git delta encoding, and bounded decoding shared by remote reads and incoming packs.

use std::io::{self, Read, Seek, SeekFrom, Write};

/// Length of the blocks that [`encode`] looks up in its base. A copy instruction for
/// fewer bytes saves little.
const BLOCK: usize = 16;

/// Structural failures in Git delta instructions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum DeltaCorruption {
    /// Size header is absent, truncated, overflowing, or not addressable.
    #[error("invalid delta size header")]
    SizeHeader,
    /// Delta declared a base size different from the supplied base.
    #[error("declared base size does not match the base object")]
    BaseSizeMismatch,
    /// Copy offset or length overflows addressable memory.
    #[error("copy range overflows")]
    CopyOverflow,
    /// Copy command reads beyond the base object.
    #[error("copy range exceeds the base object")]
    CopyOutOfBounds,
    /// Zero is a reserved delta command.
    #[error("delta command zero is reserved")]
    ReservedCommand,
    /// Insert command length overflows addressable memory.
    #[error("insert range overflows")]
    InsertOverflow,
    /// Delta instruction bytes are truncated.
    #[error("delta instruction is truncated")]
    InstructionTruncated,
    /// Reconstructed output exceeds or disagrees with its declaration.
    #[error("reconstructed size does not match the delta declaration")]
    ResultSizeMismatch,
}

/// Structural, allocation, limit or cancellation failure in a delta program.
#[derive(Debug, thiserror::Error)]
pub enum DeltaError {
    #[error(transparent)]
    Invalid(#[from] DeltaCorruption),
    #[error("delta result {actual} exceeds limit {maximum}")]
    ResultTooLarge { actual: usize, maximum: usize },
    #[error("cannot allocate {requested} delta bytes")]
    Allocation {
        requested: usize,
        #[source]
        source: std::collections::TryReserveError,
    },
    #[error("delta I/O failed")]
    Io(#[from] io::Error),
    #[error("delta operation cancelled")]
    Cancelled,
}

/// Parsed and size-bounded Git delta program.
pub struct Delta<'a> {
    pub base_size: usize,
    pub result_size: usize,
    pub instructions: &'a [u8],
}

/// Parses delta size headers and rejects results larger than `maximum` before allocation.
pub fn parse(bytes: &[u8], maximum: usize) -> Result<Delta<'_>, DeltaError> {
    let mut input = io::Cursor::new(bytes);
    let (base_size, result_size) = sizes(&mut input, maximum)?;
    Ok(Delta {
        base_size,
        result_size,
        instructions: &bytes[input.position() as usize..],
    })
}

/// Applies a parsed delta, rejecting invalid ranges, sizes and cancellation.
pub fn apply(
    base: &[u8],
    delta: Delta<'_>,
    cancelled: impl Fn() -> bool,
) -> Result<Vec<u8>, DeltaError> {
    if base.len() != delta.base_size {
        return Err(invalid(DeltaCorruption::BaseSizeMismatch));
    }
    let mut output = Vec::new();
    output
        .try_reserve_exact(delta.result_size)
        .map_err(|source| DeltaError::Allocation {
            requested: delta.result_size,
            source,
        })?;
    let mut input = io::Cursor::new(delta.instructions);
    let append = |instruction: Instruction<'_>| {
        let source = match instruction {
            Instruction::Copy(range) => &base[range],
            Instruction::Insert(bytes) => bytes,
        };
        output.extend_from_slice(source);
        Ok(())
    };
    walk(
        &mut input,
        delta.base_size,
        delta.result_size,
        cancelled,
        append,
    )?;
    Ok(output)
}

/// Describes `target` as changes to `base`, or returns `None` if that saves next to nothing.
///
/// Files and directories mostly change in a few places. So this compares from both ends
/// first, and looks for blocks of the base only between the outermost changes.
#[must_use]
pub fn encode(base: &[u8], target: &[u8]) -> Option<Vec<u8>> {
    // Copy instructions name a position in the base with 32 bits.
    u32::try_from(base.len()).ok()?;
    let start = common_start(base, target);
    let end = common_end(&base[start..], &target[start..]);
    let old = &base[start..base.len() - end];
    let new = &target[start..target.len() - end];

    let mut delta = Vec::new();
    push_size(base.len(), &mut delta);
    push_size(target.len(), &mut delta);
    push_copy(0, start, &mut delta);
    let blocks = Blocks::new(old);
    // What follows `copied` in the target has no instruction yet. The last copy ended
    // at `next` in the base.
    let (mut copied, mut next, mut at) = (0, 0, 0);
    while let Some(block) = new[at..].first_chunk::<BLOCK>() {
        // A change that keeps the length leaves what follows it in place. Asking there
        // first finds the longer of several matches.
        let beside = next + at - copied;
        let is_beside = old[beside.min(old.len())..].starts_with(block);
        let found = if is_beside {
            Some(beside)
        } else {
            blocks.find(block)
        };
        let Some(from) = found else {
            at += 1;
            continue;
        };
        let before = old[..from].iter().rev().zip(new[copied..at].iter().rev());
        let before = before.take_while(|(old, new)| old == new).count();
        let after = common_start(&old[from..], &new[at..]);
        push_insert(&new[copied..at - before], &mut delta);
        push_copy(start + from - before, before + after, &mut delta);
        at += after;
        copied = at;
        next = from + after;
    }
    push_insert(&new[copied..], &mut delta);
    push_copy(base.len() - end, end, &mut delta);
    (delta.len() + BLOCK < target.len()).then_some(delta)
}

/// Where the blocks of a base begin. Of several with the same hash only the first counts,
/// so that no content makes a lookup slow.
struct Blocks<'a> {
    base: &'a [u8],
    starts: Vec<Option<u32>>,
}

impl<'a> Blocks<'a> {
    fn new(base: &'a [u8]) -> Self {
        let (blocks, _) = base.as_chunks::<BLOCK>();
        let mut starts = vec![None; 2 * blocks.len().next_power_of_two()];
        for (index, block) in (0..).zip(blocks) {
            let slot = Self::slot(block, starts.len());
            starts[slot].get_or_insert(index);
        }
        Self { base, starts }
    }

    fn find(&self, block: &[u8; BLOCK]) -> Option<usize> {
        let index = self.starts[Self::slot(block, self.starts.len())]?;
        let start = index as usize * BLOCK;
        self.base[start..].starts_with(block).then_some(start)
    }

    /// Hash a block to one of `slots`, whose number is a power of two above one.
    fn slot(block: &[u8; BLOCK], slots: usize) -> usize {
        // The upper bits of a product with the golden ratio depend on all input bits.
        const GOLDEN: u128 = 0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835;
        let hash = u128::from_le_bytes(*block).wrapping_mul(GOLDEN);
        (hash >> (u128::BITS - slots.trailing_zeros())) as usize
    }
}

fn common_start(left: &[u8], right: &[u8]) -> usize {
    // Most bytes of successive versions are equal. Slices of equal length compare
    // many of them at once.
    let ((left_blocks, _), (right_blocks, _)) = (left.as_chunks::<64>(), right.as_chunks::<64>());
    let blocks = left_blocks.iter().zip(right_blocks);
    let start = 64 * blocks.take_while(|(left, right)| left == right).count();
    let rest = left[start..].iter().zip(&right[start..]);
    start + rest.take_while(|(left, right)| left == right).count()
}

fn common_end(left: &[u8], right: &[u8]) -> usize {
    let blocks = left.rchunks_exact(64).zip(right.rchunks_exact(64));
    let end = 64 * blocks.take_while(|(left, right)| left == right).count();
    let (left, right) = (&left[..left.len() - end], &right[..right.len() - end]);
    let rest = left.iter().rev().zip(right.iter().rev());
    end + rest.take_while(|(left, right)| left == right).count()
}

pub(crate) fn push_size(mut value: usize, delta: &mut Vec<u8>) {
    while value > 0x7f {
        delta.push(value as u8 | 0x80);
        value >>= 7;
    }
    delta.push(value as u8);
}

pub(crate) fn push_insert(bytes: &[u8], delta: &mut Vec<u8>) {
    for bytes in bytes.chunks(0x7f) {
        delta.push(bytes.len() as u8);
        delta.extend_from_slice(bytes);
    }
}

/// Copies a range of the base, whose end must fit 32 bits.
pub(crate) fn push_copy(mut offset: usize, mut size: usize, delta: &mut Vec<u8>) {
    while size > 0 {
        let count = size.min(0x00ff_ffff);
        let command = delta.len();
        delta.push(0x80);
        let offsets = (offset as u32).to_le_bytes();
        let sizes = (count as u32).to_le_bytes();
        for (bit, byte) in offsets.iter().chain(&sizes[..3]).enumerate() {
            if *byte != 0 {
                delta[command] |= 1 << bit;
                delta.push(*byte);
            }
        }
        size -= count;
        offset += count;
    }
}

/// Validates every instruction without allocating the reconstructed object.
pub fn validate(delta: &Delta<'_>, cancelled: impl Fn() -> bool) -> Result<(), DeltaError> {
    let mut input = io::Cursor::new(delta.instructions);
    walk(
        &mut input,
        delta.base_size,
        delta.result_size,
        cancelled,
        |_| Ok(()),
    )
}

/// Copy a complete delta program using a seekable base and fixed-size buffers.
///
/// The caller supplies the exact base size, admits output growth and discards
/// output after failure. This validates instructions and lengths, not Git identity.
/// Callers supervise blocked I/O and verify the final object checksum separately.
pub fn copy(
    mut input: impl Read,
    base: &mut (impl Read + Seek),
    base_size: usize,
    output: &mut impl Write,
    maximum: usize,
    cancelled: &dyn Fn() -> bool,
) -> Result<usize, DeltaError> {
    check_cancelled(cancelled)?;
    let (declared_base, result_size) = sizes(&mut input, maximum)?;
    if declared_base != base_size {
        return Err(invalid(DeltaCorruption::BaseSizeMismatch));
    }
    let mut buffer = [0; 64 * 1024];
    let append = |instruction: Instruction<'_>| {
        match instruction {
            Instruction::Insert(bytes) => output.write_all(bytes)?,
            Instruction::Copy(range) => {
                base.seek(SeekFrom::Start(range.start as u64))?;
                let mut remaining = range.len();
                while remaining != 0 {
                    check_cancelled(cancelled)?;
                    let wanted = remaining.min(buffer.len());
                    let count = base.read(&mut buffer[..wanted])?;
                    if count == 0 {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "delta base is truncated",
                        )
                        .into());
                    }
                    output.write_all(&buffer[..count])?;
                    remaining -= count;
                }
            }
        }
        Ok(())
    };
    walk(&mut input, base_size, result_size, cancelled, append)?;
    check_cancelled(cancelled)?;
    Ok(result_size)
}

enum Instruction<'a> {
    Copy(std::ops::Range<usize>),
    Insert(&'a [u8]),
}

impl Instruction<'_> {
    fn len(&self) -> usize {
        match self {
            Self::Copy(range) => range.len(),
            Self::Insert(bytes) => bytes.len(),
        }
    }
}

fn walk(
    input: &mut impl Read,
    base_size: usize,
    result_size: usize,
    cancelled: impl Fn() -> bool,
    mut append: impl FnMut(Instruction<'_>) -> Result<(), DeltaError>,
) -> Result<(), DeltaError> {
    let mut inserted = [0; 127];
    let mut output_len = 0usize;
    while let Some(command) = byte(input)? {
        check_cancelled(&cancelled)?;
        let instruction = if command & 0x80 != 0 {
            let mut offset = 0u32;
            let mut size = 0u32;
            for (mask, shift) in [(0x01, 0), (0x02, 8), (0x04, 16), (0x08, 24)] {
                if command & mask != 0 {
                    offset |= u32::from(next(input)?) << shift;
                }
            }
            for (mask, shift) in [(0x10, 0), (0x20, 8), (0x40, 16)] {
                if command & mask != 0 {
                    size |= u32::from(next(input)?) << shift;
                }
            }
            // Git encodes a 64 KiB copy with a zero size field.
            if size == 0 {
                size = 0x1_0000;
            }
            let start = offset as usize;
            let end = start
                .checked_add(size as usize)
                .ok_or_else(|| invalid(DeltaCorruption::CopyOverflow))?;
            if end > base_size {
                return Err(invalid(DeltaCorruption::CopyOutOfBounds));
            }
            Instruction::Copy(start..end)
        } else if command == 0 {
            return Err(invalid(DeltaCorruption::ReservedCommand));
        } else {
            let bytes = &mut inserted[..command as usize];
            // Do not let read_exact retry Interrupted indefinitely; cancellation
            // and source failures must reach the joined physical reader owner.
            let mut read = 0;
            while read < bytes.len() {
                check_cancelled(&cancelled)?;
                let count = input.read(&mut bytes[read..])?;
                if count == 0 {
                    return Err(invalid(DeltaCorruption::InstructionTruncated));
                }
                read += count;
            }
            Instruction::Insert(bytes)
        };
        output_len = output_len
            .checked_add(instruction.len())
            .ok_or_else(|| invalid(DeltaCorruption::ResultSizeMismatch))?;
        if output_len > result_size {
            return Err(invalid(DeltaCorruption::ResultSizeMismatch));
        }
        append(instruction)?;
    }
    if output_len != result_size {
        return Err(invalid(DeltaCorruption::ResultSizeMismatch));
    }
    Ok(())
}

pub(crate) fn sizes(input: &mut impl Read, maximum: usize) -> Result<(usize, usize), DeltaError> {
    let base = decode_size(input)?;
    let result = decode_size(input)?;
    if result > maximum {
        return Err(DeltaError::ResultTooLarge {
            actual: result,
            maximum,
        });
    }
    Ok((base, result))
}

fn decode_size(input: &mut impl Read) -> Result<usize, DeltaError> {
    let mut value = 0u64;
    let mut shift = 0;
    loop {
        if shift >= u64::BITS {
            return Err(invalid(DeltaCorruption::SizeHeader));
        }
        let byte = next(input)?;
        let component = u64::from(byte & 0x7f);
        if component > (u64::MAX >> shift) {
            return Err(invalid(DeltaCorruption::SizeHeader));
        }
        value |= component << shift;
        if byte & 0x80 == 0 {
            return usize::try_from(value).map_err(|_| invalid(DeltaCorruption::SizeHeader));
        }
        shift += 7;
    }
}

fn byte(input: &mut impl Read) -> Result<Option<u8>, DeltaError> {
    let mut byte = [0];
    Ok((input.read(&mut byte)? != 0).then_some(byte[0]))
}

fn next(input: &mut impl Read) -> Result<u8, DeltaError> {
    byte(input)?.ok_or_else(|| invalid(DeltaCorruption::InstructionTruncated))
}

fn check_cancelled(cancelled: &dyn Fn() -> bool) -> Result<(), DeltaError> {
    if cancelled() {
        return Err(DeltaError::Cancelled);
    }
    Ok(())
}

fn invalid(reason: DeltaCorruption) -> DeltaError {
    DeltaError::Invalid(reason)
}

#[cfg(test)]
#[path = "delta_tests.rs"]
mod tests;
