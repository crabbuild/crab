use super::*;

#[test]
fn new_metrics_are_zeroed() {
    let m = Metrics::new();
    let snap = m.snapshot();
    assert_eq!(
        snap,
        MetricsSnapshot {
            chunk_index_persistent_hits: 0,
            shard_bloom_queries: 0,
            shard_bloom_false_positives: 0,
            staging_compression_ratio: 0,
            adaptive_threshold_effective: 0,
            chunk_index_lookups: 0,
            chunk_index_hits: 0,
            chunk_index_shards_installed: 0,
            chunk_index_entries: 0,
            staging_segments_sealed: 0,
            staging_segments_compacted: 0,
            staging_bytes_written: 0,
            staging_bytes_read: 0,
            staging_fsyncs: 0,
            staging_compactions_skipped_inflight: 0,
            push_stream_backpressure_events: 0,
            head_list_requests: 0,
            head_point_requests: 0,
            head_check_errors: 0,
            xorbs_skipped: 0,
            cas_pipelined_commits: 0,
            clean_fastpath_taken: 0,
            clean_fastpath_false_positives: 0,
            shard_hint_hits: 0,
            shard_hint_misses: 0,
            prefetch_started: 0,
            prefetch_completed: 0,
            prefetch_bytes: 0,
            prefetch_cache_hits: 0,
            xorb_fetch_requests_coalesced: 0,
            xorb_fetch_bytes_saved: 0,
            smudge_batch_size: 0,
            multipart_resumed_uploads: 0,
            upload_concurrency_current: 0,
            dedup_total_bytes: 0,
            dedup_saved_bytes: 0,
            dedup_new_bytes: 0,
            dedup_defrag_prevented_bytes: 0,
            dedup_global_bytes: 0,
            chunks_compressed: 0,
            chunks_bg4_transformed: 0,
            chunks_stored_raw: 0,
            compression_bytes_saved: 0,
            fuse_read_count: 0,
            fuse_read_bytes: 0,
            hydration_queue_depth: 0,
            cache_hits: 0,
            cache_misses: 0,
            chunk_cache_hits: 0,
            chunk_cache_misses: 0,
            chunk_cache_bytes: 0,
            push_duration_ms: 0,
            bytes_uploaded: 0,
            fetch_duration_ms: 0,
            bytes_downloaded: 0,
            gc_duration_ms: 0,
            gc_objects_deleted: 0,
            import_files_total: 0,
            import_versions_total: 0,
            import_commits_total: 0,
            import_bytes_source_total: 0,
            import_bytes_staged_total: 0,
            import_failures_total: 0,
            workflow_stages_executed: 0,
            workflow_stage_cache_hits_local: 0,
            workflow_stage_cache_hits_remote: 0,
            workflow_stages_failed: 0,
            workflow_stage_retry_attempts: 0,
            workflow_journal_resumes: 0,
            workflow_runs_total: 0,
            workflow_stages_total: 0,
            workflow_retry_attempts_total: 0,
            workflow_cache_push_bytes_total: 0,
            workflow_cache_pull_bytes_total: 0,
            tier_plans_generated: 0,
            tier_plans_applied: 0,
            tier_apply_failures: 0,
            tier_lifecycle_conflicts: 0,
            hydrate_restore_requests_s3_standard: 0,
            hydrate_restore_requests_s3_expedited: 0,
            hydrate_restore_requests_s3_bulk: 0,
            hydrate_restore_requests_azure_high: 0,
            hydrate_restore_requests_azure_standard: 0,
            hydrate_restore_completions: 0,
            hydrate_restore_timeouts: 0,
            gc_blocked_early_delete: 0,
            gc_force_early_delete: 0,
            optimize_xorbs_processed: 0,
            optimize_xorbs_corrupt: 0,
            cost_inventory_objects_scanned: 0,
            speculation_hydrates_total: 0,
            speculation_hits_total: 0,
            speculation_evictions_total: 0,
            manifest_cas_conflicts_total: 0,
            manifest_cas_failures_total: 0,
            metadb_close_on_drop_count: 0,
            metadb_file_index_entries: 0,
            metadb_file_index_sstables: 0,
            metadb_file_index_wal_segments: 0,
            metadb_chunk_index_entries: 0,
            metadb_chunk_index_sstables: 0,
            metadb_chunk_index_wal_segments: 0,
            metadb_chunk_index_cache_entries: 0,
            metadb_chunk_index_cache_size_bytes: 0,
            metadb_get_count: 0,
            metadb_get_hits: 0,
            metadb_batch_get_count: 0,
            metadb_batch_write_count: 0,
            metadb_buffered_batch_write_count: 0,
            metadb_wal_flush_count: 0,
            metadb_memtable_flush_count: 0,
            metadb_write_bytes: 0,
            metadb_open_count: 0,
            metadb_close_count: 0,
            metadb_chunk_index_cache_hits: 0,
            metadb_chunk_index_cache_misses: 0,
            metadb_chunk_index_cache_lazy_fills: 0,
            metadb_last_push_batch_ms: 0,
            metadb_last_compaction_ms: 0,
        }
    );
}

