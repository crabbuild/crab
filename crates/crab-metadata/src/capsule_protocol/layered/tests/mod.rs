mod ref_head_cache;

use std::collections::BTreeMap;

use super::*;
use crate::git_visibility::GitVisibilityIndex;

fn pack() -> CapsuleGitPack {
    CapsuleGitPack::new(
        Bytes::from_static(b"PACK\0\0\0\0\0\0\0\0"),
        Bytes::from_static(b"index"),
        Bytes::from_static(b"reverse"),
        Bytes::from_static(b"locator"),
        "0123456789012345678901234567890123456789",
        1,
    )
    .unwrap()
}

#[test]
fn layer_round_trip_preserves_source_identity() {
    let layer = PackLayer::build(&pack()).unwrap();
    let decoded = PackLayer::decode(layer.bytes().clone()).unwrap();
    assert_eq!(decoded.hash(), layer.hash());
    let source = decoded.source_descriptor().unwrap();
    assert_eq!(source.kind(), PackSourceKind::PackLayer);
    assert_eq!(source.members().len(), 1);
}

#[test]
fn repeated_run_members_preserve_positions_and_reject_conflicting_evidence() {
    use crate::capsule_protocol::{Capsule, CapsuleRefEdit, CapsuleTransaction};

    let runs = ["first", "second"]
        .into_iter()
        .map(|name| {
            let transaction = CapsuleTransaction::new(
                &"a".repeat(64),
                vec![CapsuleRefEdit::new(
                    format!("refs/tags/{name}"),
                    None,
                    Some("b".repeat(40)),
                    None,
                )],
            )
            .unwrap();
            CapsuleRun::leaf(Capsule::build(&transaction, vec![pack()], vec![]).unwrap()).unwrap()
        })
        .collect();
    let run = CapsuleRun::compact(runs).unwrap();
    let source = PackSourceDescriptor::from_capsule_run(&run).unwrap();
    assert_eq!(source.members(), run.git_packs());
    assert_eq!(source.members().len(), 2);
    assert_ne!(
        source.members()[0].pack().offset(),
        source.members()[1].pack().offset()
    );

    for field in [
        "pack-size",
        "index",
        "reverse",
        "locator",
        "checksum",
        "count",
        "bases",
    ] {
        let mut corrupt = source.clone();
        let member = corrupt.0.edit().members[1].0.edit();
        match field {
            "pack-size" => member.pack.length -= 1,
            "index" => member.index.blake3 = "c".repeat(64),
            "reverse" => member.reverse_index.blake3 = "c".repeat(64),
            "locator" => member.locator.blake3 = "c".repeat(64),
            "checksum" => member.git_checksum = "c".repeat(40),
            "count" => member.object_count += 1,
            "bases" => member.external_delta_bases.push("c".repeat(40)),
            _ => unreachable!(),
        }
        assert!(
            corrupt.validate().is_err(),
            "conflicting {field} was accepted"
        );
    }
}

#[test]
fn checkpoint_control_rejects_invalid_catalog_roots() {
    let source = PackLayer::build(&pack())
        .unwrap()
        .source_descriptor()
        .unwrap();
    let mut catalog = PointerCatalog::new();
    catalog
        .insert_shard(
            "a".repeat(64),
            crate::capsule_protocol::ShardCatalogEntry::new(10, Vec::new()),
        )
        .unwrap();
    catalog
        .insert_file(
            "b".repeat(64),
            crate::capsule_protocol::FileCatalogEntry::new(0, "a".repeat(64)),
        )
        .unwrap();
    let checkpoint =
        LayeredCheckpoint::build(0, &"3".repeat(64), vec![source], catalog, None).unwrap();
    for field in ["hash", "bytes", "page_bytes"] {
        let mut footer = serde_json::to_value(&checkpoint.footer).unwrap();
        match field {
            "hash" => footer["catalog"]["hash"] = serde_json::json!("invalid"),
            "bytes" => footer["catalog"]["bytes"] = serde_json::json!(0),
            _ => footer["catalog"]["pages"]["files"]["bytes"] = serde_json::json!(0),
        }
        let footer = serde_json::from_value(footer).unwrap();
        assert!(
            validate_checkpoint_footer(
                &footer,
                checkpoint.control_offset(),
                checkpoint.bytes.len() as u64,
            )
            .is_err(),
            "accepted invalid {field}"
        );
    }
}

