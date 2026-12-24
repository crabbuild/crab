use super::*;
use crate::capsule_protocol::{
    Capsule, CapsuleRefEdit, CapsuleRun, CapsuleSection, CapsuleSectionKind, CapsuleTransaction,
};
use std::sync::Arc;

#[tokio::test]
async fn mixed_layout_pool_keeps_selected_membership_proofs_separate() {
    use crate::git_visibility::{GitVisibilityDictionary, GitVisibilityObjects};

    let mut leaves = Vec::new();
    let mut expected = Vec::new();
    for (index, shared) in [false, true].into_iter().enumerate() {
        let base = ((index + 1) as u128) << 64;
        let name = format!("refs/heads/layout-{index}");
        let tip = format!("{:040x}", base + 500);
        let objects = (1..=1000)
            .map(|index| format!("{:040x}", base + index))
            .collect::<Vec<_>>();
        let mut edit =
            GitVisibilityEdit::from_replacement_objects(None, tip.clone(), objects.clone());
        if shared {
            edit.added = GitVisibilityObjects::from_shared_ordinals(
                GitVisibilityDictionary::new(objects).unwrap(),
                (0..1000).collect(),
            )
            .unwrap();
        }
        let delta = CapsuleVisibilityDelta::new(BTreeMap::from([(name.clone(), edit)])).unwrap();
        let transaction = CapsuleTransaction::new(
            &"1".repeat(64),
            vec![CapsuleRefEdit::new(&name, None, Some(tip.clone()), None)],
        )
        .unwrap();
        let capsule = Capsule::build(
            &transaction,
            vec![],
            vec![CapsuleSection::new(
                CapsuleSectionKind::VisibilityDelta,
                encode(&delta).unwrap(),
            )],
        )
        .unwrap();
        leaves.push(CapsuleRun::leaf(capsule).unwrap());
        expected.push((name, decode_oid(&tip).unwrap()));
    }
    let run = CapsuleRun::compact(leaves).unwrap();
    let run = CapsuleRun::decode(run.bytes().clone()).unwrap();
    let layout = StoreLayout::new(
        Store::new(Arc::new(object_store::memory::InMemory::new())),
        "repositories/mixed-layout-proofs".into(),
    );
    layout
        .store()
        .create_strict(&layout.capsule_path(run.hash()), run.bytes().clone())
        .await
        .unwrap();
    let (control, _) = run.verified_controls().unwrap();
    let controls = control
        .materialize_capsules_with_paged_visibility(&layout, None)
        .unwrap();
    for (index, control) in controls.iter().enumerate() {
        let (name, tip) = &expected[index];
        let other = expected[(index + 1) % expected.len()].1;
        assert_eq!(
            control
                .paged_visibility()
                .unwrap()
                .lookup(layout.store(), name, &[*tip, other])
                .await
                .unwrap(),
            Some(vec![Some(VisibilityChange::Added), None])
        );
    }
}