#[test]
fn increment_and_snapshot_round_trip() {
    let m = Metrics::new();

    m.inc_chunk_index_persistent_hits();
    m.inc_shard_bloom_queries();
    m.inc_shard_bloom_queries();
    m.inc_shard_bloom_queries();
    m.inc_shard_bloom_false_positives();
    m.inc_staging_compression_ratio(750);
    m.inc_adaptive_threshold_effective(250);

    let snap = m.snapshot();
    assert_eq!(snap.chunk_index_persistent_hits, 1);
    assert_eq!(snap.shard_bloom_queries, 3);
    assert_eq!(snap.shard_bloom_false_positives, 1);
    assert_eq!(snap.staging_compression_ratio, 750);
    assert_eq!(snap.adaptive_threshold_effective, 250);
}

#[test]
fn counters_are_monotonic_across_many_increments() {
    let m = Metrics::new();
    for _ in 0..1_000 {
        m.inc_shard_bloom_queries();
    }
    assert_eq!(m.snapshot().shard_bloom_queries, 1_000);
}

#[test]
fn snapshot_is_independent_copy() {
    let m = Metrics::new();
    m.inc_chunk_index_persistent_hits();
    let snap1 = m.snapshot();

    m.inc_chunk_index_persistent_hits();
    let snap2 = m.snapshot();

    assert_eq!(snap1.chunk_index_persistent_hits, 1);
    assert_eq!(snap2.chunk_index_persistent_hits, 2);
}

#[test]
fn head_list_requests_increment_and_add() {
    let m = Metrics::new();
    m.inc_head_list_requests();
    assert_eq!(m.snapshot().head_list_requests, 1);

    m.add_head_list_requests(4);
    assert_eq!(m.snapshot().head_list_requests, 5);
}

#[test]
fn head_point_requests_increment_and_add() {
    let m = Metrics::new();
    m.inc_head_point_requests();
    assert_eq!(m.snapshot().head_point_requests, 1);

    m.add_head_point_requests(9);
    assert_eq!(m.snapshot().head_point_requests, 10);
}

#[test]
fn head_check_errors_increment_and_add() {
    let m = Metrics::new();
    m.inc_head_check_errors();
    assert_eq!(m.snapshot().head_check_errors, 1);

    m.add_head_check_errors(4);
    assert_eq!(m.snapshot().head_check_errors, 5);
}

#[test]
fn xorbs_skipped_increment_and_add() {
    let m = Metrics::new();
    m.inc_xorbs_skipped();
    assert_eq!(m.snapshot().xorbs_skipped, 1);

    m.add_xorbs_skipped(7);
    assert_eq!(m.snapshot().xorbs_skipped, 8);
}

#[test]
fn shard_hint_counters_increment_independently() {
    let m = Metrics::new();
    m.inc_shard_hint_hits();
    m.inc_shard_hint_hits();
    m.inc_shard_hint_misses();

    let snap = m.snapshot();
    assert_eq!(snap.shard_hint_hits, 2);
    assert_eq!(snap.shard_hint_misses, 1);
}

#[test]
fn prefetch_counters_increment_independently() {
    let m = Metrics::new();
    m.inc_prefetch_started();
    m.inc_prefetch_started();
    m.inc_prefetch_completed();
    m.add_prefetch_bytes(4096);
    m.inc_prefetch_cache_hits();

    let snap = m.snapshot();
    assert_eq!(snap.prefetch_started, 2);
    assert_eq!(snap.prefetch_completed, 1);
    assert_eq!(snap.prefetch_bytes, 4096);
    assert_eq!(snap.prefetch_cache_hits, 1);
}

#[test]
fn chunk_cache_counters_accumulate_and_override() {
    let m = Metrics::new();
    m.inc_chunk_cache_hits();
    m.add_chunk_cache_hits(4);
    m.inc_chunk_cache_misses();
    m.add_chunk_cache_misses(2);
    m.set_chunk_cache_bytes(10_000);

    let snap = m.snapshot();
    assert_eq!(snap.chunk_cache_hits, 5);
    assert_eq!(snap.chunk_cache_misses, 3);
    assert_eq!(snap.chunk_cache_bytes, 10_000);

    // set_chunk_cache_bytes is absolute, not additive.
    m.set_chunk_cache_bytes(42);
    assert_eq!(m.snapshot().chunk_cache_bytes, 42);
}