#[test]
fn checkpoint_pages_preserve_ref_membership() {
    let source = PackLayer::build(&pack())
        .unwrap()
        .source_descriptor()
        .unwrap();
    let index = GitVisibilityIndex::new(
        0,
        "1".repeat(64),
        "2".repeat(64),
        BTreeMap::from([("refs/tags/blob".to_owned(), vec!["a".repeat(40)])]),
    )
    .unwrap();
    let digest = source_catalog_digest(std::slice::from_ref(&source)).unwrap();
    let visibility = LayeredVisibilitySnapshot::from_index(&index, &digest).unwrap();
    let checkpoint = LayeredCheckpoint::build(
        0,
        &"3".repeat(64),
        vec![source],
        PointerCatalog::new(),
        Some(visibility),
    )
    .unwrap();
    let decoded = checkpoint
        .visibility_index(1, &"4".repeat(64), &"5".repeat(64))
        .unwrap()
        .unwrap();
    assert_eq!(
        [
            decoded.contains_hex_in_ref("refs/tags/blob", &"a".repeat(40)),
            decoded.contains_hex_in_ref("refs/tags/blob", &"b".repeat(40))
        ],
        [true, false]
    );
}

#[test]
fn layered_visibility_rejects_a_different_source_catalog() {
    let source = PackLayer::build(&pack())
        .unwrap()
        .source_descriptor()
        .unwrap();
    let index = GitVisibilityIndex::new(
        0,
        "1".repeat(64),
        "2".repeat(64),
        BTreeMap::from([("refs/tags/blob".to_owned(), vec!["a".repeat(40)])]),
    )
    .unwrap();
    let visibility = LayeredVisibilitySnapshot::from_index(&index, &"f".repeat(64)).unwrap();
    assert!(
        LayeredCheckpoint::build(
            0,
            &"3".repeat(64),
            vec![source],
            PointerCatalog::new(),
            Some(visibility)
        )
        .is_err()
    );
}

#[test]
fn layered_checkpoint_round_trip_is_metadata_only() {
    let layer = PackLayer::build(&pack()).unwrap();
    let checkpoint = LayeredCheckpoint::build(
        3,
        &"a".repeat(64),
        vec![layer.source_descriptor().unwrap()],
        PointerCatalog::new(),
        None,
    )
    .unwrap();
    let decoded = LayeredCheckpoint::decode(checkpoint.bytes().clone()).unwrap();
    assert_eq!(decoded.hash(), checkpoint.hash());
    assert_eq!(decoded.pack_count().unwrap(), 1);
    assert!(decoded.bytes().len() < 16 * 1024);
}

#[test]
fn checkpoint_control_demotion_releases_body_and_decoded_visibility() {
    let source = PackLayer::build(&pack())
        .unwrap()
        .source_descriptor()
        .unwrap();
    let index = GitVisibilityIndex::new(
        3,
        "0".repeat(64),
        "0".repeat(64),
        BTreeMap::from([("refs/heads/main".to_owned(), vec!["2".repeat(40)])]),
    )
    .unwrap();
    let visibility = LayeredVisibilitySnapshot::from_index(
        &index,
        &source_catalog_digest(std::slice::from_ref(&source)).unwrap(),
    )
    .unwrap();
    let checkpoint = LayeredCheckpoint::build(
        3,
        &"a".repeat(64),
        vec![source],
        PointerCatalog::new(),
        Some(visibility),
    )
    .unwrap();
    let expected = LayeredCheckpoint::decode_control(
        checkpoint
            .bytes()
            .slice(checkpoint.control_offset() as usize..),
        checkpoint.bytes().len() as u64,
        checkpoint.control_offset(),
        checkpoint.hash(),
        checkpoint.footer_hash(),
    )
    .unwrap();
    for shared in [false, true] {
        let decoded = LayeredCheckpoint::decode(checkpoint.bytes().clone()).unwrap();
        decoded.visibility_ordinal_snapshot().unwrap();
        let cache = Arc::downgrade(&decoded.visibility);
        let other = shared.then(|| decoded.clone());
        let control = decoded.into_control_only();
        assert_eq!(cache.upgrade().is_some(), shared);
        assert_eq!(control, expected);
        assert!(control.bytes().is_empty());
        assert!(control.visibility_ordinal_snapshot().is_err());
        if let Some(other) = other {
            assert_eq!(
                other
                    .visibility_index(3, &"0".repeat(64), &"0".repeat(64))
                    .unwrap()
                    .unwrap(),
                index
            );
        }
    }
}

