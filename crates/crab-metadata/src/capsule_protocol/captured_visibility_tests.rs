use super::*;
use crate::capsule_protocol::{
    Capsule, CapsulePointer, CapsuleRefEdit, CapsuleRun, CapsuleSection, CapsuleSectionKind,
    CapsuleTransaction, CapsuleVisibilityDelta,
};
use crate::git_visibility::GitVisibilityEdit;
use crab_storage::StoreLayout;
use object_store::memory::InMemory;
use std::collections::BTreeSet;

fn hex(value: u8) -> String {
    format!("{value:040x}")
}

fn object(value: u8) -> [u8; 20] {
    let mut oid = [0; 20];
    oid[19] = value;
    oid
}

async fn control(
    layout: &StoreLayout<Store>,
    name: &str,
    expected: Option<u8>,
    edit: GitVisibilityEdit,
) -> CapsuleControl {
    control_set(
        layout,
        BTreeMap::from([(name.to_owned(), (expected, edit))]),
    )
    .await
}

async fn control_set(
    layout: &StoreLayout<Store>,
    edits: BTreeMap<String, (Option<u8>, GitVisibilityEdit)>,
) -> CapsuleControl {
    let transaction = CapsuleTransaction::new(
        &"1".repeat(64),
        edits
            .iter()
            .map(|(name, (expected, edit))| {
                CapsuleRefEdit::new(name, expected.map(hex), Some(edit.new_oid.clone()), None)
            })
            .collect(),
    )
    .unwrap();
    let delta = CapsuleVisibilityDelta::new(
        edits
            .into_iter()
            .map(|(name, (_, edit))| (name, edit))
            .collect(),
    )
    .unwrap();
    let capsule = Capsule::build(
        &transaction,
        Vec::new(),
        vec![CapsuleSection::new(
            CapsuleSectionKind::VisibilityDelta,
            delta.encode().unwrap(),
        )],
    )
    .unwrap();
    let run = CapsuleRun::leaf(capsule).unwrap();
    layout
        .store()
        .create_strict(&layout.capsule_path(run.hash()), run.bytes().clone())
        .await
        .unwrap();
    let pointer = CapsulePointer::new(
        run.hash(),
        run.bytes().len() as u64,
        run.control_offset(),
        run.control_size(),
        run.footer_hash(),
        run.level(),
        run.transaction_ids(),
        run.newest_base_root_digest(),
    )
    .unwrap();
    let (_, mut controls) = crate::capsule_protocol::load_capsule_run_git_control(layout, &pointer)
        .await
        .unwrap();
    controls.remove(0)
}

fn initial() -> GitVisibilityIndex {
    GitVisibilityIndex::new(0, "0".repeat(64), "0".repeat(64), BTreeMap::new()).unwrap()
}

#[tokio::test]
async fn ordering_paged_replacements_does_not_scan_unrequested_history() {
    for shared in [false, true] {
        check_paged_replacement_reads(shared).await;
    }
}