#[tokio::test]
async fn cold_tip_membership_keeps_large_closures_on_small_proof_pages() {
    use crate::git_visibility::{GitVisibilityDictionary, GitVisibilityObjects};
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    for shared in [false, true] {
        let name = "refs/heads/main";
        let oid = format!("{:040x}", 5000);
        let objects = (1..=10_000)
            .map(|index| format!("{index:040x}"))
            .collect::<Vec<_>>();
        let mut edit =
            GitVisibilityEdit::from_replacement_objects(None, oid.clone(), objects.clone());
        if shared {
            let dictionary = GitVisibilityDictionary::new(objects).unwrap();
            edit.added =
                GitVisibilityObjects::from_shared_ordinals(dictionary, (0..10_000).collect())
                    .unwrap();
        }
        let delta = CapsuleVisibilityDelta::new(BTreeMap::from([(name.to_owned(), edit)])).unwrap();
        let transaction = CapsuleTransaction::new(
            &"1".repeat(64),
            vec![CapsuleRefEdit::new(name, None, Some(oid), None)],
        )
        .unwrap();
        {
            let encoded = encode(&delta).unwrap();
            let capsule = Capsule::build(
                &transaction,
                vec![],
                vec![CapsuleSection::new(
                    CapsuleSectionKind::VisibilityDelta,
                    encoded,
                )],
            )
            .unwrap();
            let run = CapsuleRun::leaf(capsule.clone()).unwrap();
            let bytes = Arc::new(AtomicU64::new(0));
            let reads = Arc::new(AtomicU64::new(0));
            let observed_bytes = bytes.clone();
            let observed_reads = reads.clone();
            let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
                .with_read_byte_observer(Arc::new(move |size| {
                    observed_bytes.fetch_add(size, Relaxed);
                }))
                .with_read_request_observer(Arc::new(move |_| {
                    observed_reads.fetch_add(1, Relaxed);
                }));
            let layout = StoreLayout::new(store, "repositories/cold-tip-proof".into());
            layout
                .store()
                .create_strict(&layout.capsule_path(run.hash()), run.bytes().clone())
                .await
                .unwrap();
            let (control, _) = run.verified_controls().unwrap();
            let reader = control
                .visibility_reader(&layout, capsule.hash(), 1024 * 1024)
                .unwrap()
                .unwrap();
            assert_eq!(
                reader
                    .lookup(
                        layout.store(),
                        name,
                        &[decode_oid(&format!("{:040x}", 5000)).unwrap()]
                    )
                    .await
                    .unwrap(),
                Some(vec![Some(VisibilityChange::Added)])
            );
            assert!(
                bytes.load(Relaxed) <= 24 * 1024,
                "shared={shared}, proof bytes={}, requests={}",
                bytes.load(Relaxed),
                reads.load(Relaxed)
            );
        }
    }
}

#[tokio::test]
async fn larger_leaf_edits_keep_selected_membership_reads() {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    let name = "refs/heads/main";
    let oid = format!("{:040x}", 1_000);
    let transaction = CapsuleTransaction::new(
        &"1".repeat(64),
        vec![CapsuleRefEdit::new(name, None, Some(oid.clone()), None)],
    )
    .unwrap();
    let delta = CapsuleVisibilityDelta::new(BTreeMap::from([(
        name.to_owned(),
        GitVisibilityEdit::from_replacement_objects(
            None,
            oid.clone(),
            (1..=1_000).map(|value| format!("{value:040x}")).collect(),
        ),
    )]))
    .unwrap();
    let capsule = Capsule::build(
        &transaction,
        vec![],
        vec![CapsuleSection::new(
            CapsuleSectionKind::VisibilityDelta,
            delta.encode().unwrap(),
        )],
    )
    .unwrap();
    let run = CapsuleRun::leaf(capsule.clone()).unwrap();
    let received = Arc::new(AtomicU64::new(0));
    let observed = received.clone();
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_read_byte_observer(Arc::new(move |bytes| {
            observed.fetch_add(bytes, Relaxed);
        }));
    let layout = StoreLayout::new(store, "repositories/selected-leaf".into());
    layout
        .store()
        .create_strict(&layout.capsule_path(run.hash()), run.bytes().clone())
        .await
        .unwrap();
    let (control, _) = run.verified_controls().unwrap();
    let mut reader = control
        .visibility_reader(&layout, capsule.hash(), crate::pages::READ_AHEAD_BYTES)
        .unwrap()
        .unwrap();
    let body_bytes = reader.descriptor.body_bytes;
    reader.coalesce_small_edit(&AtomicU64::new(crate::pages::READ_AHEAD_BYTES));
    assert_eq!(
        reader
            .lookup(layout.store(), name, &[decode_oid(&oid).unwrap()])
            .await
            .unwrap(),
        Some(vec![Some(VisibilityChange::Added)]),
    );
    let bytes = received.load(Relaxed);
    assert!(
        bytes < body_bytes,
        "{bytes} bytes fetched for a selected tip"
    );
}