#[test]
fn checkpoint_visibility_transfer_preserves_body_and_independent_proofs() {
    let source = PackLayer::build(&pack())
        .unwrap()
        .source_descriptor()
        .unwrap();
    let index = GitVisibilityIndex::new(
        3,
        "0".repeat(64),
        "0".repeat(64),
        BTreeMap::from([
            ("refs/heads/main".to_owned(), vec!["2".repeat(40)]),
            ("refs/tags/blob".to_owned(), vec!["2".repeat(40)]),
        ]),
    )
    .unwrap();
    let visibility = LayeredVisibilitySnapshot::from_index_with_member_admission(
        &index,
        &source_catalog_digest(std::slice::from_ref(&source)).unwrap(),
        vec![LayeredObjectMember::new(0, 0)],
    )
    .unwrap();
    let checkpoint = LayeredCheckpoint::build(
        3,
        &"a".repeat(64),
        vec![source],
        PointerCatalog::new(),
        Some(visibility),
    )
    .unwrap();
    for shared in [false, true] {
        let mut decoded = LayeredCheckpoint::decode(checkpoint.bytes().clone()).unwrap();
        let dictionary = decoded
            .visibility_ordinal_snapshot()
            .unwrap()
            .unwrap()
            .objects()
            .as_ptr();
        let other = shared.then(|| decoded.clone());
        let mut taken = decoded
            .take_visibility_index(3, &"0".repeat(64), &"0".repeat(64))
            .unwrap()
            .unwrap();
        assert_eq!(taken, index);
        assert_eq!(decoded.visibility.get().is_some(), shared);
        if !shared {
            assert_eq!(taken.objects().as_ptr(), dictionary);
        }
        assert!(!decoded.is_control_only());
        assert_eq!(decoded.bytes(), checkpoint.bytes());
        taken.remove_ref("refs/heads/main");
        for retained in std::iter::once(&decoded).chain(other.as_ref()) {
            assert_eq!(
                retained
                    .visibility_index(3, &"0".repeat(64), &"0".repeat(64))
                    .unwrap()
                    .unwrap(),
                index
            );
            assert_eq!(
                retained
                    .visibility_ordinal_snapshot()
                    .unwrap()
                    .unwrap()
                    .member_admission(),
                Some([LayeredObjectMember::new(0, 0)].as_slice())
            );
        }
    }
}

#[test]
fn checkpoint_pointer_binding_checks_every_field_for_full_and_control_reads() {
    let checkpoint = LayeredCheckpoint::build(
        3,
        &"a".repeat(64),
        vec![
            PackLayer::build(&pack())
                .unwrap()
                .source_descriptor()
                .unwrap(),
        ],
        PointerCatalog::new(),
        None,
    )
    .unwrap();
    let control = LayeredCheckpoint::decode_control(
        checkpoint
            .bytes()
            .slice(checkpoint.control_offset() as usize..),
        checkpoint.bytes().len() as u64,
        checkpoint.control_offset(),
        checkpoint.hash(),
        checkpoint.footer_hash(),
    )
    .unwrap();
    let pointer = crate::capsule_protocol::CheckpointPointer::new_layered(
        checkpoint.hash(),
        checkpoint.bytes().len() as u64,
        checkpoint.control_offset(),
        checkpoint.control_size(),
        checkpoint.footer_hash(),
        checkpoint.covered_generation(),
        checkpoint.covered_root_digest(),
        checkpoint.pack_count().unwrap(),
        checkpoint.object_count().unwrap(),
    )
    .unwrap();
    let encoded = serde_json::to_value(&pointer).unwrap();
    for checkpoint in [checkpoint, control] {
        assert!(checkpoint.matches_pointer(&pointer).unwrap());
        for field in encoded.as_object().unwrap().keys() {
            let mut changed = encoded.clone();
            let value = &mut changed[field];
            *value = match value.as_u64() {
                Some(number) => serde_json::json!(number + 1),
                None => serde_json::json!("f".repeat(64)),
            };
            let changed = serde_json::from_value(changed).unwrap();
            assert!(!checkpoint.matches_pointer(&changed).unwrap(), "{field}");
        }
    }
}

