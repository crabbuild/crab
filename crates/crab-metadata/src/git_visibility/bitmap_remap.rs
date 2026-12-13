//! Bounded, shared plans for canonicalizing dense ref membership bitmaps.

use std::ops::Range;

use super::{Result, corrupt};

// Retain at most one three-word descriptor per 64 dictionary entries. Small
// or unordered ranges keep the original per-set-bit mapping path.
const MIN_RUN_BITS: usize = 64;

#[derive(Debug)]
struct Run {
    source: usize,
    target: usize,
    length: usize,
}

pub(super) struct BitmapRemap<'a> {
    ordinals: &'a [u32],
    runs: Vec<Run>,
}

impl<'a> BitmapRemap<'a> {
    pub(super) fn new(ordinals: &'a [u32]) -> Result<Self> {
        if ordinals
            .iter()
            .any(|ordinal| *ordinal as usize >= ordinals.len())
        {
            return Err(corrupt("visibility ordinal remap escapes its dictionary"));
        }
        let mut runs = Vec::new();
        let mut start = 0;
        for end in 1..=ordinals.len() {
            if end == ordinals.len() || ordinals[end - 1].checked_add(1) != Some(ordinals[end]) {
                let length = end - start;
                if length >= MIN_RUN_BITS {
                    runs.push(Run {
                        source: start,
                        target: ordinals[start] as usize,
                        length,
                    });
                }
                start = end;
            }
        }
        Ok(Self { ordinals, runs })
    }

    pub(super) fn ordinals(&self) -> &[u32] {
        self.ordinals
    }

    // The caller validates exact bitmap length and zero dictionary padding.
    // Every target ordinal is checked once when this shared plan is built.
    pub(super) fn apply(&self, bitmap: &[u8]) -> Vec<u8> {
        let mut output = vec![0; bitmap.len()];
        let mut source = 0;
        for run in &self.runs {
            self.remap_individual(bitmap, source..run.source, &mut output);
            or_run(bitmap, run, &mut output);
            source = run.source + run.length;
        }
        self.remap_individual(bitmap, source..self.ordinals.len(), &mut output);
        output
    }

    fn remap_individual(&self, bitmap: &[u8], range: Range<usize>, output: &mut [u8]) {
        if range.is_empty() {
            return;
        }
        let first = range.start / 8;
        for (byte_index, byte) in bitmap
            .iter()
            .enumerate()
            .take(range.end.div_ceil(8))
            .skip(first)
        {
            let mut bits = *byte;
            if byte_index == first {
                bits &= u8::MAX << (range.start % 8);
            }
            if byte_index == range.end / 8 {
                bits &= (1 << (range.end % 8)) - 1;
            }
            while bits != 0 {
                let position = byte_index * 8 + bits.trailing_zeros() as usize;
                let ordinal = self.ordinals[position] as usize;
                output[ordinal / 8] |= 1 << (ordinal % 8);
                bits &= bits - 1;
            }
        }
    }
}

fn or_run(bitmap: &[u8], run: &Run, output: &mut [u8]) {
    let mut source = run.source;
    let mut target = run.target;
    let mut remaining = run.length;
    // Align source reads; target writes may cross a byte boundary and must OR
    // with bits copied by other runs or individual mappings.
    while remaining != 0 && !source.is_multiple_of(8) {
        or_bit(bitmap, source, output, target);
        source += 1;
        target += 1;
        remaining -= 1;
    }
    let shift = target % 8;
    while remaining >= 64 {
        let word = u64::from_le_bytes(bitmap[source / 8..source / 8 + 8].try_into().unwrap());
        let target_byte = target / 8;
        let bytes = &mut output[target_byte..target_byte + 8];
        let previous = u64::from_le_bytes(bytes[..].try_into().unwrap());
        bytes.copy_from_slice(&(previous | word << shift).to_le_bytes());
        if shift != 0 {
            output[target_byte + 8] |= (word >> (64 - shift)) as u8;
        }
        source += 64;
        target += 64;
        remaining -= 64;
    }
    while remaining >= 8 {
        let byte = bitmap[source / 8];
        output[target / 8] |= byte << shift;
        if shift != 0 {
            output[target / 8 + 1] |= byte >> (8 - shift);
        }
        source += 8;
        target += 8;
        remaining -= 8;
    }
    for offset in 0..remaining {
        or_bit(bitmap, source + offset, output, target + offset);
    }
}

fn or_bit(bitmap: &[u8], source: usize, output: &mut [u8], target: usize) {
    let bit = (bitmap[source / 8] >> (source % 8)) & 1;
    output[target / 8] |= bit << (target % 8);
}

#[cfg(test)]
#[path = "bitmap_remap_tests.rs"]
mod tests;