#[tokio::test]
async fn leaf_read_ahead_shares_headroom_without_overdrawing_it() {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    let name = "refs/heads/main";
    let oid = "2".repeat(40);
    let transaction = CapsuleTransaction::new(
        &"1".repeat(64),
        vec![CapsuleRefEdit::new(name, None, Some(oid.clone()), None)],
    )
    .unwrap();
    let delta = CapsuleVisibilityDelta::new(BTreeMap::from([(
        name.to_owned(),
        GitVisibilityEdit::from_replacement_objects(None, oid.clone(), vec![oid]),
    )]))
    .unwrap();
    let capsule = Capsule::build(
        &transaction,
        vec![],
        vec![CapsuleSection::new(
            CapsuleSectionKind::VisibilityDelta,
            delta.encode().unwrap(),
        )],
    )
    .unwrap();
    let run = CapsuleRun::leaf(capsule.clone()).unwrap();
    let layout = StoreLayout::new(
        Store::new(Arc::new(object_store::memory::InMemory::new())),
        "repositories/bounded-leaf".into(),
    );
    layout
        .store()
        .create_strict(&layout.capsule_path(run.hash()), run.bytes().clone())
        .await
        .unwrap();
    let (control, _) = run.verified_controls().unwrap();
    let reader = || {
        control
            .visibility_reader(&layout, capsule.hash(), crate::pages::READ_AHEAD_BYTES)
            .unwrap()
            .unwrap()
    };
    let body_bytes = reader().descriptor.body_bytes;
    for available in [0, body_bytes - 1, body_bytes, 2 * body_bytes - 1] {
        let headroom = AtomicU64::new(available);
        for _ in 0..2 {
            let mut reader = reader();
            reader.coalesce_small_edit(&headroom);
            assert_eq!(
                reader
                    .objects(layout.store(), name, VisibilityChange::Added)
                    .await
                    .unwrap(),
                vec![[0x22; 20]]
            );
        }
        assert_eq!(headroom.load(Relaxed), available % body_bytes);
    }
}

