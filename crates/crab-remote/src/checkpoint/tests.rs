use super::*;

#[test]
fn checkpoint_work_combines_independently_of_publication_and_rejects_overflow() {
    let logical = CheckpointOutcome {
        published: true,
        pack_bytes_read: 100,
        pack_bytes_written: 60,
    };
    let physical = CheckpointOutcome {
        published: false,
        pack_bytes_read: 80,
        pack_bytes_written: 40,
    };
    assert_eq!(
        logical.combine(physical).unwrap(),
        CheckpointOutcome {
            published: true,
            pack_bytes_read: 180,
            pack_bytes_written: 100,
        }
    );
    for overflowing in [
        CheckpointOutcome {
            pack_bytes_read: u64::MAX,
            ..Default::default()
        },
        CheckpointOutcome {
            pack_bytes_written: u64::MAX,
            ..Default::default()
        },
    ] {
        assert!(matches!(
            logical.combine(overflowing),
            Err(CheckpointError::AccountingOverflow)
        ));
    }
}

fn source(pack_length: usize) -> PackSourceDescriptor {
    let pack = CapsuleGitPack::new(
        Bytes::from(vec![b'p'; pack_length]),
        Bytes::from_static(b"index"),
        Bytes::from_static(b"reverse"),
        Bytes::from_static(b"locator"),
        "0".repeat(40),
        1,
    )
    .expect("pack descriptor");
    PackLayer::build(&pack)
        .expect("layer")
        .source_descriptor()
        .expect("source descriptor")
}

fn capsule_run_source(member_count: usize) -> PackSourceDescriptor {
    let mut members = Vec::with_capacity(member_count);
    for index in 0..member_count {
        let offset = u64::try_from(index).unwrap() * 16;
        let pack_bytes = u64::try_from(index).unwrap().to_be_bytes();
        members.push(
            PackMemberDescriptor::new(
                PackRange::new(offset, &pack_bytes).unwrap(),
                PackRange::new(offset + 8, b"i").unwrap(),
                PackRange::new(offset + 9, b"r").unwrap(),
                PackRange::new(offset + 10, b"l").unwrap(),
                format!("{index:040x}"),
                1,
                Vec::new(),
            )
            .unwrap(),
        );
    }
    PackSourceDescriptor::new(
        PackSourceKind::CapsuleRun,
        "a".repeat(64),
        u64::try_from(member_count).unwrap() * 16 + 8,
        u64::try_from(member_count).unwrap() * 16,
        8,
        "b".repeat(64),
        members,
    )
    .unwrap()
}