async fn check_paged_replacement_reads(shared: bool) {
    use crab_storage::{StorageObservation, StorageObserver, StorageOperation};
    use std::sync::atomic::{AtomicU64, Ordering};

    #[derive(Default)]
    struct Reads(AtomicU64);
    impl StorageObserver for Reads {
        fn started(&self, _: StorageOperation) {}
        fn finished(&self, observation: StorageObservation) {
            self.0.fetch_add(observation.bytes_read, Ordering::Relaxed);
        }
    }
    let reads = Arc::new(Reads::default());
    let store = Store::new(Arc::new(InMemory::new())).with_storage_observer(reads.clone());
    let layout = StoreLayout::new(store, "repositories/capture-io".into());
    let common = (1000_u32..33_000)
        .map(|oid| format!("{oid:040x}"))
        .collect::<Vec<_>>();
    let mut pending = BTreeMap::new();
    for reference in 1..=4 {
        let name = format!("refs/heads/developer-{reference}");
        let mut objects = common.clone();
        objects.push(hex(reference));
        let edit = if shared {
            use crate::git_visibility::{
                GIT_VISIBILITY_EDIT_VERSION, GitVisibilityDictionary, GitVisibilityObjects,
            };
            objects.sort_unstable();
            let count = objects.len() as u32;
            let dictionary = GitVisibilityDictionary::new(objects).unwrap();
            GitVisibilityEdit {
                version: GIT_VISIBILITY_EDIT_VERSION,
                old_oid: None,
                new_oid: hex(reference),
                replaces: true,
                added: GitVisibilityObjects::from_shared_ordinals(
                    dictionary.clone(),
                    (0..count).collect(),
                )
                .unwrap(),
                removed: GitVisibilityObjects::from_shared_ordinals(dictionary, vec![]).unwrap(),
            }
        } else {
            GitVisibilityEdit::from_replacement_objects(None, hex(reference), objects)
        };
        let control = control(&layout, &name, None, edit).await;
        pending.insert(control.transaction_id().to_owned(), control);
    }
    reads.0.store(0, Ordering::Relaxed);
    let captured = CapturedVisibility::new(layout.store().clone(), initial(), std::iter::empty());
    let mut visibility = VisibilityReconciliation::Paged(Box::new(captured));
    let ordered = crate::capsule_protocol::order_ref_controls(
        &BTreeMap::new(),
        &BTreeMap::new(),
        &mut visibility,
        &BTreeMap::new(),
        pending,
    )
    .await
    .unwrap();
    assert_eq!(
        visibility
            .contains_any(&[object(1), object(2), object(255)])
            .await
            .unwrap(),
        [true, true, false]
    );
    let bytes = reads.0.load(Ordering::Relaxed);
    let VisibilityReconciliation::Paged(captured) = visibility else {
        unreachable!()
    };
    let mut common = [0; 20];
    common[16..].copy_from_slice(&1000_u32.to_be_bytes());
    for reference in 1..=4 {
        let layer = captured.refs[&format!("refs/heads/developer-{reference}")];
        assert_eq!(
            captured
                .contains(Some(layer), &[common, object(reference), object(255)])
                .await
                .unwrap(),
            [true, true, false]
        );
    }
    assert!(
        ordered.len() == 4 && bytes < 1024 * 1024,
        "capture read {bytes} bytes (shared={shared})"
    );
    let mut full = initial();
    for control in ordered {
        let complete = control
            .materialize_visibility(layout.store())
            .await
            .unwrap();
        apply_transaction_visibility_index(
            complete.transaction(),
            complete.visibility_delta().unwrap(),
            &mut full,
        )
        .unwrap();
    }
    assert_eq!(full.objects().len(), 32_004);
}

#[tokio::test]
#[ignore = "explicit large captured-visibility memory qualification"]
async fn many_ref_replacements_preserve_captured_membership() {
    let layout = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "repositories/many-replacements".into(),
    );
    let mut lazy = CapturedVisibility::new(layout.store().clone(), initial(), std::iter::empty());
    let shared = (1000_u32..33_000)
        .map(|value| format!("{value:040x}"))
        .collect::<Vec<_>>();
    for reference in 1_u8..=128 {
        let name = format!("refs/heads/developer-{reference}");
        let mut added = shared.clone();
        added.push(hex(reference));
        let edit = GitVisibilityEdit::from_replacement_objects(None, hex(reference), added);
        let control = control(&layout, &name, None, edit).await;
        lazy.apply(&control).await.unwrap();
    }
    let mut common = [0; 20];
    common[16..].copy_from_slice(&1000_u32.to_be_bytes());
    for reference in [1_u8, 64, 128] {
        let name = format!("refs/heads/developer-{reference}");
        let layer = lazy.refs[&name];
        assert_eq!(
            lazy.contains(Some(layer), &[common, object(reference), object(255)])
                .await
                .unwrap(),
            vec![true, true, false],
        );
    }
}

