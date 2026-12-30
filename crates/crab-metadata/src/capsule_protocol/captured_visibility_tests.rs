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

/// Say whether evidence for an edit of `expected` borrows, as a planner does.
fn planned(expected: Option<&str>, edit: GitVisibilityEdit) -> GitVisibilityEdit {
    GitVisibilityEdit {
        borrows: edit.old_oid.is_some() && edit.old_oid.as_deref() != expected,
        ..edit
    }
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
            .map(|(name, (expected, edit))| (name, planned(expected.map(hex).as_deref(), edit)))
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

/// Open a capture that holds no ref yet.
fn empty(store: &Store) -> CapturedVisibility {
    CapturedVisibility::new(store.clone(), initial(), &BTreeMap::new()).unwrap()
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
                borrows: false,
            }
        } else {
            GitVisibilityEdit::from_replacement_objects(None, hex(reference), objects)
        };
        let control = control(&layout, &name, None, edit).await;
        pending.insert(control.transaction_id().to_owned(), control);
    }
    reads.0.store(0, Ordering::Relaxed);
    let captured = empty(layout.store());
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
                .contains_in(Closure(layer), &[common, object(reference), object(255)])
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
    let mut lazy = empty(layout.store());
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
            lazy.contains_in(Closure(layer), &[common, object(reference), object(255)])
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
    let mut lazy = empty(layout.store());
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
    let mut controls = Vec::new();
    for (name, expected, edit) in edits {
        let control = control(&layout, name, expected, edit).await;
        lazy.apply(&control).await.unwrap();
        controls.push(
            control
                .materialize_visibility(layout.store())
                .await
                .unwrap(),
        );
    }
    let mut complete = VisibilityReconciliation::Complete(initial());
    complete
        .keep_bases(controls.iter(), &BTreeMap::new())
        .unwrap();
    for control in &controls {
        complete.apply(control).await.unwrap();
    }
    let VisibilityReconciliation::Complete(full) = &complete else {
        unreachable!()
    };
    let requested = (1..7).map(object).collect::<Vec<_>>();
    let mut actual = BTreeMap::new();
    for (name, index) in &lazy.refs {
        actual.insert(
            name.clone(),
            lazy.contains_in(Closure(*index), &requested).await.unwrap(),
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
    let mut lazy = empty(layout.store());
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
async fn deleted_refs_supply_only_the_closure_of_their_exact_tip() {
    let layout = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "repositories/deleted".into(),
    );
    let mut lazy = empty(layout.store());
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
    let mut ready = Vec::new();
    for base in [1, 3] {
        let edit =
            GitVisibilityEdit::from_delta_objects(Some(hex(base)), hex(4), vec![hex(4)], vec![]);
        let branch = control(&layout, "refs/heads/feature", None, edit).await;
        ready.push(lazy.ready(&branch, &BTreeMap::new()).await.unwrap());
    }
    assert_eq!(ready, [true, false]);
}

#[tokio::test]
async fn removal_outside_captured_prior_closure_is_rejected() {
    let layout = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "repositories/bad-removal".into(),
    );
    let mut lazy = empty(layout.store());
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
        borrows: false,
    }
}

