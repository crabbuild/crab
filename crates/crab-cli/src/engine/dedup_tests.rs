use super::*;

fn hash(seed: u64) -> MerkleHash {
    MerkleHash::from([seed, seed, seed, seed])
}

fn xorb_ref(xorb_seed: u64, idx: u32) -> XorbRef {
    XorbRef {
        xorb_hash: hash(xorb_seed),
        chunk_index: idx,
        uncompressed_size: 0,
    }
}

// --- Classifier tests ---

#[test]
fn new_classifier_has_empty_session() {
    let c = Classifier::new();
    assert_eq!(c.session_seen_count(), 0);
}

#[test]
fn classify_new_chunk_returns_new() {
    let c = Classifier::new();
    let idx = ChunkIndex::new();
    let h = hash(1);
    assert_eq!(c.classify(&h, &idx), ChunkClass::New);
}

#[test]
fn classify_existing_chunk_returns_existing() {
    let c = Classifier::new();
    let mut idx = ChunkIndex::new();
    let h = hash(1);
    let xr = xorb_ref(100, 0);
    idx.insert(h, xr);

    assert_eq!(c.classify(&h, &idx), ChunkClass::Existing(xr));
}

#[test]
fn classify_staged_chunk_returns_staged() {
    let mut c = Classifier::new();
    let idx = ChunkIndex::new();
    let h = hash(1);

    c.mark_seen(h);
    assert_eq!(c.classify(&h, &idx), ChunkClass::Staged);
}

#[test]
fn repo_first_precedence_existing_over_staged() {
    let mut c = Classifier::new();
    let mut idx = ChunkIndex::new();
    let h = hash(1);
    let xr = xorb_ref(100, 0);

    // Mark as both staged and existing in ChunkIndex.
    c.mark_seen(h);
    idx.insert(h, xr);

    // ChunkIndex hit (class A) must win over session seen (class B).
    assert_eq!(c.classify(&h, &idx), ChunkClass::Existing(xr));
}

#[test]
fn session_dedup_prevents_duplicate_new() {
    let mut c = Classifier::new();
    let idx = ChunkIndex::new();
    let h = hash(42);

    // First time: New.
    assert_eq!(c.classify(&h, &idx), ChunkClass::New);

    // Mark as seen.
    c.mark_seen(h);

    // Second time: Staged.
    assert_eq!(c.classify(&h, &idx), ChunkClass::Staged);
}

#[test]
fn session_seen_count_tracks_unique_hashes() {
    let mut c = Classifier::new();
    c.mark_seen(hash(1));
    c.mark_seen(hash(2));
    c.mark_seen(hash(1)); // duplicate
    assert_eq!(c.session_seen_count(), 2);
}

// --- FilePlan tests ---

#[test]
fn file_plan_records_classifications() {
    let mut plan = FilePlan::new(hash(10));
    plan.record(&ChunkClass::Existing(xorb_ref(100, 0)), 1024);
    plan.record(&ChunkClass::Staged, 2048);
    plan.record(&ChunkClass::New, 4096);

    assert_eq!(plan.total_chunks, 3);
    assert_eq!(plan.existing_chunks, 1);
    assert_eq!(plan.staged_chunks, 1);
    assert_eq!(plan.new_chunks, 1);
    assert_eq!(plan.total_bytes, 7168);
}

#[test]
fn file_plan_dedup_ratio() {
    let mut plan = FilePlan::new(hash(10));
    plan.record(&ChunkClass::Existing(xorb_ref(100, 0)), 100);
    plan.record(&ChunkClass::Existing(xorb_ref(100, 1)), 100);
    plan.record(&ChunkClass::New, 100);

    let ratio = plan.dedup_ratio();
    assert!((ratio - 2.0 / 3.0).abs() < 1e-10);
}

#[test]
fn file_plan_empty_dedup_ratio_is_zero() {
    let plan = FilePlan::new(hash(10));
    assert_eq!(plan.dedup_ratio(), 0.0);
}

// --- FileStats tests ---

#[test]
fn file_stats_aggregates_plans() {
    let mut stats = FileStats::new();

    let mut plan1 = FilePlan::new(hash(1));
    plan1.record(&ChunkClass::Existing(xorb_ref(100, 0)), 100);
    plan1.record(&ChunkClass::New, 100);

    let mut plan2 = FilePlan::new(hash(2));
    plan2.record(&ChunkClass::Existing(xorb_ref(200, 0)), 200);
    plan2.record(&ChunkClass::Existing(xorb_ref(200, 1)), 200);
    plan2.record(&ChunkClass::New, 200);

    stats.add(&plan1);
    stats.add(&plan2);

    assert_eq!(stats.total_files, 2);
    assert_eq!(stats.total_chunks, 5);
    assert_eq!(stats.existing_chunks, 3);
    assert_eq!(stats.new_chunks, 2);
    assert!((stats.dedup_ratio - 0.6).abs() < 1e-10);
}

#[test]
fn file_stats_empty_ratio_is_zero() {
    let stats = FileStats::new();
    assert_eq!(stats.dedup_ratio, 0.0);
}