#[tokio::test]
async fn layered_closures_match_complete_edits_and_preserve_captured_bases() {
    let layout = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "repositories/layers".into(),
    );
    let mut full = initial();
    let mut lazy =
        CapturedVisibility::new(layout.store().clone(), full.clone(), std::iter::empty());
    let edits = [
        (
            "refs/heads/main",
            None,
            GitVisibilityEdit::from_replacement_objects(None, hex(1), vec![hex(1), hex(2), hex(3)]),
        ),
        (
            "refs/heads/feature",
            None,
            GitVisibilityEdit::from_delta_objects(Some(hex(1)), hex(2), vec![hex(4)], vec![hex(3)]),
        ),
        (
            "refs/heads/main",
            Some(1),
            GitVisibilityEdit::from_delta_objects(Some(hex(1)), hex(5), vec![hex(5)], vec![hex(3)]),
        ),
    ];
    for (name, expected, edit) in edits {
        let control = control(&layout, name, expected, edit.clone()).await;
        full.apply_ref_edit(name.to_owned(), &edit).unwrap();
        lazy.apply(&control).await.unwrap();
    }
    let requested = (1..7).map(object).collect::<Vec<_>>();
    let mut actual = BTreeMap::new();
    for (name, index) in &lazy.refs {
        actual.insert(
            name.clone(),
            lazy.contains(Some(*index), &requested).await.unwrap(),
        );
    }
    let expected = lazy
        .refs
        .keys()
        .map(|name| {
            (
                name.clone(),
                requested
                    .iter()
                    .map(|oid| full.contains_in_ref(name, oid))
                    .collect::<Vec<_>>(),
            )
        })
        .collect::<BTreeMap<_, _>>();
    assert_eq!(actual, expected);
    let complete = VisibilityReconciliation::Complete(full);
    let paged = VisibilityReconciliation::Paged(Box::new(lazy));
    assert_eq!(
        paged.contains_any(&requested).await.unwrap(),
        complete.contains_any(&requested).await.unwrap()
    );
    assert!(paged.contains_any(&[]).await.unwrap().is_empty());
}

#[tokio::test]
async fn removed_invisible_objects_do_not_supply_new_ref_bases() {
    let layout = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "repositories/invisible".into(),
    );
    let mut lazy = CapturedVisibility::new(layout.store().clone(), initial(), std::iter::empty());
    let create = control(
        &layout,
        "refs/heads/main",
        None,
        GitVisibilityEdit::from_replacement_objects(None, hex(1), vec![hex(1), hex(3)]),
    )
    .await;
    lazy.apply(&create).await.unwrap();
    let remove = control(
        &layout,
        "refs/heads/main",
        Some(1),
        GitVisibilityEdit::from_delta_objects(Some(hex(1)), hex(2), vec![hex(2)], vec![hex(3)]),
    )
    .await;
    lazy.apply(&remove).await.unwrap();
    assert_eq!(
        lazy.contains_any(&[object(1), object(2), object(3)])
            .await
            .unwrap(),
        [true, true, false]
    );
    let branch = control(
        &layout,
        "refs/heads/feature",
        None,
        GitVisibilityEdit::from_delta_objects(Some(hex(3)), hex(4), vec![hex(4)], vec![]),
    )
    .await;
    assert!(
        !lazy
            .ready(
                &branch,
                &BTreeMap::from([("refs/heads/main".into(), hex(2))])
            )
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn deleted_refs_cannot_supply_captured_new_bases() {
    let layout = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "repositories/deleted".into(),
    );
    let mut lazy = CapturedVisibility::new(layout.store().clone(), initial(), std::iter::empty());
    let create = control(
        &layout,
        "refs/heads/main",
        None,
        GitVisibilityEdit::from_replacement_objects(None, hex(1), vec![hex(1), hex(3)]),
    )
    .await;
    lazy.apply(&create).await.unwrap();
    let transaction = CapsuleTransaction::new(
        &"1".repeat(64),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            Some(hex(1)),
            None,
            None,
        )],
    )
    .unwrap();
    let run =
        CapsuleRun::leaf(Capsule::build(&transaction, Vec::new(), Vec::new()).unwrap()).unwrap();
    let (_, mut controls) = run.verified_controls().unwrap();
    lazy.apply(&controls.remove(0)).await.unwrap();
    let branch = control(
        &layout,
        "refs/heads/feature",
        None,
        GitVisibilityEdit::from_delta_objects(Some(hex(3)), hex(4), vec![hex(4)], vec![]),
    )
    .await;
    assert!(!lazy.ready(&branch, &BTreeMap::new()).await.unwrap());
}

