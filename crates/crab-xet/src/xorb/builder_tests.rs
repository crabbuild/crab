use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use bytes::Bytes;

use super::*;

#[derive(Default)]
struct TestCompressionMetrics {
    chunks_compressed: AtomicU64,
    chunks_bg4_transformed: AtomicU64,
    chunks_stored_raw: AtomicU64,
    compression_bytes_saved: AtomicU64,
}

#[derive(Debug, Clone, Copy)]
struct TestCompressionMetricsSnapshot {
    chunks_compressed: u64,
    chunks_bg4_transformed: u64,
    chunks_stored_raw: u64,
    compression_bytes_saved: u64,
}

impl TestCompressionMetrics {
    fn snapshot(&self) -> TestCompressionMetricsSnapshot {
        TestCompressionMetricsSnapshot {
            chunks_compressed: self.chunks_compressed.load(Relaxed),
            chunks_bg4_transformed: self.chunks_bg4_transformed.load(Relaxed),
            chunks_stored_raw: self.chunks_stored_raw.load(Relaxed),
            compression_bytes_saved: self.compression_bytes_saved.load(Relaxed),
        }
    }
}

impl CompressionMetrics for TestCompressionMetrics {
    fn add_chunks_compressed(&self, n: u64) {
        self.chunks_compressed.fetch_add(n, Relaxed);
    }

    fn add_chunks_bg4_transformed(&self, n: u64) {
        self.chunks_bg4_transformed.fetch_add(n, Relaxed);
    }

    fn add_chunks_stored_raw(&self, n: u64) {
        self.chunks_stored_raw.fetch_add(n, Relaxed);
    }

    fn add_compression_bytes_saved(&self, n: u64) {
        self.compression_bytes_saved.fetch_add(n, Relaxed);
    }
}

#[derive(Default)]
struct CountingPolicy {
    calls: AtomicU64,
}

impl CompressionPolicy for CountingPolicy {
    fn select(&self, _chunk_data: &[u8]) -> CompressionScheme {
        self.calls.fetch_add(1, Relaxed);
        CompressionScheme::None
    }
}

/// Helper: create a chunk with deterministic data from a seed.
fn make_chunk(seed: u32, size: usize) -> Chunk {
    let data: Vec<u8> = (0..size as u32)
        .map(|i| (i.wrapping_mul(seed.wrapping_mul(2654435761))) as u8)
        .collect();
    Chunk::new(Bytes::from(data))
}

fn push_batch_and_collect(
    builder: &mut XorbBuilder,
    batch: &[(Chunk, RunId)],
) -> Result<Vec<XorbResult>> {
    let mut completed = Vec::new();
    builder.push_batch_with_rollover_admission(
        batch,
        || Ok::<_, XetError>(()),
        |result, ()| {
            completed.push(result);
            Ok(())
        },
    )?;
    Ok(completed)
}

/// Helper: create a high-entropy chunk that resists compression.
fn make_incompressible_chunk(seed: u32, size: usize) -> Chunk {
    let data: Vec<u8> = (0..size)
        .map(|j| {
            let v = (j as u32).wrapping_add(seed.wrapping_mul(0x9E3779B9));
            let v = v ^ (v >> 16);
            let v = v.wrapping_mul(0x45d9f3b);
            let v = v ^ (v >> 16);
            v as u8
        })
        .collect();
    Chunk::new(Bytes::from(data))
}

#[test]
fn single_chunk_produces_one_xorb() {
    let mut builder = XorbBuilder::new();
    let chunk = make_chunk(1, 1024);
    let outcome = builder.push(&chunk, RunId(0)).unwrap();
    assert_eq!(outcome, PackOutcome::Packed);

    let xorbs = builder.finalize().unwrap();
    assert_eq!(xorbs.len(), 1);
    assert_eq!(xorbs[0].placements.len(), 1);
    assert!(!xorbs[0].bytes.is_empty());
}

#[test]
fn duplicate_chunk_is_deduped() {
    let mut builder = XorbBuilder::new();
    let chunk = make_chunk(42, 2048);

    assert_eq!(builder.push(&chunk, RunId(0)).unwrap(), PackOutcome::Packed);
    assert_eq!(
        builder.push(&chunk, RunId(0)).unwrap(),
        PackOutcome::Deduped
    );

    let xorbs = builder.finalize().unwrap();
    assert_eq!(xorbs.len(), 1);
    assert_eq!(xorbs[0].placements.len(), 1);
}

#[test]
fn push_batch_compresses_duplicate_hash_once() {
    let policy = Arc::new(CountingPolicy::default());
    let builder_policy: Arc<dyn CompressionPolicy> = policy.clone();
    let mut builder = XorbBuilder::with_policy(builder_policy);
    let repeated = make_chunk(42, 2048);
    let other = make_chunk(43, 2048);
    let batch = vec![
        (repeated.clone(), RunId(0)),
        (repeated.clone(), RunId(0)),
        (other, RunId(0)),
        (repeated.clone(), RunId(0)),
        (repeated, RunId(0)),
    ];

    builder.push_batch(&batch).expect("push batch");
    assert_eq!(policy.calls.load(Relaxed), 2);

    let xorbs = builder.finalize().expect("finalize");
    assert_eq!(xorbs.len(), 1);
    assert_eq!(xorbs[0].placements.len(), 2);
}

#[test]
fn raw_batch_reuses_source_bytes_without_compression_allocations() {
    let policy =
        Arc::new(FixedCompression::new(CompressionScheme::None)) as Arc<dyn CompressionPolicy>;
    let builder = XorbBuilder::with_policy(policy);
    let batch = (1_u32..=4)
        .map(|seed| (make_chunk(seed, 1024), RunId(0)))
        .collect::<Vec<_>>();

    let compressed = builder.compress_batch(&batch).unwrap();

    assert!(
        compressed
            .iter()
            .all(|(_, scheme, payload)| *scheme == CompressionScheme::None && payload.is_none())
    );
}

#[test]
fn rollover_when_target_exceeded() {
    let mut builder = XorbBuilder::new();
    let run = RunId(1);
    let chunk_size = 1024 * 1024;
    let mut rolled = false;

    for i in 0..200u32 {
        let chunk = make_incompressible_chunk(i, chunk_size);
        let outcome = builder.push(&chunk, run).unwrap();
        if outcome == PackOutcome::RolledOver {
            rolled = true;
            break;
        }
    }
    assert!(rolled, "expected a rollover before 200 chunks");

    let xorbs = builder.finalize().unwrap();
    assert!(xorbs.len() >= 2);
}

