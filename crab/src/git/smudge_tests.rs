use super::*;
use crate::core::context::AppContext;

// --- Mock implementations ---

struct MockFileIndexResolver {
    /// Maps file_hash → shard_hash.
    index: HashMap<[u8; 32], [u8; 32]>,
    /// Maps file_hash → shard_hash for the fallback scan.
    shard_list: HashMap<[u8; 32], [u8; 32]>,
}

impl FileIndexResolver for MockFileIndexResolver {
    fn resolve_file_index(
        &self,
        file_hash: &[u8; 32],
        _shard_hint: Option<&[u8; 32]>,
    ) -> crab_vfs::Result<Option<[u8; 32]>> {
        Ok(self.index.get(file_hash).copied())
    }

    fn scan_shard_list_for_file(&self, file_hash: &[u8; 32]) -> crab_vfs::Result<Option<[u8; 32]>> {
        Ok(self.shard_list.get(file_hash).copied())
    }
}

struct MockShardLoader {
    /// Maps (shard_hash, file_hash) → terms.
    terms: HashMap<([u8; 32], [u8; 32]), Vec<ReconstructionTerm>>,
}

impl ShardLoader for MockShardLoader {
    fn load_reconstruction_terms(
        &self,
        shard_hash: &[u8; 32],
        file_hash: &[u8; 32],
    ) -> crab_vfs::Result<Vec<ReconstructionTerm>> {
        Ok(self
            .terms
            .get(&(*shard_hash, *file_hash))
            .cloned()
            .unwrap_or_default())
    }
}

struct MockXorbFetcher {
    /// Maps xorb_hash → full xorb content.
    xorbs: HashMap<[u8; 32], Vec<u8>>,
}

impl XorbFetcher for MockXorbFetcher {
    fn fetch_range(&self, xorb_hash: &[u8; 32], range: Range<u64>) -> crab_vfs::Result<Vec<u8>> {
        let data = self
            .xorbs
            .get(xorb_hash)
            .ok_or_else(|| crab_vfs::VfsError::NotFound {
                path: format!("xorb/{}", hex_encode(xorb_hash)),
            })?;
        let start = range.start as usize;
        let end = range.end as usize;
        if end > data.len() {
            return Err(crab_vfs::VfsError::NotFound {
                path: format!("xorb/{} range {start}..{end}", hex_encode(xorb_hash)),
            });
        }
        Ok(data[start..end].to_vec())
    }
}

// --- Helper to build a complete mock smudge scenario ---

fn build_test_scenario(content: &[u8]) -> (SmudgeSession, Vec<u8>) {
    let file_hash: [u8; 32] = *blake3::hash(content).as_bytes();
    let chunk_hash: [u8; 32] = *blake3::hash(content).as_bytes();
    let shard_hash = [0xAA; 32];
    let xorb_hash = [0xBB; 32];

    let pointer = Pointer {
        file_hash,
        size: content.len() as u64,
        shard_hint: None,
    };

    let mut index = HashMap::new();
    index.insert(file_hash, shard_hash);

    let mut terms_map = HashMap::new();
    terms_map.insert(
        (shard_hash, file_hash),
        vec![ReconstructionTerm {
            xorb_hash,
            offset: 0,
            length: content.len() as u64,
            chunk_hash,
        }],
    );

    let mut xorbs = HashMap::new();
    xorbs.insert(xorb_hash, content.to_vec());

    let ctx = AppContext::default();
    let session = SmudgeSession::with_deps(
        ctx,
        Box::new(MockFileIndexResolver {
            index,
            shard_list: HashMap::new(),
        }),
        Box::new(MockShardLoader { terms: terms_map }),
        Box::new(MockXorbFetcher { xorbs }),
        Duration::from_secs(10),
        DEFAULT_SMUDGE_BATCH_MEMORY_BYTES,
    );

    (session, pointer.serialize())
}

// --- SmudgeSession tests ---

#[tokio::test]
async fn smudge_round_trip() {
    let content = b"hello smudge world";
    let (session, pointer_bytes) = build_test_scenario(content);
    let result = session.smudge_file(&pointer_bytes).await.unwrap();
    assert_eq!(result, content);
}

#[tokio::test]
async fn smudge_empty_file() {
    let content = b"";
    let (session, pointer_bytes) = build_test_scenario(content);
    let result = session.smudge_file(&pointer_bytes).await.unwrap();
    assert_eq!(result, content.as_slice());
}

