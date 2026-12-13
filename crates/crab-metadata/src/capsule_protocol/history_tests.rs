use super::*;

fn checkpoint() -> CheckpointPointer {
    CheckpointPointer::new_layered(
        "1".repeat(64),
        100,
        0,
        100,
        "0".repeat(64),
        7,
        "2".repeat(64),
        1,
        3,
    )
    .unwrap()
}

fn run() -> CapsulePointer {
    CapsulePointer::new(
        "3".repeat(64),
        200,
        100,
        100,
        "5".repeat(64),
        0,
        vec!["4".repeat(64)],
        "2".repeat(64),
    )
    .unwrap()
}

fn state() -> HistorySegmentState {
    HistorySegmentState::new(
        BTreeMap::from([("refs/heads/main".to_owned(), "5".repeat(40))]),
        BTreeMap::new(),
        "refs/heads/main".to_owned(),
        BTreeMap::from([("refs/heads/main".to_owned(), "4".repeat(64))]),
        vec![run()],
    )
}

fn history_with_unvalidated_pointers(format: u32, capsule_count: u32) -> HistorySegment {
    let mut segment = HistorySegment::build(checkpoint(), None, state()).unwrap();
    let mut pointer = serde_json::to_value(&segment.payload.checkpoint).unwrap();
    pointer["format"] = format.into();
    segment.payload.checkpoint = serde_json::from_value(pointer).unwrap();
    let mut pointer = serde_json::to_value(&segment.payload.capsule_runs[0]).unwrap();
    pointer["capsule_count"] = capsule_count.into();
    segment.payload.capsule_runs[0] = serde_json::from_value(pointer).unwrap();
    segment.payload.previous = Some(HistorySegmentPointer {
        hash: "6".repeat(64),
        size: 100,
        covered_generation: 6,
        covered_root_digest: "7".repeat(64),
        previous_segment_hash: None,
        transaction_count: 1,
    });
    // Preserve canonical encoding and the content hash so neither masks a
    // malformed descriptor during history admission.
    segment.bytes = Bytes::from(serde_json::to_vec(&segment.payload).unwrap());
    segment.hash = blake3::hash(&segment.bytes).to_hex().to_string();
    segment
}

#[test]
fn history_rejects_unsupported_checkpoint_formats() {
    for format in [0, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, u32::MAX] {
        let segment = history_with_unvalidated_pointers(format, 1);
        let built = HistorySegment::build(
            segment.checkpoint().clone(),
            segment.previous().cloned(),
            state(),
        );
        let decoded = HistorySegment::decode(segment.bytes().clone());

        assert!(
            matches!(built, Err(MetadataError::CapsuleContract { reason, .. })
                if reason.contains("checkpoint format is unsupported")),
            "builder admitted checkpoint format {format}"
        );
        assert!(
            matches!(decoded, Err(MetadataError::CorruptObject { reason, .. })
                if reason.contains("checkpoint format is unsupported")),
            "decoder admitted checkpoint format {format}"
        );
    }
}

#[test]
fn history_rejects_implicit_checkpoint_format() {
    let segment = HistorySegment::build(checkpoint(), None, state()).unwrap();
    let body = std::str::from_utf8(segment.bytes()).unwrap();
    let field = format!("\"format\":{},", super::super::layered::CHECKPOINT_VERSION);
    assert_eq!(body.matches(&field).count(), 1);
    let bytes = Bytes::from(body.replace(&field, ""));

    let error =
        HistorySegment::decode(bytes).expect_err("an implicit retired checkpoint format must fail");

    assert!(matches!(error, MetadataError::CorruptObject { reason, .. }
        if reason.contains("format")));
}