#[test]
fn operation_counters_add_and_accumulate() {
    let m = Metrics::new();

    m.add_push_duration_ms(150);
    m.add_push_duration_ms(200);
    m.add_bytes_uploaded(1024);
    m.add_fetch_duration_ms(300);
    m.add_bytes_downloaded(2048);
    m.add_gc_duration_ms(500);
    m.add_gc_objects_deleted(10);
    m.add_gc_objects_deleted(5);

    let snap = m.snapshot();
    assert_eq!(snap.push_duration_ms, 350);
    assert_eq!(snap.bytes_uploaded, 1024);
    assert_eq!(snap.fetch_duration_ms, 300);
    assert_eq!(snap.bytes_downloaded, 2048);
    assert_eq!(snap.gc_duration_ms, 500);
    assert_eq!(snap.gc_objects_deleted, 15);
}

#[test]
fn import_counters_accumulate_independently() {
    let m = Metrics::new();
    m.add_import_files_total(3);
    m.add_import_versions_total(7);
    m.inc_import_commits_total();
    m.inc_import_commits_total();
    m.add_import_bytes_source_total(1_000_000);
    m.add_import_bytes_staged_total(900_000);
    m.inc_import_failures_total();

    let snap = m.snapshot();
    assert_eq!(snap.import_files_total, 3);
    assert_eq!(snap.import_versions_total, 7);
    assert_eq!(snap.import_commits_total, 2);
    assert_eq!(snap.import_bytes_source_total, 1_000_000);
    assert_eq!(snap.import_bytes_staged_total, 900_000);
    assert_eq!(snap.import_failures_total, 1);
}

#[test]
fn summary_reflects_snapshot_values() {
    let m = Metrics::new();
    m.add_push_duration_ms(100);
    m.add_bytes_uploaded(512);
    m.add_fetch_duration_ms(200);
    m.add_bytes_downloaded(1024);
    m.add_gc_duration_ms(50);
    m.add_gc_objects_deleted(3);
    m.inc_chunk_index_lookups();
    m.inc_chunk_index_hits();

    let summary = m.snapshot().summary();
    assert_eq!(summary.push_duration_ms, 100);
    assert_eq!(summary.bytes_uploaded, 512);
    assert_eq!(summary.fetch_duration_ms, 200);
    assert_eq!(summary.bytes_downloaded, 1024);
    assert_eq!(summary.gc_duration_ms, 50);
    assert_eq!(summary.gc_objects_deleted, 3);
    assert_eq!(summary.chunk_index_lookups, 1);
    assert_eq!(summary.chunk_index_hits, 1);
}

#[test]
fn summary_display_contains_sections() {
    let m = Metrics::new();
    m.add_push_duration_ms(42);
    m.add_gc_objects_deleted(7);

    let text = m.snapshot().summary().to_string();
    assert!(text.contains("Push:"));
    assert!(text.contains("Fetch:"));
    assert!(text.contains("GC:"));
    assert!(text.contains("42"));
    assert!(text.contains("7"));
}

#[test]
fn set_dedup_metrics_copies_all_fields() {
    use xet_data::deduplication::DeduplicationMetrics;

    let m = Metrics::new();
    let dm = DeduplicationMetrics {
        total_bytes: 10_000,
        deduped_bytes: 7_000,
        new_bytes: 3_000,
        defrag_prevented_dedup_bytes: 500,
        deduped_bytes_by_global_dedup: 2_000,
        ..DeduplicationMetrics::default()
    };

    m.set_dedup_metrics(&dm);
    let snap = m.snapshot();
    assert_eq!(snap.dedup_total_bytes, 10_000);
    assert_eq!(snap.dedup_saved_bytes, 7_000);
    assert_eq!(snap.dedup_new_bytes, 3_000);
    assert_eq!(snap.dedup_defrag_prevented_bytes, 500);
    assert_eq!(snap.dedup_global_bytes, 2_000);

    // Calling again overwrites (absolute store, not additive).
    let dm2 = DeduplicationMetrics {
        total_bytes: 42,
        deduped_bytes: 0,
        new_bytes: 42,
        defrag_prevented_dedup_bytes: 0,
        deduped_bytes_by_global_dedup: 0,
        ..DeduplicationMetrics::default()
    };
    m.set_dedup_metrics(&dm2);
    let snap2 = m.snapshot();
    assert_eq!(snap2.dedup_total_bytes, 42);
    assert_eq!(snap2.dedup_saved_bytes, 0);
}

