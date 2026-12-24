use super::*;

fn delta() -> CapsuleVisibilityDelta {
    CapsuleVisibilityDelta::new(BTreeMap::from([
        (
            "refs/heads/main".into(),
            GitVisibilityEdit::from_delta_objects(
                Some("1".repeat(40)),
                "2".repeat(40),
                vec!["2".repeat(40)],
                vec!["3".repeat(40)],
            ),
        ),
        (
            "refs/heads/alias".into(),
            GitVisibilityEdit::from_delta_objects(
                Some("2".repeat(40)),
                "2".repeat(40),
                vec![],
                vec![],
            ),
        ),
    ]))
    .unwrap()
}

fn wire(body: Vec<u8>, mut descriptor: Descriptor) -> Vec<u8> {
    descriptor.body_bytes = body.len() as u64;
    descriptor.body_hash = *blake3::hash(&body).as_bytes();
    let header = serde_json::to_vec(&descriptor).unwrap();
    let mut bytes = body;
    bytes.extend_from_slice(&header);
    bytes.extend_from_slice(&(header.len() as u32).to_le_bytes());
    bytes.extend_from_slice(MAGIC);
    bytes
}

#[test]
fn paged_visibility_preserves_added_removed_and_empty_edits() {
    let expected = delta();
    assert_eq!(decode(&encode(&expected).unwrap()).unwrap(), expected);
}

#[test]
fn visibility_rejects_authenticated_unclaimed_bytes() {
    let bytes = encode(&delta()).unwrap();
    let descriptor = Descriptor::decode(&bytes).unwrap();
    let mut body = bytes[..descriptor.body_bytes as usize].to_vec();
    body.push(0);
    assert!(decode(&wire(body, descriptor)).is_err());
}

#[test]
fn visibility_pages_reject_corruption_and_retired_encodings() {
    let bytes = encode(&delta()).unwrap();
    let mut damaged = bytes.to_vec();
    damaged[0] ^= 1;
    let old =
        serde_json::to_vec(&serde_json::json!({"version":2,"edits":delta().edits()})).unwrap();
    assert_eq!(
        (
            decode(&damaged).is_err(),
            decode(&old).is_err(),
            decode(&bytes[..bytes.len() - 1]).is_err()
        ),
        (true, true, true)
    );
}

#[test]
fn re_signed_visibility_cannot_add_and_remove_the_same_oid() {
    let mut writer = Writer::default();
    let changes = writer
        .tree(Kind::VisibilityChanges, vec![(vec![0x22; 20], vec![])])
        .unwrap();
    let row = VisibilityEditHeader {
        name: "refs/heads/main".into(),
        old_oid: Some("1".repeat(40)),
        new_oid: "2".repeat(40),
        replaces: false,
        added: Some(changes.clone()),
        removed: Some(changes),
        shared: None,
        inline_added_root: None,
        inline_removed_root: None,
        borrows: false,
    };
    let refs = writer
        .tree(
            Kind::VisibilityRefs,
            vec![(
                blake3::hash(row.name.as_bytes()).as_bytes().to_vec(),
                serde_json::to_vec(&row).unwrap(),
            )],
        )
        .unwrap();
    let descriptor = Descriptor {
        version: VISIBILITY_DELTA_VERSION,
        body_bytes: 0,
        body_hash: [0; 32],
        refs,
        shared: None,
    };
    assert!(decode(&wire(writer.bytes, descriptor)).is_err());
}

/// The row of one edit as release v2.0.0-alpha.2 reads it.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(dead_code, reason = "only the names of the fields matter")]
struct ReleasedRow {
    name: String,
    old_oid: Option<String>,
    new_oid: String,
    replaces: bool,
    added: serde_json::Value,
    removed: serde_json::Value,
    shared: Option<serde_json::Value>,
    inline_added_root: Option<serde_json::Value>,
    inline_removed_root: Option<serde_json::Value>,
}

