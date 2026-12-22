use super::*;
use crate::capsule_protocol::{CapsuleGitPack, CapsuleRefEdit, CapsuleSection, CapsuleTransaction};

fn fixture_parts(version: u8) -> (CapsuleTransaction, Bytes, Vec<CapsuleSection>) {
    let oid = format!("{version:040x}");
    let transaction = CapsuleTransaction::for_plan(
        &"1".repeat(64),
        &format!("{version:064x}"),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some(oid.clone()),
            None,
        )],
    )
    .unwrap();
    let visibility = CapsuleVisibilityDelta::new(BTreeMap::from([(
        "refs/heads/main".to_owned(),
        crate::git_visibility::GitVisibilityEdit::from_replacement_objects(
            None,
            oid.clone(),
            vec![oid],
        ),
    )]))
    .unwrap();
    let sections = vec![
        CapsuleSection::new(
            CapsuleSectionKind::VisibilityDelta,
            visibility.encode().unwrap(),
        ),
        CapsuleSection::new(
            CapsuleSectionKind::CatalogDelta,
            PointerCatalog::new().encode_delta().unwrap(),
        ),
    ];
    (transaction, Bytes::from(vec![version; 131_072]), sections)
}

fn encoding_fixture(version: u8) -> Capsule {
    let (transaction, pack, sections) = fixture_parts(version);
    let pack = CapsuleGitPack::new(
        pack,
        Bytes::from_static(b"index"),
        Bytes::from_static(b"reverse"),
        Bytes::from_static(b"locator"),
        "4".repeat(40),
        1,
    )
    .unwrap();
    Capsule::build(&transaction, vec![pack], sections).unwrap()
}

#[test]
fn streamed_leaf_runs_are_byte_identical_to_complete_runs() {
    let version = 9;
    let mut oid = [0_u8; 20];
    oid[19] = version;
    let complete = encoding_leaf(version);
    let (transaction, pack, sections) = fixture_parts(version);
    let prefix = DetachedPackCapsule::prefix(&transaction).unwrap();
    let mut hasher = blake3::Hasher::new();
    hasher.update(&prefix);
    hasher.update(&pack);
    let capsule = DetachedPackCapsule::build(
        &transaction,
        crate::capsule_protocol::DetachedGitPack {
            length: pack.len() as u64,
            blake3: blake3::hash(&pack).to_hex().to_string(),
            index: Bytes::from_static(b"index"),
            reverse_index: Bytes::from_static(b"reverse"),
            locator: Bytes::from_static(b"locator"),
            git_checksum: "4".repeat(40),
            object_count: 1,
        },
        sections,
        hasher,
    )
    .unwrap();
    let streamed = StreamedLeafRun::build(capsule, vec![vec![oid]]).unwrap();
    let mut wire = streamed.prefix().to_vec();
    assert_eq!(streamed.pack_length(), pack.len() as u64);
    wire.extend_from_slice(&pack);
    wire.extend_from_slice(streamed.suffix());
    assert_eq!(wire.as_slice(), complete.bytes().as_ref());
    assert_eq!(streamed.size(), complete.bytes().len() as u64);
    assert_eq!(streamed.hash(), complete.hash());
    assert_eq!(streamed.level(), complete.level());
    assert_eq!(streamed.control_offset(), complete.control_offset());
    assert_eq!(streamed.control_size(), complete.control_size());
    assert_eq!(streamed.footer_hash(), complete.footer_hash());
    assert_eq!(streamed.transaction_ids(), complete.transaction_ids());
    assert_eq!(
        streamed.newest_base_root_digest(),
        complete.newest_base_root_digest()
    );
    assert_eq!(streamed.git_packs(), complete.git_packs());
    assert_eq!(streamed.admission(), complete.admission());
    assert_eq!(CapsuleRun::decode(Bytes::from(wire)).unwrap(), complete);
}

fn encoding_leaf(version: u8) -> CapsuleRun {
    let mut oid = [0_u8; 20];
    oid[19] = version;
    CapsuleRun::leaf_with_member_oids(encoding_fixture(version), vec![vec![oid]]).unwrap()
}

#[test]
fn verified_controls_share_complete_run_admission() {
    let runs = [
        encoding_leaf(1),
        CapsuleRun::compact(vec![encoding_leaf(1), encoding_leaf(2)]).unwrap(),
    ];
    for built in runs {
        for run in [
            built.clone(),
            CapsuleRun::decode(built.bytes().clone()).unwrap(),
        ] {
            let cloned = run.clone();
            let (control, _) = run.verified_controls().unwrap();
            let admission = run.admission().unwrap();
            assert!(
                [cloned.admission().unwrap(), control.admission().unwrap()]
                    .iter()
                    .all(|captured| std::ptr::eq(admission, *captured)),
                "verified admission must remain shared through cloning and control capture"
            );
        }
    }
}