#[tokio::test]
async fn smudge_file_index_fallback() {
    let content = b"fallback content";
    let file_hash: [u8; 32] = *blake3::hash(content).as_bytes();
    let chunk_hash = file_hash;
    let shard_hash = [0xCC; 32];
    let xorb_hash = [0xDD; 32];

    let pointer = Pointer {
        file_hash,
        size: content.len() as u64,
        shard_hint: None,
    };

    // File-index has no entry, but shard-list scan finds it.
    let mut shard_list = HashMap::new();
    shard_list.insert(file_hash, shard_hash);

    let mut terms_map = HashMap::new();
    terms_map.insert(
        (shard_hash, file_hash),
        vec![ReconstructionTerm {
            xorb_hash,
            offset: 0,
            length: content.len() as u64,
            chunk_hash,
        }],
    );

    let mut xorbs = HashMap::new();
    xorbs.insert(xorb_hash, content.to_vec());

    let ctx = AppContext::default();
    let session = SmudgeSession::with_deps(
        ctx,
        Box::new(MockFileIndexResolver {
            index: HashMap::new(),
            shard_list,
        }),
        Box::new(MockShardLoader { terms: terms_map }),
        Box::new(MockXorbFetcher { xorbs }),
        Duration::from_secs(10),
        DEFAULT_SMUDGE_BATCH_MEMORY_BYTES,
    );

    let result = session.smudge_file(&pointer.serialize()).await.unwrap();
    assert_eq!(result, content);
}

#[tokio::test]
async fn smudge_not_found_when_no_shard() {
    let content = b"orphan file";
    let file_hash: [u8; 32] = *blake3::hash(content).as_bytes();

    let pointer = Pointer {
        file_hash,
        size: content.len() as u64,
        shard_hint: None,
    };

    let ctx = AppContext::default();
    let session = SmudgeSession::with_deps(
        ctx,
        Box::new(NoopFileIndexResolver),
        Box::new(NoopShardLoader),
        Box::new(NoopXorbFetcher),
        Duration::from_secs(10),
        DEFAULT_SMUDGE_BATCH_MEMORY_BYTES,
    );

    let err = session.smudge_file(&pointer.serialize()).await.unwrap_err();
    assert!(matches!(err, CrabError::NotFound { .. }));
}

#[tokio::test]
async fn smudge_timeout() {
    let content = b"timeout test";
    let file_hash: [u8; 32] = *blake3::hash(content).as_bytes();

    let pointer = Pointer {
        file_hash,
        size: content.len() as u64,
        shard_hint: None,
    };

    // Use a resolver that always returns None, forcing the fallback
    // scan which also returns None. With a very short timeout and
    // a slow resolver, we'd hit the timeout. For this test, we use
    // a zero-duration timeout to guarantee it fires.
    let ctx = AppContext::default();
    let session = SmudgeSession::with_deps(
        ctx,
        Box::new(NoopFileIndexResolver),
        Box::new(NoopShardLoader),
        Box::new(NoopXorbFetcher),
        Duration::from_nanos(1), // effectively instant timeout
        DEFAULT_SMUDGE_BATCH_MEMORY_BYTES,
    );

    // The operation may either timeout or complete with NotFound —
    // both are acceptable since the timeout is racing with the
    // synchronous resolver. We just verify no panic and no partial output.
    let result = session.smudge_file(&pointer.serialize()).await;
    assert!(result.is_err());
}

// --- Smudge gate tests ---

#[test]
fn smudge_gate_passes_on_match() {
    let content = b"verified content";
    let hash = *blake3::hash(content).as_bytes();
    assert!(smudge_gate_verify(content, &hash, content.len() as u64).is_ok());
}

#[test]
fn smudge_gate_rejects_size_mismatch() {
    let content = b"some content";
    let hash = *blake3::hash(content).as_bytes();
    let err = smudge_gate_verify(content, &hash, 999).unwrap_err();
    assert!(matches!(err, CrabError::CorruptObject { .. }));
}

#[test]
fn smudge_gate_rejects_hash_mismatch() {
    let content = b"some content";
    let wrong_hash = [0xFF; 32];
    let err = smudge_gate_verify(content, &wrong_hash, content.len() as u64).unwrap_err();
    assert!(matches!(err, CrabError::CorruptObject { .. }));
}