#[test]
fn xorb_hash_is_deterministic() {
    let build = || {
        let mut b = XorbBuilder::new();
        for i in 0..5u32 {
            b.push(&make_chunk(i, 4096), RunId(0)).unwrap();
        }
        b.finalize().unwrap()
    };

    let xorbs_a = build();
    let xorbs_b = build();
    assert_eq!(xorbs_a.len(), xorbs_b.len());
    for (a, b) in xorbs_a.iter().zip(xorbs_b.iter()) {
        assert_eq!(a.hash, b.hash);
        assert_eq!(a.placements.len(), b.placements.len());
    }
}

#[test]
fn serialized_xorb_fixture_is_stable() {
    let policy: Arc<dyn CompressionPolicy> =
        Arc::new(FixedCompression::new(CompressionScheme::None));
    let mut builder = XorbBuilder::with_policy(policy);
    for i in 0..20u32 {
        builder
            .push(&make_incompressible_chunk(i, 32 * 1024), RunId(7))
            .unwrap();
    }

    let xorbs = builder.finalize().unwrap();
    assert_eq!(xorbs.len(), 1);
    assert_eq!(
        blake3::hash(&xorbs[0].bytes).to_hex().to_string(),
        "a20b0fba10c3a7c73f9e0305f7ceff63d87ce05d4366e1721a0ef6a2a9b703a4"
    );
}

#[test]
fn compressed_data_decompresses_via_parser() {
    let original_data = vec![42u8; 8192];
    let chunk = Chunk::new(Bytes::from(original_data.clone()));

    let mut builder = XorbBuilder::new();
    builder.push(&chunk, RunId(0)).unwrap();
    let xorbs = builder.finalize().unwrap();

    // The xorb now includes metadata footer, so we parse it properly.
    let parsed = crate::xorb::parser::XorbParser::parse(xorbs[0].bytes.clone())
        .expect("parse should succeed");
    let recovered = parsed.get_chunk(0).expect("get_chunk should succeed");
    assert_eq!(recovered.data.as_ref(), &original_data[..]);
}

#[test]
fn push_records_pending_placements() {
    let mut builder = XorbBuilder::new();
    let c0 = make_chunk(10, 2048);
    let c1 = make_chunk(11, 4096);
    let c2 = make_chunk(12, 1024);

    builder.push(&c0, RunId(0)).unwrap();
    builder.push(&c1, RunId(0)).unwrap();
    builder.push(&c2, RunId(1)).unwrap();

    assert_eq!(builder.pending_placements.len(), 3);

    // Verify chunk_index is 0-based and sequential.
    for (i, p) in builder.pending_placements.iter().enumerate() {
        assert_eq!(p.chunk_index, i as u32);
        assert_eq!(p.xorb_hash, MerkleHash::default());
    }

    // Verify chunk hashes match.
    assert_eq!(builder.pending_placements[0].chunk_hash, c0.hash);
    assert_eq!(builder.pending_placements[1].chunk_hash, c1.hash);
    assert_eq!(builder.pending_placements[2].chunk_hash, c2.hash);

    // Verify uncompressed sizes.
    assert_eq!(builder.pending_placements[0].uncompressed_size, 2048);
    assert_eq!(builder.pending_placements[1].uncompressed_size, 4096);
    assert_eq!(builder.pending_placements[2].uncompressed_size, 1024);
}

#[test]
fn deduped_chunk_does_not_record_placement() {
    let mut builder = XorbBuilder::new();
    let chunk = make_chunk(42, 2048);

    builder.push(&chunk, RunId(0)).unwrap();
    builder.push(&chunk, RunId(0)).unwrap(); // deduped

    assert_eq!(builder.pending_placements.len(), 1);
}

#[test]
fn finalize_fills_xorb_hash_in_placements() {
    let mut builder = XorbBuilder::new();
    let c0 = make_chunk(10, 2048);
    let c1 = make_chunk(11, 4096);
    let c2 = make_chunk(12, 1024);

    builder.push(&c0, RunId(0)).unwrap();
    builder.push(&c1, RunId(0)).unwrap();
    builder.push(&c2, RunId(1)).unwrap();

    let xorbs = builder.finalize().unwrap();
    assert_eq!(xorbs.len(), 1);

    let result = &xorbs[0];
    assert_ne!(result.hash, MerkleHash::default());
    assert_eq!(result.placements.len(), 3);

    // Every placement should have the real xorb hash, not the placeholder.
    for p in &result.placements {
        assert_eq!(p.xorb_hash, result.hash);
    }

    // Verify chunk hashes and indices are preserved.
    assert_eq!(result.placements[0].chunk_hash, c0.hash);
    assert_eq!(result.placements[1].chunk_hash, c1.hash);
    assert_eq!(result.placements[2].chunk_hash, c2.hash);
    for (i, p) in result.placements.iter().enumerate() {
        assert_eq!(p.chunk_index, i as u32);
    }
}

#[test]
fn rollover_clears_pending_placements() {
    let mut builder = XorbBuilder::new();
    let run = RunId(1);
    let chunk_size = 1024 * 1024;

    for i in 0..200u32 {
        let chunk = make_incompressible_chunk(i, chunk_size);
        let outcome = builder.push(&chunk, run).unwrap();
        if outcome == PackOutcome::RolledOver {
            // After rollover, pending_placements should only contain
            // the chunk that started the new xorb.
            assert_eq!(builder.pending_placements.len(), 1);
            assert_eq!(builder.pending_placements[0].chunk_index, 0);
            return;
        }
    }
    panic!("expected a rollover before 200 chunks");
}

#[test]
fn rollover_produces_xorb_results_with_correct_placements() {
    let mut builder = XorbBuilder::new();
    let run = RunId(1);
    let chunk_size = 1024 * 1024;

    for i in 0..200u32 {
        let chunk = make_incompressible_chunk(i, chunk_size);
        let outcome = builder.push(&chunk, run).unwrap();
        if outcome == PackOutcome::RolledOver {
            // The completed xorb should have placements with the real hash.
            let taken = builder.take_completed().unwrap();
            assert_ne!(taken.hash, MerkleHash::default());
            assert!(!taken.placements.is_empty());
            for (idx, p) in taken.placements.iter().enumerate() {
                assert_eq!(p.xorb_hash, taken.hash);
                assert_eq!(p.chunk_index, idx as u32);
            }

            // Push a couple more and finalize.
            for j in 200..203u32 {
                builder
                    .push(&make_incompressible_chunk(j, chunk_size), run)
                    .unwrap();
            }
            let remaining = builder.finalize().unwrap();
            assert!(!remaining.is_empty());
            for result in &remaining {
                assert_ne!(result.hash, MerkleHash::default());
                for (idx, p) in result.placements.iter().enumerate() {
                    assert_eq!(p.xorb_hash, result.hash);
                    assert_eq!(p.chunk_index, idx as u32);
                }
            }
            return;
        }
    }
    panic!("expected a rollover before 200 chunks");
}