#[test]
fn compaction_preserves_retained_admission_ordinals() {
    let oid = [7; 20];
    for retain_control in [false, true] {
        let older = CapsuleRun::leaf_with_member_oids(capsule('1', '2'), vec![vec![oid]]).unwrap();
        let captured = retain_control.then(|| older.verified_controls().unwrap().0);
        let newer = CapsuleRun::leaf_with_member_oids(capsule('3', '4'), vec![vec![oid]]).unwrap();
        let merged = CapsuleRun::compact(vec![older, newer]).unwrap();
        assert_eq!(
            merged.admission().unwrap().object_members(&oid),
            Some(&[0, 1][..])
        );
        if let Some(captured) = captured {
            assert_eq!(
                captured.admission().unwrap().object_members(&oid),
                Some(&[0][..])
            );
        }
    }
}

fn capsule(base: char, transaction: char) -> Capsule {
    let transaction = CapsuleTransaction::new(
        &base.to_string().repeat(64),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some(transaction.to_string().repeat(40)),
            None,
        )],
    )
    .unwrap();
    Capsule::build(
        &transaction,
        vec![
            CapsuleGitPack::new(
                Bytes::from_static(b"PACK"),
                Bytes::from_static(b"index"),
                Bytes::from_static(b"reverse"),
                Bytes::from_static(b"locator"),
                "4".repeat(40),
                1,
            )
            .unwrap(),
        ],
        Vec::new(),
    )
    .unwrap()
}

#[test]
fn equal_level_runs_merge_without_changing_capsules() {
    let older = CapsuleRun::leaf(capsule('1', '2')).unwrap();
    let newer = CapsuleRun::leaf(capsule('3', '4')).unwrap();

    let merged = CapsuleRun::compact(vec![older.clone(), newer.clone()]).unwrap();
    let decoded = CapsuleRun::decode(merged.bytes().clone()).unwrap();

    assert_eq!(decoded.level(), 1);
    assert_eq!(decoded.capsules().len(), 2);
    assert_eq!(decoded.capsules()[0].hash(), older.capsules()[0].hash());
    assert_eq!(decoded.capsules()[1].hash(), newer.capsules()[0].hash());
}

#[test]
fn compaction_releases_source_buffers_and_relocates_capsules_into_output() {
    let inputs = vec![
        CapsuleRun::leaf(capsule('1', '2')).unwrap(),
        CapsuleRun::leaf(capsule('3', '4')).unwrap(),
    ];
    let sources = inputs
        .iter()
        .map(|run| run.bytes().clone())
        .collect::<Vec<_>>();
    let run = CapsuleRun::compact(inputs).unwrap();
    assert!(sources.iter().all(Bytes::is_unique));
    for (capsule, location) in run.capsules.iter().zip(&run.footer.capsules) {
        assert_eq!(
            capsule.bytes().as_ptr(),
            run.bytes()[location.offset as usize..].as_ptr()
        );
    }
}

#[test]
fn compacted_run_indexes_are_contiguous_without_relocating_canonical_members() {
    let older = CapsuleRun::leaf(capsule('1', '2')).unwrap();
    let newer = CapsuleRun::leaf(capsule('3', '4')).unwrap();
    let merged = CapsuleRun::compact(vec![older, newer]).unwrap();
    let control = CapsuleRunControl::decode_suffix(
        merged.bytes().slice(merged.control_offset() as usize..),
        merged.bytes().len() as u64,
        merged.hash(),
        merged.level(),
        &merged.transaction_ids(),
        merged.newest_base_root_digest(),
    )
    .unwrap();
    let indexes = control.git_index_ranges().unwrap();
    assert_eq!(
        indexes[0].offset() + indexes[0].length(),
        indexes[1].offset()
    );
    for (range, member) in indexes.iter().zip(merged.git_packs()) {
        let actual =
            &merged.bytes()[range.offset() as usize..(range.offset() + range.length()) as usize];
        let original = &merged.bytes()[member.index().offset() as usize
            ..(member.index().offset() + member.index().length()) as usize];
        assert_eq!(actual, original);
        assert_eq!(range.blake3(), member.index().blake3());
    }
    assert_eq!(control.git_packs(), merged.git_packs());
}