#[tokio::test]
async fn removal_outside_captured_prior_closure_is_rejected() {
    let layout = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "repositories/bad-removal".into(),
    );
    let mut lazy = CapturedVisibility::new(layout.store().clone(), initial(), std::iter::empty());
    let create = control(
        &layout,
        "refs/heads/main",
        None,
        GitVisibilityEdit::from_replacement_objects(None, hex(1), vec![hex(1)]),
    )
    .await;
    lazy.apply(&create).await.unwrap();
    let bad = control(
        &layout,
        "refs/heads/main",
        Some(1),
        GitVisibilityEdit::from_delta_objects(Some(hex(1)), hex(2), vec![hex(2)], vec![hex(9)]),
    )
    .await;
    assert!(lazy.apply(&bad).await.is_err());
}

fn shared_edit(
    old: Option<u8>,
    new: u8,
    added: &[u8],
    removed: &[u8],
    replaces: bool,
) -> GitVisibilityEdit {
    use crate::git_visibility::{
        GIT_VISIBILITY_EDIT_VERSION, GitVisibilityDictionary, GitVisibilityObjects,
    };
    let objects = added
        .iter()
        .chain(removed)
        .copied()
        .collect::<BTreeSet<_>>();
    let dictionary =
        GitVisibilityDictionary::new(objects.iter().copied().map(hex).collect()).unwrap();
    let set = |values: &[u8]| {
        GitVisibilityObjects::from_shared_ordinals(
            dictionary.clone(),
            values
                .iter()
                .map(|value| objects.iter().position(|object| object == value).unwrap() as u32)
                .collect(),
        )
        .unwrap()
    };
    GitVisibilityEdit {
        version: GIT_VISIBILITY_EDIT_VERSION,
        old_oid: old.map(hex),
        new_oid: hex(new),
        replaces,
        added: set(added),
        removed: set(removed),
    }
}