#[test]
fn layered_checkpoint_control_round_trip_skips_body() {
    let layer = PackLayer::build(&pack()).unwrap();
    let checkpoint = LayeredCheckpoint::build(
        3,
        &"a".repeat(64),
        vec![layer.source_descriptor().unwrap()],
        PointerCatalog::new(),
        None,
    )
    .unwrap();
    let start = usize::try_from(checkpoint.control_offset()).unwrap();
    let control = checkpoint.bytes().slice(start..);
    let decoded = LayeredCheckpoint::decode_control(
        control,
        checkpoint.bytes().len() as u64,
        checkpoint.control_offset(),
        checkpoint.hash(),
        checkpoint.footer_hash(),
    )
    .unwrap();
    assert!(decoded.is_control_only());
    assert!(decoded.bytes().is_empty());
    assert_eq!(decoded.sources(), checkpoint.sources());
    assert_eq!(decoded.control_size(), checkpoint.control_size());
    assert!(
        LayeredCheckpoint::decode_control(
            checkpoint.bytes().slice(start..),
            checkpoint.bytes().len() as u64,
            checkpoint.control_offset(),
            checkpoint.hash(),
            &"b".repeat(64),
        )
        .is_err()
    );
}

#[test]
fn source_rejects_overlapping_members() {
    let first = PackMemberDescriptor::new(
        PackRange::new(0, b"pack").unwrap(),
        PackRange::new(4, b"index").unwrap(),
        PackRange::new(9, b"reverse").unwrap(),
        PackRange::new(16, b"locator").unwrap(),
        "0".repeat(40),
        1,
        Vec::new(),
    )
    .unwrap();
    let second = PackMemberDescriptor::new(
        PackRange::new(24, b"pack2").unwrap(),
        PackRange::new(29, b"index").unwrap(),
        PackRange::new(34, b"reverse").unwrap(),
        PackRange::new(41, b"locator").unwrap(),
        "1".repeat(40),
        1,
        Vec::new(),
    )
    .unwrap();
    let overlapping = PackMemberDescriptor::new(
        PackRange::new(18, b"pack").unwrap(),
        PackRange::new(22, b"index").unwrap(),
        PackRange::new(27, b"reverse").unwrap(),
        PackRange::new(34, b"locator").unwrap(),
        "1".repeat(40),
        1,
        Vec::new(),
    )
    .unwrap();
    let source = PackSourceDescriptor::new(
        PackSourceKind::PackLayer,
        "a".repeat(64),
        128,
        64,
        64,
        "b".repeat(64),
        vec![first.clone(), overlapping],
    );
    assert!(source.is_err());
    let source = PackSourceDescriptor::new(
        PackSourceKind::PackLayer,
        "a".repeat(64),
        128,
        64,
        64,
        "b".repeat(64),
        vec![first, second],
    );
    assert!(source.is_ok());
}

#[test]
fn checkpoint_rejects_duplicate_source_identity() {
    let layer = PackLayer::build(&pack()).unwrap();
    let source = layer.source_descriptor().unwrap();
    let error = LayeredCheckpoint::build(
        3,
        &"a".repeat(64),
        vec![source.clone(), source],
        PointerCatalog::new(),
        None,
    )
    .expect_err("duplicate source identities must fail closed");
    assert!(matches!(error, MetadataError::CorruptObject { .. }));
}