#[test]
fn empty_builder_produces_no_xorbs() {
    let builder = XorbBuilder::new();
    let xorbs = builder.finalize().unwrap();
    assert!(xorbs.is_empty());
}

#[test]
fn run_continuity_keeps_small_runs_together() {
    let mut builder = XorbBuilder::new();

    // Small run A: 10 KiB total (well under 1 MiB MIN_RUN_SIZE).
    for i in 0..10u32 {
        let outcome = builder.push(&make_chunk(i, 1024), RunId(1)).unwrap();
        assert_eq!(outcome, PackOutcome::Packed);
    }

    // Switch to run B — should still pack (run A was small).
    let outcome = builder.push(&make_chunk(100, 1024), RunId(2)).unwrap();
    assert_eq!(outcome, PackOutcome::Packed);

    let xorbs = builder.finalize().unwrap();
    assert_eq!(xorbs.len(), 1);
    assert_eq!(xorbs[0].placements.len(), 11);
}

#[test]
fn multiple_runs_in_single_xorb() {
    let mut builder = XorbBuilder::new();

    for i in 0..3u32 {
        builder.push(&make_chunk(i, 4096), RunId(1)).unwrap();
    }
    for i in 10..13u32 {
        builder.push(&make_chunk(i, 4096), RunId(2)).unwrap();
    }

    let xorbs = builder.finalize().unwrap();
    assert_eq!(xorbs.len(), 1);
    assert_eq!(xorbs[0].placements.len(), 6);
}

#[test]
fn has_completed_xorb_false_when_no_rollover() {
    let mut builder = XorbBuilder::new();
    assert!(!builder.has_completed_xorb());

    builder.push(&make_chunk(1, 1024), RunId(0)).unwrap();
    assert!(!builder.has_completed_xorb());
}

#[test]
fn take_completed_returns_none_when_empty() {
    let mut builder = XorbBuilder::new();
    assert!(builder.take_completed().is_none());

    builder.push(&make_chunk(1, 1024), RunId(0)).unwrap();
    assert!(builder.take_completed().is_none());
}

#[test]
fn take_completed_returns_xorb_after_rollover() {
    let mut builder = XorbBuilder::new();
    let run = RunId(1);
    let chunk_size = 1024 * 1024;

    // Push incompressible chunks until rollover.
    for i in 0..200u32 {
        let chunk = make_incompressible_chunk(i, chunk_size);
        let outcome = builder.push(&chunk, run).unwrap();
        if outcome == PackOutcome::RolledOver {
            break;
        }
    }

    assert!(builder.has_completed_xorb());
    let xorb = builder.take_completed().unwrap();
    assert!(!xorb.placements.is_empty());
    assert!(!xorb.bytes.is_empty());

    // After taking, no more completed xorbs.
    assert!(!builder.has_completed_xorb());
    assert!(builder.take_completed().is_none());
}

#[test]
fn serialized_payload_pool_reuses_allocation_across_builders() {
    let pool = SerializedPayloadPool::new(1);
    let mut first = XorbBuilder::new()
        .with_size_bounds(8, 8)
        .with_max_overshoot(0)
        .with_serialized_payload_pool(pool.clone());
    let chunk = Chunk {
        hash: MerkleHash::from([4; 32]),
        data: Bytes::from(vec![4; 8]),
    };
    first
        .push_precompressed(&chunk, CompressionScheme::None, vec![4; 8], RunId(0))
        .unwrap();
    let serialized_capacity = first.payload.capacity();
    let completed = first.finalize().unwrap().pop().unwrap();
    assert!(pool.recycle_serialized_bytes(completed.bytes));

    let mut second = XorbBuilder::new()
        .with_size_bounds(8, 8)
        .with_max_overshoot(0)
        .with_serialized_payload_pool(pool);
    second
        .push_precompressed(&chunk, CompressionScheme::None, vec![4; 8], RunId(0))
        .unwrap();

    assert!(second.payload.capacity() >= serialized_capacity);
}

#[test]
fn batch_boundary_adopts_larger_recycled_payload() {
    let pool = SerializedPayloadPool::new(1);
    let policy =
        Arc::new(FixedCompression::new(CompressionScheme::None)) as Arc<dyn CompressionPolicy>;
    let mut builder = XorbBuilder::with_policy(policy)
        .with_size_bounds(8, 8)
        .with_max_overshoot(0)
        .with_serialized_payload_pool(pool.clone());
    let batch = (1_u8..=2)
        .map(|byte| {
            (
                Chunk {
                    hash: MerkleHash::from([byte; 32]),
                    data: Bytes::from(vec![byte; 8]),
                },
                RunId(0),
            )
        })
        .collect::<Vec<_>>();

    let completed = push_batch_and_collect(&mut builder, &batch)
        .unwrap()
        .pop()
        .unwrap();
    let partial_capacity = builder.payload.capacity();
    let partial_ptr = builder.payload.as_ptr();
    assert!(pool.recycle_serialized_bytes(completed.bytes));

    assert!(
        push_batch_and_collect(&mut builder, &[])
            .unwrap()
            .is_empty()
    );
    assert!(builder.payload.capacity() > partial_capacity);
    assert_eq!(builder.payload, vec![2; 8]);
    let displaced = pool.take().unwrap();
    assert_eq!(displaced.as_ptr(), partial_ptr);
    assert_eq!(displaced.capacity(), partial_capacity);
}

#[test]
fn batch_drain_matches_serial_xorb_bytes_and_placements() {
    let policy =
        Arc::new(FixedCompression::new(CompressionScheme::None)) as Arc<dyn CompressionPolicy>;
    let batch = (1_u8..=3)
        .map(|byte| {
            (
                Chunk {
                    hash: MerkleHash::from([byte; 32]),
                    data: Bytes::from(vec![byte; 8]),
                },
                RunId(0),
            )
        })
        .collect::<Vec<_>>();
    let mut drained = XorbBuilder::with_policy(Arc::clone(&policy))
        .with_size_bounds(8, 8)
        .with_max_overshoot(0);
    let mut serial = XorbBuilder::with_policy(policy)
        .with_size_bounds(8, 8)
        .with_max_overshoot(0);

    let mut actual = push_batch_and_collect(&mut drained, &batch).unwrap();
    actual.extend(drained.finalize().unwrap());
    for (chunk, run_id) in &batch {
        serial.push(chunk, *run_id).unwrap();
    }
    let expected = serial.finalize().unwrap();

    assert_eq!(actual.len(), expected.len());
    for (actual, expected) in actual.iter().zip(expected.iter()) {
        assert_eq!(actual.hash, expected.hash);
        assert_eq!(actual.bytes, expected.bytes);
        assert_eq!(actual.payload_digest, expected.payload_digest);
        assert_eq!(actual.placements.len(), expected.placements.len());
        for (actual, expected) in actual.placements.iter().zip(&expected.placements) {
            assert_eq!(actual.chunk_hash, expected.chunk_hash);
            assert_eq!(actual.xorb_hash, expected.xorb_hash);
            assert_eq!(actual.chunk_index, expected.chunk_index);
            assert_eq!(actual.uncompressed_size, expected.uncompressed_size);
        }
    }
}

