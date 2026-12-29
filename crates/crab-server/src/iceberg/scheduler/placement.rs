//! Deterministic file or row-group assignments from the verified snapshot. Fleet load
//! chooses the width once. A replacement host must reproduce the same slots.
use super::Prepared;

pub(super) struct Workload {
    inputs: Vec<Input>,
}

struct Input {
    files: Vec<(u64, u64)>,
    row_limit: u64,
}

struct Layout {
    slots: Vec<Vec<usize>>,
    peak: u128,
    fits: bool,
}

impl Workload {
    pub(super) fn new(prepared: &Prepared) -> Self {
        Self {
            inputs: prepared
                .inputs
                .iter()
                .map(|input| Input {
                    files: input.scan.workload(),
                    row_limit: input.scan.row_limit(),
                })
                .collect(),
        }
    }

    pub(super) fn files(&self) -> usize {
        self.inputs
            .iter()
            .map(|input| input.files.len())
            .max()
            .unwrap_or(0)
    }

    pub(super) fn prefer_local_join(&self) -> bool {
        let [a, b] = self.inputs.as_slice() else {
            return false;
        };
        let rows = |input: &Input| {
            input
                .files
                .iter()
                .map(|(_, n)| u128::from(*n))
                .sum::<u128>()
        };
        let (x, y) = (rows(a), rows(b));
        // A tiny dimension fits locally and can publish a complete runtime
        // filter. Shuffling both sides instead copies the entire probe.
        x <= u128::from(a.row_limit) && y <= u128::from(b.row_limit) && x.min(y) * 32 <= x.max(y)
    }

    pub(super) fn width(&self, available: usize) -> Option<usize> {
        // Each additional peer adds dispatch and checkpoint work. Require
        // at least a one-eighth reduction in peak estimated scan cost.
        let mut peak = self.layout(1).peak;
        let mut width = None;
        for n in 2..=available.min(self.files()) {
            let layout = self.layout(n);
            if layout.fits && layout.peak * 8 <= peak * 7 {
                width = Some(n);
                peak = layout.peak;
            }
        }
        width
    }

    pub(super) fn pages(&self, prepared: &Prepared, count: usize) -> Vec<super::Page> {
        let [input] = prepared.inputs.as_slice() else {
            return Vec::new();
        };
        input.scan.pages(&self.layout(count).slots[0], count)
    }

    pub(super) fn assign(&self, prepared: &mut Prepared, index: usize, count: usize) {
        let layout = self.layout(count);
        let independent = matches!(prepared.plan.plans.as_slice(), [p] if p.independent());
        for (input, slots) in prepared.inputs.iter_mut().zip(layout.slots) {
            input.scan.partition(index, count, slots, independent);
        }
    }

    fn layout(&self, count: usize) -> Layout {
        let mut loads = vec![0u128; count];
        let mut slots = Vec::with_capacity(self.inputs.len());
        let mut fits = true;
        for input in &self.inputs {
            let mut assigned = vec![0; input.files.len()];
            let mut rows = vec![0u128; count];
            // Approximate I/O plus one decoded 64-bit value per physical
            // row. Path order breaks ties. Carry load across join inputs.
            let mut files: Vec<_> = input
                .files
                .iter()
                .enumerate()
                .map(|(i, &(size, n))| {
                    (
                        std::cmp::Reverse(u128::from(size) + 8 * u128::from(n)),
                        i,
                        u128::from(n),
                    )
                })
                .collect();
            files.sort_unstable();
            for (std::cmp::Reverse(cost), i, n) in files {
                // Large compressed files can have many more rows than the
                // byte-lightest slot can still take. Prefer a feasible slot.
                let cap = u128::from(input.row_limit / count as u64);
                let slot = (0..count)
                    .min_by_key(|&slot| (rows[slot] + n > cap, loads[slot]))
                    .unwrap_or_default();
                loads[slot] += cost.max(1);
                rows[slot] += n;
                assigned[i] = slot;
            }
            // When the full table requires pruning even locally, only row
            // group selection can establish the actual cost. Keep runtime caps.
            if rows.iter().sum::<u128>() <= u128::from(input.row_limit) {
                fits &= rows
                    .iter()
                    .all(|n| *n <= u128::from(input.row_limit / count as u64));
            }
            slots.push(assigned);
        }
        Layout {
            slots,
            peak: loads.into_iter().max().unwrap_or_default(),
            fits,
        }
    }
}

