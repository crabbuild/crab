use super::*;

#[test]
fn pristine_origin_requires_every_initial_authority_field() {
    type Change = (&'static str, fn(&mut RepositoryRoot));
    let changes: &[Change] = &[
        ("version", |root| root.version = 3),
        ("repository identity", |root| {
            root.repository_id = "2".repeat(64)
        }),
        ("invalid identity", |root| {
            root.repository_id.clear();
            root.ref_epoch.clear();
        }),
        ("epoch", |root| root.ref_epoch = "2".repeat(64)),
        ("generation", |root| root.generation = 1),
        ("parent", |root| {
            root.parent_root_digest = Some("2".repeat(64))
        }),
        ("transaction base", |root| {
            root.latest_transaction_base_digest = Some("2".repeat(64))
        }),
        ("refs", |root| {
            root.refs.insert("refs/heads/main".into(), "a".repeat(40));
        }),
        ("peeled refs", |root| {
            root.peeled_refs
                .insert("refs/tags/v1".into(), "a".repeat(40));
        }),
        ("HEAD", |root| root.head = "refs/tags/v1".into()),
        ("checkpoint", |root| {
            root.checkpoint = checkpointed_record().root().checkpoint.clone()
        }),
        ("history", |root| {
            root.history = checkpointed_record().root().history.clone()
        }),
        ("frontier", |root| {
            root.capsule_frontier.push(
                CapsulePointer::new(
                    "2".repeat(64),
                    2,
                    1,
                    1,
                    "3".repeat(64),
                    0,
                    vec!["4".repeat(64)],
                    "5".repeat(64),
                )
                .unwrap(),
            );
        }),
        ("compacted positions", |root| {
            root.compacted_ref_transactions
                .insert("refs/heads/main".into(), "2".repeat(64));
        }),
        ("depth", |root| root.delta_depth = 1),
        ("fence", |root| {
            root.gc_fence = Some(GcFence::new("2".repeat(64), 1).unwrap())
        }),
        ("capabilities", |root| {
            root.capabilities.insert("unknown".into());
        }),
    ];
    for version in [1, 2] {
        let mut origin = RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap();
        origin.version = version;
        let mut alternate_head = origin.clone();
        alternate_head.head = "refs/heads/topic".into();
        assert!(alternate_head.is_pristine_origin());
        let encoded = RootRecord::encode(origin.clone()).unwrap();
        assert!(
            RootRecord::decode(encoded.bytes().clone())
                .unwrap()
                .root()
                .is_pristine_origin()
        );
        for &(name, change) in changes {
            let mut changed = origin.clone();
            change(&mut changed);
            assert!(!changed.is_pristine_origin(), "version {version}: {name}");
        }
    }
}

#[test]
fn pristine_origin_refuses_an_unborn_upgrade_successor() {
    let mut original = RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap();
    original.version = 1;
    let record = RootRecord::encode(original).unwrap();
    let successor = record
        .root()
        .upgrade_unborn(record.digest(), "2".repeat(64))
        .unwrap();
    assert!(record.root().is_pristine_origin());
    assert!(!successor.is_pristine_origin());
}

#[test]
fn run_pointer_requires_explicit_control_suffix() {
    let pointer = CapsulePointer::new(
        "1".repeat(64),
        200,
        100,
        100,
        "2".repeat(64),
        0,
        vec!["3".repeat(64)],
        "4".repeat(64),
    )
    .unwrap();
    for field in ["control_offset", "control_size", "footer_hash"] {
        let mut encoded = serde_json::to_value(&pointer).unwrap();
        encoded.as_object_mut().unwrap().remove(field);
        assert!(
            serde_json::from_value::<CapsulePointer>(encoded).is_err(),
            "missing {field}"
        );
    }
    assert!(
        CapsulePointer::new(
            "1".repeat(64),
            200,
            0,
            0,
            "",
            0,
            vec!["3".repeat(64)],
            "4".repeat(64),
        )
        .is_err()
    );
}

#[test]
fn run_pointer_validates_bounded_size_class_counts() {
    let transactions = (1..=500)
        .map(|sequence| format!("{sequence:064x}"))
        .collect::<Vec<_>>();
    let pointer = CapsulePointer::new(
        "1".repeat(64),
        200,
        100,
        100,
        "2".repeat(64),
        9,
        transactions.clone(),
        "4".repeat(64),
    )
    .unwrap();

    assert_eq!(pointer.capsule_count(), 500);
    assert!(
        CapsulePointer::new(
            pointer.hash(),
            pointer.size(),
            pointer.control_offset(),
            pointer.control_size(),
            pointer.footer_hash(),
            8,
            transactions,
            pointer.newest_base_root_digest(),
        )
        .is_err()
    );
}

#[test]
fn root_round_trip_preserves_digest_and_generation() {
    let root = RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap();
    let encoded = RootRecord::encode(root).unwrap();

    let decoded = RootRecord::decode(encoded.bytes().clone()).unwrap();

    assert_eq!(decoded.digest(), encoded.digest());
    assert_eq!(decoded.root().generation(), 0);
}

#[test]
fn root_rejects_corrupt_digest() {
    let root = RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap();
    let encoded = RootRecord::encode(root).unwrap();
    let mut bytes = encoded.bytes().to_vec();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;

    let error = RootRecord::decode(Bytes::from(bytes)).expect_err("corruption must fail");

    assert!(matches!(error, MetadataError::CorruptObject { .. }));
}

#[test]
fn linked_format_two_rejects_flat_development_envelopes_even_when_unborn() {
    let root = RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap();
    let record = RootRecord::encode(root).unwrap();
    assert_eq!(&record.bytes()[..12], b"CRBROOT2\0\0\0\x02");
    let mut bytes = record.bytes().to_vec();
    bytes[..8].copy_from_slice(b"CRBROOT1");
    bytes.truncate(bytes.len() - ROOT_DIGEST_BYTES);
    bytes.extend_from_slice(blake3::hash(&bytes).as_bytes());
    assert!(matches!(RootRecord::decode(bytes.into()),
        Err(MetadataError::CorruptObject { reason, .. }) if reason.contains("unsupported root envelope")));
}

#[test]
fn root_rejects_envelopes_and_payloads_without_read_retention() {
    let root = RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap();
    for (envelope_version, payload_version) in [(3_u32, 3), (4, ROOT_VERSION), (ROOT_VERSION, 4)] {
        let mut payload = serde_json::to_value(&root).unwrap();
        payload["version"] = serde_json::json!(payload_version);
        let payload = serde_json::to_vec(&payload).unwrap();
        let mut bytes = ROOT_MAGIC.to_vec();
        bytes.extend_from_slice(&envelope_version.to_be_bytes());
        bytes.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        bytes.extend_from_slice(&payload);
        bytes.extend_from_slice(blake3::hash(&bytes).as_bytes());
        assert!(matches!(RootRecord::decode(bytes.into()),
            Err(MetadataError::CorruptObject { reason, .. }) if reason.contains("version")));
    }
}

fn advance_with_synthetic_run(record: &RootRecord, sequence: u64) -> Result<RootRecord> {
    let transaction_id = format!("{:064x}", sequence + 10);
    let mut frontier = record.root().capsule_frontier().to_vec();
    let mut level = 0_u8;
    let mut transaction_ids = vec![transaction_id.clone()];
    while frontier
        .last()
        .is_some_and(|pointer| pointer.level() == level)
    {
        let older = frontier
            .pop()
            .ok_or_else(|| contract_error("synthetic frontier became empty"))?;
        let mut merged = older.transaction_ids().to_vec();
        merged.extend(transaction_ids);
        transaction_ids = merged;
        level += 1;
    }
    frontier.push(CapsulePointer::new(
        format!(
            "{:064x}",
            sequence.saturating_mul(16) + u64::from(level) + 1
        ),
        2,
        1,
        1,
        "f".repeat(64),
        level,
        transaction_ids,
        record.digest(),
    )?);
    RootRecord::encode(record.root().advance(
        record.digest(),
        BTreeMap::new(),
        BTreeMap::new(),
        frontier,
        &transaction_id,
    )?)
}

#[test]
fn delta_limit_requires_checkpoint_before_transaction_501() {
    let mut record =
        RootRecord::encode(RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap())
            .unwrap();
    for generation in 0..MAX_DELTA_DEPTH {
        record = advance_with_synthetic_run(&record, u64::from(generation)).unwrap();
    }

    let error = advance_with_synthetic_run(&record, u64::from(MAX_DELTA_DEPTH))
        .expect_err("checkpoint must bound the transaction window");

    assert!(matches!(error, MetadataError::CapsuleContract { .. }));
}

fn checkpointed_record() -> RootRecord {
    let mut record =
        RootRecord::encode(RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap())
            .unwrap();
    for generation in 0..10 {
        record = advance_with_synthetic_run(&record, generation).unwrap();
    }
    let pointer = CheckpointPointer::new_layered(
        "b".repeat(64),
        100,
        0,
        100,
        "0".repeat(64),
        record.root().generation(),
        record.digest(),
        1,
        1,
    )
    .unwrap();
    let history = crate::capsule_protocol::HistorySegment::build(
        pointer.clone(),
        None,
        crate::capsule_protocol::HistorySegmentState::new(
            BTreeMap::new(),
            BTreeMap::new(),
            "refs/heads/main".to_owned(),
            BTreeMap::new(),
            record.root().capsule_frontier().to_vec(),
        ),
    )
    .unwrap()
    .pointer()
    .unwrap();
    let checkpoint_root = record
        .root()
        .install_checkpoint(record.digest(), pointer, Some(history))
        .unwrap();
    RootRecord::encode(checkpoint_root).unwrap()
}

#[test]
fn root_rejects_retired_or_implicit_checkpoint_formats() {
    let record = checkpointed_record();
    let payload = serde_json::to_string(record.root()).unwrap();
    let field = format!("\"format\":{},", super::super::layered::CHECKPOINT_VERSION);
    assert_eq!(payload.matches(&field).count(), 1);
    for replacement in [
        "",
        "\"format\":0,",
        "\"format\":2,",
        "\"format\":9,",
        "\"format\":10,",
        "\"format\":11,",
        "\"format\":3,",
        "\"format\":4,",
        "\"format\":5,",
        "\"format\":6,",
        "\"format\":7,",
        "\"format\":8,",
    ] {
        let payload = payload.replace(&field, replacement);
        // Recompute the envelope digest so only format admission can fail.
        let mut bytes = ROOT_MAGIC.to_vec();
        bytes.extend_from_slice(&ROOT_VERSION.to_be_bytes());
        bytes.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        bytes.extend_from_slice(payload.as_bytes());
        bytes.extend_from_slice(blake3::hash(&bytes).as_bytes());

        let error = RootRecord::decode(Bytes::from(bytes))
            .expect_err("retired or implicit checkpoint format must fail");

        assert!(matches!(error, MetadataError::CorruptObject { reason, .. }
            if reason.contains("format")));
    }
}

#[test]
fn checkpoint_resets_frontier_before_the_next_push() {
    let checkpoint_record = checkpointed_record();

    let next = advance_with_synthetic_run(&checkpoint_record, 100)
        .unwrap()
        .root()
        .clone();

    assert_eq!(checkpoint_record.root().capsule_frontier().len(), 0);
    assert_eq!(next.capsule_frontier().len(), 1);
    assert_eq!(checkpoint_record.root().generation(), 10);
    assert_eq!(next.generation(), 11);
}

#[test]
fn gc_fence_preserves_logical_state_and_blocks_publication() {
    let initial =
        RootRecord::encode(RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap())
            .unwrap();
    let published = advance_with_synthetic_run(&initial, 1).unwrap();
    let fence = GcFence::new("f".repeat(64), 1).unwrap();
    let fenced = RootRecord::encode(
        published
            .root()
            .begin_gc(published.digest(), fence)
            .unwrap(),
    )
    .unwrap();

    assert_eq!(fenced.root().generation(), published.root().generation());
    assert_eq!(fenced.root().refs(), published.root().refs());
    assert_eq!(
        fenced.root().capsule_frontier(),
        published.root().capsule_frontier()
    );
    assert!(advance_with_synthetic_run(&fenced, 2).is_err());

    let released = RootRecord::encode(
        fenced
            .root()
            .end_gc(fenced.digest(), &"f".repeat(64))
            .unwrap(),
    )
    .unwrap();
    assert!(released.root().gc_fence().is_none());
    assert!(advance_with_synthetic_run(&released, 2).is_ok());
}

#[test]
fn head_retarget_preserves_publication_state_and_generation() {
    let initial =
        RootRecord::encode(RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap())
            .unwrap();
    let published = advance_with_synthetic_run(&initial, 1).unwrap();

    let retargeted = RootRecord::encode(
        published
            .root()
            .retarget_head(published.digest(), "refs/heads/main", "refs/heads/trunk")
            .unwrap(),
    )
    .unwrap();

    assert_eq!(
        retargeted.root().generation(),
        published.root().generation()
    );
    assert_eq!(retargeted.root().refs(), published.root().refs());
    assert_eq!(
        retargeted.root().capsule_frontier(),
        published.root().capsule_frontier()
    );
    assert_eq!(retargeted.root().head(), "refs/heads/trunk");
    assert_eq!(
        retargeted.root().parent_root_digest(),
        Some(published.digest())
    );
}
