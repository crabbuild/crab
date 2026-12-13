use super::*;

#[test]
fn ratio_one_includes_everything() {
    assert!(should_include("any-key", 1.0));
    assert!(should_include("", 1.0));
    assert!(should_include("a/b/c/d/e", 1.0));
}

#[test]
fn ratio_zero_excludes_everything() {
    assert!(!should_include("any-key", 0.0));
    assert!(!should_include("", 0.0));
}

#[test]
fn ratio_negative_excludes_everything() {
    assert!(!should_include("key", -0.5));
}

#[test]
fn ratio_above_one_includes_everything() {
    assert!(should_include("key", 1.5));
    assert!(should_include("key", 2.0));
}

#[test]
fn deterministic_same_key_same_result() {
    let key = ".crab/xorbs/abcdef1234567890";
    let ratio = 0.5;
    let first = should_include(key, ratio);
    let second = should_include(key, ratio);
    assert_eq!(first, second);
}

#[test]
fn approximate_ratio_at_half() {
    // With enough keys, roughly half should be included at ratio 0.5.
    let total = 10_000;
    let included: usize = (0..total)
        .filter(|i| should_include(&format!(".crab/xorbs/{i:016x}"), 0.5))
        .count();

    let ratio = included as f64 / total as f64;
    // Allow ±5% tolerance for statistical variation.
    assert!(
        (0.45..=0.55).contains(&ratio),
        "expected ~50% inclusion, got {ratio:.2}%"
    );
}

#[test]
fn approximate_ratio_at_quarter() {
    let total = 10_000;
    let included: usize = (0..total)
        .filter(|i| should_include(&format!("prefix/{i:016x}"), 0.25))
        .count();

    let ratio = included as f64 / total as f64;
    assert!(
        (0.20..=0.30).contains(&ratio),
        "expected ~25% inclusion, got {ratio:.2}%"
    );
}

#[test]
fn hoeffding_bound_95_returns_none_for_zero() {
    assert!(hoeffding_bound_95(0).is_none());
}

#[test]
fn hoeffding_bound_95_decreases_with_n() {
    let bound_100 = hoeffding_bound_95(100).expect("n=100");
    let bound_1000 = hoeffding_bound_95(1000).expect("n=1000");
    let bound_10000 = hoeffding_bound_95(10000).expect("n=10000");

    assert!(bound_100 > bound_1000);
    assert!(bound_1000 > bound_10000);
}

#[test]
fn hoeffding_bound_95_reasonable_for_large_n() {
    // For n=10000, bound should be small (< 5%).
    let bound = hoeffding_bound_95(10000).expect("n=10000");
    assert!(bound < 0.05, "bound {bound} should be < 0.05 for n=10000");
}