// The product bounds candidate pairs including hash collisions. Keep
// balanced and small joins on the single-read path. Cap extra shuffle I/O
// by the entire stage size even if all of its rows land in one bucket.
pub(super) fn split_join(rows: &[[u64; 2]], bytes: usize) -> Option<(super::JoinSplit, usize)> {
    if bytes > super::MAP_BYTES {
        return None;
    }
    let pairs = |i: &usize| u128::from(rows[*i][0]) * u128::from(rows[*i][1]);
    let hot = (0..rows.len()).max_by_key(pairs)?;
    let helper = (0..rows.len()).min_by_key(pairs)?;
    let peak = pairs(&hot);
    let rest = (0..rows.len()).map(|i| pairs(&i)).sum::<u128>() - peak;
    if peak < 65_536 || peak < 2 * rest {
        return None;
    }
    let side = usize::from(rows[hot][1] > rows[hot][0]);
    Some((super::JoinSplit { hot, side }, helper))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dominant_join_shares_only_with_the_lightest_reducer_within_budget() {
        let rows = [[25, 20], [200, 1000], [20, 5]];
        let (split, helper) = split_join(&rows, super::super::MAP_BYTES).unwrap();
        assert_eq!((split.hot, split.side, helper), (1, 1, 2));
        assert!(split_join(&rows, super::super::MAP_BYTES + 1).is_none());
        assert!(split_join(&[[500, 500]; 2], 100).is_none());
        assert!(split_join(&[[5, 50], [0, 0]], 100).is_none());
    }

    #[test]
    fn large_files_in_one_stride_are_separated_and_join_load_carries_over() {
        let input = |sizes: &[u64]| Input {
            files: sizes.iter().map(|s| (*s, 1)).collect(),
            row_limit: 100,
        };
        let work = Workload {
            inputs: vec![input(&[1000, 1, 900, 1]), input(&[100])],
        };
        let plan = work.layout(2);
        assert_eq!(plan.slots, [vec![0, 1, 1, 1], vec![1]]);
        assert_eq!(plan.peak, 1034);
        assert_eq!(plan.slots, work.layout(2).slots);
    }

    #[test]
    fn skew_avoids_unproductive_peers_and_dimension_shuffles() {
        let input = |rows: &[u64]| Input {
            files: rows.iter().map(|n| (8 * n, *n)).collect(),
            row_limit: 100_000,
        };
        let mut work = Workload {
            inputs: vec![input(&[39_000, 1_000])],
        };
        assert_eq!(work.width(4), None);
        work.inputs.push(input(&[400]));
        assert!(work.prefer_local_join());
        work.inputs.reverse();
        assert!(work.prefer_local_join());
        work.inputs[0] = input(&[20_000]);
        assert!(!work.prefer_local_join());
    }

    #[test]
    fn placement_respects_remaining_rows_when_file_sizes_are_skewed() {
        let work = Workload {
            inputs: vec![Input {
                files: vec![(600, 10), (100, 50), (1, 20)],
                row_limit: 100,
            }],
        };
        assert_eq!(work.width(2), Some(2));
        assert_eq!(work.layout(2).slots[0], [0, 1, 0]);
    }

    #[test]
    fn width_avoids_idle_peers_and_shards_that_cannot_fit() {
        let work = |rows: &[u64]| Workload {
            inputs: vec![Input {
                files: rows.iter().map(|n| (10, *n)).collect(),
                row_limit: 120,
            }],
        };
        assert_eq!(work(&[55, 15, 15, 15]).width(4), Some(2));
        assert_eq!(work(&[65, 15, 15]).width(3), None);
        assert_eq!(work(&[20; 4]).width(3), Some(2));
        assert_eq!(work(&[20; 4]).width(4), Some(4));
        assert_eq!(work(&[1; 16]).width(16), Some(16));
    }
}