#[test]
fn non_power_of_two_capsule_counts_compact_and_round_trip() {
    let leaves = vec![
        CapsuleRun::leaf(capsule('1', '2')).unwrap(),
        CapsuleRun::leaf(capsule('3', '4')).unwrap(),
        CapsuleRun::leaf(capsule('5', '6')).unwrap(),
    ];
    let expected = leaves
        .iter()
        .flat_map(|run| run.transaction_ids())
        .collect::<Vec<_>>();

    let compacted = CapsuleRun::compact(leaves).unwrap();
    let decoded = CapsuleRun::decode(compacted.bytes().clone()).unwrap();
    let control = CapsuleRunControl::decode_suffix(
        compacted
            .bytes()
            .slice(compacted.control_offset() as usize..),
        compacted.bytes().len() as u64,
        compacted.hash(),
        compacted.level(),
        &compacted.transaction_ids(),
        compacted.newest_base_root_digest(),
    )
    .unwrap();

    assert_eq!(compacted.level(), 2);
    assert_eq!(decoded.transaction_ids(), expected);
    assert_eq!(
        control
            .capsule_locations()
            .iter()
            .map(|location| location.transaction_id().to_owned())
            .collect::<Vec<_>>(),
        expected
    );
}

#[test]
fn mixed_level_compaction_preserves_capsules_and_complete_member_admission() {
    for count in [4, 32, 64, MAX_CAPSULES_PER_RUN] {
        let mut capsules = Vec::new();
        let mut member_oids = Vec::new();
        let leaves = (0..count)
            .map(|ordinal| {
                let mut member_oid = [0; 20];
                member_oid[..8].copy_from_slice(&(ordinal as u64).to_be_bytes());
                let capsule = if ordinal % 3 == 0 {
                    Capsule::build(
                        &capsule('1', '2').transaction().unwrap(),
                        Vec::new(),
                        Vec::new(),
                    )
                    .unwrap()
                } else {
                    capsule('3', '4')
                };
                let oids = if capsule.git_packs().is_empty() {
                    Vec::new()
                } else {
                    vec![vec![member_oid, [255; 20]]]
                };
                capsules.push(capsule.clone());
                member_oids.extend(oids.clone());
                CapsuleRun::leaf_with_member_oids(capsule, oids).unwrap()
            })
            .collect::<Vec<_>>();
        let expected_admission =
            CapsuleRunAdmission::from_member_oids(&member_oids, member_oids.len()).unwrap();
        let expected = CapsuleRun::encode(
            count.ilog2() as u8,
            capsules,
            Some(expected_admission),
            Default::default(),
            None,
        )
        .unwrap();
        let mut runs = vec![CapsuleRun::compact(leaves[..count / 2].to_vec()).unwrap()];
        runs.extend_from_slice(&leaves[count / 2..]);
        let compacted = CapsuleRun::compact(runs).unwrap();
        assert_eq!(
            CapsuleRun::decode(compacted.bytes().clone()).unwrap(),
            compacted
        );
        assert_eq!(compacted, expected);
    }
}

#[test]
fn mixed_level_compaction_cannot_recover_missing_admission() {
    let proven = CapsuleRun::leaf_with_member_oids(capsule('1', '2'), vec![vec![[7; 20]]]).unwrap();
    let unknown = CapsuleRun::leaf(capsule('3', '4')).unwrap();
    let carry = CapsuleRun::compact(vec![proven.clone(), unknown]).unwrap();
    let compacted = CapsuleRun::compact(vec![carry, proven.clone(), proven]).unwrap();
    assert!(compacted.admission().is_none());
}

#[test]
fn compaction_rejects_empty_singleton_and_oversized_inputs() {
    let leaf = CapsuleRun::leaf(capsule('1', '2')).unwrap();
    for count in [0, 1, MAX_CAPSULES_PER_RUN + 1] {
        assert!(CapsuleRun::compact(vec![leaf.clone(); count]).is_err());
    }
}

#[test]
fn corrupted_pooled_indexes_fail_full_run_verification() {
    let leaf = CapsuleRun::leaf(capsule('1', '2')).unwrap();
    let run = CapsuleRun::compact(vec![leaf.clone(), leaf]).unwrap();
    let range = &run.git_index_ranges().unwrap()[0];
    let mut bytes = run.bytes().to_vec();
    bytes[range.offset() as usize] ^= 1;
    assert!(CapsuleRun::decode(Bytes::from(bytes)).is_err());
}