#[tokio::test]
async fn shared_captures_preserve_exact_ref_memberships() {
    let layout = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "repositories/shared-union".into(),
    );
    let mut lazy = empty(layout.store());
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
        lazy.contains_in(Closure(lazy.refs["refs/heads/main"]), &wants)
            .await
            .unwrap(),
        vec![true, false, true, false, false]
    );
    assert_eq!(
        lazy.contains_in(Closure(lazy.refs["refs/heads/feature"]), &wants)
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
        lazy.contains_in(
            Closure(lazy.refs["refs/heads/main"]),
            &[object(3), object(5)]
        )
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
    // A closure belongs to its tip, so it outlives its ref in the capture.
    assert!(lazy.ready(&deleted_base, &BTreeMap::new()).await.unwrap());
    lazy.apply(&deleted_base).await.unwrap();
    assert_eq!(
        lazy.contains_in(
            Closure(lazy.refs["refs/heads/deleted-base"]),
            &[object(2), object(4), object(5), object(8)]
        )
        .await
        .unwrap(),
        vec![true, true, false, true]
    );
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
        &BTreeMap::from([
            ("refs/heads/main".into(), hex(1)),
            ("refs/heads/other".into(), hex(9)),
        ]),
    )
    .unwrap();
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
        lazy.contains_in(
            Closure(lazy.refs["refs/heads/main"]),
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
        &BTreeMap::from([("refs/heads/main".into(), hex(1))]),
    )
    .unwrap();
    let branch = control(
        &layout,
        "refs/heads/new",
        None,
        shared_edit(None, 3, &[1, 3, 4], &[], true),
    )
    .await;
    lazy.apply(&branch).await.unwrap();
    assert_eq!(
        lazy.contains_in(
            Closure(lazy.refs["refs/heads/new"]),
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
        &BTreeMap::from([("refs/heads/main".into(), hex(1))]),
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
            .contains_in(
                Closure(captured.refs["refs/heads/new"]),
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
    let mut lazy = empty(&Store::new(delayed.clone()));
    lazy.apply(&control).await.unwrap();
    assert!(delayed.max_active_gets() > 1, "tip reads ran serially");
    for reference in 1_u8..=8 {
        let layer = lazy.refs[&format!("refs/heads/developer-{reference}")];
        assert_eq!(
            lazy.contains_in(
                Closure(layer),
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
    let mut captured = empty(&store);
    assert!(captured.ready(&control, &BTreeMap::new()).await.unwrap());
    requests.store(0, Relaxed);
    captured.apply(&control).await.unwrap();
    assert_eq!(requests.load(Relaxed), 1);
    let mut warm = empty(&store);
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
                .contains_in(Closure(layer), &[object(0), object(tip), object(65 - tip)])
                .await
                .unwrap(),
            [true, true, false]
        );
    }
}

/// Reference closures for random histories: each ref's tip and all its objects.
type Closures = BTreeMap<String, (u32, BTreeSet<u32>)>;

/// What every tip reached that some ref ever had. It never changes for a tip.
type Tips = BTreeMap<u32, BTreeSet<u32>>;

fn number(value: u32) -> String {
    format!("{value:040x}")
}

fn numbers(values: impl IntoIterator<Item = u32>) -> Vec<String> {
    values.into_iter().map(number).collect()
}

fn oids(values: impl IntoIterator<Item = u32>) -> Vec<[u8; 20]> {
    let decode = |value| decode_oid(&number(value)).unwrap();
    values.into_iter().map(decode).collect()
}

fn ref_tips(closures: &Closures) -> BTreeMap<String, String> {
    closures
        .iter()
        .map(|(name, (tip, _))| (name.clone(), number(*tip)))
        .collect()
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
/// `tips` holds every tip from before this change. Evidence can borrow any of
/// them, also when its ref has moved on or disappeared. `latest` is one that the
/// same transaction brings.
fn random_change(
    random: &mut Random,
    closures: &mut Closures,
    tips: &Tips,
    latest: Option<u32>,
    next: &mut u32,
    name: &str,
) -> (Option<String>, Option<GitVisibilityEdit>) {
    let known = tips.values().flatten().copied().collect::<BTreeSet<_>>();
    let prior = closures.remove(name);
    let expected = prior.as_ref().map(|(tip, _)| number(*tip));
    if prior.is_some() && random.below(6) == 0 {
        return (expected, None);
    }
    // Some closures exceed the size that a layer keeps in memory.
    let count = if random.below(6) == 0 {
        1_100
    } else {
        1 + random.below(4) as u32
    };
    // A new tip is a new object: a tip never reaches anything else later.
    let mut added = (*next..*next + count).collect::<BTreeSet<_>>();
    let tip = random.pick(&added);
    added.extend(random.some_of(&known, 3));
    let base = match (&prior, latest) {
        (_, Some(latest)) if random.below(2) == 0 => latest,
        (Some((tip, _)), _) if random.below(2) == 0 => *tip,
        _ => random.pick(&tips.keys().copied().collect()),
    };
    let own = prior.as_ref().is_some_and(|(tip, _)| *tip == base);
    let (edit, tip, objects) = match random.below(4) {
        0 => {
            added.extend(random.some_of(&known, 20));
            let objects = numbers(added.iter().copied());
            let edit =
                GitVisibilityEdit::from_replacement_objects(expected.clone(), number(tip), objects);
            (edit, tip, added)
        }
        // The ref now names a tip that another ref has or had.
        1 if !own => {
            let edit = GitVisibilityEdit::from_delta_objects(
                Some(number(base)),
                number(base),
                Vec::new(),
                Vec::new(),
            );
            (edit, base, tips[&base].clone())
        }
        _ => {
            let mut objects = tips[&base].clone();
            let mut removed = random.some_of(&objects, 4);
            removed.retain(|object| !added.contains(object));
            objects.retain(|object| !removed.contains(object));
            objects.extend(&added);
            let edit = GitVisibilityEdit::from_delta_objects(
                Some(number(base)),
                number(tip),
                numbers(added),
                numbers(removed),
            );
            (edit, tip, objects)
        }
    };
    *next += count;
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
        .filter_map(|(name, expected, edit)| Some((name, planned(expected.as_deref(), edit?))))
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
    let captured = match proof {
        VisibilityReconciliation::Paged(captured) => CapturedVisibility::clone(captured),
        VisibilityReconciliation::Complete(index) => {
            // Complete evidence answers without any read.
            let store = Store::new(Arc::new(InMemory::new()));
            CapturedVisibility::new(store, index.clone(), &ref_tips(closures)).unwrap()
        }
    };
    let asked = (0..objects)
        .step_by(1 + objects as usize / 400)
        .chain(closures.values().map(|(tip, _)| *tip))
        .collect::<Vec<_>>();
    let oids = oids(asked.iter().copied());
    for (name, (_, closure)) in closures {
        assert!(proof.contains_ref(name));
        let known = captured.closure(name).unwrap();
        assert_eq!(
            captured.contains_in(known, &oids).await.unwrap(),
            asked
                .iter()
                .map(|object| closure.contains(object))
                .collect::<Vec<_>>(),
        );
        for (object, oid) in asked.iter().zip(&oids) {
            let recollected = captured.recollect(known, oid);
            assert!(recollected.is_none_or(|held| held == closure.contains(object)));
        }
        assert_eq!(
            captured.objects_in(&[known]).await.unwrap(),
            self::oids(closure.iter().copied()),
        );
    }
    let is_held = |object| closures.values().any(|(_, held)| held.contains(object));
    let held = asked.iter().map(is_held).collect::<Vec<_>>();
    assert_eq!(proof.contains_any(&oids).await.unwrap(), held);
    // Whatever refs a question asks first and wherever it stops, its answers are right.
    let likely = closures.keys().step_by(2).map(String::as_str);
    let likely = likely.collect::<Vec<_>>();
    for limit in [0, 1, usize::MAX] {
        let found = captured.find(&oids, &likely, limit).await.unwrap();
        let is_right = |(found, held): (&Option<bool>, &bool)| match found {
            Some(found) => found == held,
            None => limit < usize::MAX,
        };
        assert!(found.iter().zip(&held).all(is_right));
    }
    let absent = "refs/heads/never-existed";
    assert!(!proof.contains_ref(absent));
    assert_eq!(captured.closure(absent), None);
}

/// Check that every recorded step sends exactly what its older tip lacks.
fn assert_steps(proof: &VisibilityReconciliation, closures: &Closures, tips: &Tips) -> usize {
    let VisibilityReconciliation::Complete(index) = proof else {
        unreachable!()
    };
    let mut steps = 0;
    for (name, (tip, closure)) in closures {
        let to = oids([*tip])[0];
        for (from, held) in tips {
            let Some(mut sent) = index.incremental_objects(name, &to, &oids([*from])) else {
                continue;
            };
            sent.sort_unstable();
            assert_eq!(sent, oids(closure.difference(held).copied()));
            steps += 1;
        }
    }
    steps
}

struct RandomHistory {
    layout: StoreLayout<Store>,
    index: GitVisibilityIndex,
    /// Every transaction with the closures that it leaves behind.
    changes: Vec<(CapsuleControl, Closures)>,
    initial: Closures,
    tips: Tips,
    objects: u32,
}

impl RandomHistory {
    async fn new(seed: u64) -> Self {
        let layout = StoreLayout::new(
            Store::new(Arc::new(InMemory::new())),
            format!("repositories/random-{seed}"),
        );
        let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let initial = (0..3)
            .map(|reference| {
                let tip = 40 + reference;
                let mut objects = (0..12)
                    .map(|_| random.below(40) as u32)
                    .collect::<BTreeSet<_>>();
                objects.insert(tip);
                (format!("refs/heads/r{reference}"), (tip, objects))
            })
            .collect::<Closures>();
        let index = GitVisibilityIndex::new(
            0,
            "0".repeat(64),
            "0".repeat(64),
            initial
                .iter()
                .map(|(name, (_, objects))| (name.clone(), numbers(objects.iter().copied())))
                .collect(),
        )
        .unwrap();
        let mut tips = initial.values().cloned().collect::<Tips>();
        let mut closures = initial.clone();
        let mut objects = 43;
        let mut changes = Vec::new();
        for _ in 0..24 {
            let names = (0..1 + random.below(4))
                .map(|_| format!("refs/heads/r{}", random.below(5)))
                .collect::<BTreeSet<_>>();
            // Evidence can build on a ref that comes later by name.
            let mut names = names.into_iter().collect::<Vec<_>>();
            for place in (1..names.len()).rev() {
                names.swap(place, random.below(place + 1));
            }
            let mut latest = None;
            let mut edits = Vec::new();
            for name in names {
                let (expected, edit) = random_change(
                    &mut random,
                    &mut closures,
                    &tips,
                    latest,
                    &mut objects,
                    &name,
                );
                if let Some((tip, closure)) = closures.get(&name) {
                    tips.insert(*tip, closure.clone());
                    latest = Some(*tip);
                }
                edits.push((name, expected, edit));
            }
            changes.push((publish_changes(&layout, edits).await, closures.clone()));
        }
        Self {
            layout,
            index,
            changes,
            initial,
            tips,
            objects,
        }
    }

    async fn paged(&self) -> VisibilityReconciliation {
        let reader = checkpoint(&self.layout, &self.index).await;
        let store = self.layout.store().clone();
        let captured =
            CapturedVisibility::from_checkpoint(store, reader, &ref_tips(&self.initial)).await;
        VisibilityReconciliation::Paged(Arc::new(captured.unwrap()))
    }

    async fn complete_controls(&self) -> Vec<CapsuleControl> {
        let mut controls = Vec::new();
        for (control, _) in &self.changes {
            let complete = control.materialize_visibility(self.layout.store()).await;
            controls.push(complete.unwrap());
        }
        controls
    }
}

#[tokio::test]
async fn paged_and_complete_evidence_agree_over_random_histories() {
    let mut steps = 0;
    for seed in 1..=8_u64 {
        let history = RandomHistory::new(seed).await;
        let materialized = history.complete_controls().await;
        let mut paged = history.paged().await;
        let mut complete = VisibilityReconciliation::from(history.index.clone());
        let mut closures = &history.initial;
        complete
            .keep_bases(materialized.iter(), &ref_tips(closures))
            .unwrap();
        let changes = history.changes.iter().zip(&materialized);
        for (step, ((control, next), materialized)) in changes.enumerate() {
            // Changes stay on their pages while many others are in memory.
            if let VisibilityReconciliation::Paged(captured) = &mut paged {
                let is_full = step % 3 == 1;
                Arc::make_mut(captured).loaded = if is_full { LOADED_OBJECTS } else { 0 };
            }
            let refs = ref_tips(closures);
            assert!(complete.ready(materialized, &refs).await.unwrap());
            assert!(paged.ready(control, &refs).await.unwrap());
            let before = paged.clone();
            complete.apply(materialized).await.unwrap();
            paged.apply(control).await.unwrap();
            assert_closures(&paged, next, history.objects).await;
            assert_closures(&complete, next, history.objects).await;
            steps += assert_steps(&complete, next, &history.tips);
            // Extending a copy must leave the earlier capture as it was.
            assert_closures(&before, closures, history.objects).await;
            closures = next;
        }
        let VisibilityReconciliation::Paged(captured) = &mut paged else {
            unreachable!()
        };
        Arc::make_mut(captured).load_checkpoint().await.unwrap();
        assert_closures(&paged, closures, history.objects).await;
    }
    assert!(steps > 500, "only {steps} steps were compared");
}

/// List every known tip with its closure, also of refs that moved on.
fn tips(captured: &CapturedVisibility) -> Vec<([u8; 20], Closure)> {
    let layers = captured.layers.iter().enumerate();
    let tips = layers.map(|(index, layer)| (layer.tip, Closure(index)));
    tips.collect()
}

/// Compare the difference of two known closures with the reference closures.
///
/// An object that both hold may be listed, but no other one, and none may lack.
async fn assert_missing(
    captured: &CapturedVisibility,
    tips: &Tips,
    want: ([u8; 20], Closure),
    have: ([u8; 20], Closure),
) -> bool {
    let closure = |tip: [u8; 20]| {
        let tip = u32::from_be_bytes(tip[16..].try_into().unwrap());
        &tips[&tip]
    };
    let (wanted, held) = (closure(want.0), closure(have.0));
    let missing = captured.missing(want.1, have.1, u64::MAX).await.unwrap();
    let Some(missing) = missing else {
        return false;
    };
    assert!(missing.is_sorted_by(|left, right| left < right));
    for oid in oids(wanted.difference(held).copied()) {
        assert!(missing.binary_search(&oid).is_ok(), "an object is missing");
    }
    let wanted = oids(wanted.iter().copied());
    assert!(missing.iter().all(|oid| wanted.binary_search(oid).is_ok()));
    true
}

#[tokio::test]
async fn closures_answer_together_as_well_as_one_by_one() {
    for seed in 1..=8_u64 {
        let history = RandomHistory::new(seed).await;
        let VisibilityReconciliation::Paged(mut captured) = history.paged().await else {
            unreachable!()
        };
        let captured = Arc::make_mut(&mut captured);
        for (step, (control, _)) in history.changes.iter().enumerate() {
            // Some changes stay on their pages.
            captured.loaded = if step % 3 == 1 { LOADED_OBJECTS } else { 0 };
            captured.apply(control).await.unwrap();
        }
        let known = tips(captured);
        let asked = oids(0..history.objects);
        let mut random = Random(seed);
        for _ in 0..2 {
            for _ in 0..100 {
                let picked = (0..1 + random.below(6)).map(|_| known[random.below(known.len())]);
                let (tips, closures): (Vec<_>, Vec<_>) = picked.unzip();
                let held = tips.iter().flat_map(|tip| {
                    let tip = u32::from_be_bytes(tip[16..].try_into().unwrap());
                    &history.tips[&tip]
                });
                let held = held.copied().collect::<BTreeSet<_>>();
                let listed = captured.objects_in(&closures).await.unwrap();
                assert_eq!(listed, oids(held.iter().copied()));
                let found = captured.contains_in_any(&closures, &asked).await.unwrap();
                let expected = (0..history.objects).map(|object| held.contains(&object));
                assert!(found.into_iter().eq(expected));
            }
            // The complete checkpoint gives the same answers.
            captured.load_checkpoint().await.unwrap();
        }
    }
}

#[tokio::test]
async fn a_checkpoint_tells_how_many_objects_each_closure_holds() {
    for seed in 1..=8_u64 {
        let history = RandomHistory::new(seed).await;
        let VisibilityReconciliation::Paged(paged) = history.paged().await else {
            unreachable!()
        };
        let (store, tips) = (history.layout.store().clone(), ref_tips(&history.initial));
        let complete = CapturedVisibility::new(store, history.index.clone(), &tips).unwrap();
        for captured in [&*paged, &complete] {
            for (name, (_, objects)) in &history.initial {
                let closure = captured.closure(name).unwrap();
                assert_eq!(captured.size_hint(closure), objects.len() as u64);
            }
        }
    }
}

#[tokio::test]
async fn recorded_changes_tell_what_one_closure_lacks() {
    let mut connected = 0;
    for seed in 1..=8_u64 {
        let history = RandomHistory::new(seed).await;
        let VisibilityReconciliation::Paged(mut captured) = history.paged().await else {
            unreachable!()
        };
        for (control, _) in &history.changes {
            Arc::make_mut(&mut captured).apply(control).await.unwrap();
        }
        let known = tips(&captured);
        assert!(known.len() > history.initial.len());
        for want in &known {
            let objects = captured.objects_in(&[want.1]).await.unwrap();
            let tip = u32::from_be_bytes(want.0[16..].try_into().unwrap());
            assert_eq!(objects, oids(history.tips[&tip].iter().copied()));
            assert_eq!(
                captured.contains_in(want.1, &objects).await.unwrap(),
                vec![true; objects.len()]
            );
            for have in &known {
                let missing = assert_missing(&captured, &history.tips, *want, *have);
                connected += usize::from(missing.await);
            }
            // The nearest ref is one that recorded changes connect.
            if let Some((name, near)) = captured.nearest_ref(want.1, &[]) {
                assert_eq!(captured.closure(name), Some(near));
                let missing = captured.missing(near, want.1, u64::MAX).await.unwrap();
                let back = captured.missing(want.1, near, u64::MAX).await.unwrap();
                assert!(missing.is_some() || back.is_some());
            }
        }
    }
    assert!(connected > 2_000, "only {connected} closures were compared");
}

#[tokio::test]
async fn the_nearest_ref_is_the_one_with_the_fewest_changes_between() {
    let layout = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "repositories/nearest".into(),
    );
    let mut captured = empty(layout.store());
    let (main, old, new) = ("refs/heads/main", "refs/heads/old", "refs/heads/new");
    let grown = |from: u32, to: u32, added: std::ops::Range<u32>| {
        GitVisibilityEdit::from_delta_objects(
            Some(number(from)),
            number(to),
            numbers(added.chain([to])),
            Vec::new(),
        )
    };
    let start = GitVisibilityEdit::from_replacement_objects(None, number(1), numbers([1]));
    let steps = [
        (main, None, start),
        (old, None, grown(1, 100, 100..103)),
        (main, Some(1), grown(1, 200, 200..240)),
        (main, Some(200), grown(200, 300, 300..302)),
        (new, None, grown(300, 400, 400..409)),
    ];
    for (name, expected, edit) in steps {
        let change = vec![(name.to_owned(), expected.map(number), Some(edit))];
        let control = publish_changes(&layout, change).await;
        captured.apply(&control).await.unwrap();
    }
    let nearest = |tip: u32, likely: &[&str]| {
        let tip = decode_oid(&number(tip)).unwrap();
        let closure = captured.closure_of(&tip).unwrap();
        captured.nearest_ref(closure, likely).unwrap().0.to_owned()
    };
    assert_eq!(nearest(1, &[]), old);
    assert_eq!(nearest(200, &[]), main);
    assert_eq!(nearest(400, &[]), new);
    // Another capture without the first branch has only the longer way.
    let gone = CapsuleRefEdit::new(old, Some(number(100)), None, None);
    let gone = CapsuleTransaction::new(&"1".repeat(64), vec![gone]).unwrap();
    let gone = Capsule::build(&gone, Vec::new(), Vec::new()).unwrap();
    captured
        .apply(&store_control(&layout, gone).await)
        .await
        .unwrap();
    let first = decode_oid(&number(1)).unwrap();
    let closure = captured.closure_of(&first).unwrap();
    assert_eq!(captured.nearest_ref(closure, &[]).unwrap().0, main);
}

/// A closure as a walk over all its changes would find it.
struct Reference {
    closure: Closure,
    objects: BTreeSet<u32>,
    /// The closures that it builds on, itself first, each with the changes up to there.
    path: Vec<(Closure, u64)>,
}

/// Plan closures as pushes to many branches leave them behind.
fn planned_tree(captured: &mut CapturedVisibility, seed: u64) -> Vec<Reference> {
    let mut random = Random(seed);
    let mut tree = Vec::<Reference>::new();
    for number in 0..400_u32 {
        // Most pushes continue one of a few recent tips, some an old one or none.
        let base = match random.below(20) {
            0 => None,
            1 => tree.get(random.below(tree.len().max(1))),
            _ => tree.iter().rev().nth(random.below(8)),
        };
        let mut objects = base.map(|base| base.objects.clone()).unwrap_or_default();
        let removed = random.some_of(&objects, 3);
        objects.retain(|object| !removed.contains(object));
        let tip = 1_000 + number;
        // Branches share objects, and an object can come back after it was removed.
        let mut added = (0..random.below(4))
            .map(|_| random.below(60) as u32)
            .collect::<BTreeSet<_>>();
        added.retain(|object| !objects.contains(object) && !removed.contains(object));
        added.insert(tip);
        objects.extend(&added);
        let changes = (added.len() + removed.len()) as u64;
        let closure = captured
            .plan(
                oids([tip])[0],
                base.map(|base| base.closure),
                oids(added),
                oids(removed),
            )
            .unwrap();
        let below = base.into_iter().flat_map(|base| &base.path);
        let path = below.map(|(closure, distance)| (*closure, distance + changes));
        let path = [(closure, 0)].into_iter().chain(path).collect();
        tree.push(Reference {
            closure,
            objects,
            path,
        });
    }
    tree
}

#[tokio::test]
async fn deep_and_branched_closures_hold_what_their_changes_add_up_to() {
    let store = Store::new(Arc::new(InMemory::new()));
    let mut captured = empty(&store);
    let asked = (0..60).chain(1_000..1_400);
    let queried = oids(asked.clone());
    for known in planned_tree(&mut captured, 11) {
        let found = captured.contains_in(known.closure, &queried).await;
        let expected = asked.clone().map(|object| known.objects.contains(&object));
        assert_eq!(found.unwrap(), expected.collect::<Vec<_>>());
    }
}

#[tokio::test]
async fn the_distance_of_two_closures_counts_the_changes_between_them() {
    let store = Store::new(Arc::new(InMemory::new()));
    let mut captured = empty(&store);
    let tree = planned_tree(&mut captured, 23);
    let mut connected = 0;
    for (left, right) in tree
        .iter()
        .flat_map(|left| tree.iter().map(move |right| (left, right)))
    {
        let expected = left.path.iter().find_map(|(common, distance)| {
            let mut path = right.path.iter();
            let (_, other) = path.find(|(closure, _)| closure == common)?;
            Some(distance + other)
        });
        assert_eq!(captured.distance(left.closure.0, right.closure.0), expected);
        connected += usize::from(expected.is_some());
    }
    assert!(connected > 20_000 && connected < tree.len() * tree.len());
}

#[tokio::test]
async fn a_capture_recalls_the_tips_that_a_checkpoint_recorded() {
    // Many refs with one closure make the checkpoint share their sets.
    for refs in [1, 40] {
        check_recalled_tips(refs).await;
    }
}

async fn check_recalled_tips(refs: u32) {
    const STEPS: u32 = 700;
    let layout = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        format!("repositories/recalled-{refs}"),
    );
    let main = "refs/heads/main";
    let base = numbers((1..3_000).chain([5_000]));
    let mut index = GitVisibilityIndex::new(
        0,
        "0".repeat(64),
        "0".repeat(64),
        BTreeMap::from([(main.to_owned(), base)]),
    )
    .unwrap();
    // Each step of the branch adds its tip and up to two more objects.
    let tip = |step: u32| 5_000 + step * 10;
    let mut closures = vec![(1..3_000).chain([5_000]).collect::<BTreeSet<_>>()];
    for step in 1..=STEPS {
        let added = (tip(step)..=tip(step) + step % 3).collect::<BTreeSet<_>>();
        let edit = GitVisibilityEdit::from_delta_objects(
            Some(number(tip(step - 1))),
            number(tip(step)),
            numbers(added.iter().copied()),
            Vec::new(),
        );
        index.apply_ref_edit(main.to_owned(), &edit).unwrap();
        let mut closure = closures.last().unwrap().clone();
        closure.extend(added);
        closures.push(closure);
    }
    let newest = numbers(closures.last().unwrap().iter().copied());
    for reference in 1..refs {
        let copy =
            GitVisibilityEdit::from_replacement_objects(None, number(tip(STEPS)), newest.clone());
        let name = format!("refs/heads/copy-{reference}");
        index.apply_ref_edit(name, &copy).unwrap();
    }
    let tips = (1..refs)
        .map(|reference| format!("refs/heads/copy-{reference}"))
        .chain([main.to_owned()])
        .map(|name| (name, number(tip(STEPS))))
        .collect();
    let reader = checkpoint(&layout, &index).await;
    let mut captured =
        CapturedVisibility::from_checkpoint(layout.store().clone(), reader.clone(), &tips)
            .await
            .unwrap();
    let find = |captured: &CapturedVisibility, tip: u32| captured.closure_of(&oids([tip])[0]);
    assert!(find(&captured, tip(STEPS - 1)).is_none());
    assert!(captured.recall(main).await.unwrap());
    assert!(find(&captured, tip(STEPS - 200)).is_some());
    assert!(find(&captured, tip(0)).is_none());
    assert!(!captured.is_recalled(main));
    while captured.recall(main).await.unwrap() {}
    assert!(!captured.recall("refs/heads/unknown").await.unwrap());
    assert!(captured.is_recalled(main) && captured.is_recalled("refs/heads/unknown"));

    let now = find(&captured, tip(STEPS)).unwrap();
    for step in [0, 1, 2, 99, 350, STEPS - 1] {
        let closure = &closures[step as usize];
        let known = find(&captured, tip(step)).unwrap();
        assert_eq!(
            captured.objects_in(&[known]).await.unwrap(),
            oids(closure.iter().copied())
        );
        let gained = closures[STEPS as usize].difference(closure);
        let missing = captured.missing(now, known, u64::MAX).await.unwrap();
        assert_eq!(missing, Some(oids(gained.copied())));
        let missing = captured.missing(known, now, u64::MAX).await.unwrap();
        assert_eq!(missing, Some(Vec::new()));
        // A new branch can start at an old tip.
        let new = 20_000 + step;
        let base = captured.closure_of(&oids([tip(step)])[0]);
        let (gained, lost) = (oids([new]), oids([1]));
        let planned = captured.plan(gained[0], base, gained.clone(), lost);
        let expected = (2..tip(STEPS + 1)).filter(|object| closure.contains(object));
        let asked = oids(expected.clone().chain([1, tip(step) + 9, new]));
        let found = captured.contains_in(planned.unwrap(), &asked).await;
        let mut held = vec![true; expected.count()];
        held.extend([false, false, true]);
        assert_eq!(found.unwrap(), held);
    }
    let first = find(&captured, tip(0)).unwrap();
    assert_eq!(captured.missing(now, first, 100).await.unwrap(), None);
    assert_eq!(captured.nearest_ref(first, &[main]).unwrap().0, main);

    // Loading the whole checkpoint must not lose its recorded steps.
    let mut loaded =
        CapturedVisibility::from_checkpoint(layout.store().clone(), reader.clone(), &tips)
            .await
            .unwrap();
    loaded.load_checkpoint().await.unwrap();
    assert!(loaded.recall(main).await.unwrap());
    let known = find(&loaded, tip(STEPS - 5)).unwrap();
    assert_eq!(
        loaded.objects_in(&[known]).await.unwrap(),
        oids(closures[(STEPS - 5) as usize].iter().copied())
    );
}

#[tokio::test]
async fn recorded_steps_end_where_a_ref_was_replaced() {
    let layout = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "repositories/replaced".into(),
    );
    let main = "refs/heads/main".to_owned();
    let mut index = GitVisibilityIndex::new(
        0,
        "0".repeat(64),
        "0".repeat(64),
        BTreeMap::from([(main.clone(), numbers([1]))]),
    )
    .unwrap();
    let grown = |from: u32, to: u32| {
        GitVisibilityEdit::from_delta_objects(
            Some(number(from)),
            number(to),
            numbers([to]),
            Vec::new(),
        )
    };
    index.apply_ref_edit(main.clone(), &grown(1, 2)).unwrap();
    let replaced =
        GitVisibilityEdit::from_replacement_objects(Some(number(2)), number(3), numbers([1, 3]));
    index.apply_ref_edit(main.clone(), &replaced).unwrap();
    index.apply_ref_edit(main.clone(), &grown(3, 4)).unwrap();
    let reader = checkpoint(&layout, &index).await;
    let refs = BTreeMap::from([(main.clone(), number(4))]);
    let mut captured = CapturedVisibility::from_checkpoint(layout.store().clone(), reader, &refs)
        .await
        .unwrap();
    assert!(captured.recall(&main).await.unwrap());
    assert!(!captured.recall(&main).await.unwrap());
    let known = tips(&captured).into_iter().map(|(tip, _)| tip);
    assert_eq!(known.collect::<Vec<_>>(), oids([4, 3]));
}

#[tokio::test]
async fn refs_of_one_push_need_a_closure_that_none_of_them_borrows() {
    let layout = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "repositories/circle".into(),
    );
    let borrow = |name: &str, base, new| {
        let edit = GitVisibilityEdit::from_delta_objects(
            Some(number(base)),
            number(new),
            vec![number(new)],
            Vec::new(),
        );
        (name.to_owned(), None, Some(edit))
    };
    let circle = vec![borrow("refs/heads/a", 1, 2), borrow("refs/heads/b", 2, 1)];
    let paged = publish_changes(&layout, circle).await;
    let complete = paged.materialize_visibility(layout.store()).await.unwrap();
    let mut index = VisibilityReconciliation::from(initial());
    index
        .keep_bases([&complete].into_iter(), &BTreeMap::new())
        .unwrap();
    let captured = VisibilityReconciliation::Paged(Arc::new(empty(layout.store())));
    for (mut proof, control) in [(captured, &paged), (index, &complete)] {
        assert!(!proof.ready(control, &BTreeMap::new()).await.unwrap());
        assert!(proof.apply(control).await.is_err());
    }
}

