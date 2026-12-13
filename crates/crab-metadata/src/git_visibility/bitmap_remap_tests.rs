use proptest::prelude::*;

use super::*;
use crate::git_visibility::GitVisibilityClosure;

fn oracle(bitmap: &[u8], ordinals: &[u32]) -> Vec<u8> {
    let mut output = vec![0; bitmap.len()];
    for (position, target) in ordinals.iter().enumerate() {
        if bitmap[position / 8] & (1 << (position % 8)) != 0 {
            let target = *target as usize;
            output[target / 8] |= 1 << (target % 8);
        }
    }
    output
}

fn assert_mapping(bitmap: Vec<u8>, ordinals: &[u32]) {
    let plan = BitmapRemap::new(ordinals).unwrap();
    let expected = oracle(&bitmap, ordinals);
    let actual = GitVisibilityClosure::Bitmap(bitmap.into())
        .remap(&plan)
        .unwrap();
    assert_eq!(actual, GitVisibilityClosure::Bitmap(expected.into()));
    actual.validate(ordinals.len()).unwrap();
}

#[test]
fn runs_copy_all_bit_offsets_and_word_boundaries() {
    let count: usize = 517;
    for source in 0..8 {
        for target in 0..8 {
            for length in [64, 65, 71, 72, 127, 128, 129, 192, 193, 256, 257] {
                let mut other =
                    (0..count).filter(|ordinal| !(target..target + length).contains(ordinal));
                let ordinals = (0..count)
                    .map(|position| {
                        if (source..source + length).contains(&position) {
                            (target + position - source) as u32
                        } else {
                            other.next().unwrap() as u32
                        }
                    })
                    .collect::<Vec<_>>();
                for pattern in [0xff, 0xa5, 0x42] {
                    let mut bitmap = vec![pattern; count.div_ceil(8)];
                    *bitmap.last_mut().unwrap() &= (1 << (count % 8)) - 1;
                    assert_mapping(bitmap, &ordinals);
                }
            }
        }
    }
}

#[test]
fn disjoint_runs_and_repeated_targets_keep_exact_union() {
    let count: usize = 8_195;
    let order = (0..count as u32).collect::<Vec<_>>();
    let ordinals = order
        .chunks(64)
        .rev()
        .flat_map(|chunk| chunk.iter().copied())
        .collect::<Vec<_>>();
    let mut bitmap = vec![0xb5; count.div_ceil(8)];
    *bitmap.last_mut().unwrap() &= (1 << (count % 8)) - 1;
    let plan = BitmapRemap::new(&ordinals).unwrap();
    assert_eq!(plan.runs.len(), count / MIN_RUN_BITS);
    assert_mapping(bitmap.clone(), &ordinals);
    assert_mapping(bitmap, &vec![7; count]);
}

#[test]
fn unstructured_permutation_uses_bounded_fallback() {
    let ordinals = (0..4_096).rev().collect::<Vec<_>>();
    let plan = BitmapRemap::new(&ordinals).unwrap();
    assert!(plan.runs.is_empty());
    assert_mapping(vec![0xc3; 512], &ordinals);
    assert_mapping(Vec::new(), &[]);
}

#[test]
fn invalid_targets_and_bitmap_padding_are_rejected() {
    assert!(BitmapRemap::new(&[1]).is_err());
    assert!(BitmapRemap::new(&[u32::MAX]).is_err());
    let ordinals = (0..9).collect::<Vec<_>>();
    let plan = BitmapRemap::new(&ordinals).unwrap();
    assert!(
        GitVisibilityClosure::Bitmap(vec![0].into())
            .remap(&plan)
            .is_err()
    );
    assert!(
        GitVisibilityClosure::Bitmap(vec![0, 2].into())
            .remap(&plan)
            .is_err()
    );
    assert_mapping(vec![0, 1], &ordinals);
}

#[test]
fn sparse_closures_keep_sorted_exact_positions() {
    let ordinals = (0..512)
        .map(|position| (position + 37) % 512)
        .collect::<Vec<_>>();
    let plan = BitmapRemap::new(&ordinals).unwrap();
    let closure = GitVisibilityClosure::Sparse(vec![0, 17, 511]);
    assert_eq!(closure.remap(&plan).unwrap().positions(), vec![36, 37, 54]);
}

proptest! {
    #[test]
    fn permutations_match_independent_bit_oracle(
        entries in prop::collection::vec((any::<u16>(), any::<bool>()), 0..512),
    ) {
        let mut ordinals = (0..entries.len() as u32).collect::<Vec<_>>();
        ordinals.sort_unstable_by_key(|position| (entries[*position as usize].0, *position));
        let mut bitmap = vec![0; entries.len().div_ceil(8)];
        for (position, (_, present)) in entries.iter().enumerate() {
            if *present {
                bitmap[position / 8] |= 1 << (position % 8);
            }
        }
        assert_mapping(bitmap, &ordinals);
    }
}
