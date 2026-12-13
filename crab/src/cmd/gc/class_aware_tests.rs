use super::*;
use std::time::Duration;

fn make_obj_with_class(key: &str, size: u64, age: Duration, class: StorageClass) -> ObjectMeta {
    ObjectMeta {
        key: key.to_string(),
        size,
        last_modified: SystemTime::now() - age,
        e_tag: None,
        version: None,
        storage_class: Some(class),
        transitioned_at: None,
    }
}

fn make_obj_no_class(key: &str, size: u64, age: Duration) -> ObjectMeta {
    ObjectMeta {
        key: key.to_string(),
        size,
        last_modified: SystemTime::now() - age,
        e_tag: None,
        version: None,
        storage_class: None,
        transitioned_at: None,
    }
}

fn test_prices() -> PriceInfo {
    PriceInfo {
        gb_month_usd: 0.0125,
    }
}

// --- check_early_delete (Task 7.3) ---

#[test]
fn no_class_info_allows_delete() {
    let obj = make_obj_no_class("xorbs/ab/obj1", 1024, Duration::from_secs(86_400));
    let decision = check_early_delete(&obj, false, &test_prices());
    assert_eq!(decision, Decision::Delete);
}

#[test]
fn standard_class_allows_delete() {
    let obj = make_obj_with_class(
        "xorbs/ab/obj2",
        1024,
        Duration::from_secs(86_400),
        StorageClass::S3Standard,
    );
    let decision = check_early_delete(&obj, false, &test_prices());
    assert_eq!(decision, Decision::Delete);
}

#[test]
fn ia_within_retention_blocks_delete() {
    // S3 Standard-IA has 30-day minimum; object is 10 days old
    let obj = make_obj_with_class(
        "xorbs/ab/obj3",
        1024 * 1024 * 1024, // 1 GiB
        Duration::from_secs(10 * 86_400),
        StorageClass::S3StandardIa,
    );
    let decision = check_early_delete(&obj, false, &test_prices());
    match decision {
        Decision::Skip(blocked) => {
            assert_eq!(blocked.class, StorageClass::S3StandardIa);
            assert_eq!(blocked.age_days, 10);
            assert_eq!(blocked.min_days, 30);
            // penalty should be non-zero
            let penalty: f64 = blocked.penalty_usd.parse().expect("valid float");
            assert!(penalty > 0.0, "penalty should be positive");
        }
        Decision::Delete => panic!("expected Skip, got Delete"),
    }
}

#[test]
fn ia_past_retention_allows_delete() {
    // S3 Standard-IA has 30-day minimum; object is 31 days old
    let obj = make_obj_with_class(
        "xorbs/ab/obj4",
        1024,
        Duration::from_secs(31 * 86_400),
        StorageClass::S3StandardIa,
    );
    let decision = check_early_delete(&obj, false, &test_prices());
    assert_eq!(decision, Decision::Delete);
}

#[test]
fn glacier_deep_within_retention_blocks_delete() {
    // Deep Archive has 180-day minimum; object is 90 days old
    let obj = make_obj_with_class(
        "xorbs/ab/obj5",
        1024,
        Duration::from_secs(90 * 86_400),
        StorageClass::S3GlacierDeepArchive,
    );
    let decision = check_early_delete(&obj, false, &test_prices());
    assert!(matches!(decision, Decision::Skip(_)));
}

#[test]
fn force_early_delete_proceeds_within_retention() {
    let obj = make_obj_with_class(
        "xorbs/ab/obj6",
        1024,
        Duration::from_secs(10 * 86_400),
        StorageClass::S3StandardIa,
    );
    let decision = check_early_delete(&obj, true, &test_prices());
    assert_eq!(decision, Decision::Delete);
}

#[test]
fn transitioned_at_used_over_last_modified() {
    // Object was last-modified 60 days ago but transitioned 10 days ago.
    // For S3 Standard-IA (30-day min), the 10-day transition age should
    // trigger the block.
    let now = SystemTime::now();
    let obj = ObjectMeta {
        key: "xorbs/ab/obj7".to_string(),
        size: 1024,
        last_modified: now - Duration::from_secs(60 * 86_400),
        e_tag: None,
        version: None,
        storage_class: Some(StorageClass::S3StandardIa),
        transitioned_at: Some(now - Duration::from_secs(10 * 86_400)),
    };
    let decision = check_early_delete(&obj, false, &test_prices());
    assert!(matches!(decision, Decision::Skip(_)));
}