#[test]
fn rollover_admission_tokens_stay_paired_with_completed_xorbs() {
    let policy =
        Arc::new(FixedCompression::new(CompressionScheme::None)) as Arc<dyn CompressionPolicy>;
    let batch = (1_u8..=3)
        .map(|byte| {
            (
                Chunk {
                    hash: MerkleHash::from([byte; 32]),
                    data: Bytes::from(vec![byte; 8]),
                },
                RunId(0),
            )
        })
        .collect::<Vec<_>>();
    let mut builder = XorbBuilder::with_policy(policy)
        .with_size_bounds(8, 8)
        .with_max_overshoot(0);
    let mut next_token = 0_u8;
    let permit_available = Cell::new(true);

    let mut admitted = Vec::new();
    builder
        .push_batch_with_rollover_admission(
            &batch,
            || {
                assert!(permit_available.replace(false));
                next_token += 1;
                Ok::<_, XetError>(next_token)
            },
            |result, token| {
                assert!(!permit_available.replace(true));
                admitted.push((result, token));
                Ok(())
            },
        )
        .unwrap();

    assert_eq!(
        admitted.iter().map(|(_, token)| *token).collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert!(permit_available.get());
    assert_eq!(builder.completed_count(), 0);
    assert_eq!(builder.staged_count(), 1);
    assert_eq!(builder.payload.capacity(), 8);
}

#[test]
fn rollover_admission_reserves_initial_payload_once() {
    let policy =
        Arc::new(FixedCompression::new(CompressionScheme::None)) as Arc<dyn CompressionPolicy>;
    let mut builder = XorbBuilder::with_policy(policy)
        .with_size_bounds(64, 64)
        .with_max_overshoot(0);
    let batch = [(make_chunk(1, 8), RunId(0))];

    let completed = push_batch_and_collect(&mut builder, &batch).unwrap();

    assert!(completed.is_empty());
    assert!(builder.payload.capacity() >= 64);
    assert!(!builder.has_finalized_xorb);
}

#[test]
fn rollover_admission_rechecks_pool_after_wait() {
    let pool = SerializedPayloadPool::new(1);
    let policy =
        Arc::new(FixedCompression::new(CompressionScheme::None)) as Arc<dyn CompressionPolicy>;
    let mut builder = XorbBuilder::with_policy(policy)
        .with_size_bounds(8, 8)
        .with_max_overshoot(0)
        .with_serialized_payload_pool(pool.clone());
    let chunks = (1_u8..=3)
        .map(|byte| {
            (
                Chunk {
                    hash: MerkleHash::from([byte; 32]),
                    data: Bytes::from(vec![byte; 8]),
                },
                RunId(0),
            )
        })
        .collect::<Vec<_>>();

    push_batch_and_collect(&mut builder, &chunks[..1]).unwrap();
    let initial_capacity = builder.payload.capacity();
    let mut first = push_batch_and_collect(&mut builder, &chunks[1..2])
        .unwrap()
        .pop();
    let mut second = Vec::new();
    builder
        .push_batch_with_rollover_admission(
            &chunks[2..],
            || {
                assert!(pool.recycle_serialized_bytes(first.take().unwrap().bytes));
                Ok::<_, XetError>(())
            },
            |result, ()| {
                second.push(result);
                Ok(())
            },
        )
        .unwrap();

    let serialized = second.pop().unwrap().bytes.try_into_mut().unwrap();
    assert!(serialized.capacity() >= initial_capacity);
}

#[test]
fn rollover_admission_failure_leaves_current_xorb_unsealed() {
    let policy =
        Arc::new(FixedCompression::new(CompressionScheme::None)) as Arc<dyn CompressionPolicy>;
    let batch = (1_u8..=2)
        .map(|byte| {
            (
                Chunk {
                    hash: MerkleHash::from([byte; 32]),
                    data: Bytes::from(vec![byte; 8]),
                },
                RunId(0),
            )
        })
        .collect::<Vec<_>>();
    let mut builder = XorbBuilder::with_policy(policy)
        .with_size_bounds(8, 8)
        .with_max_overshoot(0);

    let error = builder
        .push_batch_with_rollover_admission(
            &batch,
            || Err::<(), _>(XetError::Internal("admission denied".to_owned())),
            |_, _| Ok(()),
        )
        .unwrap_err();

    assert!(matches!(error, XetError::Internal(message) if message == "admission denied"));
    assert_eq!(builder.completed_count(), 0);
    assert_eq!(builder.staged_count(), 1);
    let completed = push_batch_and_collect(&mut builder, &batch[1..]).unwrap();
    assert_eq!(completed.len(), 1);
}

#[test]
fn finalize_works_after_take_completed() {
    let mut builder = XorbBuilder::new();
    let run = RunId(1);
    let chunk_size = 1024 * 1024;

    // Push until rollover, then push a few more.
    let mut rolled = false;
    for i in 0..200u32 {
        let chunk = make_incompressible_chunk(i, chunk_size);
        let outcome = builder.push(&chunk, run).unwrap();
        if outcome == PackOutcome::RolledOver {
            rolled = true;
            // Push a couple more chunks after rollover.
            for j in 200..203u32 {
                builder
                    .push(&make_incompressible_chunk(j, chunk_size), run)
                    .unwrap();
            }
            break;
        }
    }
    assert!(rolled);

    // Take the completed xorb.
    let taken = builder.take_completed().unwrap();
    assert!(!taken.placements.is_empty());

    // Finalize should produce the remaining staged chunks.
    let remaining = builder.finalize().unwrap();
    assert!(!remaining.is_empty());
    assert!(!remaining[0].placements.is_empty());
}

#[test]
fn fixed_compression_default_returns_lz4() {
    let policy = FixedCompression::default();
    let data = vec![0u8; 4096];
    assert_eq!(policy.select(&data), CompressionScheme::LZ4);
}

#[test]
fn fixed_compression_ignores_chunk_content() {
    let policy = FixedCompression::new(CompressionScheme::None);
    assert_eq!(policy.select(&[0u8; 100]), CompressionScheme::None);
    assert_eq!(policy.select(&[0xFF; 8192]), CompressionScheme::None);
    assert_eq!(policy.select(&[]), CompressionScheme::None);
}

#[test]
fn fixed_compression_custom_scheme() {
    let policy = FixedCompression::new(CompressionScheme::ByteGrouping4LZ4);
    assert_eq!(
        policy.select(&[1, 2, 3]),
        CompressionScheme::ByteGrouping4LZ4
    );
}

#[test]
fn adaptive_compression_empty_data_returns_none() {
    let policy = AdaptiveCompression::default();
    assert_eq!(policy.select(&[]), CompressionScheme::None);
}

#[test]
fn adaptive_compression_compressible_data_returns_lz4() {
    let policy = AdaptiveCompression::default();
    // All-zeros: very low entropy, highly compressible → LZ4.
    let data = vec![0u8; 4096];
    assert_eq!(policy.select(&data), CompressionScheme::LZ4);
}

#[test]
fn adaptive_compression_incompressible_data_returns_none() {
    let policy = AdaptiveCompression::default();
    // Uniform byte distribution: entropy ≈ 1.0 → None.
    let mut data = Vec::with_capacity(4096);
    for _ in 0..16 {
        for b in 0..=255u8 {
            data.push(b);
        }
    }
    assert_eq!(policy.select(&data), CompressionScheme::None);
}

#[test]
fn adaptive_compression_structured_floats_returns_bg4() {
    let policy = AdaptiveCompression::default();
    // Float32 array with values in a narrow range — BG4 predictor should
    // detect the structured byte pattern and recommend byte grouping.
    let data: Vec<u8> = (0..1024u32)
        .flat_map(|i| {
            let f = (i as f32) * 0.001;
            f.to_le_bytes()
        })
        .collect();
    assert_eq!(policy.select(&data), CompressionScheme::ByteGrouping4LZ4);
}

#[test]
fn adaptive_compression_custom_threshold() {
    // With a very low threshold, even moderately compressible data is stored raw.
    let policy = AdaptiveCompression::new(0.2);
    // Two-value alternating pattern: entropy ≈ 0.125 → below 0.2 → LZ4.
    let mut data = Vec::with_capacity(4096);
    for _ in 0..2048 {
        data.push(0x00);
        data.push(0xFF);
    }
    assert_eq!(policy.select(&data), CompressionScheme::LZ4);

    // Slightly higher entropy data that exceeds the low threshold → None.
    let mut data = Vec::with_capacity(4096);
    for i in 0..4096u16 {
        data.push((i % 8) as u8);
    }
    // 8 distinct values, entropy = 3/8 = 0.375 > 0.2 → None.
    assert_eq!(policy.select(&data), CompressionScheme::None);
}

#[test]
fn adaptive_compression_default_threshold_is_0_95() {
    let policy = AdaptiveCompression::default();
    assert!((policy.entropy_threshold - 0.95).abs() < f32::EPSILON);
}

#[test]
fn compression_metrics_recorded_for_lz4_chunks() {
    let metrics = Arc::new(TestCompressionMetrics::default());
    let mut builder = XorbBuilder::new().with_metrics(Arc::clone(&metrics));

    // All-zeros: highly compressible → LZ4.
    let chunk = Chunk::new(Bytes::from(vec![0u8; 4096]));
    builder.push(&chunk, RunId(0)).unwrap();
    builder.finalize().unwrap();

    let snap = metrics.snapshot();
    assert_eq!(snap.chunks_compressed, 1);
    assert_eq!(snap.chunks_bg4_transformed, 0);
    assert_eq!(snap.chunks_stored_raw, 0);
    assert!(snap.compression_bytes_saved > 0);
}

#[test]
fn compression_metrics_recorded_for_raw_chunks() {
    let metrics = Arc::new(TestCompressionMetrics::default());
    let policy: Box<dyn CompressionPolicy> =
        Box::new(FixedCompression::new(CompressionScheme::None));
    let mut builder = XorbBuilder::with_policy(policy).with_metrics(Arc::clone(&metrics));

    let chunk = make_chunk(1, 4096);
    builder.push(&chunk, RunId(0)).unwrap();
    builder.finalize().unwrap();

    let snap = metrics.snapshot();
    assert_eq!(snap.chunks_compressed, 0);
    assert_eq!(snap.chunks_stored_raw, 1);
    assert_eq!(snap.compression_bytes_saved, 0);
}

#[test]
fn compression_metrics_recorded_for_bg4_chunks() {
    let metrics = Arc::new(TestCompressionMetrics::default());
    let policy: Box<dyn CompressionPolicy> = Box::new(AdaptiveCompression::default());
    let mut builder = XorbBuilder::with_policy(policy).with_metrics(Arc::clone(&metrics));

    // Float32 array with values in a narrow range — BG4 predictor should
    // detect the structured byte pattern.
    let data: Vec<u8> = (0..1024u32)
        .flat_map(|i| {
            let f = (i as f32) * 0.001;
            f.to_le_bytes()
        })
        .collect();
    let chunk = Chunk::new(Bytes::from(data));
    builder.push(&chunk, RunId(0)).unwrap();
    builder.finalize().unwrap();

    let snap = metrics.snapshot();
    assert_eq!(snap.chunks_bg4_transformed, 1);
    assert_eq!(snap.chunks_compressed, 0);
    assert_eq!(snap.chunks_stored_raw, 0);
    assert!(snap.compression_bytes_saved > 0);
}

#[test]
fn compression_metrics_not_recorded_without_metrics() {
    // Builder without metrics should not panic.
    let mut builder = XorbBuilder::new();
    let chunk = make_chunk(1, 4096);
    builder.push(&chunk, RunId(0)).unwrap();
    builder.finalize().unwrap();
}

#[test]
fn defrag_prevention_tracks_run_chunks_on_run_break() {
    let mut builder = XorbBuilder::new();

    // Push chunks in run A with enough compressed bytes to exceed MIN_RUN_SIZE.
    // MIN_RUN_SIZE is 1 MiB, so we need ~1 MiB of compressed data.
    // Use incompressible 256 KiB chunks — 5 of them gives ~1.25 MiB.
    for i in 0..5u32 {
        builder
            .push(&make_incompressible_chunk(i, 256 * 1024), RunId(1))
            .unwrap();
    }
    assert_eq!(builder.current_run_chunks, 5);
    assert!(builder.current_run_size >= MIN_RUN_SIZE);

    // Switch to run B — run A's chunk count should be recorded and counter reset.
    builder
        .push(&make_incompressible_chunk(100, 4096), RunId(2))
        .unwrap();
    assert_eq!(builder.current_run_chunks, 1);
}

#[test]
fn defrag_prevention_records_final_run_on_finalize() {
    let mut builder = XorbBuilder::new();

    // Push 5 chunks in a single run.
    for i in 0..5u32 {
        builder.push(&make_chunk(i, 4096), RunId(1)).unwrap();
    }
    assert_eq!(builder.current_run_chunks, 5);

    // Finalize should record the run and reset.
    let xorbs = builder.finalize().unwrap();
    assert_eq!(xorbs.len(), 1);
}

#[test]
fn defrag_prevention_not_recorded_for_empty_run() {
    let mut builder = XorbBuilder::new();

    // The first push sets current_run from None — no previous run to record.
    builder
        .push(&make_incompressible_chunk(0, 256 * 1024), RunId(1))
        .unwrap();
    assert_eq!(builder.current_run_chunks, 1);

    // Small runs (under MIN_RUN_SIZE) don't trigger a run break, so the
    // builder keeps accumulating into the same logical run even when
    // RunId changes. This is by design — run-continuity keeps small runs
    // together.
    builder
        .push(&make_incompressible_chunk(10, 4096), RunId(2))
        .unwrap();
    // No run break occurred, so chunks accumulate in the same run.
    assert_eq!(builder.current_run_chunks, 2);
}

#[test]
fn defrag_prevention_accessible_via_mut_accessor() {
    let mut builder = XorbBuilder::new();

    // Fill the defrag window so allow_dedup_on_next_range returns a meaningful result.
    for i in 0..10u32 {
        builder
            .defrag_prevention_mut()
            .add_range_to_fragmentation_estimate(20);
        let _ = i;
    }

    // With avg = 20 and default min_chunks_per_range = 16, dedup should be allowed.
    assert!(builder.defrag_prevention_mut().allow_dedup_on_next_range(5));
}

#[test]
fn extension_mode_defers_rollover_when_fragmented() {
    // When DefragPrevention says fragmentation is too high, the builder
    // should extend past TARGET_XORB_SIZE instead of sealing immediately.
    //
    // We use a small overshoot to make the test tractable: set overshoot
    // to 2 MiB so we can observe extension within a few extra chunks.
    let mut builder = XorbBuilder::new().with_max_overshoot(2 * 1024 * 1024);

    // Prime DefragPrevention with small ranges to trigger fragmentation.
    // Window size is 10, min_chunks_per_range = 16, low threshold = 8.
    // Filling with ranges of 2 chunks each → avg = 2, well below threshold.
    for _ in 0..10 {
        builder
            .defrag_prevention_mut()
            .add_range_to_fragmentation_estimate(2);
    }

    let run = RunId(1);
    let chunk_size = 1024 * 1024; // 1 MiB incompressible chunks

    // Push chunks until we exceed TARGET_XORB_SIZE.
    let mut exceeded_target = false;
    for i in 0..200u32 {
        let chunk = make_incompressible_chunk(i, chunk_size);
        let outcome = builder.push(&chunk, run).unwrap();
        if builder.in_extension() {
            exceeded_target = true;
            // In extension mode — the builder deferred the seal.
            assert_eq!(outcome, PackOutcome::Packed);
            assert!(builder.current_size > TARGET_XORB_SIZE);
            break;
        }
        if outcome == PackOutcome::RolledOver {
            // Shouldn't happen with fragmented defrag state and same run.
            panic!("expected extension mode, got rollover");
        }
    }
    assert!(
        exceeded_target,
        "builder should have entered extension mode"
    );
}

#[test]
fn extension_mode_bounded_by_max_overshoot() {
    // Extension cannot exceed TARGET_XORB_SIZE + max_xorb_overshoot.
    let overshoot = 2 * 1024 * 1024; // 2 MiB
    let mut builder = XorbBuilder::new().with_max_overshoot(overshoot);

    // Prime DefragPrevention with small ranges to trigger fragmentation.
    for _ in 0..10 {
        builder
            .defrag_prevention_mut()
            .add_range_to_fragmentation_estimate(2);
    }

    let run = RunId(1);
    let chunk_size = 1024 * 1024;

    let mut rolled = false;
    for i in 0..200u32 {
        let chunk = make_incompressible_chunk(i, chunk_size);
        let outcome = builder.push(&chunk, run).unwrap();
        if outcome == PackOutcome::RolledOver {
            rolled = true;
            break;
        }
    }
    assert!(rolled, "builder should eventually seal at the hard limit");

    // The completed xorb should be within the overshoot budget.
    let taken = builder.take_completed().unwrap();
    let max_allowed = TARGET_XORB_SIZE + overshoot;
    assert!(
        taken.bytes.len()
            <= max_allowed + FOOTER_SIZE + taken.placements.len() * CHUNK_META_ENTRY_SIZE,
        "xorb data ({}) should be within overshoot budget",
        taken.bytes.len()
    );
}

#[test]
fn no_extension_when_fragmentation_acceptable() {
    // When DefragPrevention says fragmentation is OK, the builder seals
    // at the target boundary without entering extension mode.
    let mut builder = XorbBuilder::new();

    // Prime DefragPrevention with large ranges — avg = 50, well above threshold.
    for _ in 0..10 {
        builder
            .defrag_prevention_mut()
            .add_range_to_fragmentation_estimate(50);
    }

    let run = RunId(1);
    let chunk_size = 1024 * 1024;

    let mut rolled = false;
    for i in 0..200u32 {
        let chunk = make_incompressible_chunk(i, chunk_size);
        let outcome = builder.push(&chunk, run).unwrap();
        if outcome == PackOutcome::RolledOver {
            rolled = true;
            assert!(!builder.in_extension());
            break;
        }
        // Should never enter extension mode with healthy fragmentation.
        assert!(!builder.in_extension());
    }
    assert!(rolled, "builder should seal at target boundary");
}

#[test]
fn extension_ends_on_run_break() {
    // When in extension mode and the run changes, the builder should seal.
    let overshoot = 4 * 1024 * 1024; // 4 MiB — generous overshoot
    let mut builder = XorbBuilder::new().with_max_overshoot(overshoot);

    // Prime DefragPrevention with small ranges to trigger fragmentation.
    for _ in 0..10 {
        builder
            .defrag_prevention_mut()
            .add_range_to_fragmentation_estimate(2);
    }

    let chunk_size = 256 * 1024; // 256 KiB

    // Push chunks in run A until we enter extension mode.
    let mut entered_extension = false;
    for i in 0..500u32 {
        let chunk = make_incompressible_chunk(i, chunk_size);
        builder.push(&chunk, RunId(1)).unwrap();
        if builder.in_extension() {
            entered_extension = true;
            break;
        }
    }
    assert!(entered_extension, "should enter extension mode");

    // Now push enough chunks in run A to exceed MIN_RUN_SIZE so a run
    // break is allowed, then switch to run B.
    // current_run_size is already > MIN_RUN_SIZE since we're past target.
    assert!(builder.current_run_size >= MIN_RUN_SIZE);

    // Switch to run B — should trigger a seal.
    let outcome = builder
        .push(&make_incompressible_chunk(999, chunk_size), RunId(2))
        .unwrap();
    assert_eq!(outcome, PackOutcome::RolledOver);
    assert!(!builder.in_extension());
}

#[test]
fn with_max_overshoot_sets_value() {
    let builder = XorbBuilder::new().with_max_overshoot(1234);
    assert_eq!(builder.max_xorb_overshoot, 1234);
}

#[test]
fn default_max_overshoot_is_ten_percent_of_target() {
    let builder = XorbBuilder::new();
    assert_eq!(builder.max_xorb_overshoot, TARGET_XORB_SIZE / 10);
}

#[test]
fn in_extension_false_initially() {
    let builder = XorbBuilder::new();
    assert!(!builder.in_extension());
}

#[test]
fn default_target_size_is_target_xorb_size() {
    let builder = XorbBuilder::new();
    assert_eq!(builder.target_size, TARGET_XORB_SIZE);
}

#[test]
fn default_size_bounds() {
    let builder = XorbBuilder::new();
    assert_eq!(builder.min_size, MIN_XORB_SIZE);
    assert_eq!(builder.max_size, MAX_XORB_SIZE);
}

#[test]
fn set_target_size_within_bounds() {
    let mut builder = XorbBuilder::new();
    builder.set_target_size(128 * 1024 * 1024);
    assert_eq!(builder.target_size, 128 * 1024 * 1024);
    assert_eq!(builder.max_xorb_overshoot, 128 * 1024 * 1024 / 10);
}

#[test]
fn set_target_size_clamps_below_min() {
    let mut builder = XorbBuilder::new();
    builder.set_target_size(1); // way below MIN_XORB_SIZE
    assert_eq!(builder.target_size, MIN_XORB_SIZE);
    assert_eq!(builder.max_xorb_overshoot, MIN_XORB_SIZE / 10);
}

#[test]
fn set_target_size_clamps_above_max() {
    let mut builder = XorbBuilder::new();
    builder.set_target_size(1024 * 1024 * 1024); // 1 GiB, above MAX_XORB_SIZE
    assert_eq!(builder.target_size, MAX_XORB_SIZE);
    assert_eq!(builder.max_xorb_overshoot, MAX_XORB_SIZE / 10);
}

#[test]
fn with_size_bounds_configures_bounds() {
    let builder = XorbBuilder::new().with_size_bounds(8 * 1024 * 1024, 512 * 1024 * 1024);
    assert_eq!(builder.min_size, 8 * 1024 * 1024);
    assert_eq!(builder.max_size, 512 * 1024 * 1024);
}

#[test]
fn with_size_bounds_reclamps_target() {
    // Start with default target (64 MiB), then set bounds that exclude it.
    let builder = XorbBuilder::new().with_size_bounds(128 * 1024 * 1024, 256 * 1024 * 1024);
    // Target was 64 MiB, now clamped up to min of 128 MiB.
    assert_eq!(builder.target_size, 128 * 1024 * 1024);
    assert_eq!(builder.max_xorb_overshoot, 128 * 1024 * 1024 / 10);
}

#[test]
fn with_size_bounds_min_exceeds_max_uses_min() {
    let builder = XorbBuilder::new().with_size_bounds(200 * 1024 * 1024, 100 * 1024 * 1024);
    // max is clamped to at least min.
    assert_eq!(builder.min_size, 200 * 1024 * 1024);
    assert_eq!(builder.max_size, 200 * 1024 * 1024);
}

#[test]
fn set_target_size_respects_custom_bounds() {
    let mut builder = XorbBuilder::new().with_size_bounds(32 * 1024 * 1024, 128 * 1024 * 1024);
    builder.set_target_size(10 * 1024 * 1024); // below custom min
    assert_eq!(builder.target_size, 32 * 1024 * 1024);

    builder.set_target_size(200 * 1024 * 1024); // above custom max
    assert_eq!(builder.target_size, 128 * 1024 * 1024);

    builder.set_target_size(64 * 1024 * 1024); // within bounds
    assert_eq!(builder.target_size, 64 * 1024 * 1024);
}

#[test]
fn target_size_affects_rollover_threshold() {
    // With a small target size, rollover should happen sooner.
    let small_target = MIN_XORB_SIZE; // 16 MiB
    let mut builder = XorbBuilder::new();
    builder.set_target_size(small_target);

    let run = RunId(1);
    let chunk_size = 1024 * 1024; // 1 MiB incompressible chunks
    let mut rollover_at = None;

    for i in 0..200u32 {
        let chunk = make_incompressible_chunk(i, chunk_size);
        let outcome = builder.push(&chunk, run).unwrap();
        if outcome == PackOutcome::RolledOver {
            rollover_at = Some(i);
            break;
        }
    }

    // With 16 MiB target and 1 MiB chunks, rollover should happen
    // around chunk 16-18 (accounting for overshoot).
    let idx = rollover_at.expect("expected rollover with small target");
    assert!(
        idx < 30,
        "rollover at chunk {idx}, expected sooner with 16 MiB target"
    );
}

#[test]
fn chunk_count_limit_produces_verified_xorbs_for_every_ingestion_path() {
    let chunks = (0..*MAX_XORB_CHUNKS + 2)
        .map(|index| Chunk::new(Bytes::from((index as u64).to_le_bytes().to_vec())))
        .collect::<Vec<_>>();
    let mut batch = chunks[..*MAX_XORB_CHUNKS]
        .iter()
        .cloned()
        .map(|chunk| (chunk, RunId(0)))
        .collect::<Vec<_>>();
    batch.push((chunks[0].clone(), RunId(0)));
    batch.extend(
        chunks[*MAX_XORB_CHUNKS..]
            .iter()
            .cloned()
            .map(|chunk| (chunk, RunId(0))),
    );
    let mut expected = None;
    for mode in ["serial", "precompressed", "batch", "admitted"] {
        let mut builder =
            XorbBuilder::with_policy(Arc::new(FixedCompression::new(CompressionScheme::None))
                as Arc<dyn CompressionPolicy>);
        let mut xorbs = Vec::new();
        match mode {
            "serial" => {
                for (chunk, run) in &batch {
                    builder.push(chunk, *run).unwrap();
                }
            }
            "precompressed" => {
                for (chunk, run) in &batch {
                    builder
                        .push_precompressed(
                            chunk,
                            CompressionScheme::None,
                            chunk.data.to_vec(),
                            *run,
                        )
                        .unwrap();
                }
            }
            "batch" => builder.push_batch(&batch).unwrap(),
            "admitted" => xorbs = push_batch_and_collect(&mut builder, &batch).unwrap(),
            _ => unreachable!(),
        }
        xorbs.extend(builder.finalize().unwrap());
        let mut decoded = Vec::new();
        for xorb in &xorbs {
            let parser = crate::xorb::parser::XorbParser::parse(xorb.bytes.clone()).unwrap();
            parser.verify_payload_digest().unwrap();
            parser.verify_all_chunks().unwrap();
            assert_eq!(parser.hash(), xorb.hash);
            for (index, placement) in xorb.placements.iter().enumerate() {
                assert_eq!(placement.chunk_index, index as u32);
                assert_eq!(placement.xorb_hash, xorb.hash);
                decoded.push(parser.get_chunk(index as u32).unwrap().data);
            }
        }
        assert_eq!(
            decoded,
            chunks
                .iter()
                .map(|chunk| chunk.data.clone())
                .collect::<Vec<_>>(),
            "{mode}"
        );
        assert_eq!(
            xorbs
                .iter()
                .map(|xorb| xorb.placements.len())
                .collect::<Vec<_>>(),
            vec![*MAX_XORB_CHUNKS, 2],
            "{mode}"
        );
        let bytes = xorbs
            .iter()
            .map(|xorb| xorb.bytes.clone())
            .collect::<Vec<_>>();
        if let Some(expected) = &expected {
            assert_eq!(&bytes, expected, "{mode}");
        } else {
            expected = Some(bytes);
        }
    }
}

#[test]
fn chunk_count_limit_preserves_staged_chunks_when_admission_fails() {
    let batch = (0..=*MAX_XORB_CHUNKS)
        .map(|index| {
            (
                Chunk::new(Bytes::from((index as u64).to_le_bytes().to_vec())),
                RunId(0),
            )
        })
        .collect::<Vec<_>>();
    let mut builder = XorbBuilder::with_policy(Arc::new(FixedCompression::new(
        CompressionScheme::None,
    )) as Arc<dyn CompressionPolicy>);
    builder.push_batch(&batch[..*MAX_XORB_CHUNKS]).unwrap();
    builder
        .push_batch_with_rollover_admission(
            &batch[..1],
            || -> Result<()> { panic!("dedup must not request rollover admission") },
            |_, ()| -> Result<()> { panic!("dedup must not seal the current xorb") },
        )
        .unwrap();
    let error = builder
        .push_batch_with_rollover_admission(
            &batch[*MAX_XORB_CHUNKS..],
            || Err::<(), _>(XetError::Internal("admission denied".to_owned())),
            |_, ()| -> Result<()> { panic!("failed admission must not publish a result") },
        )
        .unwrap_err();
    assert!(matches!(error, XetError::Internal(message) if message == "admission denied"));
    assert_eq!(builder.staged_count(), *MAX_XORB_CHUNKS);
    assert_eq!(builder.completed_count(), 0);
    assert!(!builder.seen.contains(&batch[*MAX_XORB_CHUNKS].0.hash));
    let mut xorbs = push_batch_and_collect(&mut builder, &batch[*MAX_XORB_CHUNKS..]).unwrap();
    xorbs.extend(builder.finalize().unwrap());
    assert_eq!(
        xorbs
            .iter()
            .map(|xorb| xorb.placements.len())
            .collect::<Vec<_>>(),
        vec![*MAX_XORB_CHUNKS, 1]
    );
    for xorb in xorbs {
        let parsed = crate::xorb::parser::XorbParser::parse(xorb.bytes).unwrap();
        parsed.verify_payload_digest().unwrap();
        parsed.verify_all_chunks().unwrap();
    }
}

#[test]
fn push_rolls_over_before_uncompressed_xorb_size_exceeds_shard_limit() {
    let mut builder = XorbBuilder::new();
    let first = make_chunk(41, 16);

    builder.staged.push(StagedChunk {
        hash: first.hash,
        uncompressed_len: u64::from(u32::MAX),
        compressed_len: 1,
        scheme: CompressionScheme::None,
    });
    builder.payload.push(0xAA);
    builder.current_size = 1;
    builder.current_uncompressed_size = u64::from(u32::MAX);
    builder.current_run = Some(RunId(1));
    builder.current_run_size = 1;
    builder.current_run_chunks = 1;
    builder.seen.insert(first.hash);
    builder.pending_placements.push(ChunkPlacement {
        chunk_hash: first.hash,
        xorb_hash: MerkleHash::default(),
        chunk_index: 0,
        uncompressed_size: u32::MAX,
    });

    let next = make_chunk(42, 16);
    let outcome = builder
        .push_precompressed(&next, CompressionScheme::None, vec![0xBB], RunId(1))
        .expect("push should roll over instead of overflowing metadata");

    assert_eq!(outcome, PackOutcome::RolledOver);
    assert_eq!(builder.completed_count(), 1);
    assert_eq!(builder.staged_count(), 1);
    assert_eq!(builder.pending_placements[0].chunk_index, 0);
    assert_eq!(
        builder.current_uncompressed_size,
        u64::try_from(next.data.len()).unwrap()
    );
}

#[test]
fn finalize_rejects_unrepresentable_chunk_metadata_without_dropping_state() {
    let mut builder = XorbBuilder::new();
    let chunk = make_chunk(42, 16);

    builder.staged.push(StagedChunk {
        hash: chunk.hash,
        uncompressed_len: u64::from(u32::MAX) + 1,
        compressed_len: 1,
        scheme: CompressionScheme::None,
    });
    builder.payload.push(0xAA);
    builder.pending_placements.push(ChunkPlacement {
        chunk_hash: chunk.hash,
        xorb_hash: MerkleHash::default(),
        chunk_index: 0,
        uncompressed_size: 16,
    });

    let err = builder
        .finalize_current()
        .expect_err("oversized chunk metadata should fail");

    assert!(err.to_string().contains("uncompressed chunk length"));
    assert_eq!(builder.staged.len(), 1);
    assert_eq!(builder.pending_placements.len(), 1);
    assert!(builder.completed.is_empty());
}
