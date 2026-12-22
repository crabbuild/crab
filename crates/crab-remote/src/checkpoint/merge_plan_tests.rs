#![expect(
    clippy::single_range_in_vec_init,
    reason = "a plan lists ranges, often only one"
)]

use super::*;

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;
const GIB: u64 = 1024 * MIB;

fn cost(packed: u64, packs: usize) -> Cost {
    Cost {
        packed,
        footprint: packed.saturating_add(PACK_FILE_BYTES * packs as u64),
        packs,
    }
}

fn single_packs(sizes: impl IntoIterator<Item = u64>) -> Vec<Cost> {
    sizes.into_iter().map(|size| cost(size, 1)).collect()
}

/// Replace each range as a merge would and return the pack bytes it copied.
fn apply(costs: &mut Vec<Cost>, merges: Vec<Range<usize>>) -> u64 {
    let mut copied = 0;
    for range in merges.into_iter().rev() {
        let packed = costs[range.clone()].iter().map(|cost| cost.packed).sum();
        copied += packed;
        costs.splice(range, single_packs([packed]));
    }
    copied
}

#[test]
fn merge_limit_leaves_room_for_every_copy() {
    // Two copies in memory.
    assert_eq!(merge_limit(2 * GIB, u64::MAX, REWRITE_COPIES), GIB);
    // Four copies and the workspace on disk.
    assert_eq!(merge_limit(2 * GIB, 432 * MIB, REWRITE_COPIES), 100 * MIB);
    assert_eq!(merge_limit(2 * GIB, 31 * MIB, REWRITE_COPIES), 0);
    assert_eq!(merge_limit(0, 332 * MIB, COMPRESSED_COPIES), 100 * MIB);
}

#[test]
fn admission_keeps_sources_that_already_fit() {
    let sources = single_packs([1; LAYERED_MAX_PHYSICAL_SOURCES]);

    assert_eq!(plan_admission(&sources, 0, GIB), Some(vec![]));
}

#[test]
fn admission_merges_new_commits_and_leaves_older_packs() {
    let sources = single_packs([1; 60].into_iter().chain([MIB; 500]));

    assert_eq!(plan_admission(&sources, 60, GIB), Some(vec![60..560]));
    // A first checkpoint has no older packs.
    assert_eq!(plan_admission(&sources[..65], 0, GIB), Some(vec![0..65]));
}

#[test]
fn admission_splits_new_commits_at_the_merge_budget() {
    let sources = single_packs([1; 10].into_iter().chain([32 * MIB; 60]));

    // Fifteen 32 MiB packs and their file overhead fit 512 MiB. Sixteen do not.
    assert_eq!(
        plan_admission(&sources, 10, GIB),
        Some(vec![10..25, 25..40, 40..55, 55..70])
    );
}

#[test]
fn admission_frees_a_place_with_the_cheapest_similar_neighbours() {
    let mut sizes = vec![400 * MIB; LAYERED_MAX_PHYSICAL_SOURCES + 1];
    sizes[20] = MIB;
    sizes[40] = 30 * MIB;
    sizes[41] = 40 * MIB;

    assert_eq!(
        plan_admission(&single_packs(sizes), LAYERED_MAX_PHYSICAL_SOURCES, GIB),
        Some(vec![40..42])
    );
}

#[test]
fn admission_joins_uneven_neighbours_before_refusing_a_write() {
    let mut sizes = vec![600 * MIB; LAYERED_MAX_PHYSICAL_SOURCES + 1];
    sizes[20] = MIB;

    assert_eq!(
        plan_admission(&single_packs(sizes), LAYERED_MAX_PHYSICAL_SOURCES, GIB),
        Some(vec![19..21])
    );
}

#[test]
fn admission_is_refused_when_no_neighbours_fit_the_limit() {
    let sources = single_packs([GIB / 2; LAYERED_MAX_PHYSICAL_SOURCES + 1]);

    assert_eq!(plan_admission(&sources, 0, GIB), None);
    assert_eq!(
        plan_admission(&single_packs([u64::MAX; 65]), 0, u64::MAX - 1),
        None
    );
}

#[test]
fn a_repack_with_a_larger_limit_lets_refused_checkpoints_continue() {
    let mut sources = single_packs([600 * MIB; LAYERED_MAX_PHYSICAL_SOURCES + 1]);
    assert_eq!(
        plan_admission(&sources, LAYERED_MAX_PHYSICAL_SOURCES, GIB),
        None
    );

    let merges = plan_admission(&sources, LAYERED_MAX_PHYSICAL_SOURCES, 4 * GIB).unwrap();
    apply(&mut sources, merges);
    sources.extend(single_packs([400 * MIB]));

    assert_eq!(
        plan_admission(&sources, LAYERED_MAX_PHYSICAL_SOURCES, GIB),
        Some(vec![63..65])
    );
}