#[tokio::test]
async fn paged_and_complete_evidence_choose_one_order() {
    use crate::capsule_protocol::{order_ref_controls, refs_before};
    for seed in 1..=8_u64 {
        let history = RandomHistory::new(seed).await;
        // Each transaction follows the one that moved the same ref before it.
        let mut predecessors = BTreeMap::<String, BTreeSet<String>>::new();
        let mut moved = BTreeMap::new();
        for (control, _) in &history.changes {
            let id = control.transaction_id();
            for edit in control.transaction().edits() {
                if let Some(earlier) = moved.insert(edit.ref_name().to_owned(), id.to_owned()) {
                    predecessors
                        .entry(id.to_owned())
                        .or_default()
                        .insert(earlier);
                }
            }
        }
        let by_id = |controls: Vec<CapsuleControl>| {
            controls
                .into_iter()
                .map(|control| (control.transaction_id().to_owned(), control))
                .collect::<BTreeMap<_, _>>()
        };
        let paged = history.changes.iter().map(|(control, _)| control.clone());
        let mut orders = Vec::new();
        for (mut proof, pending) in [
            (history.paged().await, by_id(paged.collect())),
            (
                VisibilityReconciliation::from(history.index.clone()),
                by_id(history.complete_controls().await),
            ),
        ] {
            let mut refs = ref_tips(&history.initial);
            let mut peeled = BTreeMap::new();
            let ordered =
                order_ref_controls(&mut refs, &mut peeled, &mut proof, &predecessors, pending)
                    .await
                    .unwrap();
            let (_, closures) = history.changes.last().unwrap();
            assert_closures(&proof, closures, history.objects).await;
            assert_eq!(
                refs_before(&refs, ordered.iter().map(CapsuleControl::transaction)),
                ref_tips(&history.initial)
            );
            let ids = ordered.iter().map(CapsuleControl::transaction_id);
            orders.push(ids.map(str::to_owned).collect::<Vec<_>>());
        }
        assert_eq!(orders[0], orders[1]);
    }
}