#[test]
fn invalid_index_pool_descriptors_fail_full_and_control_decoding() {
    let leaf = CapsuleRun::leaf(capsule('1', '2')).unwrap();
    let run = CapsuleRun::compact(vec![leaf.clone(), leaf]).unwrap();
    for change in ["missing", "offset", "length", "hash"] {
        let mut footer = run.footer.clone();
        match change {
            "missing" => footer.index_pool = None,
            "offset" => footer.index_pool.as_mut().unwrap().offset += 1,
            "length" => footer.index_pool.as_mut().unwrap().length += 1,
            "hash" => footer.index_pool.as_mut().unwrap().hash = "invalid".to_owned(),
            _ => unreachable!(),
        }
        let mut body = run.bytes()[..run.control_offset() as usize].to_vec();
        let footer = serde_json::to_vec(&footer).unwrap();
        body.extend_from_slice(&footer);
        body.extend_from_slice(&(footer.len() as u64).to_be_bytes());
        body.extend_from_slice(blake3::hash(&footer).as_bytes());
        body.extend_from_slice(RUN_MAGIC);
        let body = Bytes::from(body);
        assert!(CapsuleRun::decode(body.clone()).is_err(), "{change}");
        assert!(
            CapsuleRunControl::decode_suffix(
                body.slice(run.control_offset() as usize..),
                body.len() as u64,
                run.hash(),
                run.level(),
                &run.transaction_ids(),
                run.newest_base_root_digest(),
            )
            .is_err(),
            "{change}"
        );
    }
}

#[test]
fn retired_run_magic_is_rejected() {
    let run = CapsuleRun::leaf(capsule('1', '2')).unwrap();
    for magic in [b"CRBRUN04", b"CRBRUN05", b"CRBRUN06", b"CRBRUN07"] {
        let mut bytes = run.bytes().to_vec();
        let start = bytes.len() - RUN_MAGIC.len();
        bytes[start..].copy_from_slice(magic);
        let bytes = Bytes::from(bytes);
        assert!(CapsuleRun::decode(bytes.clone()).is_err());
        assert!(
            CapsuleRunControl::decode_suffix(
                bytes.slice(run.control_offset() as usize..),
                bytes.len() as u64,
                run.hash(),
                run.level(),
                &run.transaction_ids(),
                run.newest_base_root_digest(),
            )
            .is_err()
        );
    }
}

#[test]
fn unsupported_run_footer_versions_are_rejected() {
    let run = CapsuleRun::leaf(capsule('1', '2')).unwrap();
    for version in [0, 2, 3, 4, 5, 6, 7] {
        let mut footer = run.footer.clone();
        footer.version = version;
        let footer = serde_json::to_vec(&footer).unwrap();
        let mut bytes = run.bytes()[..run.control_offset() as usize].to_vec();
        bytes.extend_from_slice(&footer);
        bytes.extend_from_slice(&(footer.len() as u64).to_be_bytes());
        bytes.extend_from_slice(blake3::hash(&footer).as_bytes());
        bytes.extend_from_slice(b"CRBRUN01");
        let bytes = Bytes::from(bytes);
        assert!(CapsuleRun::decode(bytes.clone()).is_err(), "{version}");
        assert!(
            CapsuleRunControl::decode_suffix(
                bytes.slice(run.control_offset() as usize..),
                bytes.len() as u64,
                run.hash(),
                run.level(),
                &run.transaction_ids(),
                run.newest_base_root_digest(),
            )
            .is_err(),
            "{version}"
        );
    }
}

#[test]
fn corrupt_embedded_capsule_fails_closed() {
    let run = CapsuleRun::leaf(capsule('1', '2')).unwrap();
    let mut bytes = run.bytes().to_vec();
    bytes[0] ^= 1;

    let error = CapsuleRun::decode(Bytes::from(bytes)).expect_err("corruption must fail");

    assert!(matches!(error, MetadataError::CorruptObject { .. }));
}

#[test]
fn control_suffix_round_trips_without_capsule_payload() {
    let run = CapsuleRun::leaf(capsule('1', '2')).unwrap();
    let control = CapsuleRunControl::decode_suffix(
        run.bytes().slice(run.control_offset() as usize..),
        run.bytes().len() as u64,
        run.hash(),
        run.level(),
        &run.transaction_ids(),
        run.newest_base_root_digest(),
    )
    .unwrap();
    let capsules = control
        .materialize_capsules_with_external_controls(&std::collections::BTreeMap::new())
        .unwrap();

    assert_eq!(capsules[0].transaction_id(), run.transaction_ids()[0]);
    assert_eq!(
        capsules[0].base_root_digest(),
        run.newest_base_root_digest()
    );
}

