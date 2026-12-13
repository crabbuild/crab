//! File reconstruction terms over xorb chunk placements.

use std::collections::{HashMap, HashSet};
use std::fmt;

use xet_core_structures::merklehash::MerkleHash;

use crate::error::{Result, XetError};
use crate::xorb::format::ChunkPlacement;

/// Map from chunk hash to where that chunk was packed.
pub type ChunkPlacementMap = HashMap<MerkleHash, ChunkPlacement>;

/// A contiguous xorb-local chunk range used to reconstruct one file.
#[derive(Debug, Clone, PartialEq)]
pub struct FileTerm {
    /// Content hash of the xorb containing these chunks.
    pub xorb_hash: MerkleHash,
    /// First xorb-local chunk index, inclusive.
    pub chunk_start: u32,
    /// One past the last xorb-local chunk index.
    pub chunk_end: u32,
    /// Total uncompressed bytes across the term.
    pub unpacked_bytes: u32,
}

fn shard_format_overflow(field: &str, value: impl fmt::Display) -> XetError {
    XetError::ShardFormat {
        field: field.to_owned(),
        value: value.to_string(),
    }
}

fn checked_shard_add(field: &str, lhs: u32, rhs: u32) -> Result<u32> {
    lhs.checked_add(rhs)
        .ok_or_else(|| shard_format_overflow(field, u64::from(lhs).saturating_add(u64::from(rhs))))
}

fn checked_shard_len(field: &str, start: u32, end: u32) -> Result<u32> {
    end.checked_sub(start)
        .ok_or_else(|| XetError::Internal(format!("shard term {field} has end before start")))
}

/// Incrementally coalesces a recipe without retaining its input chunk list.
///
/// Memory grows with emitted terms and distinct term starts; fragmented recipes
/// can still require one term per chunk occurrence.
pub struct FileTermBuilder {
    terms: Vec<FileTerm>,
    current: Option<FileTerm>,
    emitted_starts: HashSet<(MerkleHash, u32)>,
    uncovered: usize,
    first_miss: Option<(u32, MerkleHash)>,
    chunk_count: u64,
}

impl FileTermBuilder {
    #[must_use]
    pub fn new() -> Self {
        Self {
            terms: Vec::new(),
            current: None,
            emitted_starts: HashSet::new(),
            uncovered: 0,
            first_miss: None,
            chunk_count: 0,
        }
    }

    /// Consume one ordered recipe occurrence.
    pub fn push(&mut self, chunk_hash: MerkleHash, placement: &ChunkPlacementMap) -> Result<()> {
        self.push_with_placement(chunk_hash, placement.get(&chunk_hash))
    }

    /// Consume one occurrence using a placement lookup performed by the caller.
    pub fn push_with_placement(
        &mut self,
        chunk_hash: MerkleHash,
        placement: Option<&ChunkPlacement>,
    ) -> Result<()> {
        let file_index = u32::try_from(self.chunk_count)
            .map_err(|_| shard_format_overflow("file chunk index", self.chunk_count))?;
        self.chunk_count = self
            .chunk_count
            .checked_add(1)
            .ok_or_else(|| shard_format_overflow("file chunk count", u64::MAX))?;
        let Some(p) = placement else {
            self.uncovered = self.uncovered.saturating_add(1);
            self.first_miss.get_or_insert((file_index, chunk_hash));
            return Ok(());
        };
        match &mut self.current {
            Some(term)
                if term.xorb_hash == p.xorb_hash
                    && term.chunk_end == p.chunk_index
                    && !self
                        .emitted_starts
                        .contains(&(term.xorb_hash, term.chunk_start)) =>
            {
                term.chunk_end = checked_shard_add("xorb chunk range end", term.chunk_end, 1)?;
                term.unpacked_bytes = checked_shard_add(
                    "file term uncompressed bytes",
                    term.unpacked_bytes,
                    p.uncompressed_size,
                )?;
            }
            _ => {
                if let Some(term) = self.current.take() {
                    self.emitted_starts
                        .insert((term.xorb_hash, term.chunk_start));
                    self.terms.push(term);
                }
                self.current = Some(FileTerm {
                    xorb_hash: p.xorb_hash,
                    chunk_start: p.chunk_index,
                    chunk_end: checked_shard_add("xorb chunk range end", p.chunk_index, 1)?,
                    unpacked_bytes: p.uncompressed_size,
                });
            }
        }
        Ok(())
    }

    /// Seal after every recipe occurrence has been consumed.
    pub fn finish(mut self, file_hash: &MerkleHash, expected_chunks: u64) -> Result<Vec<FileTerm>> {
        if let Some(term) = self.current.take() {
            self.terms.push(term);
        }
        if let Some((example_chunk_index, example_chunk_hash)) = self.first_miss {
            return Err(XetError::IncompleteShardReconstruction {
                file_hash: file_hash.hex(),
                path: None,
                uncovered_chunks: self.uncovered,
                example_chunk_hash: example_chunk_hash.hex(),
                example_chunk_index,
            });
        }
        if self.chunk_count != expected_chunks {
            return Err(XetError::IncompleteShardReconstruction {
                file_hash: file_hash.hex(),
                path: None,
                uncovered_chunks: usize::try_from(expected_chunks.saturating_sub(self.chunk_count))
                    .unwrap_or(usize::MAX),
                example_chunk_hash: String::new(),
                example_chunk_index: u32::try_from(self.chunk_count).unwrap_or(u32::MAX),
            });
        }
        Ok(self.terms)
    }
}

impl Default for FileTermBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// Coalesce consecutive chunks in the same xorb into reconstruction terms.
pub fn build_file_terms(
    file_hash: &MerkleHash,
    chunk_hashes: &[MerkleHash],
    placement: &ChunkPlacementMap,
) -> Result<Vec<FileTerm>> {
    let mut builder = FileTermBuilder::new();
    for ch in chunk_hashes {
        builder.push(*ch, placement)?;
    }
    builder.finish(file_hash, chunk_hashes.len() as u64)
}

/// Check that term lengths account for exactly the file's chunk count.
///
/// Reject reversed ranges, count overflow, and missing or excess occurrences.
/// Xorb-local ranges may overlap because a file can repeat a chunk. This check
/// does not compare chunk identities or bytes; reconstruction must still verify
/// payload integrity and the final file hash.
pub fn validate_term_coverage(
    file_hash: &MerkleHash,
    chunk_hashes: &[MerkleHash],
    terms: &[FileTerm],
) -> Result<()> {
    let covered_chunks = terms.iter().try_fold(0u32, |acc, term| {
        let len = checked_shard_len("range", term.chunk_start, term.chunk_end)?;
        checked_shard_add("covered chunk count", acc, len)
    })?;
    if covered_chunks as usize != chunk_hashes.len() {
        // Terms concatenate in file order. A short count names the first absent
        // file position; excess coverage retains the first-chunk diagnostic.
        let example_chunk_index = if (covered_chunks as usize) < chunk_hashes.len() {
            covered_chunks
        } else {
            0
        };
        return Err(XetError::IncompleteShardReconstruction {
            file_hash: file_hash.hex(),
            path: None,
            uncovered_chunks: chunk_hashes.len().saturating_sub(covered_chunks as usize),
            example_chunk_hash: chunk_hashes
                .get(example_chunk_index as usize)
                .map(MerkleHash::hex)
                .unwrap_or_default(),
            example_chunk_index,
        });
    }

    Ok(())
}

#[cfg(test)]
#[path = "reconstruction_tests.rs"]
mod tests;