#[test]
fn the_tagged_release_refuses_only_evidence_that_borrows() {
    use crate::git_visibility::{GitVisibilityDictionary, GitVisibilityObjects};
    let (main, topic) = ("refs/heads/main", "refs/heads/topic");
    let tip = |digit: char| digit.to_string().repeat(40);
    let dictionary = GitVisibilityDictionary::new(vec![tip('3')]).unwrap();
    let shared = GitVisibilityObjects::from_shared_ordinals(dictionary, vec![0]).unwrap();
    for added in [vec![tip('3')].into(), shared] {
        let edit = |borrows| GitVisibilityEdit {
            version: GIT_VISIBILITY_EDIT_VERSION,
            old_oid: Some(tip('1')),
            new_oid: tip('3'),
            replaces: false,
            added: added.clone(),
            removed: GitVisibilityObjects::default(),
            borrows,
        };
        let edits = [(main, edit(false)), (topic, edit(true))];
        let delta = CapsuleVisibilityDelta::new(
            edits
                .map(|(name, edit)| (name.to_owned(), edit))
                .into_iter()
                .collect(),
        );
        let bytes = encode(&delta.unwrap()).unwrap();
        let descriptor = Descriptor::decode(&bytes).unwrap();
        let rows = crate::pages::scan(
            &bytes[..descriptor.body_bytes as usize],
            &descriptor.refs,
            Kind::VisibilityRefs,
            "capsule visibility refs",
            &mut BTreeMap::new(),
        );
        for (_, row) in rows.unwrap() {
            let name = serde_json::from_slice::<serde_json::Value>(&row).unwrap()["name"].take();
            match serde_json::from_slice::<ReleasedRow>(&row) {
                Ok(released) => assert_eq!((name, released.name.as_str()), (main.into(), main)),
                Err(error) => {
                    assert_eq!(name, topic);
                    assert!(error.to_string().contains("unknown field `borrows`"));
                }
            }
        }
    }
}

#[test]
fn wide_ref_directory_pages_internal_routing_and_shared_changes() {
    let edit =
        GitVisibilityEdit::from_replacement_objects(None, "2".repeat(40), vec!["2".repeat(40)]);
    let expected = CapsuleVisibilityDelta::new(
        (0..2000)
            .map(|i| (format!("refs/heads/branch-{i:04}"), edit.clone()))
            .collect(),
    )
    .unwrap();
    let bytes = encode(&expected).unwrap();
    let descriptor = Descriptor::decode(&bytes).unwrap();
    assert_eq!(
        (descriptor.refs.height > 0, decode(&bytes).unwrap()),
        (true, expected)
    );
}

proptest::proptest! {
    #[test]
    fn visibility_change_pages_match_normalized_edits(
        added in proptest::collection::vec(2u8..64,0..100),
        removed in proptest::collection::vec(64u8..128,0..100),
    ) {
        let edit = GitVisibilityEdit::from_delta_objects(Some("1".repeat(40)), "2".repeat(40),
            added.into_iter().map(|n|format!("{n:040x}")).collect(),
            removed.into_iter().map(|n|format!("{n:040x}")).collect());
        let expected = CapsuleVisibilityDelta::new(BTreeMap::from([("refs/heads/main".into(),edit)])).unwrap();
        proptest::prop_assert_eq!(decode(&encode(&expected).unwrap()).unwrap(),expected);
    }
}

fn shared_fixture(first: u8) -> CapsuleVisibilityDelta {
    use crate::git_visibility::{
        GitVisibilityDictionary, GitVisibilityObjects, VISIBILITY_CHUNK_BYTES,
    };
    use std::sync::Arc;
    let dictionary =
        GitVisibilityDictionary::new(vec![format!("{first:040x}"), format!("{:040x}", first + 1)])
            .unwrap();
    let mut bits = [0; VISIBILITY_CHUNK_BYTES];
    bits[0] = 3;
    let objects =
        GitVisibilityObjects::from_shared_chunks(dictionary, vec![Arc::new(bits)]).unwrap();
    CapsuleVisibilityDelta::new(
        [("refs/heads/a", first), ("refs/heads/b", first + 1)]
            .into_iter()
            .map(|(name, tip)| {
                (
                    name.into(),
                    GitVisibilityEdit {
                        version: GIT_VISIBILITY_EDIT_VERSION,
                        old_oid: None,
                        new_oid: format!("{tip:040x}"),
                        replaces: true,
                        added: objects.clone(),
                        removed: GitVisibilityObjects::default(),
                        borrows: false,
                    },
                )
            })
            .collect(),
    )
    .unwrap()
}