#[test]
fn ordinal_visibility_round_trips_and_binds_source_catalog() {
    let layer = PackLayer::build(&pack()).unwrap();
    let source = layer.source_descriptor().unwrap();
    let catalog_digest = source_catalog_digest(std::slice::from_ref(&source)).unwrap();
    let refs = BTreeMap::from([(
        "refs/heads/main".to_owned(),
        vec!["aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned()],
    )]);
    let index = GitVisibilityIndex::new(1, "1".repeat(64), "2".repeat(64), refs).unwrap();
    let snapshot = LayeredVisibilitySnapshot::from_index(&index, &catalog_digest).unwrap();
    let encoded = snapshot.encode().unwrap();
    let decoded = LayeredVisibilitySnapshot::decode(&encoded).unwrap();
    let restored = decoded
        .to_index(1, &"1".repeat(64), &"2".repeat(64), &catalog_digest)
        .unwrap();
    assert_eq!(restored.ref_closures(), index.ref_closures());
    assert!(
        decoded
            .to_index(1, &"1".repeat(64), &"2".repeat(64), &"f".repeat(64))
            .is_err()
    );
    assert!(
        decoded
            .into_index(1, &"1".repeat(64), &"2".repeat(64), &"f".repeat(64))
            .is_err()
    );
}

#[test]
fn checkpoint_visibility_rejects_admission_outside_its_own_sources() {
    let layer = PackLayer::build(&pack()).unwrap();
    let source = layer.source_descriptor().unwrap();
    let digest = source_catalog_digest(std::slice::from_ref(&source)).unwrap();
    let index = GitVisibilityIndex::new(
        1,
        "1".repeat(64),
        "2".repeat(64),
        BTreeMap::from([("refs/heads/main".to_owned(), vec!["a".repeat(40)])]),
    )
    .unwrap();
    for (member, valid) in [
        (LayeredObjectMember::new(0, 0), true),
        (LayeredObjectMember::new(1, 0), false),
        (LayeredObjectMember::new(0, 1), false),
    ] {
        let snapshot = LayeredVisibilitySnapshot::from_index_with_member_admission(
            &index,
            &digest,
            vec![member],
        )
        .unwrap();
        let checkpoint = LayeredCheckpoint::build(
            1,
            &"3".repeat(64),
            vec![source.clone()],
            PointerCatalog::new(),
            Some(snapshot),
        );
        assert_eq!(checkpoint.is_ok(), valid);
    }
}

#[test]
fn ordinal_visibility_member_admission_round_trips() {
    let refs = BTreeMap::from([(
        "refs/heads/main".to_owned(),
        vec!["aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned()],
    )]);
    let index = GitVisibilityIndex::new(1, "1".repeat(64), "2".repeat(64), refs).unwrap();
    let snapshot = LayeredVisibilitySnapshot::from_index_with_member_admission(
        &index,
        &"3".repeat(64),
        vec![LayeredObjectMember::new(0, 0)],
    )
    .unwrap();
    let decoded = LayeredVisibilitySnapshot::decode(&snapshot.encode().unwrap()).unwrap();
    assert_eq!(
        decoded.member_admission(),
        Some([LayeredObjectMember::new(0, 0)].as_slice())
    );
    assert!(
        LayeredVisibilitySnapshot::from_index_with_member_admission(
            &index,
            &"3".repeat(64),
            Vec::new(),
        )
        .is_err()
    );

    let layer = PackLayer::build(&pack()).unwrap();
    let source = layer.source_descriptor().unwrap();
    let catalog_digest = source_catalog_digest(std::slice::from_ref(&source)).unwrap();
    let snapshot = LayeredVisibilitySnapshot::from_index_with_member_admission(
        &index,
        &catalog_digest,
        vec![LayeredObjectMember::new(0, 0)],
    )
    .unwrap();
    let expected_digest = snapshot.object_set_digest();
    let checkpoint = LayeredCheckpoint::build(
        1,
        &"4".repeat(64),
        vec![source],
        PointerCatalog::new(),
        Some(snapshot),
    )
    .unwrap();
    assert_eq!(
        checkpoint.cold_clone_object_set_digest(),
        Some(expected_digest.as_str())
    );
    assert_eq!(checkpoint.cold_clone_object_count(), Some(1));
    let control_start = usize::try_from(checkpoint.control_offset()).unwrap();
    let control = LayeredCheckpoint::decode_control(
        checkpoint.bytes().slice(control_start..),
        checkpoint.bytes().len() as u64,
        checkpoint.control_offset(),
        checkpoint.hash(),
        checkpoint.footer_hash(),
    )
    .unwrap();
    assert_eq!(
        control.cold_clone_object_set_digest(),
        Some(expected_digest.as_str())
    );
    assert_eq!(control.cold_clone_object_count(), Some(1));
}

#[test]
fn ordinal_footer_matches_materialized_history_after_dictionary_remap() {
    let name = "refs/heads/main";
    let oid = |value: usize| format!("{value:040x}");
    let mut index = GitVisibilityIndex::new(
        1,
        "1".repeat(64),
        "2".repeat(64),
        BTreeMap::from([(name.to_owned(), vec![oid(600)])]),
    )
    .unwrap();
    for value in (0..600).rev() {
        index
            .apply_ref_edit(
                name.to_owned(),
                &crate::git_visibility::GitVisibilityEdit::from_delta_objects(
                    Some(oid(value + 1)),
                    oid(value),
                    vec![oid(value)],
                    Vec::new(),
                ),
            )
            .unwrap();
    }
    let snapshot = LayeredVisibilitySnapshot::from_index(&index, &"3".repeat(64)).unwrap();
    assert_eq!(
        snapshot
            .recent_transitions(MAX_CHECKPOINT_FOOTER_BYTES)
            .unwrap(),
        index.recent_checkpoint_history()
    );
    let complete = index.recent_checkpoint_history();
    for budget in [2, 50, 512, 4096] {
        let bounded = snapshot.recent_transitions(budget).unwrap();
        assert!(serde_json::to_vec(&bounded).unwrap().len() <= budget);
        for (name, history) in bounded {
            let all = &complete[&name];
            assert_eq!(history, all[all.len() - history.len()..]);
        }
    }
}

#[test]
fn large_transition_stays_in_visibility_pages_without_overflowing_footer() {
    let name = "refs/heads/main";
    let oid = |value: u32| format!("{value:040x}");
    let mut index = GitVisibilityIndex::new(
        1,
        "1".repeat(64),
        "2".repeat(64),
        BTreeMap::from([(name.to_owned(), vec![oid(1)])]),
    )
    .unwrap();
    index
        .apply_ref_edit(
            name.to_owned(),
            &crate::git_visibility::GitVisibilityEdit::from_delta_objects(
                Some(oid(1)),
                oid(2),
                (2..250_000).map(oid).collect(),
                Vec::new(),
            ),
        )
        .unwrap();
    let source = PackLayer::build(&pack())
        .unwrap()
        .source_descriptor()
        .unwrap();
    let digest = source_catalog_digest(std::slice::from_ref(&source)).unwrap();
    let snapshot = LayeredVisibilitySnapshot::from_index(&index, &digest).unwrap();
    let checkpoint = LayeredCheckpoint::build(
        1,
        &"3".repeat(64),
        vec![source],
        PointerCatalog::new(),
        Some(snapshot.clone()),
    )
    .unwrap();
    let decoded = LayeredCheckpoint::decode(checkpoint.bytes().clone()).unwrap();
    assert_eq!(
        (
            decoded.visibility_transitions().is_empty(),
            decoded.visibility_ordinal_snapshot().unwrap(),
        ),
        (true, Some(&snapshot)),
    );
}

#[test]
fn control_footer_preserves_recent_visibility_transitions() {
    let object_a = "a".repeat(40);
    let object_b = "b".repeat(40);
    let object_c = "c".repeat(40);
    let mut index = GitVisibilityIndex::new(
        1,
        "1".repeat(64),
        "2".repeat(64),
        BTreeMap::from([("refs/heads/main".to_owned(), vec![object_b.clone()])]),
    )
    .unwrap();
    index
        .apply_ref_edit(
            "refs/heads/main".to_owned(),
            &crate::git_visibility::GitVisibilityEdit::from_delta_objects(
                Some(object_b),
                object_c.clone(),
                vec![object_a, object_c],
                Vec::new(),
            ),
        )
        .unwrap();
    let layer = PackLayer::build(&pack()).unwrap();
    let source = layer.source_descriptor().unwrap();
    let catalog_digest = source_catalog_digest(std::slice::from_ref(&source)).unwrap();
    let snapshot = LayeredVisibilitySnapshot::from_index(&index, &catalog_digest).unwrap();
    let checkpoint = LayeredCheckpoint::build(
        1,
        &"3".repeat(64),
        vec![source],
        PointerCatalog::new(),
        Some(snapshot),
    )
    .unwrap();
    assert_eq!(
        checkpoint
            .visibility_transitions()
            .get("refs/heads/main")
            .map(Vec::len),
        Some(1)
    );
    let control_start = usize::try_from(checkpoint.control_offset()).unwrap();
    let control = LayeredCheckpoint::decode_control(
        checkpoint.bytes().slice(control_start..),
        checkpoint.bytes().len() as u64,
        checkpoint.control_offset(),
        checkpoint.hash(),
        checkpoint.footer_hash(),
    )
    .unwrap();
    assert_eq!(
        control.visibility_transitions(),
        checkpoint.visibility_transitions()
    );
}

#[test]
fn a_checkpoint_without_hints_keeps_its_history_in_visibility_pages() {
    let name = "refs/heads/main";
    let [first, second] = ["a", "b"].map(|digit| digit.repeat(40));
    let refs = BTreeMap::from([(name.to_owned(), vec![first.clone()])]);
    let mut index = GitVisibilityIndex::new(1, "1".repeat(64), "2".repeat(64), refs).unwrap();
    let step = crate::git_visibility::GitVisibilityEdit::from_delta_objects(
        Some(first),
        second.clone(),
        vec![second],
        Vec::new(),
    );
    index.apply_ref_edit(name.to_owned(), &step).unwrap();
    let source = PackLayer::build(&pack()).unwrap();
    let source = source.source_descriptor().unwrap();
    let digest = source_catalog_digest(std::slice::from_ref(&source)).unwrap();
    let snapshot = LayeredVisibilitySnapshot::from_index(&index, &digest).unwrap();
    let build = |has_hints| {
        let checkpoint = LayeredCheckpoint::build_with_catalog(
            1,
            &"3".repeat(64),
            vec![source.clone()],
            CatalogInput::New(PointerCatalog::new()),
            Some(snapshot.clone()),
            has_hints,
            None,
            MAX_CHECKPOINT_BYTES,
        );
        LayeredCheckpoint::decode(checkpoint.unwrap().bytes().clone()).unwrap()
    };
    for has_hints in [true, false] {
        let checkpoint = build(has_hints);
        assert_eq!(
            (
                checkpoint.visibility_transitions().is_empty(),
                checkpoint.visibility_ordinal_snapshot().unwrap(),
            ),
            (!has_hints, Some(&snapshot)),
        );
    }
}

#[test]
fn ordinal_visibility_member_admission_follows_dictionary_remap() {
    let object_b = "b".repeat(40);
    let object_a = "a".repeat(40);
    let object_c = "c".repeat(40);
    let mut index = GitVisibilityIndex::new(
        1,
        "1".repeat(64),
        "2".repeat(64),
        BTreeMap::from([("refs/heads/main".to_owned(), vec![object_b.clone()])]),
    )
    .unwrap();
    index
        .apply_ref_edit(
            "refs/heads/main".to_owned(),
            &crate::git_visibility::GitVisibilityEdit::from_delta_objects(
                Some(object_b),
                object_c.clone(),
                vec![object_a, object_c],
                Vec::new(),
            ),
        )
        .unwrap();

    let first = LayeredObjectMember::new(0, 0);
    let second = LayeredObjectMember::new(0, 1);
    let third = LayeredObjectMember::new(0, 2);
    let snapshot = LayeredVisibilitySnapshot::from_index_with_member_admission(
        &index,
        &"3".repeat(64),
        vec![first, second, third],
    )
    .unwrap();
    assert!(
        snapshot
            .objects()
            .windows(2)
            .all(|window| window[0] < window[1])
    );
    assert_eq!(
        snapshot.member_admission(),
        Some([second, first, third].as_slice())
    );
    LayeredVisibilitySnapshot::decode(&snapshot.encode().unwrap()).unwrap();
}
