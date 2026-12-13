use super::*;

#[test]
fn default_construction() {
    let dp = DefragPrevention::default();
    assert_eq!(dp.window_size, 10);
    assert_eq!(dp.min_chunks_per_range, 16.0);
    assert_eq!(dp.hysteresis_factor, 0.5);
    assert!(dp.defrag_at_low_threshold);
    assert_eq!(dp.rolling_last_nranges.len(), 0);
    assert_eq!(dp.rolling_nranges_chunks, 0);
}

#[test]
fn window_fills_and_rolls_over() {
    let mut dp = DefragPrevention::new(3, 16.0, 0.5);

    dp.add_range_to_fragmentation_estimate(10);
    dp.add_range_to_fragmentation_estimate(20);
    dp.add_range_to_fragmentation_estimate(30);
    assert_eq!(dp.rolling_last_nranges.len(), 3);
    assert_eq!(dp.rolling_nranges_chunks, 60);

    dp.add_range_to_fragmentation_estimate(40);
    assert_eq!(dp.rolling_last_nranges.len(), 3);
    assert_eq!(dp.rolling_nranges_chunks, 90);
}

#[test]
fn allow_dedup_when_window_not_full() {
    let mut dp = DefragPrevention::new(5, 16.0, 0.5);
    dp.add_range_to_fragmentation_estimate(1);
    assert!(dp.allow_dedup_on_next_range(1));
    assert!(dp.allow_dedup_on_next_range(100));
}

#[test]
fn allow_dedup_with_healthy_fragmentation() {
    let mut dp = DefragPrevention::new(3, 10.0, 0.5);
    for _ in 0..3 {
        dp.add_range_to_fragmentation_estimate(20);
    }
    assert!(dp.allow_dedup_on_next_range(5));
    assert!(dp.allow_dedup_on_next_range(1));
}

#[test]
fn suppress_dedup_when_fragmented() {
    let mut dp = DefragPrevention::new(3, 10.0, 0.5);
    for _ in 0..3 {
        dp.add_range_to_fragmentation_estimate(2);
    }
    assert!(!dp.allow_dedup_on_next_range(1));
}

#[test]
fn hysteresis_prevents_oscillation() {
    let mut dp = DefragPrevention::new(3, 10.0, 0.5);

    for _ in 0..3 {
        dp.add_range_to_fragmentation_estimate(4);
    }
    assert!(!dp.allow_dedup_on_next_range(1));
    assert!(!dp.defrag_at_low_threshold);

    dp.add_range_to_fragmentation_estimate(7);
    dp.add_range_to_fragmentation_estimate(7);
    dp.add_range_to_fragmentation_estimate(7);
    assert!(!dp.allow_dedup_on_next_range(5));

    assert!(dp.allow_dedup_on_next_range(10));

    dp.add_range_to_fragmentation_estimate(20);
    dp.add_range_to_fragmentation_estimate(20);
    dp.add_range_to_fragmentation_estimate(20);
    assert!(dp.allow_dedup_on_next_range(1));
    assert!(dp.defrag_at_low_threshold);
}

#[test]
fn empty_window_always_allows() {
    let mut dp = DefragPrevention::new(5, 16.0, 0.5);
    assert!(dp.allow_dedup_on_next_range(0));
    assert!(dp.allow_dedup_on_next_range(100));
}

#[test]
fn single_range_window() {
    let mut dp = DefragPrevention::new(1, 10.0, 0.5);
    dp.add_range_to_fragmentation_estimate(3);
    assert!(!dp.allow_dedup_on_next_range(1));
    assert!(dp.allow_dedup_on_next_range(5));
}