#[test]
fn visibility_rejects_non_v1_descriptors() {
    for delta in [delta(), shared_fixture(1)] {
        let bytes = encode(&delta).unwrap();
        let descriptor = Descriptor::decode(&bytes).unwrap();
        assert_eq!(descriptor.version, 1);
        for version in [0, 2, 3, 4, 5, 6, u32::MAX] {
            let mut changed = descriptor.clone();
            changed.version = version;
            assert!(
                decode(&wire(
                    bytes[..descriptor.body_bytes as usize].to_vec(),
                    changed
                ))
                .is_err()
            );
        }
    }
}

#[test]
fn visibility_layouts_preserve_capsule_bytes_through_compaction() {
    use crate::capsule_protocol::{
        Capsule, CapsuleRefEdit, CapsuleRun, CapsuleSection, CapsuleSectionKind, CapsuleTransaction,
    };

    let mut originals = Vec::new();
    let mut leaves = Vec::new();
    let singleton = CapsuleVisibilityDelta::new(BTreeMap::from([(
        "refs/heads/singleton".to_owned(),
        GitVisibilityEdit::from_replacement_objects(
            None,
            format!("{:040x}", 1000),
            (0..2000).map(|value| format!("{value:040x}")).collect(),
        ),
    )]))
    .unwrap();
    for (index, delta) in [delta(), shared_fixture(3), singleton]
        .into_iter()
        .enumerate()
    {
        let edits = delta
            .edits()
            .iter()
            .filter(|(_, edit)| edit.old_oid.as_ref() != Some(&edit.new_oid))
            .map(|(name, edit)| {
                CapsuleRefEdit::new(name, edit.old_oid.clone(), Some(edit.new_oid.clone()), None)
            })
            .collect();
        let transaction = CapsuleTransaction::new(&format!("{index:064x}"), edits).unwrap();
        let capsule = Capsule::build(
            &transaction,
            vec![],
            vec![CapsuleSection::new(
                CapsuleSectionKind::VisibilityDelta,
                encode(&delta).unwrap(),
            )],
        )
        .unwrap();
        originals.push(capsule.bytes().clone());
        leaves.push(CapsuleRun::leaf(capsule).unwrap());
    }
    let run = CapsuleRun::compact(leaves).unwrap();
    let decoded = CapsuleRun::decode(run.bytes().clone()).unwrap();
    assert_eq!(
        decoded
            .capsules()
            .iter()
            .map(|capsule| capsule.bytes().clone())
            .collect::<Vec<_>>(),
        originals
    );
}

#[test]
fn shared_codec_rejects_mixed_versions_unclaimed_bytes_and_unbound_headers() {
    let delta = shared_fixture(1);
    let bytes = delta.encode().unwrap();
    let descriptor = Descriptor::decode(&bytes).unwrap();
    let body = &bytes[..descriptor.body_bytes as usize];
    assert_eq!(decode(&bytes).unwrap(), delta);
    let rows = crate::pages::scan(
        body,
        &descriptor.refs,
        Kind::VisibilityRefs,
        "test",
        &mut BTreeMap::new(),
    )
    .unwrap();
    let (key, value) = &rows[0];
    let row = VisibilityEditHeader::decode(key, value, &descriptor).unwrap();
    for mutation in ["binding", "absent", "mixed", "zero_count"] {
        let mut changed = row.clone();
        match mutation {
            "binding" => changed.shared.as_mut().unwrap().binding[0] ^= 1,
            "absent" => changed.shared = None,
            "mixed" => changed.added = Some(descriptor.refs.clone()),
            "zero_count" => {
                changed
                    .shared
                    .as_mut()
                    .unwrap()
                    .added
                    .as_mut()
                    .unwrap()
                    .count = 0
            }
            _ => unreachable!(),
        }
        assert!(
            VisibilityEditHeader::decode(key, &serde_json::to_vec(&changed).unwrap(), &descriptor)
                .is_err(),
            "{mutation}"
        );
    }
    let mut version = descriptor.clone();
    version.version = 2;
    assert!(decode(&wire(body.to_vec(), version)).is_err());
    let mut missing = descriptor.clone();
    missing.shared = None;
    assert!(decode(&wire(body.to_vec(), missing)).is_err());
    let mut extra = body.to_vec();
    extra.push(0);
    assert!(decode(&wire(extra, descriptor)).is_err());
}
