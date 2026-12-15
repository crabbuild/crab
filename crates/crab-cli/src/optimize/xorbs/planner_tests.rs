use super::*;
use crate::optimize::xorbs::profile::Profile;

fn make_sources(count: usize, size: u64, archive: bool) -> Vec<SourceXorbMeta> {
    (0..count)
        .map(|i| SourceXorbMeta {
            hash: format!("xorb-{i:04}"),
            size_bytes: size,
            storage_class: if archive {
                "GLACIER".to_string()
            } else {
                "STANDARD".to_string()
            },
            is_archive: archive,
        })
        .collect()
}

#[test]
fn estimate_basic_ml_profile() {
    let profile = Profile::ml();
    let sources = make_sources(10, 256 * 1024 * 1024, false);
    let cal = CalibrationConfig::default();

    let est = estimate("ml", &profile, &sources, &cal, true);

    assert_eq!(est.source_count, 10);
    assert_eq!(est.source_bytes, 10 * 256 * 1024 * 1024);
    assert!(est.estimated_dest_count > 0);
    assert!(est.estimated_dest_bytes > 0);
    assert!(est.estimated_wall_secs > 0);
    assert!(est.estimated_cost_usd.parse::<f64>().unwrap() > 0.0);
    assert_eq!(est.archive_source_count, 0);
}

#[test]
fn estimate_skips_archive_when_include_cold_false() {
    let profile = Profile::ml();
    let mut sources = make_sources(5, 100 * 1024 * 1024, false);
    sources.extend(make_sources(3, 100 * 1024 * 1024, true));
    let cal = CalibrationConfig::default();

    let est = estimate("ml", &profile, &sources, &cal, false);

    // Only warm sources counted.
    assert_eq!(est.source_count, 5);
    assert_eq!(est.archive_source_count, 3);
    assert_eq!(est.archive_source_bytes, 3 * 100 * 1024 * 1024);
}

#[test]
fn estimate_includes_archive_when_include_cold_true() {
    let profile = Profile::ml();
    let mut sources = make_sources(5, 100 * 1024 * 1024, false);
    sources.extend(make_sources(3, 100 * 1024 * 1024, true));
    let cal = CalibrationConfig::default();

    let est = estimate("ml", &profile, &sources, &cal, true);

    assert_eq!(est.source_count, 8);
    assert_eq!(est.archive_source_count, 3);
}

#[test]
fn estimate_empty_sources() {
    let profile = Profile::code();
    let cal = CalibrationConfig::default();

    let est = estimate("code", &profile, &[], &cal, true);

    assert_eq!(est.source_count, 0);
    assert_eq!(est.estimated_dest_count, 0);
    assert_eq!(est.estimated_dest_bytes, 0);
    assert_eq!(est.estimated_wall_secs, 0);
}

#[test]
fn compression_ratio_lookup() {
    let ml = Profile::ml();
    let ratio = lookup_compression_ratio(&ml);
    assert!((ratio - 0.75).abs() < 0.01); // Zstd(3) → 0.75

    let code = Profile::code();
    let ratio = lookup_compression_ratio(&code);
    assert!((ratio - 0.50).abs() < 0.01); // Zstd(9) → 0.50
}

#[test]
fn calibration_config_defaults() {
    let cal = CalibrationConfig::default();
    assert_eq!(cal.throughput_bytes_per_sec, 100 * 1024 * 1024);
    assert!(cal.put_per_k_ops_usd > Decimal::ZERO);
    assert!(cal.gb_month_usd > Decimal::ZERO);
}
