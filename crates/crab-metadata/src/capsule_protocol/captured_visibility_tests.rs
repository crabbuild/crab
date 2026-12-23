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
    store_control(layout, capsule).await
}

async fn store_control(layout: &StoreLayout<Store>, capsule: Capsule) -> CapsuleControl {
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

/// Store a checkpoint of `index` and open its paged closures.
async fn checkpoint(
    layout: &StoreLayout<Store>,
    index: &GitVisibilityIndex,
) -> Arc<LayeredVisibilityReader> {
    use crate::capsule_protocol::{
        CapsuleGitPack, LayeredCheckpoint, LayeredObjectMember, LayeredVisibilitySnapshot,
        PackLayer, PointerCatalog, source_catalog_digest,
    };
    use bytes::Bytes;
    let objects = index.objects().len();
    let pack = CapsuleGitPack::new(
        Bytes::from_static(b"pack"),
        Bytes::from_static(b"index"),
        Bytes::from_static(b"reverse"),
        Bytes::from_static(b"locator"),
        "1".repeat(40),
        objects as u64,
    )
    .unwrap();
    let source = PackLayer::build(&pack)
        .unwrap()
        .source_descriptor()
        .unwrap();
    let digest = source_catalog_digest(std::slice::from_ref(&source)).unwrap();
    let snapshot = LayeredVisibilitySnapshot::from_index_with_member_admission(
        index,
        &digest,
        vec![LayeredObjectMember::new(0, 0); objects],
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
    let reader = control
        .visibility_reader(layout, 128 * 1024 * 1024)
        .unwrap()
        .unwrap();
    Arc::new(reader)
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
    let mut visibility = VisibilityReconciliation::Paged(Arc::new(captured));
    let ordered = crate::capsule_protocol::order_ref_controls(
        &mut BTreeMap::new(),
        &mut BTreeMap::new(),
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
    let paged = VisibilityReconciliation::Paged(Arc::new(lazy));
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
        lazy.find(&[object(1), object(2), object(3)], &[], usize::MAX)
            .await
            .unwrap(),
        [true, true, false].map(Some)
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
    let reader = checkpoint(&layout, &index).await;
    let mut captured = CapturedVisibility::from_checkpoint(
        layout.store().clone(),
        reader,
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

/// Reference closures for random histories: each ref's tip and all its objects.
type Closures = BTreeMap<String, (u32, BTreeSet<u32>)>;

fn reachable(closures: &Closures) -> BTreeSet<u32> {
    closures
        .values()
        .flat_map(|(_, objects)| objects.iter().copied())
        .collect()
}

fn number(value: u32) -> String {
    format!("{value:040x}")
}

fn numbers(values: impl IntoIterator<Item = u32>) -> Vec<String> {
    values.into_iter().map(number).collect()
}

struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }

    fn pick(&mut self, values: &BTreeSet<u32>) -> u32 {
        *values.iter().nth(self.below(values.len())).unwrap()
    }

    fn some_of(&mut self, values: &BTreeSet<u32>, limit: usize) -> BTreeSet<u32> {
        (0..self.below(limit + 1).min(values.len()))
            .map(|_| self.pick(values))
            .collect()
    }
}

/// Plan one random ref change against the reference closures and advance them.
///
/// `visible` holds what any ref reached before this transaction. A new ref can
/// borrow only that, because readiness is judged before the transaction applies.
fn random_change(
    random: &mut Random,
    closures: &mut Closures,
    visible: &BTreeSet<u32>,
    next: &mut u32,
    name: &str,
) -> (Option<String>, Option<GitVisibilityEdit>) {
    // Some closures exceed the size that a layer keeps in memory.
    let mut fresh = |random: &mut Random, small: usize| {
        let count = if random.below(6) == 0 { 1_100 } else { small };
        let start = *next;
        *next += count as u32;
        (start..*next).collect::<BTreeSet<_>>()
    };
    let known = reachable(closures);
    let prior = closures.remove(name);
    let expected = prior.as_ref().map(|(tip, _)| number(*tip));
    // A ref edit must move its ref.
    let new_tip = |random: &mut Random, objects: &BTreeSet<u32>| {
        let mut objects = objects.clone();
        if let Some((tip, _)) = &prior {
            objects.remove(tip);
        }
        random.pick(&objects)
    };
    let base = match &prior {
        Some((tip, objects)) => Some((*tip, objects.clone())),
        // A new ref can borrow the first closure that holds the named object.
        None => {
            let lendable = known
                .intersection(visible)
                .copied()
                .collect::<BTreeSet<_>>();
            (!lendable.is_empty() && random.below(2) == 0).then(|| {
                let old = random.pick(&lendable);
                let (_, objects) = closures
                    .values()
                    .find(|(_, objects)| objects.contains(&old))
                    .unwrap();
                (old, objects.clone())
            })
        }
    };
    let (edit, tip, objects) = match base {
        Some(_) if prior.is_some() && random.below(6) == 0 => return (expected, None),
        Some((old, mut objects)) if random.below(4) != 0 => {
            let mut added = fresh(random, 1 + random.0 as usize % 4);
            added.extend(random.some_of(&known, 3));
            let tip = new_tip(random, &added);
            let mut removed = random.some_of(&objects, 4);
            removed.retain(|object| !added.contains(object));
            objects.retain(|object| !removed.contains(object));
            objects.extend(&added);
            let edit = GitVisibilityEdit::from_delta_objects(
                Some(number(old)),
                number(tip),
                numbers(added),
                numbers(removed),
            );
            (edit, tip, objects)
        }
        _ => {
            let mut objects = fresh(random, 3);
            objects.extend(random.some_of(&known, 20));
            let tip = new_tip(random, &objects);
            let edit = GitVisibilityEdit::from_replacement_objects(
                expected.clone(),
                number(tip),
                numbers(objects.iter().copied()),
            );
            (edit, tip, objects)
        }
    };
    closures.insert(name.to_owned(), (tip, objects));
    (expected, Some(edit))
}

async fn publish_changes(
    layout: &StoreLayout<Store>,
    changes: Vec<(String, Option<String>, Option<GitVisibilityEdit>)>,
) -> CapsuleControl {
    let transaction = CapsuleTransaction::new(
        &"1".repeat(64),
        changes
            .iter()
            .map(|(name, expected, edit)| {
                CapsuleRefEdit::new(
                    name,
                    expected.clone(),
                    edit.as_ref().map(|edit| edit.new_oid.clone()),
                    None,
                )
            })
            .collect(),
    )
    .unwrap();
    let edits = changes
        .into_iter()
        .filter_map(|(name, _, edit)| edit.map(|edit| (name, edit)))
        .collect::<BTreeMap<_, _>>();
    let sections = if edits.is_empty() {
        Vec::new()
    } else {
        vec![CapsuleSection::new(
            CapsuleSectionKind::VisibilityDelta,
            CapsuleVisibilityDelta::new(edits)
                .unwrap()
                .encode()
                .unwrap(),
        )]
    };
    store_control(
        layout,
        Capsule::build(&transaction, Vec::new(), sections).unwrap(),
    )
    .await
}

/// Compare every question a capture answers with the reference closures.
async fn assert_closures(proof: &VisibilityReconciliation, closures: &Closures, objects: u32) {
    let asked = (0..objects)
        .step_by(1 + objects as usize / 400)
        .chain(closures.values().map(|(tip, _)| *tip))
        .collect::<Vec<_>>();
    let oids = asked
        .iter()
        .map(|object| decode_oid(&number(*object)).unwrap())
        .collect::<Vec<_>>();
    for (name, (_, closure)) in closures {
        assert!(proof.contains_ref(name));
        assert_eq!(
            proof.contains_in_ref(name, &oids).await.unwrap(),
            asked
                .iter()
                .map(|object| closure.contains(object))
                .collect::<Vec<_>>(),
        );
        assert_eq!(
            proof.objects_in_ref(name).await.unwrap().unwrap(),
            closure
                .iter()
                .map(|object| decode_oid(&number(*object)).unwrap())
                .collect::<Vec<_>>(),
        );
    }
    assert_eq!(
        proof.contains_any(&oids).await.unwrap(),
        asked
            .iter()
            .map(|object| closures.values().any(|(_, held)| held.contains(object)))
            .collect::<Vec<_>>(),
    );
    let absent = "refs/heads/never-existed";
    assert!(!proof.contains_ref(absent));
    assert!(proof.objects_in_ref(absent).await.unwrap().is_none());
    assert!(
        !proof
            .contains_in_ref(absent, &oids)
            .await
            .unwrap()
            .contains(&true)
    );
}

#[tokio::test]
async fn paged_and_complete_evidence_agree_over_random_histories() {
    for seed in 1..=8_u64 {
        let layout = StoreLayout::new(
            Store::new(Arc::new(InMemory::new())),
            format!("repositories/random-{seed}"),
        );
        let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut next = 40;
        let mut closures = (0..3)
            .map(|reference| {
                let objects = (0..12).map(|_| random.below(40) as u32).collect();
                let tip = random.pick(&objects);
                (format!("refs/heads/r{reference}"), (tip, objects))
            })
            .collect::<Closures>();
        let index = GitVisibilityIndex::new(
            0,
            "0".repeat(64),
            "0".repeat(64),
            closures
                .iter()
                .map(|(name, (_, objects))| (name.clone(), numbers(objects.iter().copied())))
                .collect(),
        )
        .unwrap();
        let captured = CapturedVisibility::from_checkpoint(
            layout.store().clone(),
            checkpoint(&layout, &index).await,
            closures.keys().cloned(),
        )
        .await
        .unwrap();
        let mut paged = VisibilityReconciliation::Paged(Arc::new(captured));
        let mut complete = VisibilityReconciliation::from(index);
        for _ in 0..24 {
            let refs = closures
                .iter()
                .map(|(name, (tip, _))| (name.clone(), number(*tip)))
                .collect::<BTreeMap<_, _>>();
            let before = (paged.clone(), closures.clone(), next);
            let visible = reachable(&closures);
            let names = (0..1 + random.below(2))
                .map(|_| format!("refs/heads/r{}", random.below(5)))
                .collect::<BTreeSet<_>>();
            let changes = names
                .into_iter()
                .map(|name| {
                    let (expected, edit) =
                        random_change(&mut random, &mut closures, &visible, &mut next, &name);
                    (name, expected, edit)
                })
                .filter(|(_, expected, edit)| expected.is_some() || edit.is_some())
                .collect::<Vec<_>>();
            if changes.is_empty() {
                continue;
            }
            let control = publish_changes(&layout, changes).await;
            let materialized = control
                .materialize_visibility(layout.store())
                .await
                .unwrap();
            assert!(complete.ready(&materialized, &refs).await.unwrap());
            assert!(paged.ready(&control, &refs).await.unwrap());
            complete.apply(&materialized).await.unwrap();
            paged.apply(&control).await.unwrap();
            assert_closures(&paged, &closures, next).await;
            assert_closures(&complete, &closures, next).await;
            // Extending a copy must leave the earlier capture as it was.
            assert_closures(&before.0, &before.1, before.2).await;
        }
        paged.load_checkpoint().await.unwrap();
        assert_closures(&paged, &closures, next).await;
    }
}

#[tokio::test]
async fn questions_ask_likely_refs_first_and_stop_before_they_ask_them_all() {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    const REFS: u32 = 200;
    let requests = Arc::new(AtomicU64::new(0));
    let observed = requests.clone();
    let store =
        Store::new(Arc::new(InMemory::new())).with_read_request_observer(Arc::new(move |_| {
            observed.fetch_add(1, Relaxed);
        }));
    let layout = StoreLayout::new(store.clone(), "repositories/many-refs".into());
    let name = |reference: u32| format!("refs/heads/r{reference:03}");
    let index = GitVisibilityIndex::new(
        0,
        "0".repeat(64),
        "0".repeat(64),
        (0..REFS)
            .map(|reference| (name(reference), numbers([reference])))
            .collect(),
    )
    .unwrap();
    let reader = checkpoint(&layout, &index).await;
    let open = || async {
        let captured =
            CapturedVisibility::from_checkpoint(store.clone(), reader.clone(), (0..REFS).map(name));
        let captured = captured.await.unwrap();
        requests.store(0, Relaxed);
        VisibilityReconciliation::Paged(Arc::new(captured))
    };
    let oid = |object: u32| decode_oid(&number(object)).unwrap();

    // The dictionary alone rules a new object out of every checkpoint closure.
    let mut proof = open().await;
    let new = proof.find(&[oid(REFS)], &[], 0).await.unwrap();
    assert_eq!(new, [Some(false)]);
    let far = name(REFS - 1);
    let likely = proof.find(&[oid(REFS - 1)], &[&far], 1).await.unwrap();
    assert_eq!(likely, [Some(true)]);

    let asked = [oid(REFS), oid(REFS - 1), oid(7)];
    let found = proof.find(&asked, &[&far], 8).await.unwrap();
    assert_eq!(found, [None, Some(true), None]);
    proof.load_checkpoint().await.unwrap();
    requests.store(0, Relaxed);
    let found = proof.find(&asked, &[], usize::MAX).await.unwrap();
    assert_eq!(found, [Some(false), Some(true), Some(true)]);
    assert_eq!(requests.load(Relaxed), 0);
}

#[tokio::test]
async fn ordinary_updates_answer_from_memory_after_they_apply() {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    let requests = Arc::new(AtomicU64::new(0));
    let observed = requests.clone();
    let store =
        Store::new(Arc::new(InMemory::new())).with_read_request_observer(Arc::new(move |_| {
            observed.fetch_add(1, Relaxed);
        }));
    let layout = StoreLayout::new(store.clone(), "repositories/loaded".into());
    let mut captured = VisibilityReconciliation::Paged(Arc::new(CapturedVisibility::new(
        store,
        initial(),
        std::iter::empty(),
    )));
    for tip in 1..=20_u8 {
        let edit = if tip == 1 {
            GitVisibilityEdit::from_replacement_objects(None, hex(1), vec![hex(1), hex(101)])
        } else {
            GitVisibilityEdit::from_delta_objects(
                Some(hex(tip - 1)),
                hex(tip),
                vec![hex(tip), hex(100 + tip)],
                vec![],
            )
        };
        let expected = (tip > 1).then(|| tip - 1);
        let control = control(&layout, "refs/heads/main", expected, edit).await;
        captured.apply(&control).await.unwrap();
    }
    requests.store(0, Relaxed);
    let asked = [object(1), object(20), object(111), object(200)];
    let answer = [true, true, true, false];
    assert_eq!(
        captured
            .contains_in_ref("refs/heads/main", &asked)
            .await
            .unwrap(),
        answer
    );
    assert_eq!(captured.contains_any(&asked).await.unwrap(), answer);
    assert_eq!(
        captured
            .objects_in_ref("refs/heads/main")
            .await
            .unwrap()
            .unwrap()
            .len(),
        40
    );
    assert_eq!(requests.load(Relaxed), 0);
}