#[test]
fn workflow_counters_default_to_zero_and_increment_by_one() {
    let m = Metrics::new();
    let zero = m.snapshot();
    assert_eq!(zero.workflow_stages_executed, 0);
    assert_eq!(zero.workflow_stage_cache_hits_local, 0);
    assert_eq!(zero.workflow_stage_cache_hits_remote, 0);
    assert_eq!(zero.workflow_stages_failed, 0);
    assert_eq!(zero.workflow_stage_retry_attempts, 0);
    assert_eq!(zero.workflow_journal_resumes, 0);
    assert_eq!(zero.workflow_runs_total, 0);
    assert_eq!(zero.workflow_stages_total, 0);
    assert_eq!(zero.workflow_retry_attempts_total, 0);
    assert_eq!(zero.workflow_cache_push_bytes_total, 0);
    assert_eq!(zero.workflow_cache_pull_bytes_total, 0);

    m.inc_workflow_stages_executed();
    m.inc_workflow_stage_cache_hits_local();
    m.inc_workflow_stage_cache_hits_remote();
    m.inc_workflow_stages_failed();
    m.inc_workflow_stage_retry_attempts();
    m.inc_workflow_journal_resumes();
    m.inc_workflow_runs_total();
    m.inc_workflow_stages_total();
    m.inc_workflow_retry_attempts_total();
    m.add_workflow_cache_push_bytes_total(1024);
    m.add_workflow_cache_pull_bytes_total(2048);

    let snap = m.snapshot();
    assert_eq!(snap.workflow_stages_executed, 1);
    assert_eq!(snap.workflow_stage_cache_hits_local, 1);
    assert_eq!(snap.workflow_stage_cache_hits_remote, 1);
    assert_eq!(snap.workflow_stages_failed, 1);
    assert_eq!(snap.workflow_stage_retry_attempts, 1);
    assert_eq!(snap.workflow_journal_resumes, 1);
    assert_eq!(snap.workflow_runs_total, 1);
    assert_eq!(snap.workflow_stages_total, 1);
    assert_eq!(snap.workflow_retry_attempts_total, 1);
    assert_eq!(snap.workflow_cache_push_bytes_total, 1024);
    assert_eq!(snap.workflow_cache_pull_bytes_total, 2048);
}

#[test]
fn workflow_counters_accumulate_across_many_increments() {
    let m = Metrics::new();
    for _ in 0..100 {
        m.inc_workflow_stages_executed();
        m.inc_workflow_stage_retry_attempts();
    }
    let snap = m.snapshot();
    assert_eq!(snap.workflow_stages_executed, 100);
    assert_eq!(snap.workflow_stage_retry_attempts, 100);
    // Untouched counters remain zero.
    assert_eq!(snap.workflow_stage_cache_hits_local, 0);
    assert_eq!(snap.workflow_stages_failed, 0);
}