#[test]
fn file_stats_all_existing_ratio_is_one() {
    let mut stats = FileStats::new();
    let mut plan = FilePlan::new(hash(1));
    plan.record(&ChunkClass::Existing(xorb_ref(100, 0)), 100);
    plan.record(&ChunkClass::Existing(xorb_ref(100, 1)), 100);
    stats.add(&plan);

    assert!((stats.dedup_ratio - 1.0).abs() < 1e-10);
}

// --- Three-tier classify_with_context tests ---

#[test]
fn classify_with_context_tier1_hit() {
    let c = Classifier::new();
    let mut idx = ChunkIndex::new();
    let h = hash(1);
    let xr = xorb_ref(100, 0);
    idx.insert(h, xr);

    let ctx = DedupContext {
        chunk_index: &idx,
        persistent_index: None,
        shard_files: &[],
    };
    assert_eq!(c.classify_with_context(&h, &ctx), ChunkClass::Existing(xr));
}

#[test]
fn classify_with_context_tier2_hit() {
    let c = Classifier::new();
    let idx = ChunkIndex::new();

    let dir = tempfile::TempDir::new().unwrap();
    let pi = PersistentChunkIndex::open_or_create(&dir.path().join("test.sqlite")).unwrap();
    let h = hash(1);
    let xr = xorb_ref(100, 0);
    pi.install_shard(hash(999), &[(h, xr)]).unwrap();

    let ctx = DedupContext {
        chunk_index: &idx,
        persistent_index: Some(&pi),
        shard_files: &[],
    };
    assert_eq!(c.classify_with_context(&h, &ctx), ChunkClass::Existing(xr));
}

#[test]
fn classify_with_context_tier1_wins_over_tier2() {
    let c = Classifier::new();
    let mut idx = ChunkIndex::new();
    let h = hash(1);
    let xr_tier1 = xorb_ref(100, 0);
    let xr_tier2 = xorb_ref(200, 0);
    idx.insert(h, xr_tier1);

    let dir = tempfile::TempDir::new().unwrap();
    let pi = PersistentChunkIndex::open_or_create(&dir.path().join("test.sqlite")).unwrap();
    pi.install_shard(hash(999), &[(h, xr_tier2)]).unwrap();

    let ctx = DedupContext {
        chunk_index: &idx,
        persistent_index: Some(&pi),
        shard_files: &[],
    };
    // Tier 1 should win.
    assert_eq!(
        c.classify_with_context(&h, &ctx),
        ChunkClass::Existing(xr_tier1)
    );
}

#[test]
fn classify_with_context_falls_through_to_new() {
    let c = Classifier::new();
    let idx = ChunkIndex::new();

    let ctx = DedupContext {
        chunk_index: &idx,
        persistent_index: None,
        shard_files: &[],
    };
    assert_eq!(c.classify_with_context(&hash(42), &ctx), ChunkClass::New);
}

#[test]
fn classify_with_context_session_seen_returns_staged() {
    let mut c = Classifier::new();
    let idx = ChunkIndex::new();
    let h = hash(1);
    c.mark_seen(h);

    let ctx = DedupContext {
        chunk_index: &idx,
        persistent_index: None,
        shard_files: &[],
    };
    assert_eq!(c.classify_with_context(&h, &ctx), ChunkClass::Staged);
}

#[test]
fn classify_with_context_remote_wins_over_session() {
    let mut c = Classifier::new();
    let mut idx = ChunkIndex::new();
    let h = hash(1);
    let xr = xorb_ref(100, 0);
    c.mark_seen(h);
    idx.insert(h, xr);

    let ctx = DedupContext {
        chunk_index: &idx,
        persistent_index: None,
        shard_files: &[],
    };
    assert_eq!(c.classify_with_context(&h, &ctx), ChunkClass::Existing(xr));
}

// --- lookup_three_tier tests ---

#[test]
fn lookup_three_tier_tier1_hit() {
    let mut idx = ChunkIndex::new();
    let h = hash(1);
    let xr = xorb_ref(100, 0);
    idx.insert(h, xr);

    let ctx = DedupContext {
        chunk_index: &idx,
        persistent_index: None,
        shard_files: &[],
    };
    assert_eq!(lookup_three_tier(&h, &ctx), Some(xr));
}

#[test]
fn lookup_three_tier_tier2_hit() {
    let idx = ChunkIndex::new();

    let dir = tempfile::TempDir::new().unwrap();
    let pi = PersistentChunkIndex::open_or_create(&dir.path().join("test.sqlite")).unwrap();
    let h = hash(1);
    let xr = xorb_ref(100, 0);
    pi.install_shard(hash(999), &[(h, xr)]).unwrap();

    let ctx = DedupContext {
        chunk_index: &idx,
        persistent_index: Some(&pi),
        shard_files: &[],
    };
    assert_eq!(lookup_three_tier(&h, &ctx), Some(xr));
}

#[test]
fn lookup_three_tier_miss_returns_none() {
    let idx = ChunkIndex::new();

    let ctx = DedupContext {
        chunk_index: &idx,
        persistent_index: None,
        shard_files: &[],
    };
    assert_eq!(lookup_three_tier(&hash(42), &ctx), None);
}
