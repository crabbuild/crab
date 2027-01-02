use std::collections::HashMap;
use std::hash::Hash;

// At most 4,096 × 4,096 bits of history, plus word padding and key masks.
pub(crate) const LCS_SEGMENT_CEILING: usize = 8_192;

pub(crate) enum TieBreak {
    // Term reports pair equal trailing occurrences before skipping a column.
    Diagonal,
    // Hunt–Szymanski minimizes the last new index at each subsequence length.
    EarliestColumn,
}

pub(crate) fn exact_matches<T, K: Eq + Hash>(
    rows: &[T],
    columns: &[T],
    key: impl Fn(&T) -> K,
    ties: TieBreak,
) -> Vec<(usize, usize)> {
    debug_assert!(rows.len() + columns.len() <= LCS_SEGMENT_CEILING);
    if rows.is_empty() || columns.is_empty() {
        return Vec::new();
    }
    let width = columns.len().div_ceil(64);
    // Only row keys need masks. With one row and thousands of distinct
    // columns, indexing every column key would dwarf the history itself.
    let mut masks = HashMap::new();
    for entry in rows {
        masks.entry(key(entry)).or_insert_with(|| vec![0u64; width]);
    }
    for (j, entry) in columns.iter().enumerate() {
        if let Some(mask) = masks.get_mut(&key(entry)) {
            mask[j / 64] |= 1 << (j % 64);
        }
    }

    // Bit j records a length increase at column j. In each interval between
    // previous increases, subtraction selects the first match or the old end.
    // Carry both the shift and the borrow across word boundaries.
    let mut history = vec![0u64; (rows.len() + 1) * width];
    for (i, entry) in rows.iter().enumerate() {
        let (past, future) = history.split_at_mut((i + 1) * width);
        let previous = &past[i * width..];
        let current = &mut future[..width];
        let mask = &masks[&key(entry)];
        let mut carry = 1;
        let mut borrow = false;
        for k in 0..width {
            let candidates = previous[k] | mask[k];
            let starts = (previous[k] << 1) | carry;
            carry = previous[k] >> 63;
            let (difference, next) = candidates.borrowing_sub(starts, borrow);
            current[k] = candidates & !difference;
            borrow = next;
        }
    }

    let mut matches = Vec::new();
    let (mut i, mut j) = (rows.len(), columns.len());
    while i > 0 && j > 0 {
        let column = j - 1;
        let increased = history[i * width + column / 64] & (1 << (column % 64)) != 0;
        if (increased || matches!(ties, TieBreak::Diagonal))
            && key(&rows[i - 1]) == key(&columns[column])
        {
            matches.push((i - 1, column));
            i -= 1;
            j -= 1;
        } else if increased {
            i -= 1;
        } else {
            j -= 1;
        }
    }
    matches.reverse();
    matches
}

// Link occurrences in one flat allocation. Each index is consumed at most
// once, and a later pair can never cross an earlier one.
pub(crate) fn greedy_ordered_matches<T, K: Eq + Hash>(
    old: &[T],
    new: &[T],
    key: impl Fn(&T) -> K,
) -> Vec<(usize, usize)> {
    let mut positions = HashMap::new();
    let mut next = vec![new.len(); new.len()];
    for (idx, entry) in new.iter().enumerate().rev() {
        if let Some(later) = positions.insert(key(entry), idx) {
            next[idx] = later;
        }
    }

    let mut matches = Vec::new();
    let mut next_allowed = 0;
    for (old_idx, entry) in old.iter().enumerate() {
        if next_allowed == new.len() {
            break;
        }
        let Some(index) = positions.get_mut(&key(entry)) else {
            continue;
        };
        while *index < next_allowed {
            *index = next[*index];
        }
        if *index < new.len() {
            matches.push((old_idx, *index));
            next_allowed = *index + 1;
            *index = next[*index];
        }
    }
    matches
}