// --- SmudgeQueue tests ---

#[tokio::test]
async fn smudge_queue_enqueue_and_drain() {
    let mut queue = SmudgeQueue::new(4);
    assert_eq!(queue.pending_count(), 0);

    queue.enqueue(SmudgeRequest {
        pathname: "a.bin".into(),
        pointer_bytes: vec![1, 2, 3],
    });
    queue.enqueue(SmudgeRequest {
        pathname: "b.bin".into(),
        pointer_bytes: vec![4, 5, 6],
    });
    assert_eq!(queue.pending_count(), 2);

    let batch = queue.drain_batch();
    assert_eq!(batch.len(), 2);
    assert_eq!(queue.pending_count(), 0);
}

#[tokio::test]
async fn smudge_queue_semaphore_bounds_concurrency() {
    let queue = SmudgeQueue::new(2);

    let _p1 = queue.acquire_permit().await.unwrap();
    let _p2 = queue.acquire_permit().await.unwrap();

    // Third acquire should not complete immediately.
    let result = tokio::time::timeout(Duration::from_millis(50), queue.acquire_permit()).await;
    assert!(result.is_err(), "third permit should block");
}

// --- Coalescing tests ---

#[test]
fn coalesce_adjacent_terms() {
    let xorb = [0x11; 32];
    let terms = vec![
        ReconstructionTerm {
            xorb_hash: xorb,
            offset: 0,
            length: 1000,
            chunk_hash: [0x01; 32],
        },
        ReconstructionTerm {
            xorb_hash: xorb,
            offset: 1000,
            length: 1000,
            chunk_hash: [0x02; 32],
        },
    ];

    let refs: Vec<&ReconstructionTerm> = terms.iter().collect();
    let coalesced = coalesce_terms(xorb, &refs);

    assert_eq!(coalesced.len(), 1, "adjacent terms should coalesce");
    assert_eq!(coalesced[0].range, 0..2000);
    assert_eq!(coalesced[0].terms.len(), 2);
}

#[test]
fn coalesce_with_small_gap() {
    let xorb = [0x22; 32];
    let gap_bytes = COALESCE_GAP as u64 * ESTIMATED_CHUNK_SIZE;

    let terms = vec![
        ReconstructionTerm {
            xorb_hash: xorb,
            offset: 0,
            length: 1000,
            chunk_hash: [0x01; 32],
        },
        ReconstructionTerm {
            xorb_hash: xorb,
            offset: 1000 + gap_bytes, // exactly at the gap limit
            length: 1000,
            chunk_hash: [0x02; 32],
        },
    ];

    let refs: Vec<&ReconstructionTerm> = terms.iter().collect();
    let coalesced = coalesce_terms(xorb, &refs);

    assert_eq!(coalesced.len(), 1, "gap within limit should coalesce");
}

#[test]
fn no_coalesce_with_large_gap() {
    let xorb = [0x33; 32];
    let gap_bytes = COALESCE_GAP as u64 * ESTIMATED_CHUNK_SIZE + 1;

    let terms = vec![
        ReconstructionTerm {
            xorb_hash: xorb,
            offset: 0,
            length: 1000,
            chunk_hash: [0x01; 32],
        },
        ReconstructionTerm {
            xorb_hash: xorb,
            offset: 1000 + gap_bytes,
            length: 1000,
            chunk_hash: [0x02; 32],
        },
    ];

    let refs: Vec<&ReconstructionTerm> = terms.iter().collect();
    let coalesced = coalesce_terms(xorb, &refs);

    assert_eq!(
        coalesced.len(),
        2,
        "gap exceeding limit should not coalesce"
    );
}

#[test]
fn coalesce_empty_terms() {
    let coalesced = coalesce_terms([0; 32], &[]);
    assert!(coalesced.is_empty());
}

#[test]
fn coalesce_single_term() {
    let xorb = [0x44; 32];
    let term = ReconstructionTerm {
        xorb_hash: xorb,
        offset: 100,
        length: 500,
        chunk_hash: [0x01; 32],
    };
    let coalesced = coalesce_terms(xorb, &[&term]);

    assert_eq!(coalesced.len(), 1);
    assert_eq!(coalesced[0].range, 100..600);
    assert_eq!(coalesced[0].terms.len(), 1);
    assert_eq!(coalesced[0].terms[0].relative_offset, 0);
}