// --- validate_force_flags (Task 7.4) ---

#[test]
fn force_without_yes_really_errors() {
    let result = validate_force_flags(true, false);
    assert!(result.is_err());
}

#[test]
fn force_with_yes_really_succeeds() {
    let result = validate_force_flags(true, true);
    assert!(result.is_ok());
}

#[test]
fn no_force_no_yes_really_succeeds() {
    let result = validate_force_flags(false, false);
    assert!(result.is_ok());
}

#[test]
fn no_force_with_yes_really_succeeds() {
    // Harmless: --yes-really without --force-early-delete is a no-op
    let result = validate_force_flags(false, true);
    assert!(result.is_ok());
}

// --- check_object_lock (Task 7.5) ---

#[test]
fn object_lock_stub_returns_ok() {
    let obj = make_obj_no_class("xorbs/ab/obj8", 1024, Duration::from_secs(86_400));
    assert!(check_object_lock(&obj).is_ok());
}

// --- estimate_penalty (Task 7.6) ---

#[test]
fn penalty_zero_when_past_retention() {
    let result = estimate_penalty(1024 * 1024 * 1024, 31, 30, &test_prices());
    assert_eq!(result, "0.00");
}

#[test]
fn penalty_zero_when_no_price() {
    let result = estimate_penalty(1024 * 1024 * 1024, 10, 30, &PriceInfo::default());
    assert_eq!(result, "0.00");
}

#[test]
fn penalty_positive_within_retention() {
    // 1 GiB object, 10 days old, 30-day min, $0.0125/GB/month
    // remaining = 20 days, size = 1 GB, penalty = 20 * 0.0125 * 1 / 30 ≈ 0.0083
    let result = estimate_penalty(1024 * 1024 * 1024, 10, 30, &test_prices());
    let penalty: f64 = result.parse().expect("valid float");
    assert!(penalty > 0.0, "penalty should be positive");
    assert!(penalty < 1.0, "penalty for 1 GiB should be under $1");
}

#[test]
fn penalty_scales_with_size() {
    let prices = test_prices();
    // Use the raw estimate_penalty function to verify scaling.
    // 1 GiB vs 10 GiB — 10x size should yield ~10x penalty.
    let small = estimate_penalty(1024 * 1024 * 1024, 10, 30, &prices);
    let large = estimate_penalty(10 * 1024 * 1024 * 1024_u64, 10, 30, &prices);
    let small_val: f64 = small.parse().expect("valid float");
    let large_val: f64 = large.parse().expect("valid float");
    // Allow for rounding: 10x size should yield at least 5x penalty
    assert!(
        large_val > small_val * 5.0,
        "10x size should yield roughly 10x penalty: small={small_val}, large={large_val}"
    );
}

#[test]
fn total_penalty_sums_across_objects() {
    let prices = test_prices();
    let objects = vec![
        make_obj_with_class(
            "xorbs/ab/a",
            1024 * 1024 * 1024,
            Duration::from_secs(10 * 86_400),
            StorageClass::S3StandardIa,
        ),
        make_obj_with_class(
            "xorbs/ab/b",
            1024 * 1024 * 1024,
            Duration::from_secs(10 * 86_400),
            StorageClass::S3StandardIa,
        ),
        // This one has no class — should not contribute
        make_obj_no_class(
            "xorbs/ab/c",
            1024 * 1024 * 1024,
            Duration::from_secs(86_400),
        ),
    ];
    let total = total_estimated_penalty(&objects, &prices);
    let total_val: f64 = total.parse().expect("valid float");
    assert!(total_val > 0.0);
}

// --- check_concurrent_maintenance (Task 7.7) ---

#[test]
fn no_journal_allows_gc() {
    let tmp = tempfile::tempdir().expect("create temp dir");
    assert!(check_concurrent_maintenance(tmp.path()).is_ok());
}

#[test]
fn journal_present_blocks_gc() {
    let tmp = tempfile::tempdir().expect("create temp dir");
    let journal_dir = tmp.path().join(".crab/optimize/xorbs");
    std::fs::create_dir_all(&journal_dir).expect("create dirs");
    std::fs::write(journal_dir.join("journal.db"), b"fake journal").expect("write journal");

    let result = check_concurrent_maintenance(tmp.path());
    assert!(result.is_err());
    match result.unwrap_err() {
        CrabError::ConcurrentMaintenance { other } => {
            assert_eq!(other, "optimize xorbs");
        }
        other => panic!("expected ConcurrentMaintenance, got {other:?}"),
    }
}