#[tokio::test]
async fn visibility_lookup_distinguishes_removed_unchanged_and_absent_refs() {
    let delta = CapsuleVisibilityDelta::new(BTreeMap::from([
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
    .unwrap();
    let transaction = CapsuleTransaction::new(
        &"1".repeat(64),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            Some("1".repeat(40)),
            Some("2".repeat(40)),
            None,
        )],
    )
    .unwrap();
    let capsule = Capsule::build(
        &transaction,
        vec![],
        vec![CapsuleSection::new(
            CapsuleSectionKind::VisibilityDelta,
            delta.encode().unwrap(),
        )],
    )
    .unwrap();
    let run = CapsuleRun::leaf(capsule.clone()).unwrap();
    let layout = StoreLayout::new(
        Store::new(Arc::new(object_store::memory::InMemory::new())),
        "repositories/visibility".into(),
    );
    layout
        .store()
        .create_strict(&layout.capsule_path(run.hash()), run.bytes().clone())
        .await
        .unwrap();
    let (control, _) = run.verified_controls().unwrap();
    let reader = control
        .visibility_reader(&layout, capsule.hash(), 128 * 1024)
        .unwrap()
        .unwrap();
    let oids = [[0x33; 20], [0x22; 20], [0x44; 20], [0x33; 20]];
    assert_eq!(
        (
            reader
                .lookup(layout.store(), "refs/heads/main", &oids)
                .await
                .unwrap(),
            reader
                .lookup(layout.store(), "refs/heads/alias", &oids)
                .await
                .unwrap(),
            reader
                .lookup(layout.store(), "refs/heads/missing", &oids)
                .await
                .unwrap()
        ),
        (
            Some(vec![
                Some(VisibilityChange::Removed),
                Some(VisibilityChange::Added),
                None,
                Some(VisibilityChange::Removed)
            ]),
            Some(vec![None; 4]),
            None
        ),
    );
}

#[tokio::test]
async fn shared_visibility_preserves_directions_absent_refs_empty_edits_and_header_counts() {
    use crate::git_visibility::{
        GitVisibilityDictionary, GitVisibilityObjects, VISIBILITY_CHUNK_BYTES,
    };
    let dictionary =
        GitVisibilityDictionary::new((0..2051).map(|index| format!("{index:040x}")).collect())
            .unwrap();
    let make = |positions: Vec<usize>| {
        let mut chunks =
            vec![[0; VISIBILITY_CHUNK_BYTES]; 2051usize.div_ceil(VISIBILITY_CHUNK_BYTES * 8)];
        for index in positions {
            chunks[index / (VISIBILITY_CHUNK_BYTES * 8)]
                [index % (VISIBILITY_CHUNK_BYTES * 8) / 8] |= 1 << (index % 8);
        }
        GitVisibilityObjects::from_shared_chunks(
            dictionary.clone(),
            chunks.into_iter().map(Arc::new).collect(),
        )
        .unwrap()
    };
    let main = GitVisibilityEdit {
        version: GIT_VISIBILITY_EDIT_VERSION,
        old_oid: Some(format!("{:040x}", 3)),
        new_oid: format!("{:040x}", 2),
        replaces: false,
        added: make((0..2051).filter(|index| index % 2 == 0).collect()),
        removed: make(vec![1, 3]),
        borrows: false,
    };
    let replacement = GitVisibilityEdit {
        version: GIT_VISIBILITY_EDIT_VERSION,
        old_oid: None,
        new_oid: format!("{:040x}", 1),
        replaces: true,
        added: make((0..2051).filter(|index| index % 2 == 1).collect()),
        removed: GitVisibilityObjects::default(),
        borrows: false,
    };
    let empty = GitVisibilityEdit::from_delta_objects(
        Some(format!("{:040x}", 2)),
        format!("{:040x}", 2),
        Vec::new(),
        Vec::new(),
    );
    let delta = CapsuleVisibilityDelta::new(BTreeMap::from([
        ("refs/heads/main".into(), main),
        ("refs/heads/replace".into(), replacement),
        ("refs/heads/alias".into(), empty),
    ]))
    .unwrap();
    let transaction = CapsuleTransaction::new(
        &"1".repeat(64),
        vec![
            CapsuleRefEdit::new(
                "refs/heads/main",
                Some(format!("{:040x}", 3)),
                Some(format!("{:040x}", 2)),
                None,
            ),
            CapsuleRefEdit::new(
                "refs/heads/replace",
                None,
                Some(format!("{:040x}", 1)),
                None,
            ),
            CapsuleRefEdit::new("refs/heads/alias", None, Some(format!("{:040x}", 2)), None),
        ],
    )
    .unwrap();
    let capsule = Capsule::build(
        &transaction,
        vec![],
        vec![CapsuleSection::new(
            CapsuleSectionKind::VisibilityDelta,
            delta.encode().unwrap(),
        )],
    )
    .unwrap();
    let run = CapsuleRun::leaf(capsule.clone()).unwrap();
    let layout = StoreLayout::new(
        Store::new(Arc::new(object_store::memory::InMemory::new())),
        "repositories/shared-visibility".into(),
    );
    layout
        .store()
        .create_strict(&layout.capsule_path(run.hash()), run.bytes().clone())
        .await
        .unwrap();
    let (control, _) = run.verified_controls().unwrap();
    let reader = control
        .visibility_reader(&layout, capsule.hash(), 2 * 1024 * 1024)
        .unwrap()
        .unwrap();
    let indexes = [3usize, 2, 2051, 3, 0];
    let oids = indexes.map(|index| decode_oid(&format!("{index:040x}")).unwrap());
    assert_eq!(
        reader
            .lookup(layout.store(), "refs/heads/main", &oids)
            .await
            .unwrap(),
        Some(vec![
            Some(VisibilityChange::Removed),
            Some(VisibilityChange::Added),
            None,
            Some(VisibilityChange::Removed),
            Some(VisibilityChange::Added)
        ])
    );
    assert_eq!(
        reader
            .lookup(layout.store(), "refs/heads/alias", &oids)
            .await
            .unwrap(),
        Some(vec![None; oids.len()])
    );
    assert_eq!(
        reader
            .lookup(layout.store(), "refs/heads/missing", &oids)
            .await
            .unwrap(),
        None
    );
    assert!(
        reader
            .lookup(layout.store(), "refs/heads/main", &vec![[0; 20]; 140_000])
            .await
            .is_err()
    );
    let headers = reader
        .headers(layout.store(), &["refs/heads/main", "refs/heads/replace"])
        .await
        .unwrap();
    assert_eq!(headers[0].as_ref().unwrap().removed_count(), 2);
    assert_eq!(
        reader
            .objects(layout.store(), "refs/heads/main", VisibilityChange::Removed)
            .await
            .unwrap(),
        vec![
            decode_oid(&format!("{:040x}", 1)).unwrap(),
            decode_oid(&format!("{:040x}", 3)).unwrap()
        ]
    );
    assert_eq!(*reader.materialize(layout.store()).await.unwrap(), delta);
}
