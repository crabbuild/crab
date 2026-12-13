use std::collections::BTreeMap;

use super::*;
use crate::capsule_protocol::{CapsuleRefEdit, CapsuleTransaction};

fn transaction() -> CapsuleTransaction {
    CapsuleTransaction::new(
        &"1".repeat(64),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            Some("2".repeat(40)),
            Some("3".repeat(40)),
            None,
        )],
    )
    .unwrap()
}

fn git_pack() -> CapsuleGitPack {
    CapsuleGitPack::new(
        Bytes::from_static(b"PACK payload"),
        Bytes::from_static(b"index payload"),
        Bytes::from_static(b"reverse index payload"),
        Bytes::from_static(b"locator payload"),
        "4".repeat(40),
        1,
    )
    .unwrap()
}

#[test]
fn capsule_round_trip_authenticates_every_section() {
    let transaction = transaction();
    let capsule = Capsule::build(&transaction, vec![git_pack()], Vec::new()).unwrap();

    let decoded = Capsule::decode(capsule.bytes().clone()).unwrap();

    assert_eq!(decoded.hash(), capsule.hash());
    assert_eq!(decoded.transaction_id(), transaction.id().unwrap());
    assert_eq!(decoded.sections().len(), 5);
    assert_eq!(decoded.git_packs().len(), 1);
    assert_eq!(
        decoded
            .section_bytes(decoded.git_packs()[0].pack_section())
            .unwrap(),
        Bytes::from_static(b"PACK payload")
    );
}

#[test]
fn capsule_rejects_corrupt_payload() {
    let capsule = Capsule::build(&transaction(), vec![git_pack()], Vec::new()).unwrap();
    let mut bytes = capsule.bytes().to_vec();
    bytes[0] ^= 1;

    let error = Capsule::decode(Bytes::from(bytes)).expect_err("corruption must fail");

    assert!(matches!(error, MetadataError::CorruptObject { .. }));
}

#[test]
fn relocation_requires_identical_complete_capsule_bytes() {
    let capsule = Capsule::build(&transaction(), vec![git_pack()], Vec::new()).unwrap();
    let copied = Bytes::from(capsule.bytes().to_vec());
    assert_eq!(capsule.clone().relocate(copied).unwrap(), capsule);
    for offset in [
        0,
        capsule.sections()[1].offset() as usize,
        capsule.bytes().len() - 1,
    ] {
        let mut changed = capsule.bytes().to_vec();
        changed[offset] ^= 1;
        assert!(
            capsule.clone().relocate(changed.into()).is_err(),
            "offset {offset}"
        );
    }
    assert!(
        capsule
            .clone()
            .relocate(capsule.bytes().slice(1..))
            .is_err()
    );
}

#[test]
fn capsule_rejects_unbound_git_sections() {
    let error = Capsule::build(
        &transaction(),
        Vec::new(),
        vec![CapsuleSection::new(
            CapsuleSectionKind::GitIndex,
            Bytes::from_static(b"orphan index"),
        )],
    )
    .expect_err("Git evidence must be bound to one descriptor");

    assert!(matches!(error, MetadataError::CapsuleContract { .. }));
}

#[test]
fn capsule_rejects_cross_pack_section_binding() {
    let capsule = Capsule::build(&transaction(), vec![git_pack(), git_pack()], Vec::new()).unwrap();
    let mut footer = capsule.footer.clone();
    footer.git_packs[1].index_section = footer.git_packs[0].index_section;

    let error = validate_git_pack_descriptors(&footer)
        .expect_err("one section cannot authenticate evidence for two packs");

    assert!(matches!(error, MetadataError::CorruptObject { .. }));
}

#[test]
fn transaction_encoding_is_independent_of_input_edit_order() {
    let edits = BTreeMap::from([
        ("refs/heads/a", "2".repeat(40)),
        ("refs/heads/b", "3".repeat(40)),
    ]);
    let publication_id = "9".repeat(64);
    let forward = CapsuleTransaction::for_plan(
        &"1".repeat(64),
        &publication_id,
        edits
            .iter()
            .map(|(name, oid)| CapsuleRefEdit::new(*name, None, Some(oid.clone()), None))
            .collect(),
    )
    .unwrap();
    let reverse = CapsuleTransaction::for_plan(
        &"1".repeat(64),
        &publication_id,
        edits
            .iter()
            .rev()
            .map(|(name, oid)| CapsuleRefEdit::new(*name, None, Some(oid.clone()), None))
            .collect(),
    )
    .unwrap();

    assert_eq!(forward.id().unwrap(), reverse.id().unwrap());
}