#[test]
fn exact_admission_round_trips_and_merges_member_ordinals() {
    let older_oid = [1_u8; 20];
    let shared_oid = [2_u8; 20];
    let newer_oid = [3_u8; 20];
    let older =
        CapsuleRun::leaf_with_member_oids(capsule('1', '2'), vec![vec![shared_oid, older_oid]])
            .unwrap();
    let newer =
        CapsuleRun::leaf_with_member_oids(capsule('3', '4'), vec![vec![newer_oid, shared_oid]])
            .unwrap();

    let decoded = CapsuleRun::decode(older.bytes().clone()).unwrap();
    let admission = decoded.admission().unwrap();
    assert_eq!(admission.object_members(&older_oid), Some(&[0][..]));
    assert_eq!(admission.object_members(&shared_oid), Some(&[0][..]));

    let merged = CapsuleRun::compact(vec![older, newer]).unwrap();
    let decoded = CapsuleRun::decode(merged.bytes().clone()).unwrap();
    let admission = decoded.admission().unwrap();
    assert_eq!(admission.object_members(&older_oid), Some(&[0][..]));
    assert_eq!(admission.object_members(&shared_oid), Some(&[0, 1][..]));
    assert_eq!(admission.object_members(&newer_oid), Some(&[1][..]));
}

#[test]
fn merging_ref_only_runs_preserves_exact_pack_admission() {
    let oid = [7_u8; 20];
    let packed = CapsuleRun::leaf_with_member_oids(capsule('1', '2'), vec![vec![oid]]).unwrap();
    let ref_only = Capsule::build(
        &capsule('3', '4').transaction().unwrap(),
        Vec::new(),
        Vec::new(),
    )
    .unwrap();
    let ref_only = CapsuleRun::leaf_with_member_oids(ref_only, Vec::new()).unwrap();

    for (older, newer) in [(&packed, &ref_only), (&ref_only, &packed)] {
        let merged = CapsuleRun::compact(vec![older.clone(), newer.clone()]).unwrap();
        let decoded = CapsuleRun::decode(merged.bytes().clone()).unwrap();
        assert_eq!(
            decoded
                .admission()
                .and_then(|admission| admission.object_members(&oid)),
            Some(&[0][..])
        );
    }
}

#[test]
fn merging_unproven_pack_members_does_not_claim_complete_admission() {
    let packed =
        CapsuleRun::leaf_with_member_oids(capsule('1', '2'), vec![vec![[7_u8; 20]]]).unwrap();
    let unproven = CapsuleRun::leaf(capsule('3', '4')).unwrap();

    for (older, newer) in [(&packed, &unproven), (&unproven, &packed)] {
        let merged = CapsuleRun::compact(vec![older.clone(), newer.clone()]).unwrap();
        assert!(merged.admission().is_none());
    }
}

#[test]
fn admission_control_suffix_authenticates_before_returning_members() {
    let oid = [7_u8; 20];
    let run = CapsuleRun::leaf_with_member_oids(capsule('1', '2'), vec![vec![oid]]).unwrap();
    let control = CapsuleRunControl::decode_suffix(
        run.bytes().slice(run.control_offset() as usize..),
        run.bytes().len() as u64,
        run.hash(),
        run.level(),
        &run.transaction_ids(),
        run.newest_base_root_digest(),
    )
    .unwrap();
    assert_eq!(
        control.admission().unwrap().object_members(&oid),
        Some(&[0][..])
    );
    assert_eq!(
        control.source_descriptor().unwrap(),
        PackSourceDescriptor::from_capsule_run(&run).unwrap()
    );
    let mut corrupt_bytes = run.bytes().to_vec();
    corrupt_bytes[run.control_offset() as usize] ^= 1;
    let corrupt_bytes = Bytes::from(corrupt_bytes);
    assert!(CapsuleRun::decode(corrupt_bytes.clone()).is_err());
    assert!(
        CapsuleRunControl::decode_suffix(
            corrupt_bytes.slice(run.control_offset() as usize..),
            run.bytes().len() as u64,
            run.hash(),
            run.level(),
            &run.transaction_ids(),
            run.newest_base_root_digest(),
        )
        .is_err()
    );
}

