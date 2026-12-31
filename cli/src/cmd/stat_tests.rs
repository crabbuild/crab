use super::*;

#[test]
fn load_missing_file_returns_zeroed() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("nonexistent.json");
    let summary = load_perf_summary(&path).expect("load");
    assert_eq!(summary, MetricsSummary::zeroed());
}

#[test]
fn load_corrupt_file_returns_zeroed() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("perf-state.json");
    std::fs::write(&path, "not valid json {{{").expect("write");
    let summary = load_perf_summary(&path).expect("load");
    assert_eq!(summary, MetricsSummary::zeroed());
}

#[test]
fn load_valid_file_round_trips() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("perf-state.json");

    let original = MetricsSummary {
        push_duration_ms: 42,
        bytes_uploaded: 1024,
        fetch_duration_ms: 100,
        bytes_downloaded: 2048,
        gc_duration_ms: 10,
        gc_objects_deleted: 3,
        chunk_index_lookups: 50,
        chunk_index_hits: 25,
        shard_bloom_queries: 100,
        shard_bloom_false_positives: 2,
        staging_bytes_written: 4096,
        staging_bytes_read: 3072,
        xorbs_skipped: 5,
        clean_fastpath_taken: 8,
        xorb_fetch_requests_coalesced: 12,
        xorb_fetch_bytes_saved: 512,
        multipart_resumed_uploads: 1,
        head_list_requests: 2,
        head_point_requests: 4,
        metadb_buffered_batch_write_count: 8,
        metadb_wal_flush_count: 1,
        metadb_memtable_flush_count: 1,
        workflow_runs_total: 0,
        workflow_stages_total: 0,
        workflow_retry_attempts_total: 0,
        workflow_cache_push_bytes_total: 0,
        workflow_cache_pull_bytes_total: 0,
    };

    let json = serde_json::to_string_pretty(&original).expect("serialize");
    std::fs::write(&path, json).expect("write");

    let loaded = load_perf_summary(&path).expect("load");
    assert_eq!(loaded, original);
}

#[test]
fn classes_payload_preserves_inventory_totals_and_shares() {
    let inventory = crate::cost::inventory::Inventory {
        source: crate::cost::inventory::InventorySourceInfo::Live {
            list_concurrency: 1,
            sample_ratio: None,
        },
        scanned_at: "2026-01-01T00:00:00Z".to_owned(),
        total_objects: 3,
        total_bytes: 100,
        per_class: std::collections::BTreeMap::from([
            (
                "s3-standard".to_owned(),
                crate::cost::inventory::ClassStats {
                    objects: 2,
                    bytes: 75,
                },
            ),
            (
                "s3-glacier".to_owned(),
                crate::cost::inventory::ClassStats {
                    objects: 1,
                    bytes: 25,
                },
            ),
        ]),
        per_prefix: std::collections::BTreeMap::new(),
        heaviest_cold: Vec::new(),
    };

    let payload = classes_payload(&inventory);
    assert_eq!(payload.total_objects, 3);
    assert_eq!(payload.total_bytes, 100);
    assert_eq!(
        payload
            .classes
            .iter()
            .find(|class| class.class == "s3-standard")
            .map(|class| class.share),
        Some(0.75)
    );
    assert_eq!(
        payload
            .classes
            .iter()
            .find(|class| class.class == "s3-glacier")
            .map(|class| class.share),
        Some(0.25)
    );
}

#[test]
fn zeroed_summary_has_all_zeros() {
    let z = MetricsSummary::zeroed();
    assert_eq!(z.push_duration_ms, 0);
    assert_eq!(z.bytes_uploaded, 0);
    assert_eq!(z.fetch_duration_ms, 0);
    assert_eq!(z.bytes_downloaded, 0);
    assert_eq!(z.gc_duration_ms, 0);
    assert_eq!(z.gc_objects_deleted, 0);
    assert_eq!(z.chunk_index_lookups, 0);
    assert_eq!(z.chunk_index_hits, 0);
    assert_eq!(z.shard_bloom_queries, 0);
    assert_eq!(z.shard_bloom_false_positives, 0);
    assert_eq!(z.staging_bytes_written, 0);
    assert_eq!(z.staging_bytes_read, 0);
    assert_eq!(z.xorbs_skipped, 0);
    assert_eq!(z.clean_fastpath_taken, 0);
    assert_eq!(z.xorb_fetch_requests_coalesced, 0);
    assert_eq!(z.xorb_fetch_bytes_saved, 0);
    assert_eq!(z.multipart_resumed_uploads, 0);
    assert_eq!(z.workflow_runs_total, 0);
    assert_eq!(z.workflow_stages_total, 0);
    assert_eq!(z.workflow_retry_attempts_total, 0);
    assert_eq!(z.workflow_cache_push_bytes_total, 0);
    assert_eq!(z.workflow_cache_pull_bytes_total, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn push_plan_stats_for_missing_staging_returns_empty_inventory() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let stats = push_plan_stats_for_root(
        &tmp.path().join("missing-staging"),
        PushPlanSummaryOptions {
            verify_prepared_xorbs: true,
        },
    )
    .await
    .expect("stats for missing staging");

    assert!(stats.verified_prepared_xorbs);
    assert_eq!(stats.plan_files, 0);
    assert_eq!(stats.invalid_plan_files, 0);
    assert_eq!(stats.prepared_xorbs, 0);
    assert_eq!(stats.stale_prepared_xorb_files, 0);
}
