//! Deterministic file assignments from the verified snapshot. Fleet load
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

    pub(super) fn width(&self, available: usize) -> Option<usize> {
        (2..=available.min(self.files()))
            .filter_map(|n| {
                let layout = self.layout(n);
                layout.fits.then_some((layout.peak, n))
            })
            .min()
            .map(|(_, width)| width)
    }

    pub(super) fn assign(&self, prepared: &mut Prepared, index: usize, count: usize) {
        let layout = self.layout(count);
        for (input, slots) in prepared.inputs.iter_mut().zip(layout.slots) {
            input.scan.partition(index, count, slots);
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
                let slot =
                    (1..count).fold(0, |best, i| if loads[i] < loads[best] { i } else { best });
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

#[cfg(test)]
mod tests {
    use super::*;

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
    }
}