#[tokio::test]
async fn shared_captures_preserve_exact_ref_memberships() {
    let layout = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "repositories/shared-union".into(),
    );
    let mut lazy = CapturedVisibility::new(layout.store().clone(), initial(), std::iter::empty());
    let both = control_set(
        &layout,
        BTreeMap::from([
            (
                "refs/heads/main".into(),
                (None, shared_edit(None, 1, &[1, 3], &[], true)),
            ),
            (
                "refs/heads/feature".into(),
                (None, shared_edit(None, 2, &[2, 4], &[], true)),
            ),
        ]),
    )
    .await;
    let borrowed = control(
        &layout,
        "refs/heads/borrowed",
        None,
        shared_edit(Some(4), 5, &[5], &[], false),
    )
    .await;
    assert!(!lazy.ready(&borrowed, &BTreeMap::new()).await.unwrap());
    lazy.apply(&both).await.unwrap();
    let wants = (1..=5).map(object).collect::<Vec<_>>();
    assert_eq!(
        lazy.contains(Some(lazy.refs["refs/heads/main"]), &wants)
            .await
            .unwrap(),
        vec![true, false, true, false, false]
    );
    assert_eq!(
        lazy.contains(Some(lazy.refs["refs/heads/feature"]), &wants)
            .await
            .unwrap(),
        vec![false, true, false, true, false]
    );

    let update = control(
        &layout,
        "refs/heads/main",
        Some(1),
        shared_edit(Some(1), 5, &[5], &[3], false),
    )
    .await;
    lazy.apply(&update).await.unwrap();
    assert_eq!(
        lazy.contains(Some(lazy.refs["refs/heads/main"]), &[object(3), object(5)])
            .await
            .unwrap(),
        vec![false, true]
    );
    let borrow_removed = control(
        &layout,
        "refs/heads/removed",
        None,
        shared_edit(Some(3), 9, &[9], &[], false),
    )
    .await;
    assert!(
        !lazy
            .ready(
                &borrow_removed,
                &BTreeMap::from([
                    ("refs/heads/main".into(), hex(5)),
                    ("refs/heads/feature".into(), hex(2))
                ])
            )
            .await
            .unwrap()
    );

    let legacy = control(
        &layout,
        "refs/heads/legacy",
        None,
        GitVisibilityEdit::from_replacement_objects(None, hex(6), vec![hex(4), hex(6)]),
    )
    .await;
    lazy.apply(&legacy).await.unwrap();
    let overlap = control(
        &layout,
        "refs/heads/overlap",
        None,
        shared_edit(None, 7, &[1, 4, 6, 7], &[], true),
    )
    .await;
    lazy.apply(&overlap).await.unwrap();
    let deletion = CapsuleTransaction::new(
        &"1".repeat(64),
        vec![CapsuleRefEdit::new(
            "refs/heads/feature",
            Some(hex(2)),
            None,
            None,
        )],
    )
    .unwrap();
    let run = CapsuleRun::leaf(Capsule::build(&deletion, vec![], vec![]).unwrap()).unwrap();
    let (_, controls) = run.verified_controls().unwrap();
    lazy.apply(&controls[0]).await.unwrap();
    let deleted_base = control(
        &layout,
        "refs/heads/deleted-base",
        None,
        shared_edit(Some(2), 8, &[8], &[], false),
    )
    .await;
    assert!(!lazy.ready(&deleted_base, &BTreeMap::new()).await.unwrap());
    let mut complete = initial();
    for control in [&both, &update, &legacy, &overlap] {
        let capsule = control
            .materialize_visibility(layout.store())
            .await
            .unwrap();
        apply_transaction_visibility_index(
            capsule.transaction(),
            capsule.visibility_delta().unwrap(),
            &mut complete,
        )
        .unwrap();
    }
    complete.remove_ref("refs/heads/feature");
    assert_eq!(complete.objects().len(), 7);
}

#[tokio::test]
async fn shared_removal_cannot_borrow_another_refs_dictionary_entries() {
    let layout = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "repositories/shared-bad-removal".into(),
    );
    let initial = GitVisibilityIndex::new(
        0,
        "0".repeat(64),
        "0".repeat(64),
        BTreeMap::from([
            ("refs/heads/main".into(), vec![hex(1)]),
            ("refs/heads/other".into(), vec![hex(9)]),
        ]),
    )
    .unwrap();
    let mut lazy = CapturedVisibility::new(
        layout.store().clone(),
        initial,
        ["refs/heads/main".into(), "refs/heads/other".into()].into_iter(),
    );
    let bad = control(
        &layout,
        "refs/heads/main",
        Some(1),
        shared_edit(Some(1), 2, &[2], &[9], false),
    )
    .await;
    assert!(
        lazy.apply(&bad)
            .await
            .unwrap_err()
            .to_string()
            .contains("outside the prior closure")
    );
    assert_eq!(
        lazy.contains(
            Some(lazy.refs["refs/heads/main"]),
            &[object(1), object(2), object(9)]
        )
        .await
        .unwrap(),
        vec![true, false, false]
    );
}

#[tokio::test]
async fn appended_initial_objects_preserve_captured_membership() {
    let layout = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "repositories/appended-dictionary".into(),
    );
    let mut initial = GitVisibilityIndex::new(
        0,
        "0".repeat(64),
        "0".repeat(64),
        BTreeMap::from([("refs/heads/main".into(), vec![hex(4)])]),
    )
    .unwrap();
    initial
        .apply_ref_edit(
            "refs/heads/main".into(),
            &GitVisibilityEdit::from_delta_objects(Some(hex(4)), hex(1), vec![hex(1)], vec![]),
        )
        .unwrap();
    assert_eq!(initial.objects(), &[object(4), object(1)]);
    let mut lazy = CapturedVisibility::new(
        layout.store().clone(),
        initial,
        std::iter::once("refs/heads/main".into()),
    );
    let branch = control(
        &layout,
        "refs/heads/new",
        None,
        shared_edit(None, 3, &[1, 3, 4], &[], true),
    )
    .await;
    lazy.apply(&branch).await.unwrap();
    assert_eq!(
        lazy.contains(
            Some(lazy.refs["refs/heads/new"]),
            &(1..=4).map(object).collect::<Vec<_>>()
        )
        .await
        .unwrap(),
        vec![true, false, true, true]
    );
}