/// Commits arrive in checkpoints until `stored` bytes, with or without
/// background merges. Returns copied bytes, or `None` once a checkpoint is refused.
fn grow(commits: usize, size: u64, stored: u64, limit: u64, maintained: bool) -> Option<u64> {
    let mut sources = Vec::new();
    let (mut total, mut copied) = (0, 0);
    while total < stored {
        let existing = sources.len();
        sources.extend(single_packs(vec![size; commits]));
        total += size * commits as u64;
        let merges = plan_admission(&sources, existing, limit)?;
        for range in &merges {
            let bytes = sources[range.clone()].iter().map(|cost| cost.footprint);
            assert!(bytes.sum::<u64>() <= limit, "one merge exceeds the limit");
        }
        copied += apply(&mut sources, merges);
        assert!(sources.len() <= LAYERED_MAX_PHYSICAL_SOURCES);
        if maintained {
            let merge = plan_recent(&sources, limit).or_else(|| plan_room(&sources, limit));
            copied += apply(&mut sources, merge.into_iter().collect());
        }
    }
    Some(copied)
}

#[test]
fn checkpoints_continue_until_packs_fill_half_the_places() {
    // Neighbours that do not fit average over half the limit each, so refusal
    // needs more than 32 limits of packs whatever the commit size.
    let places = LAYERED_MAX_PHYSICAL_SOURCES as u64 / 2;
    for limit in [104 * MIB, GIB] {
        for (commits, size) in [
            (500, 64 * KIB),
            (500, MIB),
            (32, 10 * MIB),
            (32, 32 * MIB),
            (1, 100 * MIB),
        ] {
            for maintained in [false, true] {
                let copied = grow(commits, size, places * limit, limit, maintained);
                let copied = copied.unwrap_or_else(|| {
                    panic!("{commits} commits of {size} bytes stopped below {places} limits")
                });
                // Past 512 MiB, the former rule copied one growing pack every time.
                assert!(
                    copied <= 8 * places * limit,
                    "{commits} commits of {size} bytes copied {copied} bytes"
                );
            }
        }
    }
}

#[test]
fn single_commit_checkpoints_amortize_their_merges() {
    let mut sources = Vec::new();
    let (mut admitted, mut copied) = (0, 0);
    for ordinal in 0..4096 {
        let size = 4096 + (ordinal % 7) * 512;
        let existing = sources.len();
        sources.extend(single_packs([size]));
        admitted += size;
        let merges = plan_admission(&sources, existing, GIB).unwrap();
        copied += apply(&mut sources, merges);
    }

    assert!(
        copied < admitted * 8,
        "rewrote {copied} of {admitted} bytes"
    );
}

#[test]
fn maintenance_keeps_recent_packs_in_size_tiers() {
    for (sizes, expected) in [
        (vec![900, 700, 9, 9], Some(2..4)),
        (vec![900, 9], None),
        (vec![1; LAYERED_MAX_PHYSICAL_SOURCES + 1], Some(1..65)),
        // The newest pack alone fills the budget.
        (vec![1, 1, LAYERED_SUFFIX_BYTE_BUDGET], None),
    ] {
        assert_eq!(
            plan_recent(&single_packs(sizes.clone()), GIB),
            expected,
            "{sizes:?}"
        );
    }
}

#[test]
fn maintenance_reduces_recent_packs_to_the_target() {
    assert_eq!(excess_pack_sources(&single_packs([1; 8])), 0);
    assert_eq!(excess_pack_sources(&single_packs([1; 9])), 2);
    // One run with many packs is worth merging by itself.
    let run = [cost(100_000, 1), cost(8_000, 500)];
    assert_eq!(plan_recent(&run, GIB), Some(1..2));
    let over_budget = [cost(100_000, 1), cost(LAYERED_SUFFIX_BYTE_BUDGET + 1, 9)];
    assert_eq!(plan_recent(&over_budget, GIB), None);
}

#[test]
fn maintenance_reads_only_packs_that_fit_the_limit() {
    let sources = [cost(400 * MIB, 1), cost(20 * MIB, 500), cost(20 * MIB, 500)];

    for (scratch, expected) in [
        (256 * MIB, Some(1..3)),
        (192 * MIB, Some(2..3)),
        (80 * MIB, None),
    ] {
        let limit = merge_limit(0, scratch, COMPRESSED_COPIES);
        assert_eq!(plan_recent(&sources, limit), expected, "{scratch}");
    }
    let limit = merge_limit(0, 256 * MIB, COMPRESSED_COPIES);
    assert_eq!(plan_recent(&[cost(1, 32_768)], limit), None);
    let unlimited = merge_limit(0, u64::MAX, COMPRESSED_COPIES);
    assert_eq!(plan_recent(&[cost(u64::MAX, 500)], unlimited), None);
}

#[test]
fn maintenance_makes_room_among_similar_older_packs() {
    // The rest alternate between sizes too far apart to be worth joining.
    let mut sizes = [800 * MIB, 10 * MIB].repeat(SOURCE_TARGET);
    sizes[30..33].fill(100 * MIB);

    let merge = plan_room(&single_packs(sizes), GIB);

    assert_eq!(merge, Some(30..33));
}

#[test]
fn maintenance_leaves_older_packs_while_places_remain() {
    let sources = single_packs([600 * MIB; SOURCE_TARGET]);

    assert_eq!(plan_room(&sources, 2 * GIB), None);
}