#[tokio::test]
async fn questions_ask_likely_refs_first_and_all_others_together() {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    const REFS: u32 = 200;
    let requests = Arc::new(AtomicU64::new(0));
    let observed = requests.clone();
    let store =
        Store::new(Arc::new(InMemory::new())).with_read_request_observer(Arc::new(move |_| {
            observed.fetch_add(1, Relaxed);
        }));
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
    let tips = (0..REFS)
        .map(|reference| (name(reference), number(reference)))
        .collect::<BTreeMap<_, _>>();
    let open = |repository: &str| {
        let layout = StoreLayout::new(store.clone(), repository.to_owned());
        let (index, tips, requests) = (&index, &tips, &requests);
        async move {
            let reader = checkpoint(&layout, index).await;
            let store = layout.store().clone();
            let captured = CapturedVisibility::from_checkpoint(store, reader, tips).await;
            requests.store(0, Relaxed);
            captured.unwrap()
        }
    };
    let oid = |object: u32| decode_oid(&number(object)).unwrap();

    // The dictionary alone rules a new object out of every checkpoint closure.
    let proof = open("repositories/many-refs").await;
    let new = proof.find(&[oid(REFS)], &[], 0).await.unwrap();
    assert_eq!(new, [Some(false)]);
    let far = name(REFS - 1);
    let likely = proof.find(&[oid(REFS - 1)], &[&far], 1).await.unwrap();
    assert_eq!(likely, [Some(true)]);

    let asked = [oid(REFS), oid(REFS - 1), oid(7)];
    let found = proof.find(&asked, &[&far], 8).await.unwrap();
    assert_eq!(found, [Some(false), Some(true), None]);

    // Without a limit, all others answer together.
    let proof = open("repositories/many-refs-again").await;
    let found = proof.find(&asked, &[&far], usize::MAX).await.unwrap();
    assert_eq!(found, [Some(false), Some(true), Some(true)]);
    let requests = requests.load(Relaxed);
    assert!(requests < 10, "{requests} requests for {REFS} refs");
}