#[test]
fn history_rejects_inconsistent_capsule_counts() {
    for count in [0, 2, u32::MAX] {
        let segment =
            history_with_unvalidated_pointers(super::super::layered::CHECKPOINT_VERSION, count);
        let mut state = state();
        state.capsule_runs = segment.capsule_runs().to_vec();
        let built = HistorySegment::build(
            segment.checkpoint().clone(),
            segment.previous().cloned(),
            state,
        );
        let decoded = HistorySegment::decode(segment.bytes().clone());

        assert!(
            matches!(built, Err(MetadataError::CapsuleContract { reason, .. })
                if reason.contains("root capsule run descriptor is invalid")),
            "builder admitted inconsistent capsule count {count}"
        );
        assert!(
            matches!(decoded, Err(MetadataError::CorruptObject { reason, .. })
                if reason.contains("root capsule run descriptor is invalid")),
            "decoder admitted inconsistent capsule count {count}"
        );
    }
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn stored_history_rejects_invalid_pointers_before_traversal() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let reads = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&reads);
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_read_request_observer(Arc::new(move |_| {
            observed.fetch_add(1, Ordering::SeqCst);
        }));
    let layout = crab_storage::StoreLayout::new(store, "history-format".to_owned());
    for (format, count, reason) in [
        (u32::MAX, 1, "checkpoint format is unsupported"),
        (
            super::super::layered::CHECKPOINT_VERSION,
            2,
            "root capsule run descriptor is invalid",
        ),
    ] {
        let segment = history_with_unvalidated_pointers(format, count);
        let pointer = segment.pointer().unwrap();
        layout
            .store()
            .put(
                &layout.capsule_history_segment_path(segment.hash()),
                segment.bytes().clone(),
            )
            .await
            .unwrap();
        reads.store(0, Ordering::SeqCst);

        let result = super::super::load_history_chain(&layout, &pointer, 8, 1024 * 1024).await;

        assert!(
            matches!(result, Err(MetadataError::CorruptObject { reason: actual, .. })
            if actual.contains(reason))
        );
        assert_eq!(reads.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn history_segment_round_trips_with_exact_pointer() {
    let segment = HistorySegment::build(checkpoint(), None, state()).unwrap();
    let decoded = HistorySegment::decode(segment.bytes().clone()).unwrap();

    assert_eq!(decoded, segment);
    assert_eq!(decoded.pointer().unwrap().hash(), segment.hash());
    assert_eq!(decoded.pointer().unwrap().transaction_count(), 1);
    assert_eq!(decoded.refs()["refs/heads/main"], "5".repeat(40));
}

#[test]
fn history_segment_retry_has_stable_identity() {
    let first = HistorySegment::build(checkpoint(), None, state()).unwrap();
    let retry = HistorySegment::build(checkpoint(), None, state()).unwrap();

    assert_eq!(first.bytes(), retry.bytes());
    assert_eq!(first.hash(), retry.hash());
}

#[test]
fn history_without_new_transactions_retains_checkpoint_and_refs() {
    let mut state = state();
    state.capsule_runs.clear();
    let checkpoint = CheckpointPointer::new_layered(
        "1".repeat(64),
        100,
        0,
        100,
        "0".repeat(64),
        7,
        "2".repeat(64),
        1,
        3,
    )
    .unwrap();
    let segment = HistorySegment::build(checkpoint.clone(), None, state.clone()).unwrap();
    let decoded = HistorySegment::decode(segment.bytes().clone()).unwrap();
    let pointer = decoded.pointer().unwrap();

    validate_history_pointer(&pointer).unwrap();
    assert_eq!(pointer.transaction_count(), 0);
    assert_eq!(decoded.checkpoint(), &checkpoint);
    assert_eq!(decoded.refs(), &state.refs);
    assert_eq!(
        decoded.compacted_ref_transactions(),
        &state.compacted_ref_transactions
    );
}

#[test]
fn history_retains_shared_transactions_in_distinct_runs() {
    let mut state = state();
    // Another ref compacted the shared publication together with its own
    // successor. Both physical runs can still be used by the checkpoint.
    state.capsule_runs.push(
        CapsulePointer::new(
            "6".repeat(64),
            300,
            200,
            100,
            "5".repeat(64),
            1,
            vec!["4".repeat(64), "7".repeat(64)],
            "2".repeat(64),
        )
        .unwrap(),
    );
    let segment = HistorySegment::build(checkpoint(), None, state.clone()).unwrap();
    let decoded = HistorySegment::decode(segment.bytes().clone()).unwrap();

    assert_eq!(decoded.capsule_runs(), state.capsule_runs);
    assert_eq!(decoded.pointer().unwrap().transaction_count(), 2);
}

#[test]
fn history_segment_rejects_duplicate_physical_runs() {
    let mut state = state();
    state.capsule_runs.push(run());

    let error = HistorySegment::build(checkpoint(), None, state)
        .expect_err("duplicate capsule run must fail");

    assert!(
        matches!(error, MetadataError::CapsuleContract { reason, .. }
        if reason == "history segment repeats a capsule run")
    );
}

#[test]
fn history_segment_detects_noncanonical_or_corrupt_bytes() {
    let segment = HistorySegment::build(checkpoint(), None, state()).unwrap();
    let mut bytes = segment.bytes().to_vec();
    bytes.push(b' ');

    let error = HistorySegment::decode(Bytes::from(bytes))
        .expect_err("noncanonical history bytes must fail");

    assert!(matches!(error, MetadataError::CorruptObject { .. }));
}
