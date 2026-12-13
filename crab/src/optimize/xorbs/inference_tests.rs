use super::*;
use crate::core::config::CompressionConfig;
use crate::optimize::xorbs::profile::GroupBy;

/// ML workload: large files (200+ MiB each).
#[test]
fn infer_ml_workload() {
    // 10 files, each 200 MiB
    let sizes: Vec<u64> = (0..10).map(|_| 200 * 1024 * 1024).collect();
    let stats = RepoStats::scan(sizes);

    assert_eq!(stats.file_count, 10);
    assert_eq!(stats.p50_file_size, 200 * 1024 * 1024);

    let profile = infer(&stats);
    assert_eq!(profile, Profile::ml());
    assert_eq!(profile.target_xorb_bytes, 256 * 1024 * 1024);
    assert_eq!(profile.group_by, GroupBy::File);
}

/// Dataset workload: medium files (5 MiB each).
#[test]
fn infer_dataset_workload() {
    // 1000 files, each 5 MiB
    let sizes: Vec<u64> = (0..1000).map(|_| 5 * 1024 * 1024).collect();
    let stats = RepoStats::scan(sizes);

    assert_eq!(stats.file_count, 1000);
    assert_eq!(stats.p50_file_size, 5 * 1024 * 1024);

    let profile = infer(&stats);
    assert_eq!(profile, Profile::dataset());
    assert_eq!(profile.target_xorb_bytes, 64 * 1024 * 1024);
    assert_eq!(profile.group_by, GroupBy::Directory);
}

/// Code workload: small files (10 KiB each).
#[test]
fn infer_code_workload() {
    // 50000 files, each 10 KiB
    let sizes: Vec<u64> = (0..50_000).map(|_| 10 * 1024).collect();
    let stats = RepoStats::scan(sizes);

    assert_eq!(stats.file_count, 50_000);
    assert_eq!(stats.p50_file_size, 10 * 1024);

    let profile = infer(&stats);
    assert_eq!(profile, Profile::code());
    assert_eq!(profile.target_xorb_bytes, 16 * 1024 * 1024);
    assert_eq!(profile.group_by, GroupBy::Hash);
    assert_eq!(profile.compression, CompressionConfig::Zstd { level: 9 });
}

/// Empty repo defaults to code profile.
#[test]
fn infer_empty_repo() {
    let stats = RepoStats::scan(vec![]);
    assert_eq!(stats.file_count, 0);
    assert_eq!(stats.p50_file_size, 0);

    let profile = infer(&stats);
    assert_eq!(profile, Profile::code());
}

/// Mixed workload: p50 is in the dataset range even though some
/// files are very large.
#[test]
fn infer_mixed_workload() {
    let mut sizes: Vec<u64> = Vec::new();
    // 80 files at 2 MiB (dataset range)
    sizes.extend((0..80).map(|_| 2 * 1024 * 1024));
    // 20 files at 500 MiB (ML range)
    sizes.extend((0..20).map(|_| 500 * 1024 * 1024));

    let stats = RepoStats::scan(sizes);
    // p50 should be 2 MiB (the 50th file in sorted order)
    assert_eq!(stats.p50_file_size, 2 * 1024 * 1024);

    let profile = infer(&stats);
    assert_eq!(profile, Profile::dataset());
}

/// Boundary: p50 exactly at 1 MiB → dataset.
#[test]
fn infer_boundary_1mib() {
    let sizes: Vec<u64> = (0..100).map(|_| 1024 * 1024).collect();
    let stats = RepoStats::scan(sizes);
    assert_eq!(stats.p50_file_size, 1024 * 1024);

    let profile = infer(&stats);
    assert_eq!(profile, Profile::dataset());
}

/// Boundary: p50 exactly at 100 MiB → dataset (not ml, since > not >=).
#[test]
fn infer_boundary_100mib() {
    let sizes: Vec<u64> = (0..100).map(|_| 100 * 1024 * 1024).collect();
    let stats = RepoStats::scan(sizes);
    assert_eq!(stats.p50_file_size, 100 * 1024 * 1024);

    let profile = infer(&stats);
    // 100 MiB is NOT > 100 MiB, so dataset
    assert_eq!(profile, Profile::dataset());
}

/// RepoStats::scan handles bounded RAM for large file counts.
#[test]
fn repo_stats_scan_bounded_ram() {
    // Simulate 10M files with small sizes — just verify it doesn't
    // blow up. We use a smaller count for test speed.
    let sizes: Vec<u64> = (0..100_000).map(|i| (i % 1000) * 1024).collect();
    let stats = RepoStats::scan(sizes);
    assert_eq!(stats.file_count, 100_000);
    assert!(stats.p50_file_size > 0);
    assert!(stats.max_file_size > 0);
}