#[tokio::test]
async fn copies_load_a_small_checkpoint_once_between_them() {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    let requests = Arc::new(AtomicU64::new(0));
    let observed = requests.clone();
    let store =
        Store::new(Arc::new(InMemory::new())).with_read_request_observer(Arc::new(move |_| {
            observed.fetch_add(1, Relaxed);
        }));
    let layout = StoreLayout::new(store.clone(), "repositories/loads".into());
    let main = "refs/heads/main".to_owned();
    let closures = BTreeMap::from([(main.clone(), numbers([1, 2]))]);
    let index = GitVisibilityIndex::new(0, "0".repeat(64), "0".repeat(64), closures).unwrap();
    let reader = checkpoint(&layout, &index).await;
    let tips = BTreeMap::from([(main, number(1))]);
    let proof = CapturedVisibility::from_checkpoint(store, reader, &tips);
    let proof = proof.await.unwrap();
    requests.store(0, Relaxed);
    let mut loads = Vec::new();
    for _ in 0..2 {
        let (mut one, mut other) = (proof.clone(), proof.clone());
        let (first, second) = tokio::join!(one.load_checkpoint(), other.load_checkpoint());
        first.and(second).unwrap();
        loads.push(requests.load(Relaxed));
    }
    assert_eq!(loads, [1, 1]);
}