#[test]
fn storage_economy_counters_default_to_zero_and_increment() {
    let m = Metrics::new();
    let zero = m.snapshot();
    assert_eq!(zero.tier_plans_generated, 0);
    assert_eq!(zero.tier_plans_applied, 0);
    assert_eq!(zero.tier_apply_failures, 0);
    assert_eq!(zero.tier_lifecycle_conflicts, 0);
    assert_eq!(zero.hydrate_restore_requests_s3_standard, 0);
    assert_eq!(zero.hydrate_restore_requests_s3_expedited, 0);
    assert_eq!(zero.hydrate_restore_requests_s3_bulk, 0);
    assert_eq!(zero.hydrate_restore_requests_azure_high, 0);
    assert_eq!(zero.hydrate_restore_requests_azure_standard, 0);
    assert_eq!(zero.hydrate_restore_completions, 0);
    assert_eq!(zero.hydrate_restore_timeouts, 0);
    assert_eq!(zero.gc_blocked_early_delete, 0);
    assert_eq!(zero.gc_force_early_delete, 0);
    assert_eq!(zero.optimize_xorbs_processed, 0);
    assert_eq!(zero.optimize_xorbs_corrupt, 0);
    assert_eq!(zero.cost_inventory_objects_scanned, 0);

    m.inc_tier_plans_generated();
    m.inc_tier_plans_applied();
    m.inc_tier_apply_failures();
    m.inc_tier_lifecycle_conflicts();
    m.inc_hydrate_restore_requests_s3_standard();
    m.inc_hydrate_restore_requests_s3_expedited();
    m.inc_hydrate_restore_requests_s3_bulk();
    m.inc_hydrate_restore_requests_azure_high();
    m.inc_hydrate_restore_requests_azure_standard();
    m.inc_hydrate_restore_completions();
    m.inc_hydrate_restore_timeouts();
    m.inc_gc_blocked_early_delete();
    m.inc_gc_force_early_delete();
    m.inc_optimize_xorbs_processed();
    m.inc_optimize_xorbs_corrupt();
    m.add_cost_inventory_objects_scanned(500);

    let snap = m.snapshot();
    assert_eq!(snap.tier_plans_generated, 1);
    assert_eq!(snap.tier_plans_applied, 1);
    assert_eq!(snap.tier_apply_failures, 1);
    assert_eq!(snap.tier_lifecycle_conflicts, 1);
    assert_eq!(snap.hydrate_restore_requests_s3_standard, 1);
    assert_eq!(snap.hydrate_restore_requests_s3_expedited, 1);
    assert_eq!(snap.hydrate_restore_requests_s3_bulk, 1);
    assert_eq!(snap.hydrate_restore_requests_azure_high, 1);
    assert_eq!(snap.hydrate_restore_requests_azure_standard, 1);
    assert_eq!(snap.hydrate_restore_completions, 1);
    assert_eq!(snap.hydrate_restore_timeouts, 1);
    assert_eq!(snap.gc_blocked_early_delete, 1);
    assert_eq!(snap.gc_force_early_delete, 1);
    assert_eq!(snap.optimize_xorbs_processed, 1);
    assert_eq!(snap.optimize_xorbs_corrupt, 1);
    assert_eq!(snap.cost_inventory_objects_scanned, 500);
}

#[test]
fn speculation_counters_default_to_zero_and_increment() {
    let m = Metrics::new();
    let zero = m.snapshot();
    assert_eq!(zero.speculation_hydrates_total, 0);
    assert_eq!(zero.speculation_hits_total, 0);
    assert_eq!(zero.speculation_evictions_total, 0);

    m.inc_speculation_hydrates_total();
    m.inc_speculation_hydrates_total();
    m.inc_speculation_hits_total();
    m.inc_speculation_evictions_total();
    m.inc_speculation_evictions_total();
    m.inc_speculation_evictions_total();

    let snap = m.snapshot();
    assert_eq!(snap.speculation_hydrates_total, 2);
    assert_eq!(snap.speculation_hits_total, 1);
    assert_eq!(snap.speculation_evictions_total, 3);
}

#[test]
fn persisted_deltas_accumulate_and_preserve_tuning_state() {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("perf-state.json");
    std::fs::write(&path, r#"{"samples":[0.25]}"#).expect("seed state");

    let mut first = MetricsSummary::zeroed();
    first.bytes_uploaded = 12;
    first.metadb_wal_flush_count = 1;
    persist_metrics_delta(&path, &first).expect("persist first delta");

    let mut second = MetricsSummary::zeroed();
    second.bytes_uploaded = 30;
    second.head_point_requests = 4;
    persist_metrics_delta(&path, &second).expect("persist second delta");

    let loaded = load_metrics_summary(&path).expect("load counters");
    assert_eq!(loaded.bytes_uploaded, 42);
    assert_eq!(loaded.metadb_wal_flush_count, 1);
    assert_eq!(loaded.head_point_requests, 4);
    let value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(path).expect("read state")).expect("parse state");
    assert_eq!(value["samples"], serde_json::json!([0.25]));
}

#[test]
fn current_deltas_preserve_historical_buffered_write_totals() {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("perf-state.json");
    std::fs::write(&path, r#"{"metadb_buffered_batch_write_count":8}"#)
        .expect("seed historical counters");
    let metrics = Metrics::new();
    metrics.add_bytes_uploaded(64);
    persist_metrics_delta(&path, &metrics.snapshot().summary()).expect("persist current delta");

    let mut expected = MetricsSummary::zeroed();
    expected.metadb_buffered_batch_write_count = 8;
    expected.bytes_uploaded = 64;
    assert_eq!(
        load_metrics_summary(&path).expect("load counters"),
        expected
    );
}

#[test]
fn partial_older_summary_defaults_missing_counters() {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("perf-state.json");
    std::fs::write(&path, r#"{"bytes_uploaded":9}"#).expect("seed state");

    let loaded = load_metrics_summary(&path).expect("load counters");
    assert_eq!(loaded.bytes_uploaded, 9);
    assert_eq!(loaded.metadb_memtable_flush_count, 0);
}