#[test]
fn admission_decode_rejects_trailing_bytes() {
    let oid = [9_u8; 20];
    let admission = CapsuleRunAdmission::from_member_oids(&[vec![oid]], 1).unwrap();
    let mut bytes = admission.encode(1).unwrap().to_vec();
    bytes.push(0);

    let error = CapsuleRunAdmission::decode(&bytes, 1)
        .expect_err("trailing admission bytes must be rejected");
    assert!(matches!(error, MetadataError::CorruptObject { .. }));
}

#[test]
fn large_visibility_control_is_detached_from_bounded_footer() {
    let transaction = CapsuleTransaction::new(
        &"1".repeat(64),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some("2".repeat(40)),
            None,
        )],
    )
    .unwrap();
    let objects = (0..20_000)
        .map(|index| format!("{index:040x}"))
        .collect::<Vec<_>>();
    let visibility = crate::git_visibility::GitVisibilityEdit::from_replacement_objects(
        None,
        objects[2_000].clone(),
        objects,
    );
    let visibility = crate::capsule_protocol::CapsuleVisibilityDelta::new(
        std::collections::BTreeMap::from([("refs/heads/main".to_owned(), visibility)]),
    )
    .unwrap()
    .encode()
    .unwrap();
    let capsule = Capsule::build(
        &transaction,
        Vec::new(),
        vec![CapsuleSection::new(
            CapsuleSectionKind::VisibilityDelta,
            visibility.clone(),
        )],
    )
    .unwrap();
    let run = CapsuleRun::leaf(capsule.clone()).unwrap();
    let control = CapsuleRunControl::decode_suffix(
        run.bytes().slice(run.control_offset() as usize..),
        run.bytes().len() as u64,
        run.hash(),
        run.level(),
        &run.transaction_ids(),
        run.newest_base_root_digest(),
    )
    .unwrap();
    let detached = control
        .capsule_locations()
        .iter()
        .flat_map(CapsuleControlLocation::detached_controls)
        .collect::<Vec<_>>();
    assert_eq!(detached.len(), 1);
    let section = capsule
        .sections()
        .iter()
        .position(|section| section.kind() == CapsuleSectionKind::VisibilityDelta)
        .unwrap();
    let section = capsule.section_bytes(section as u32).unwrap();
    let controls = control
        .materialize_capsules_with_external_controls(&std::collections::BTreeMap::from([(
            (
                capsule.hash().to_owned(),
                CapsuleSectionKind::VisibilityDelta,
            ),
            section,
        )]))
        .unwrap();
    assert_eq!(
        controls[0]
            .visibility_delta()
            .unwrap()
            .unwrap()
            .edits()
            .len(),
        1
    );
    assert_eq!(run.verified_controls().unwrap().1, controls);
}

#[cfg(feature = "storage")]
#[test]
fn bundles_bind_previous_bodies_without_changing_admission_or_capsule_identity() {
    use crate::capsule_protocol::{CapsulePointer, RefHistory};
    let leaves = ['2', '3', '4'].map(|id| CapsuleRun::leaf(capsule('1', id)).unwrap());
    let mut history = RefHistory::default();
    history.0.insert(
        "refs/heads/main".into(),
        leaves
            .iter()
            .map(|leaf| {
                CapsulePointer::new(
                    leaf.hash(),
                    leaf.bytes().len() as u64,
                    leaf.control_offset(),
                    leaf.control_size(),
                    leaf.footer_hash(),
                    leaf.level(),
                    leaf.transaction_ids(),
                    leaf.newest_base_root_digest(),
                )
                .unwrap()
            })
            .collect(),
    );
    assert!(RunBundle::collect(&history, 3, |_, _| Some(leaves[0].bytes().clone())).is_none());
    let bundle =
        RunBundle::collect(&history, 3, |i, _| Some(leaves[3 - i].bytes().clone())).unwrap();
    let next = capsule('1', '5');
    let members = Some(vec![vec![[5; 20]]]);
    let run = CapsuleRun::linked_leaf(next.clone(), members, history, Some(bundle)).unwrap();
    assert_eq!(run.capsules(), &[next]);
    let decoded = CapsuleRun::decode(run.bytes().clone()).unwrap();
    let (control, _) = decoded.verified_controls().unwrap();
    assert_eq!(control.admission, run.admission);
    let mut bytes = run.bytes().to_vec();
    bytes[run.footer.bundle.unwrap().offset as usize] ^= 1;
    assert!(CapsuleRun::decode(bytes.into()).is_err());
}