#[tokio::test]
async fn only_objects_that_a_closure_ever_held_may_be_held() {
    let layout = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "repositories/holders".into(),
    );
    let main = "refs/heads/main".to_owned();
    let closures = BTreeMap::from([(main.clone(), numbers([1, 2]))]);
    let index = GitVisibilityIndex::new(0, "0".repeat(64), "0".repeat(64), closures).unwrap();
    let reader = checkpoint(&layout, &index).await;
    let tips = BTreeMap::from([(main.clone(), number(1))]);
    let store = layout.store().clone();
    let proof = CapturedVisibility::from_checkpoint(store, reader, &tips);
    let mut proof = proof.await.unwrap();
    // The next commit adds one object and drops another.
    let edit = GitVisibilityEdit::from_delta_objects(
        Some(hex(1)),
        hex(3),
        vec![hex(3), hex(4)],
        vec![hex(2)],
    );
    let next = control(&layout, &main, Some(1), edit).await;
    proof.apply(&next).await.unwrap();
    let mut answers = vec![proof.may_hold(&oids(1..=5)).await.unwrap()];
    proof.load_checkpoint().await.unwrap();
    answers.push(proof.may_hold(&oids(1..=5)).await.unwrap());
    assert_eq!(answers, [[true, true, true, true, false]; 2]);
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
    let mut captured = VisibilityReconciliation::Paged(Arc::new(empty(&store)));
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
    assert_eq!(captured.contains_any(&asked).await.unwrap(), answer);
    let VisibilityReconciliation::Paged(captured) = captured else {
        unreachable!()
    };
    let main = captured.closure("refs/heads/main").unwrap();
    assert_eq!(captured.contains_in(main, &asked).await.unwrap(), answer);
    assert_eq!(captured.objects_in(&[main]).await.unwrap().len(), 40);
    assert_eq!(requests.load(Relaxed), 0);
}