#[tokio::test]
async fn shared_checkpoint_captures_wait_for_their_visible_parent() {
    use crate::capsule_protocol::PointerCatalog;
    use crate::capsule_protocol::{
        CapsuleGitPack, LayeredCheckpoint, LayeredObjectMember, LayeredVisibilitySnapshot,
        PackLayer, source_catalog_digest,
    };
    use bytes::Bytes;
    let layout = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "repositories/shared-checkpoint".into(),
    );
    let mut index = GitVisibilityIndex::new(
        0,
        "0".repeat(64),
        "0".repeat(64),
        BTreeMap::from([
            ("refs/heads/main".into(), vec![hex(1), hex(2)]),
            ("refs/heads/deleted".into(), vec![hex(3)]),
        ]),
    )
    .unwrap();
    index.remove_ref("refs/heads/deleted");
    let pack = CapsuleGitPack::new(
        Bytes::from_static(b"pack"),
        Bytes::from_static(b"index"),
        Bytes::from_static(b"reverse"),
        Bytes::from_static(b"locator"),
        "1".repeat(40),
        3,
    )
    .unwrap();
    let source = PackLayer::build(&pack)
        .unwrap()
        .source_descriptor()
        .unwrap();
    let digest = source_catalog_digest(std::slice::from_ref(&source)).unwrap();
    let snapshot = LayeredVisibilitySnapshot::from_index_with_member_admission(
        &index,
        &digest,
        vec![LayeredObjectMember::new(0, 0); 3],
    )
    .unwrap();
    let checkpoint = LayeredCheckpoint::build(
        1,
        &"3".repeat(64),
        vec![source],
        PointerCatalog::new(),
        Some(snapshot),
    )
    .unwrap();
    layout
        .store()
        .create_strict(
            &layout.capsule_checkpoint_path(checkpoint.hash()),
            checkpoint.bytes().clone(),
        )
        .await
        .unwrap();
    let checkpoint_control = LayeredCheckpoint::decode_control(
        checkpoint
            .bytes()
            .slice(checkpoint.control_offset() as usize..),
        checkpoint.bytes().len() as u64,
        checkpoint.control_offset(),
        checkpoint.hash(),
        checkpoint.footer_hash(),
    )
    .unwrap();
    let reader = checkpoint_control
        .visibility_reader(&layout, 128 * 1024 * 1024)
        .unwrap()
        .unwrap();
    let mut captured = CapturedVisibility::from_checkpoint(
        layout.store().clone(),
        Arc::new(reader),
        std::iter::once("refs/heads/main".into()),
    )
    .await
    .unwrap();
    let first = control_set(
        &layout,
        BTreeMap::from([(
            "refs/heads/main".into(),
            (Some(1), shared_edit(Some(1), 4, &[2, 4], &[], false)),
        )]),
    )
    .await;
    let second = control(
        &layout,
        "refs/heads/new",
        None,
        shared_edit(Some(4), 5, &[5], &[], false),
    )
    .await;
    assert!(
        !captured
            .ready(
                &second,
                &BTreeMap::from([("refs/heads/main".into(), hex(1))])
            )
            .await
            .unwrap()
    );
    captured.apply(&first).await.unwrap();
    assert!(
        captured
            .ready(
                &second,
                &BTreeMap::from([("refs/heads/main".into(), hex(4))])
            )
            .await
            .unwrap()
    );
    captured.apply(&second).await.unwrap();
    assert_eq!(
        captured
            .contains(
                Some(captured.refs["refs/heads/new"]),
                &(1..=6).map(object).collect::<Vec<_>>()
            )
            .await
            .unwrap(),
        vec![true, true, false, true, true, false]
    );
}