#[test]
fn large_member_admission_preserves_source_order_and_replacement() {
    const SOURCES: usize = 32;
    const OBJECTS: usize = SOURCES * 8192;

    fn counted_source(length: usize, count: usize) -> PackSourceDescriptor {
        let mut value = serde_json::to_value(source(length)).unwrap();
        value["members"][0]["object_count"] = (count as u64).into();
        let descriptor: PackSourceDescriptor = serde_json::from_value(value).unwrap();
        PackSourceDescriptor::new(
            descriptor.kind(),
            descriptor.object_hash(),
            descriptor.object_size(),
            descriptor.control_offset(),
            descriptor.control_size(),
            descriptor.control_hash(),
            descriptor.members().to_vec(),
        )
        .unwrap()
    }

    fn index(count: usize) -> crab_metadata::git_visibility::GitVisibilityIndex {
        crab_metadata::git_visibility::GitVisibilityIndex::new(
            4,
            "b".repeat(64),
            "c".repeat(64),
            BTreeMap::from([(
                "refs/heads/main".to_owned(),
                (1..=count)
                    .map(|ordinal| format!("{ordinal:040x}"))
                    .collect(),
            )]),
        )
        .unwrap()
    }

    let original_index = index(OBJECTS);
    let original_sources = (1..=SOURCES)
        .map(|length| counted_source(length, OBJECTS / SOURCES))
        .collect::<Vec<_>>();
    let admission = (0..OBJECTS)
        .map(|ordinal| LayeredObjectMember::new((ordinal % SOURCES) as u16, 0))
        .collect();
    let visibility = LayeredVisibilitySnapshot::from_index_with_member_admission(
        &original_index,
        &source_catalog_digest(&original_sources).unwrap(),
        admission,
    )
    .unwrap();
    let original = LayeredCheckpoint::build_with_catalog_root(
        4,
        &"d".repeat(64),
        original_sources.clone(),
        None,
        Some(visibility),
    )
    .unwrap();

    // Retained source positions change. A newly admitted member supplies
    // both a second copy of one old object and one newly visible object.
    let updated_index = index(OBJECTS + 1);
    let mut sources = original_sources.into_iter().rev().collect::<Vec<_>>();
    let added = counted_source(SOURCES + 1, 2);
    let added_hash = added.object_hash().to_owned();
    sources.push(added);
    let member_oids = BTreeMap::from([(
        added_hash.clone(),
        vec![vec![
            updated_index.objects()[0],
            updated_index.objects()[OBJECTS],
        ]],
    )]);
    let expected = (0..=OBJECTS)
        .map(|ordinal| {
            let source = if ordinal == 0 || ordinal == OBJECTS {
                SOURCES
            } else {
                SOURCES - 1 - ordinal % SOURCES
            };
            LayeredObjectMember::new(source as u16, 0)
        })
        .collect::<Vec<_>>();

    let mut measurements = Vec::new();
    for _ in 0..3 {
        let started = Instant::now();
        let actual =
            layered_member_admission(&updated_index, &sources, Some(&original), &member_oids)
                .unwrap();
        measurements.push(started.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(actual, expected);
    }
    println!(
        "checkpoint member admission: objects={} sources={} elapsed_ms={measurements:?}",
        OBJECTS + 1,
        sources.len(),
    );

    let catalog_digest = source_catalog_digest(&sources).unwrap();
    let actual =
        layered_member_admission(&updated_index, &sources, Some(&original), &member_oids).unwrap();
    let actual = LayeredVisibilitySnapshot::from_index_with_member_admission(
        &updated_index,
        &catalog_digest,
        actual,
    )
    .unwrap();
    let expected = LayeredVisibilitySnapshot::from_index_with_member_admission(
        &updated_index,
        &catalog_digest,
        expected,
    )
    .unwrap();
    assert_eq!(actual.encode().unwrap(), expected.encode().unwrap());

    let mut missing = member_oids.clone();
    missing.get_mut(&added_hash).unwrap()[0][1] = updated_index.objects()[1];
    assert!(layered_member_admission(&updated_index, &sources, Some(&original), &missing).is_err());
    missing.get_mut(&added_hash).unwrap()[0].pop();
    assert!(layered_member_admission(&updated_index, &sources, Some(&original), &missing).is_err());
}

#[test]
fn layered_suffix_uses_weighted_geometric_cut() {
    let sources = [900, 700, 9, 9].into_iter().map(source).collect::<Vec<_>>();

    assert_eq!(layered_suffix_start(&sources).expect("selection"), Some(2));
}

#[test]
fn layered_suffix_keeps_already_geometric_inventory() {
    let sources = [900, 9].into_iter().map(source).collect::<Vec<_>>();

    assert_eq!(layered_suffix_start(&sources).expect("selection"), None);
}

#[test]
fn layered_suffix_compacts_member_heavy_run_after_large_stable_source() {
    let sources = vec![source(100_000), capsule_run_source(500)];

    assert_eq!(layered_suffix_start(&sources).expect("selection"), Some(1));
}

#[test]
fn layered_member_suffix_stays_at_target_after_one_pack_replacement() {
    assert_eq!(layered_member_suffix_start(&[1_usize; 8]), None);
    assert_eq!(layered_member_suffix_start(&[1_usize; 9]), Some(7));
}

#[test]
fn footer_admission_reaches_member_heavy_run_without_rewriting_older_prefix() {
    let sources = vec![
        source(100_000),
        capsule_run_source(32),
        source(1),
        source(1),
    ];

    let footer_bytes = serde_json::to_vec(&sources).unwrap().len();

    assert_eq!(
        footer_admission_suffix_start(&sources, footer_bytes, footer_bytes / 2).unwrap(),
        1
    );
}

#[test]
fn footer_admission_keeps_small_rollup_when_singleton_tail_can_cover_excess() {
    let sources = vec![
        source(100_000),
        capsule_run_source(32),
        source(1),
        source(1),
    ];
    let footer_bytes = serde_json::to_vec(&sources).unwrap().len();

    assert_eq!(
        footer_admission_suffix_start(&sources, footer_bytes, footer_bytes - 1).unwrap(),
        2
    );
}

#[test]
fn footer_admission_keeps_minimal_suffix_when_expansion_exceeds_byte_budget() {
    // Valid metadata ranges exercise the budget without allocating pack bodies.
    let mut descriptor = serde_json::to_value(capsule_run_source(2)).unwrap();
    let length = LAYERED_SUFFIX_BYTE_BUDGET / 2;
    for index in 0..2 {
        let offset = index as u64 * (length + 16);
        let member = &mut descriptor["members"][index];
        member["pack"]["offset"] = offset.into();
        member["pack"]["length"] = length.into();
        for (step, name) in ["index", "reverse_index", "locator"]
            .into_iter()
            .enumerate()
        {
            member[name]["offset"] = (offset + length + step as u64).into();
        }
    }
    let control = 2 * (length + 16);
    descriptor["control_offset"] = control.into();
    descriptor["object_size"] = (control + 8).into();
    let heavy = serde_json::from_value::<PackSourceDescriptor>(descriptor).unwrap();
    let heavy = PackSourceDescriptor::new(
        heavy.kind(),
        heavy.object_hash(),
        heavy.object_size(),
        heavy.control_offset(),
        heavy.control_size(),
        heavy.control_hash(),
        heavy.members().to_vec(),
    )
    .unwrap();
    let sources = vec![source(100_000), heavy, source(1), source(1)];

    let footer_bytes = serde_json::to_vec(&sources).unwrap().len();

    assert_eq!(
        footer_admission_suffix_start(&sources, footer_bytes, 0).unwrap(),
        2
    );
}

#[test]
fn layered_suffix_defers_member_rollup_over_byte_budget() {
    let weights = [100_000, LAYERED_SUFFIX_BYTE_BUDGET + 1];
    let member_counts = [1, LAYERED_PACK_MEMBER_TARGET + 1];

    assert_eq!(layered_member_suffix_start(&member_counts), Some(1));
    assert_eq!(
        layered_suffix_start_for_inventory(&weights, &member_counts),
        None
    );
}

#[test]
fn layered_suffix_keeps_geometric_rollup_when_under_budget() {
    let weights = vec![1; LAYERED_MAX_PHYSICAL_SOURCES + 1];

    assert_eq!(layered_suffix_start_for_weights(&weights), Some(1));
}

#[test]
fn source_admission_amortizes_repeated_rollups() {
    let mut weights = Vec::new();
    let mut admitted = 0_u64;
    let mut copied = 0_u64;
    for ordinal in 0..4096 {
        let weight = 4096 + (ordinal % 7) * 512;
        weights.push(weight);
        admitted += weight;
        if weights.len() <= LAYERED_MAX_PHYSICAL_SOURCES {
            continue;
        }
        let start = layered_suffix_start_for_weights(&weights).unwrap();
        let replacement = weights.drain(start..).sum::<u64>();
        copied += replacement;
        weights.push(replacement);
    }

    assert!(
        copied < admitted * 8,
        "rewrote {copied} of {admitted} bytes"
    );
}

#[test]
fn layered_suffix_defers_an_over_budget_geometric_rollup() {
    let weights = vec![1, 1, LAYERED_SUFFIX_BYTE_BUDGET];

    assert_eq!(layered_suffix_start_for_weights(&weights), None);
}

#[test]
fn layered_suffix_budget_yields_to_source_bound() {
    let weights = vec![1; LAYERED_MAX_PHYSICAL_SOURCES + 1];
    let mut weights = weights;
    let last = weights.len() - 1;
    weights[last] = LAYERED_SUFFIX_BYTE_BUDGET;

    assert_eq!(
        layered_suffix_start_for_weights(&weights),
        Some(LAYERED_MAX_PHYSICAL_SOURCES - 1)
    );
}
