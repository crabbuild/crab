use super::*;

#[test]
fn new_threshold_has_no_samples() {
    let at = AdaptiveThreshold::new();
    assert_eq!(at.sample_count(), 0);
}

#[test]
fn effective_degrades_to_fixed_with_few_samples() {
    let mut at = AdaptiveThreshold::new();
    assert_eq!(at.effective(), FIXED_THRESHOLD);

    at.record(0.5);
    assert_eq!(at.effective(), FIXED_THRESHOLD);

    at.record(0.8);
    assert_eq!(at.effective(), FIXED_THRESHOLD);
}

#[test]
fn effective_activates_at_three_samples() {
    let mut at = AdaptiveThreshold::new();
    at.record(0.5);
    at.record(0.5);
    at.record(0.5);

    // With 3 samples all at 0.5, ewma ≈ 0.5.
    // effective = clamp(0.25 * (1.0 - 0.5), 0.05, 0.50) = 0.125
    let eff = at.effective();
    assert!(eff > MIN_SAVINGS);
    assert!(eff < MAX_SAVINGS);
    assert!(eff != FIXED_THRESHOLD);
}

#[test]
fn effective_clamps_to_min() {
    let mut at = AdaptiveThreshold::new();
    // Very high dedup ratio → low threshold, clamped to MIN_SAVINGS.
    for _ in 0..5 {
        at.record(0.99);
    }
    let eff = at.effective();
    assert!((eff - MIN_SAVINGS).abs() < 1e-10);
}

#[test]
fn effective_clamps_to_max() {
    let mut at = AdaptiveThreshold::new();
    // Very low dedup ratio → high threshold, but 0.25*(1-0) = 0.25 < MAX_SAVINGS.
    // To get MAX_SAVINGS we'd need negative ewma, which is clamped.
    // With ewma = 0.0: effective = 0.25 * 1.0 = 0.25.
    for _ in 0..5 {
        at.record(0.0);
    }
    let eff = at.effective();
    assert!((eff - 0.25).abs() < 1e-10);
}

#[test]
fn record_caps_at_max_samples() {
    let mut at = AdaptiveThreshold::new();
    for i in 0..20 {
        #[expect(clippy::cast_precision_loss, reason = "test values")]
        at.record(i as f64 / 20.0);
    }
    assert_eq!(at.sample_count(), MAX_SAMPLES);
}

#[test]
fn record_clamps_input() {
    let mut at = AdaptiveThreshold::new();
    at.record(-0.5);
    at.record(1.5);
    assert_eq!(at.samples[0], 0.0);
    assert_eq!(at.samples[1], 1.0);
}

#[test]
fn ewma_empty_is_zero() {
    let at = AdaptiveThreshold::new();
    assert_eq!(at.ewma(), 0.0);
}

#[test]
fn ewma_single_sample() {
    let mut at = AdaptiveThreshold::new();
    at.record(0.7);
    assert!((at.ewma() - 0.7).abs() < 1e-10);
}

#[test]
fn save_and_load_round_trip() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("perf-state.json");

    let mut at = AdaptiveThreshold::new();
    at.record(0.3);
    at.record(0.5);
    at.record(0.7);
    at.save(&path).expect("save");

    let loaded = AdaptiveThreshold::load(&path).expect("load");
    assert_eq!(loaded.sample_count(), 3);
    assert!((loaded.ewma() - at.ewma()).abs() < 1e-10);
    assert!((loaded.effective() - at.effective()).abs() < 1e-10);
}

#[test]
fn load_missing_file_returns_fresh() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("nonexistent.json");
    let at = AdaptiveThreshold::load(&path).expect("load");
    assert_eq!(at.sample_count(), 0);
}

#[test]
fn load_corrupt_file_returns_fresh() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("perf-state.json");
    std::fs::write(&path, "not valid json {{{").expect("write");

    let at = AdaptiveThreshold::load(&path).expect("load");
    assert_eq!(at.sample_count(), 0);
}

#[test]
fn effective_bounds_always_hold() {
    // Test a range of dedup ratios to verify bounds.
    for ratio_pct in 0..=100 {
        let mut at = AdaptiveThreshold::new();
        #[expect(clippy::cast_precision_loss, reason = "test values")]
        let ratio = ratio_pct as f64 / 100.0;
        for _ in 0..5 {
            at.record(ratio);
        }
        let eff = at.effective();
        assert!(
            eff >= MIN_SAVINGS,
            "effective {eff} < MIN_SAVINGS {MIN_SAVINGS} for ratio {ratio}"
        );
        assert!(
            eff <= MAX_SAVINGS,
            "effective {eff} > MAX_SAVINGS {MAX_SAVINGS} for ratio {ratio}"
        );
    }
}