#[tokio::test]
async fn many_ref_controls_read_tips_concurrently_with_exact_closures() {
    let inner = Arc::new(InMemory::new());
    let layout = StoreLayout::new(Store::new(inner.clone()), "repositories/many-tips".into());
    let member = |reference: u8| {
        let mut oid = [0; 20];
        oid[16..].copy_from_slice(&(u32::from(reference) * 100_000).to_be_bytes());
        oid
    };
    // Each closure spans several read-ahead blocks, so every tip needs its own reads.
    let edits = (1_u8..=8)
        .map(|reference| {
            let start = u32::from(reference) * 100_000;
            let mut objects = (start..start + 8_000)
                .map(|value| format!("{value:040x}"))
                .collect::<Vec<_>>();
            objects.push(hex(reference));
            let edit = GitVisibilityEdit::from_replacement_objects(None, hex(reference), objects);
            (format!("refs/heads/developer-{reference}"), (None, edit))
        })
        .collect();
    let control = control_set(&layout, edits).await;
    let delayed = Arc::new(crate::test_stores::DelayedGetStore::new(inner));
    let mut lazy =
        CapturedVisibility::new(Store::new(delayed.clone()), initial(), std::iter::empty());
    lazy.apply(&control).await.unwrap();
    assert!(delayed.max_active_gets() > 1, "tip reads ran serially");
    for reference in 1_u8..=8 {
        let layer = lazy.refs[&format!("refs/heads/developer-{reference}")];
        assert_eq!(
            lazy.contains(
                Some(layer),
                &[object(reference), member(reference), object(255)]
            )
            .await
            .unwrap(),
            [true, true, false]
        );
    }
}

#[tokio::test]
async fn dense_shared_tip_scan_reads_one_body_and_keeps_ref_membership_separate() {
    use crate::git_visibility::{GitVisibilityDictionary, GitVisibilityObjects};
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    let requests = Arc::new(AtomicU64::new(0));
    let observed = requests.clone();
    let store = Store::new(Arc::new(InMemory::new()))
        .with_target_identity([3; 32])
        .with_verified_read_cache(crab_storage::VerifiedReadCache::new(1 << 20))
        .with_read_request_observer(Arc::new(move |_| {
            observed.fetch_add(1, Relaxed);
        }));
    let layout = StoreLayout::new(store.clone(), "repositories/shared-tips".into());
    let dictionary = GitVisibilityDictionary::new((0..=64).map(hex).collect()).unwrap();
    let edits = (1..=64)
        .map(|tip| {
            let mut edit = GitVisibilityEdit::from_replacement_objects(None, hex(tip), Vec::new());
            edit.added = GitVisibilityObjects::from_shared_ordinals(
                dictionary.clone(),
                vec![0, u32::from(tip)],
            )
            .unwrap();
            (format!("refs/heads/ref-{tip}"), (None, edit))
        })
        .collect();
    let control = control_set(&layout, edits).await;
    let mut captured = CapturedVisibility::new(store.clone(), initial(), std::iter::empty());
    assert!(captured.ready(&control, &BTreeMap::new()).await.unwrap());
    requests.store(0, Relaxed);
    captured.apply(&control).await.unwrap();
    assert_eq!(requests.load(Relaxed), 1);
    let mut warm = CapturedVisibility::new(store, initial(), std::iter::empty());
    warm.apply(&control).await.unwrap();
    assert_eq!(
        requests.load(Relaxed),
        1,
        "warm proofs should avoid the body read"
    );
    for tip in [1, 64] {
        let layer = captured.refs[&format!("refs/heads/ref-{tip}")];
        assert_eq!(
            captured
                .contains(Some(layer), &[object(0), object(tip), object(65 - tip)])
                .await
                .unwrap(),
            [true, true, false]
        );
    }
}