// --- SmudgeBatch tests ---

#[test]
fn batch_resolve_groups_by_xorb() {
    let mut batch = SmudgeBatch::new(DEFAULT_SMUDGE_BATCH_MEMORY_BYTES);

    let xorb_a = [0xAA; 32];
    let xorb_b = [0xBB; 32];

    batch.try_add_file(
        [0x01; 32],
        vec![
            ReconstructionTerm {
                xorb_hash: xorb_a,
                offset: 0,
                length: 1000,
                chunk_hash: [0x10; 32],
            },
            ReconstructionTerm {
                xorb_hash: xorb_b,
                offset: 0,
                length: 2000,
                chunk_hash: [0x20; 32],
            },
        ],
    );

    batch.try_add_file(
        [0x02; 32],
        vec![ReconstructionTerm {
            xorb_hash: xorb_a,
            offset: 1000,
            length: 1000,
            chunk_hash: [0x30; 32],
        }],
    );

    let plan = batch.resolve();

    // xorb_a should have its two terms coalesced into one range.
    let xorb_a_ranges: Vec<_> = plan.iter().filter(|r| r.xorb_hash == xorb_a).collect();
    assert_eq!(xorb_a_ranges.len(), 1);
    assert_eq!(xorb_a_ranges[0].range, 0..2000);
    assert_eq!(xorb_a_ranges[0].terms.len(), 2);

    // xorb_b should have one range.
    let xorb_b_ranges: Vec<_> = plan.iter().filter(|r| r.xorb_hash == xorb_b).collect();
    assert_eq!(xorb_b_ranges.len(), 1);
}

#[test]
fn batch_memory_cap_rejects_overflow() {
    let mut batch = SmudgeBatch::new(1000);

    let added = batch.try_add_file(
        [0x01; 32],
        vec![ReconstructionTerm {
            xorb_hash: [0xAA; 32],
            offset: 0,
            length: 800,
            chunk_hash: [0x10; 32],
        }],
    );
    assert!(added);

    // This would push us over 1000 bytes.
    let added = batch.try_add_file(
        [0x02; 32],
        vec![ReconstructionTerm {
            xorb_hash: [0xBB; 32],
            offset: 0,
            length: 300,
            chunk_hash: [0x20; 32],
        }],
    );
    assert!(!added, "should reject when memory cap exceeded");
}

#[test]
fn batch_split_produces_sub_batches() {
    let mut batch = SmudgeBatch::new(500);

    // Force-add two files that together exceed the cap.
    // First file fits.
    batch.try_add_file(
        [0x01; 32],
        vec![ReconstructionTerm {
            xorb_hash: [0xAA; 32],
            offset: 0,
            length: 400,
            chunk_hash: [0x10; 32],
        }],
    );

    // Manually insert a second file to test split logic.
    batch.file_terms.insert(
        [0x02; 32],
        vec![ReconstructionTerm {
            xorb_hash: [0xBB; 32],
            offset: 0,
            length: 400,
            chunk_hash: [0x20; 32],
        }],
    );
    batch.current_memory = 800;

    let sub_batches = batch.split_if_needed();
    assert!(sub_batches.len() >= 2, "should split into multiple batches");
}

// --- Metrics helper tests ---

#[test]
fn coalescing_metrics_counts_saved_requests() {
    let ranges = vec![CoalescedRange {
        xorb_hash: [0; 32],
        range: 0..2000,
        terms: vec![
            CoalescedTerm {
                relative_offset: 0,
                length: 1000,
                chunk_hash: [0x01; 32],
            },
            CoalescedTerm {
                relative_offset: 1000,
                length: 1000,
                chunk_hash: [0x02; 32],
            },
        ],
    }];

    let (requests_saved, _bytes_saved) = compute_coalescing_metrics(2, &ranges);
    assert_eq!(requests_saved, 1, "2 terms → 1 range = 1 request saved");
}

// --- Metrics integration ---

#[tokio::test]
async fn smudge_increments_bloom_queries() {
    let content = b"metrics test";
    let (session, pointer_bytes) = build_test_scenario(content);
    let _ = session.smudge_file(&pointer_bytes).await;
    assert!(session.ctx.metrics().snapshot().shard_bloom_queries >= 1);
}
