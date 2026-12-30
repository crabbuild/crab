use super::*;
use crab_storage::{Store, StoreLayout};
use object_store::memory::InMemory;
use std::collections::{BTreeSet, HashSet};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[test]
fn small_overlapping_checkpoints_share_ref_memberships() {
    let snapshot = overlapping_snapshot(32_000, 32, 30);
    let encoded = snapshot.encode().unwrap();
    assert!(encoded.len() < 4 * 1024 * 1024, "{} bytes", encoded.len());
    assert_eq!(
        LayeredVisibilitySnapshot::decode(&encoded).unwrap(),
        snapshot
    );
}

#[test]
fn checkpoint_visibility_rejects_non_v1_descriptors() {
    let snapshot = overlapping_snapshot(32_000, 32, 30);
    let encoded = snapshot.encode().unwrap();
    let original = Descriptor::decode(&encoded).unwrap();
    assert_eq!(original.version, 1);
    for version in [0, 2, 3, u32::MAX] {
        let mut descriptor = original.clone();
        descriptor.version = version;
        let mut relabeled = encoded[..descriptor.body_bytes as usize].to_vec();
        let header = json(&descriptor).unwrap();
        relabeled.extend_from_slice(&header);
        crate::pages::put_u32(&mut relabeled, header.len()).unwrap();
        relabeled.extend_from_slice(MAGIC);
        assert!(LayeredVisibilitySnapshot::decode(&relabeled).is_err());
    }
}

#[tokio::test]
async fn scattered_checkpoint_tips_keep_membership_proofs_bounded() {
    use std::sync::atomic::Ordering::Relaxed;

    let mut snapshot = overlapping_snapshot(32_000, 64, 30);
    let pack = CapsuleGitPack::new(
        Bytes::from_static(b"pack"),
        Bytes::from_static(b"index"),
        Bytes::from_static(b"reverse"),
        Bytes::from_static(b"locator"),
        "1".repeat(40),
        snapshot.objects.len() as u64,
    )
    .unwrap();
    let source = PackLayer::build(&pack)
        .unwrap()
        .source_descriptor()
        .unwrap();
    snapshot.catalog_digest = source_catalog_digest(std::slice::from_ref(&source)).unwrap();
    let bytes = snapshot.encode().unwrap();
    let descriptor = Descriptor::decode(&bytes).unwrap();
    let hash = blake3::hash(&bytes).to_hex().to_string();
    let range = PackRange::new(0, &bytes).unwrap();
    let received = Arc::new(AtomicUsize::new(0));
    let observed = received.clone();
    let store =
        Store::new(Arc::new(InMemory::new())).with_read_byte_observer(Arc::new(move |bytes| {
            observed.fetch_add(bytes as usize, Relaxed);
        }));
    let layout = StoreLayout::new(store, "scattered-checkpoint-tips".to_owned());
    layout
        .store()
        .create_strict(&layout.capsule_checkpoint_path(&hash), bytes)
        .await
        .unwrap();
    let reader = LayeredVisibilityReader::new(
        &layout,
        &hash,
        range,
        descriptor,
        vec![source],
        4 * 1024 * 1024,
    )
    .unwrap();
    let names = snapshot.refs.keys().map(String::as_str).collect::<Vec<_>>();
    let counts = snapshot.refs.values().map(|closure| Some(closure.len()));
    assert_eq!(
        reader.object_counts(layout.store(), &names).await.unwrap(),
        counts.collect::<Vec<_>>()
    );
    let oid = |index: u64| -> [u8; 20] {
        blake3::hash(&index.to_be_bytes()).as_bytes()[..20]
            .try_into()
            .unwrap()
    };
    for reference in 0..64_u64 {
        assert_eq!(
            held_in_ref(
                &reader,
                layout.store(),
                &format!("refs/heads/developer-{reference}"),
                &[
                    oid(32_000 + reference * 30),
                    oid(32_000 + ((reference + 1) % 64) * 30)
                ],
            )
            .await
            .unwrap(),
            [true, false],
        );
    }
    let bytes = received.load(Relaxed);
    assert!(bytes <= 1024 * 1024, "{bytes} proof bytes for 64 ref tips");
}

#[test]
fn overlapping_ref_closures_encode_once_with_exact_outlier_membership() {
    let snapshot = overlapping_snapshot(32_000, 256, 30);
    let encoded = snapshot.encode().unwrap();
    assert!(encoded.len() < 8 * 1024 * 1024, "{} bytes", encoded.len());
    assert_eq!(
        LayeredVisibilitySnapshot::decode(&encoded).unwrap(),
        snapshot
    );
}

#[test]
#[ignore = "explicit large checkpoint qualification: 1000 refs and 1.6 million shared objects"]
fn million_object_team_checkpoint_preserves_all_closures_within_the_byte_bound() {
    let snapshot = overlapping_snapshot(1_620_211, 1_000, 30);
    let encoded = snapshot.encode().unwrap();
    assert!(encoded.len() < 110 * 1024 * 1024, "{} bytes", encoded.len());
    assert_eq!(
        LayeredVisibilitySnapshot::decode(&encoded).unwrap(),
        snapshot
    );
}

fn overlapping_snapshot(common: usize, count: usize, per_ref: usize) -> LayeredVisibilitySnapshot {
    let oid = |position: usize| {
        let mut oid = [0; 20];
        oid.copy_from_slice(&blake3::hash(&(position as u64).to_be_bytes()).as_bytes()[..20]);
        oid
    };
    // Scattered insertions shift ordinary fixed-size leaf boundaries. Keep
    // their real shape instead of appending private OIDs after the common set.
    let mut objects = (0..common + count * per_ref + 1)
        .map(oid)
        .collect::<Vec<_>>();
    objects.sort_unstable();
    let position = |index| objects.binary_search(&oid(index)).unwrap() as u32;
    let mut shared = vec![0_u8; objects.len().div_ceil(8)];
    for index in 0..common {
        let position = position(index) as usize;
        shared[position / 8] |= 1 << (position % 8);
    }
    let mut refs = BTreeMap::new();
    for reference in 0..count {
        let mut bitmap = shared.clone();
        for index in common + reference * per_ref..common + (reference + 1) * per_ref {
            let position = position(index) as usize;
            bitmap[position / 8] |= 1 << (position % 8);
        }
        refs.insert(
            format!("refs/heads/developer-{reference}"),
            GitVisibilityClosure::Bitmap(bitmap.into()),
        );
    }
    refs.insert(
        "refs/tags/old-release".to_owned(),
        GitVisibilityClosure::Sparse(vec![position(0)]),
    );
    LayeredVisibilitySnapshot {
        catalog_digest: source_catalog_digest(&[]).unwrap(),
        member_admission: Some(vec![LayeredObjectMember::new(0, 0); objects.len()]),
        objects,
        refs,
        transitions: BTreeMap::new(),
        incremental_history: BTreeMap::new(),
    }
}

fn object(value: u32) -> [u8; 20] {
    let mut oid = [0; 20];
    oid[16..].copy_from_slice(&value.to_be_bytes());
    oid
}

async fn reader_for_bytes(
    bytes: Bytes,
    maximum: u64,
) -> (
    StoreLayout<Store>,
    LayeredVisibilityReader,
    Arc<AtomicUsize>,
) {
    let descriptor = Descriptor::decode(&bytes).unwrap();
    let reads = Arc::new(AtomicUsize::new(0));
    let observed = reads.clone();
    let store =
        Store::new(Arc::new(InMemory::new())).with_read_request_observer(Arc::new(move |_| {
            observed.fetch_add(1, Ordering::SeqCst);
        }));
    let layout = StoreLayout::new(store, "base-pages".to_owned());
    let hash = blake3::hash(&bytes).to_hex().to_string();
    let range = PackRange::new(0, &bytes).unwrap();
    layout
        .store()
        .put_overwrite(&layout.capsule_checkpoint_path(&hash), bytes)
        .await
        .unwrap();
    let reader =
        LayeredVisibilityReader::new(&layout, &hash, range, descriptor, Vec::new(), maximum)
            .unwrap();
    reads.store(0, Ordering::SeqCst);
    (layout, reader, reads)
}

/// Tell which objects any of some refs holds, except for those that do not count there.
async fn held_in_refs(
    reader: &LayeredVisibilityReader,
    store: &Store,
    refs: Vec<(&str, HashSet<[u8; 20]>)>,
    oids: &[[u8; 20]],
) -> Result<Vec<bool>> {
    let ordinals = reader.ordinals(store, oids).await?;
    let retained = oids.iter().zip(&ordinals);
    let retained = retained.filter_map(|(oid, ordinal)| Some((*oid, (*ordinal)?)));
    let retained = retained.collect::<Vec<_>>();
    let held = reader.contains_in_refs(store, refs, &retained).await?;
    let mut held = held.into_iter();
    let ordinals = ordinals.into_iter();
    let held = ordinals.map(|ordinal| ordinal.is_some() && held.next() == Some(true));
    Ok(held.collect())
}

async fn held_in_ref(
    reader: &LayeredVisibilityReader,
    store: &Store,
    name: &str,
    oids: &[[u8; 20]],
) -> Result<Vec<bool>> {
    held_in_refs(reader, store, vec![(name, HashSet::new())], oids).await
}

#[tokio::test]
async fn shared_membership_matches_each_ref_and_keeps_retention_separate() {
    let objects = (1..=200).map(object).collect::<Vec<_>>();
    let mut refs = BTreeMap::new();
    for index in 0..6 {
        let positions = match index {
            4 => (0..99).chain(std::iter::once(101)).collect(),
            5 => vec![0],
            _ => (0..100).chain(std::iter::once(100 + index)).collect(),
        };
        refs.insert(
            format!("refs/heads/{index}"),
            GitVisibilityClosure::from_positions(positions, objects.len()).unwrap(),
        );
    }
    let snapshot = LayeredVisibilitySnapshot {
        catalog_digest: source_catalog_digest(&[]).unwrap(),
        objects,
        member_admission: None,
        refs,
        transitions: BTreeMap::new(),
        incremental_history: BTreeMap::new(),
    };
    let bytes = snapshot.encode().unwrap();
    assert_eq!(LayeredVisibilitySnapshot::decode(&bytes).unwrap(), snapshot);
    let (layout, reader, _) = reader_for_bytes(bytes, 128 * 1024).await;
    let mut requested = (0..=201).map(object).collect::<Vec<_>>();
    requested.extend([object(100), object(200)]);
    for (name, closure) in &snapshot.refs {
        let expected = requested
            .iter()
            .map(|oid| {
                snapshot
                    .objects
                    .binary_search(oid)
                    .ok()
                    .is_some_and(|p| closure.contains(p as u32))
            })
            .collect::<Vec<_>>();
        let held = held_in_ref(&reader, layout.store(), name, &requested).await;
        assert_eq!(held.unwrap(), expected);
    }
    let missing = held_in_ref(&reader, layout.store(), "refs/heads/missing", &requested).await;
    assert!(missing.is_err());
    // The dictionary also keeps what no ref holds.
    let retained = reader.ordinals(layout.store(), &[object(200)]).await;
    assert!(retained.unwrap()[0].is_some());
}

async fn fixture(
    count: u32,
    maximum: u64,
) -> (
    StoreLayout<Store>,
    LayeredCheckpoint,
    LayeredVisibilityReader,
    Arc<AtomicUsize>,
) {
    let mut index = GitVisibilityIndex::new(
        1,
        "1".repeat(64),
        "2".repeat(64),
        BTreeMap::from([
            (
                "refs/heads/main".to_owned(),
                (1..=count).map(|value| format!("{value:040x}")).collect(),
            ),
            (
                "refs/heads/removed".to_owned(),
                vec![format!("{:040x}", count + 1)],
            ),
        ]),
    )
    .unwrap();
    index.remove_ref("refs/heads/removed");
    let pack = CapsuleGitPack::new(
        Bytes::from_static(b"pack"),
        Bytes::from_static(b"index"),
        Bytes::from_static(b"reverse"),
        Bytes::from_static(b"locator"),
        "1".repeat(40),
        u64::from(count) + 1,
    )
    .unwrap();
    let source = PackLayer::build(&pack)
        .unwrap()
        .source_descriptor()
        .unwrap();
    let digest = source_catalog_digest(std::slice::from_ref(&source)).unwrap();
    let visibility = LayeredVisibilitySnapshot::from_index_with_member_admission(
        &index,
        &digest,
        vec![LayeredObjectMember::new(0, 0); count as usize + 1],
    )
    .unwrap();
    let checkpoint = LayeredCheckpoint::build(
        1,
        &"3".repeat(64),
        vec![source],
        PointerCatalog::new(),
        Some(visibility),
    )
    .unwrap();
    let reads = Arc::new(AtomicUsize::new(0));
    let observed = reads.clone();
    let store =
        Store::new(Arc::new(InMemory::new())).with_read_request_observer(Arc::new(move |_| {
            observed.fetch_add(1, Ordering::SeqCst);
        }));
    let layout = StoreLayout::new(store, "checkpoint-pages".to_owned());
    layout
        .store()
        .put_overwrite(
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
        .visibility_reader(&layout, maximum)
        .unwrap()
        .unwrap();
    (layout, checkpoint, reader, reads)
}

#[tokio::test]
async fn paged_control_replay_keeps_unrequested_checkpoint_history_cold() {
    use crate::capsule_protocol::{
        Capsule, CapsuleRefEdit, CapsuleRun, CapsuleSection, CapsuleSectionKind,
        CapsuleTransaction, CapsuleVisibilityDelta, CapturedVisibility, VisibilityReconciliation,
        order_ref_controls,
    };
    use crate::git_visibility::GitVisibilityEdit;
    let (layout, _, reader, reads) = fixture(400_000, 128 * 1024 * 1024).await;
    let name = "refs/heads/main";
    let mut pending = BTreeMap::new();
    let mut old = format!("{:040x}", 1);
    for batch in 0_u32..64 {
        let added = (0..64)
            .map(|index| format!("{:040x}", ((batch * 64 + index + 1) * 9973) % 400_000 + 1))
            .collect::<Vec<_>>();
        let new = added[0].clone();
        let transaction = CapsuleTransaction::new(
            &"1".repeat(64),
            vec![CapsuleRefEdit::new(
                name,
                Some(old.clone()),
                Some(new.clone()),
                None,
            )],
        )
        .unwrap();
        let visibility = CapsuleVisibilityDelta::new(BTreeMap::from([(
            name.to_owned(),
            GitVisibilityEdit::from_delta_objects(Some(old), new.clone(), added, Vec::new()),
        )]))
        .unwrap();
        let capsule = Capsule::build(
            &transaction,
            Vec::new(),
            vec![CapsuleSection::new(
                CapsuleSectionKind::VisibilityDelta,
                visibility.encode().unwrap(),
            )],
        )
        .unwrap();
        let run = CapsuleRun::leaf(capsule).unwrap();
        layout
            .store()
            .create_strict(&layout.capsule_path(run.hash()), run.bytes().clone())
            .await
            .unwrap();
        let pointer = crate::capsule_protocol::CapsulePointer::new(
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
        let (_, controls) =
            crate::capsule_protocol::load_capsule_run_git_control(&layout, &pointer)
                .await
                .unwrap();
        for control in controls {
            pending.insert(control.transaction_id().to_owned(), control);
        }
        old = new;
    }
    let initial = CapturedVisibility::from_checkpoint(
        layout.store().clone(),
        Arc::new(reader),
        &BTreeMap::from([(name.to_owned(), format!("{:040x}", 1))]),
    )
    .await
    .unwrap();
    reads.store(0, Ordering::SeqCst);
    let ordered = order_ref_controls(
        &mut BTreeMap::from([(name.to_owned(), format!("{:040x}", 1))]),
        &mut BTreeMap::new(),
        &mut VisibilityReconciliation::Paged(Arc::new(initial)),
        &BTreeMap::new(),
        pending,
    )
    .await
    .unwrap();
    assert_eq!(ordered.len(), 64);
    assert!(
        reads.load(Ordering::SeqCst) < 1000,
        "checkpoint dictionary pages were repeatedly fetched: {}",
        reads.load(Ordering::SeqCst)
    );
}

#[tokio::test]
async fn paged_member_selection_preserves_order_misses_and_cache_reuse() {
    let (layout, checkpoint, reader, reads) = fixture(50_000, 128 * 1024).await;
    let requested = [object(42), object(50_001), object(99_999), object(42)];
    let expected = vec![
        Some(&checkpoint.sources()[0].members()[0]),
        Some(&checkpoint.sources()[0].members()[0]),
        None,
        Some(&checkpoint.sources()[0].members()[0]),
    ];
    assert_eq!(
        reader
            .object_members(layout.store(), &requested)
            .await
            .unwrap(),
        expected
    );
    let before = reads.load(Ordering::SeqCst);
    assert_eq!(
        reader
            .object_members(layout.store(), &requested)
            .await
            .unwrap(),
        expected
    );
    assert_eq!(reads.load(Ordering::SeqCst), before);
}

#[tokio::test]
async fn refs_tell_exactly_what_their_closures_hold_together() {
    let objects = (1..=5_000).map(object).collect::<Vec<_>>();
    let refs = [
        ("refs/heads/main", (0..4_900).collect()),
        ("refs/heads/one", vec![4_950]),
        ("refs/heads/none", Vec::new()),
    ];
    let refs = refs.map(|(name, positions)| {
        let closure = GitVisibilityClosure::from_positions(positions, objects.len());
        (name.to_owned(), closure.unwrap())
    });
    let plain = LayeredVisibilitySnapshot {
        catalog_digest: source_catalog_digest(&[]).unwrap(),
        objects,
        member_admission: None,
        refs: BTreeMap::from(refs),
        transitions: BTreeMap::new(),
        incremental_history: BTreeMap::new(),
    };
    let shared = overlapping_snapshot(4_000, 32, 30);
    for (snapshot, is_shared) in [(plain, false), (shared, true)] {
        let bytes = snapshot.encode().unwrap();
        let descriptor = Descriptor::decode(&bytes).unwrap();
        assert_eq!(descriptor.shared.is_some(), is_shared);
        let (layout, reader, _) = reader_for_bytes(bytes, 16 << 20).await;
        let closures = snapshot.refs.iter().map(|(name, closure)| {
            let positions = closure.positions().into_iter();
            let objects = positions.map(|position| snapshot.objects[position as usize]);
            (name.as_str(), objects.collect::<HashSet<_>>())
        });
        let closures = closures.collect::<Vec<_>>();
        // Some objects do not count for any ref, and others not for one in seven.
        let without = |closure: usize| {
            let objects = closures[closure].1.iter().copied();
            let kinds = [0, 1 + closure as u8 % 7];
            objects.filter(move |oid| kinds.contains(&(oid[19] % 8)))
        };
        let all = 0..closures.len();
        let mut lists = all
            .clone()
            .map(|closure| vec![(closure, HashSet::new())])
            .collect::<Vec<_>>();
        lists.push(lists.concat());
        lists.push(
            all.map(|closure| (closure, without(closure).collect()))
                .collect(),
        );
        // The same ref can come once more, with objects that do not count.
        lists.push(lists[lists.len() - 2..].concat());
        lists.push(vec![
            (0, without(0).collect()),
            (0, without(0).skip(1).collect()),
        ]);
        let mut asked = snapshot.objects.clone();
        asked.push([0xff; 20]);
        for list in lists {
            let held = list.iter();
            let held = held.flat_map(|(closure, without)| closures[*closure].1.difference(without));
            let held = held.copied().collect::<BTreeSet<_>>();
            let refs = list.iter();
            let refs = refs.map(|(closure, without)| (closures[*closure].0, without.clone()));
            let refs = refs.collect::<Vec<_>>();
            // Single objects are looked up, and many are searched for in everything.
            for asked in [&asked[..1], &asked[1..2], &asked[..]] {
                let found = held_in_refs(&reader, layout.store(), refs.clone(), asked).await;
                let expected = asked.iter().map(|oid| held.contains(oid));
                assert!(found.unwrap().into_iter().eq(expected));
            }
            let listed = reader.objects_in_refs(layout.store(), refs);
            assert!(listed.await.unwrap().into_iter().eq(held));
        }
        let missing = vec![("refs/heads/missing", HashSet::new())];
        let missing = reader.objects_in_refs(layout.store(), missing).await;
        assert!(missing.is_err());
    }
}

#[tokio::test]
async fn refs_list_no_object_that_the_checkpoint_did_not_retain() {
    // The one object is looked up in a large dictionary and searched for in a small one.
    for retained in [3, 2_048] {
        let mut writer = Writer::default();
        let rows = |oids: std::ops::Range<u32>| {
            let rows = oids.map(|oid| (object(oid).to_vec(), Vec::new()));
            rows.collect()
        };
        let objects = writer.tree(Kind::CheckpointObjects, rows(0..retained));
        let escaped = writer.tree(Kind::CheckpointSets, rows(retained..retained + 1));
        let name = "refs/heads/main".to_owned();
        let key = blake3::hash(name.as_bytes()).as_bytes().to_vec();
        let row = RefRow {
            name,
            objects: Some(escaped.unwrap()),
            shared: None,
            recent_present: false,
            recent: None,
            history_present: false,
            history: None,
        };
        let refs = writer.tree(Kind::CheckpointRefs, vec![(key, json(&row).unwrap())]);
        let mut section = writer.bytes;
        let descriptor = Descriptor {
            version: 1,
            catalog_digest: source_catalog_digest(&[]).unwrap(),
            body_bytes: section.len() as u64,
            body_hash: *blake3::hash(&section).as_bytes(),
            object_count: retained,
            member_admission: false,
            objects: Some(objects.unwrap()),
            refs: Some(refs.unwrap()),
            shared: None,
        };
        let descriptor = json(&descriptor).unwrap();
        section.extend_from_slice(&descriptor);
        crate::pages::put_u32(&mut section, descriptor.len()).unwrap();
        section.extend_from_slice(MAGIC);
        let (layout, reader, _) = reader_for_bytes(section.into(), 1 << 20).await;
        let main = vec![("refs/heads/main", HashSet::new())];
        let listed = reader.objects_in_refs(layout.store(), main);
        let refused = listed.await.unwrap_err().to_string();
        assert!(refused.contains("escapes its retained"), "{refused}");
    }
}

#[tokio::test]
async fn listed_refs_take_a_few_reads_of_neighbouring_pages() {
    let (layout, _, reader, reads) = fixture(50_000, 128 * 1024 * 1024).await;
    let main = vec![("refs/heads/main", HashSet::new())];
    let listed = reader.objects_in_refs(layout.store(), main);
    assert_eq!(listed.await.unwrap().len(), 50_000);
    // The row of the ref, then a root and two runs of leaves for both the closure and
    // the dictionary.
    assert_eq!(reads.load(Ordering::SeqCst), 7);

    let snapshot = overlapping_snapshot(32_000, 256, 8);
    let bytes = snapshot.encode().unwrap();
    let (layout, reader, reads) = reader_for_bytes(bytes, 16 << 20).await;
    let refs = snapshot.refs.keys();
    let refs = refs.map(|name| (name.as_str(), HashSet::new())).collect();
    let listed = reader.objects_in_refs(layout.store(), refs).await.unwrap();
    // All but the last object belong to some ref.
    assert_eq!(listed.len(), snapshot.objects.len() - 1);
    // A root and two runs of leaves for the rows of the refs, one read for the tag's set and
    // one for the tables of all branches. Then a root and one run of leaves for the pool and
    // for both directions of the dictionary.
    assert_eq!(reads.load(Ordering::SeqCst), 11);
}

#[tokio::test]
async fn checkpoint_membership_is_bounded_and_retained_objects_do_not_grant_visibility() {
    let (layout, checkpoint, reader, _) = fixture(50_000, 128 * 1024).await;
    assert!(checkpoint.bytes().len() > 2 * 1024 * 1024);
    let requested = [object(42), object(50_001), object(99_999), object(42)];
    let store = layout.store();
    let held = held_in_ref(&reader, store, "refs/heads/main", &requested).await;
    assert_eq!(held.unwrap(), [true, false, false, true]);
    let retained = reader.ordinals(store, &[object(50_001)]).await;
    assert!(retained.unwrap()[0].is_some());
    let removed = held_in_ref(&reader, store, "refs/heads/removed", &requested).await;
    assert!(removed.is_err());
}

#[tokio::test]
async fn warm_checkpoint_membership_rereads_no_origin_pages() {
    let (layout, _, reader, reads) = fixture(50_000, 128 * 1024).await;
    let requested = [object(42), object(50_000)];
    let mut after = Vec::new();
    for _ in 0..2 {
        let held = held_in_ref(&reader, layout.store(), "refs/heads/main", &requested).await;
        assert_eq!(held.unwrap(), [true, true]);
        after.push(reads.load(Ordering::SeqCst));
    }
    assert_eq!(after[0], after[1]);
}

#[tokio::test]
async fn a_question_about_many_refs_takes_a_few_reads() {
    const REFS: usize = 1_000;
    let snapshot = overlapping_snapshot(32_000, REFS, 8);
    let bytes = snapshot.encode().unwrap();
    let mut reads_for = Vec::new();
    for refs in [1, REFS] {
        let (layout, reader, reads) = reader_for_bytes(bytes.clone(), 16 << 20).await;
        let last = format!("refs/heads/developer-{}", REFS - 1);
        let held = snapshot.refs[&last].positions().into_iter();
        let others = &snapshot.refs["refs/heads/developer-0"];
        let own = held.filter(|position| !others.contains(*position));
        let own = own.map(|position| snapshot.objects[position as usize]);
        let own = own.collect::<Vec<_>>();
        let names = (REFS - refs..REFS).map(|name| format!("refs/heads/developer-{name}"));
        let names = names.collect::<Vec<_>>();
        let names = names.iter().map(|name| (name.as_str(), HashSet::new()));
        let found = held_in_refs(&reader, layout.store(), names.collect(), &own[..1]).await;
        assert_eq!(found.unwrap(), [true]);
        reads_for.push(reads.load(Ordering::SeqCst));
    }
    assert!(reads_for[1] < 4 * reads_for[0], "{reads_for:?} reads");
}

#[tokio::test]
async fn bulk_checkpoint_visibility_matches_the_captured_complete_proof() {
    let (layout, checkpoint, reader, _) = fixture(1000, 128 * 1024 * 1024).await;
    assert_eq!(
        &reader.snapshot(layout.store()).await.unwrap(),
        checkpoint.visibility_ordinal_snapshot().unwrap().unwrap()
    );
}

#[tokio::test]
async fn only_a_small_complete_index_outlasts_its_users() {
    let mut reads_again = Vec::new();
    for objects in [1_000, 50_000] {
        let (layout, _, reader, reads) = fixture(objects, 128 * 1024 * 1024).await;
        let index = reader.index(layout.store()).await.unwrap();
        let first = reads.load(Ordering::SeqCst);
        // Others share it as long as it is in use.
        assert!(Arc::ptr_eq(
            &index,
            &reader.index(layout.store()).await.unwrap()
        ));
        drop(index);
        reader.index(layout.store()).await.unwrap();
        reads_again.push(reads.load(Ordering::SeqCst) > first);
    }
    assert_eq!(reads_again, [false, true]);
}

#[tokio::test]
async fn checkpoint_page_tampering_and_missing_pages_fail_instead_of_membership_misses() {
    for missing in [false, true] {
        let (layout, checkpoint, reader, _) = fixture(1000, 128 * 1024).await;
        let descriptor = checkpoint.footer.visibility_pages.as_ref().unwrap();
        let section = checkpoint
            .footer
            .sections
            .iter()
            .find(|section| section.kind == CapsuleSectionKind::VisibilityOrdinalSnapshot)
            .unwrap();
        let path = layout.capsule_checkpoint_path(checkpoint.hash());
        if missing {
            layout.store().delete(&path).await.unwrap();
        } else {
            let mut bytes = checkpoint.bytes().to_vec();
            bytes[(section.offset + descriptor.objects.as_ref().unwrap().offset) as usize] ^= 1;
            layout
                .store()
                .put_overwrite(&path, bytes.into())
                .await
                .unwrap();
        }
        assert!(
            reader
                .ordinals(layout.store(), &[object(42)])
                .await
                .is_err()
        );
        assert!(
            reader
                .object_members(layout.store(), &[object(42)])
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn checkpoint_clones_share_the_verified_complete_visibility_proof() {
    let (_, checkpoint, _, _) = fixture(1000, 128 * 1024 * 1024).await;
    let checkpoint = LayeredCheckpoint::decode(checkpoint.bytes().clone()).unwrap();
    let cloned = checkpoint.clone();
    assert!(std::ptr::eq(
        checkpoint.visibility_ordinal_snapshot().unwrap().unwrap(),
        cloned.visibility_ordinal_snapshot().unwrap().unwrap(),
    ));
}

#[tokio::test]
async fn overlapping_ref_checkpoints_keep_memberships_compact() {
    let count = 32_768u32;
    let objects = (1..=count)
        .map(|value| format!("{value:040x}"))
        .collect::<Vec<_>>();
    let mut index = GitVisibilityIndex::new(
        1,
        "1".repeat(64),
        "2".repeat(64),
        (0..100)
            .map(|position| {
                let mut closure = objects.clone();
                closure.remove(position);
                (format!("refs/heads/shared-{position}"), closure)
            })
            .collect(),
    )
    .unwrap();
    // Keep an object in the dictionary after the last authorizing ref is deleted.
    index
        .apply_ref_edit(
            "refs/heads/deleted".to_owned(),
            &crate::git_visibility::GitVisibilityEdit::from_delta_objects(
                None,
                format!("{:040x}", count + 1),
                vec![format!("{:040x}", count + 1)],
                Vec::new(),
            ),
        )
        .unwrap();
    index.remove_ref("refs/heads/deleted");
    index
        .apply_ref_edit(
            "refs/heads/sparse".to_owned(),
            &crate::git_visibility::GitVisibilityEdit::from_delta_objects(
                None,
                objects[0].clone(),
                vec![objects[0].clone()],
                Vec::new(),
            ),
        )
        .unwrap();
    index
        .apply_ref_edit(
            "refs/heads/shared-0".to_owned(),
            &crate::git_visibility::GitVisibilityEdit::from_delta_objects(
                Some(format!("{count:040x}")),
                format!("{:040x}", count - 1),
                Vec::new(),
                Vec::new(),
            ),
        )
        .unwrap();
    let sources = (1..=2)
        .map(|number| {
            let pack = CapsuleGitPack::new(
                Bytes::from(format!("pack-{number}")),
                Bytes::from_static(b"index"),
                Bytes::from_static(b"reverse"),
                Bytes::from_static(b"locator"),
                format!("{number:040x}"),
                u64::from(count) + 1,
            )
            .unwrap();
            PackLayer::build(&pack)
                .unwrap()
                .source_descriptor()
                .unwrap()
        })
        .collect::<Vec<_>>();
    let digest = source_catalog_digest(&sources).unwrap();
    let mut members = vec![LayeredObjectMember::new(0, 0); count as usize + 1];
    members[0] = LayeredObjectMember::new(1, 0);
    let snapshot =
        LayeredVisibilitySnapshot::from_index_with_member_admission(&index, &digest, members)
            .unwrap();
    assert!(
        snapshot.retained_bytes() < 2 * 1024 * 1024,
        "resident closures expanded per membership"
    );
    let encoded = snapshot.encode().unwrap();
    let descriptor = Descriptor::decode(&encoded).unwrap();
    assert_eq!(descriptor.version, 1);
    let mut legacy = descriptor.clone();
    legacy.version = 2;
    assert!(legacy.validate(encoded.len() as u64).is_err());
    let mut missing = descriptor.clone();
    missing.shared = None;
    assert!(missing.validate(encoded.len() as u64).is_err());
    let mut unknown = descriptor.clone();
    unknown.version = 4;
    assert!(unknown.validate(encoded.len() as u64).is_err());
    assert!(encoded.len() < 4 * 1024 * 1024);
    let decoded = LayeredVisibilitySnapshot::decode(&encoded).unwrap();
    assert_eq!(decoded, snapshot);
    assert!(decoded.retained_bytes() < 2 * 1024 * 1024);
    let restored = decoded
        .to_index(1, &"1".repeat(64), &"2".repeat(64), &digest)
        .unwrap();
    for position in 0..100 {
        let name = format!("refs/heads/shared-{position}");
        assert!(!restored.contains_hex_in_ref(&name, &format!("{:040x}", position + 1)));
        assert!(restored.contains_hex_in_ref(&name, &format!("{count:040x}")));
        assert!(!restored.contains_hex_in_ref(&name, &format!("{:040x}", count + 1)));
    }
    assert_eq!(restored.objects().len(), count as usize + 1);
    assert!(restored.contains_hex_in_ref("refs/heads/sparse", &objects[0]));
    assert!(!restored.contains_hex_in_ref("refs/heads/sparse", &objects[1]));
    let store = Store::new(Arc::new(InMemory::new()));
    let layout = StoreLayout::new(store.clone(), "shared-checkpoint".to_owned());
    let hash = "a".repeat(64);
    store
        .put_overwrite(&layout.capsule_checkpoint_path(&hash), encoded.clone())
        .await
        .unwrap();
    let reader = LayeredVisibilityReader::new(
        &layout,
        &hash,
        PackRange::new(0, &encoded).unwrap(),
        Descriptor::decode(&encoded).unwrap(),
        sources.clone(),
        128 * 1024 * 1024,
    )
    .unwrap();
    let queries = [
        object(1),
        object(count),
        object(count + 1),
        object(count + 2),
        object(count),
    ];
    let held = held_in_ref(&reader, &store, "refs/heads/shared-0", &queries).await;
    assert_eq!(held.unwrap(), [false, true, false, false, true]);
    let deleted = held_in_ref(&reader, &store, "refs/heads/deleted", &queries).await;
    assert!(deleted.is_err());
    assert_eq!(
        reader.object_members(&store, &queries).await.unwrap(),
        vec![
            Some(&sources[1].members()[0]),
            Some(&sources[0].members()[0]),
            Some(&sources[0].members()[0]),
            None,
            Some(&sources[0].members()[0])
        ]
    );
    let retained = reader.ordinals(&store, &queries).await.unwrap();
    let retained = retained.iter().map(Option::is_some).collect::<Vec<_>>();
    assert_eq!(retained, [true, true, true, false, true]);
    assert!(admission_chunk(&descriptor, 0, &[0; 1023]).is_err());
    assert!(admission_chunk(&descriptor, 129, &[0; 4]).is_err());
    let mut uncovered = descriptor.clone();
    uncovered.objects = None;
    assert!(uncovered.validate(encoded.len() as u64).is_err());
    let mut without_admission = snapshot.clone();
    without_admission.member_admission = None;
    let unbound = without_admission.encode().unwrap();
    assert_eq!(
        LayeredVisibilitySnapshot::decode(&unbound).unwrap(),
        without_admission
    );
    let unbound_hash = "b".repeat(64);
    store
        .put_overwrite(
            &layout.capsule_checkpoint_path(&unbound_hash),
            unbound.clone(),
        )
        .await
        .unwrap();
    let unbound_reader = LayeredVisibilityReader::new(
        &layout,
        &unbound_hash,
        PackRange::new(0, &unbound).unwrap(),
        Descriptor::decode(&unbound).unwrap(),
        sources.clone(),
        128 * 1024 * 1024,
    )
    .unwrap();
    let held = held_in_ref(&unbound_reader, &store, "refs/heads/shared-0", &queries).await;
    assert_eq!(held.unwrap(), [false, true, false, false, true]);
    assert_eq!(
        unbound_reader
            .object_members(&store, &queries)
            .await
            .unwrap(),
        vec![None; queries.len()]
    );
    let body = &encoded[..descriptor.body_bytes as usize];
    let rows = crate::pages::scan(
        body,
        descriptor.refs.as_ref().unwrap(),
        Kind::CheckpointRefs,
        "test",
        &mut BTreeMap::new(),
    )
    .unwrap();
    let (key, value) = &rows[0];
    let mut mixed: RefRow = serde_json::from_slice(value).unwrap();
    mixed.objects = descriptor.shared.as_ref().unwrap().dictionary.clone();
    assert!(RefRow::decode(key, &json(&mixed).unwrap(), &descriptor).is_err());
    let mut corrupted = encoded.to_vec();
    corrupted[descriptor
        .shared
        .as_ref()
        .unwrap()
        .chunks
        .as_ref()
        .unwrap()
        .offset as usize] ^= 1;
    assert!(LayeredVisibilitySnapshot::decode(&corrupted).is_err());
    store
        .put_overwrite(&layout.capsule_checkpoint_path(&hash), corrupted.into())
        .await
        .unwrap();
    let cold = LayeredVisibilityReader::new(
        &layout,
        &hash,
        PackRange::new(0, &encoded).unwrap(),
        descriptor,
        sources,
        128 * 1024 * 1024,
    )
    .unwrap();
    let refused = held_in_ref(&cold, &store, "refs/heads/shared-0", &[object(count)]).await;
    assert!(refused.is_err());
}

#[test]
fn shared_checkpoint_remaps_dense_dictionary_without_widening_refs() {
    use crate::git_visibility::GitVisibilityEdit;
    let mut index =
        GitVisibilityIndex::new(1, "1".repeat(64), "2".repeat(64), BTreeMap::new()).unwrap();
    for (name, values) in [
        ("refs/heads/high", (2049..=4096)),
        ("refs/heads/low", (1..=2048)),
    ] {
        let values = values
            .map(|value| format!("{value:040x}"))
            .collect::<Vec<_>>();
        index
            .apply_ref_edit(
                name.to_owned(),
                &GitVisibilityEdit::from_delta_objects(None, values[0].clone(), values, Vec::new()),
            )
            .unwrap();
    }
    let digest = "3".repeat(64);
    let snapshot = LayeredVisibilitySnapshot::from_index(&index, &digest).unwrap();
    assert!(snapshot.objects.windows(2).all(|pair| pair[0] < pair[1]));
    let restored = snapshot
        .to_index(1, &"1".repeat(64), &"2".repeat(64), &digest)
        .unwrap();
    for value in 1..=4096 {
        let oid = format!("{value:040x}");
        assert_eq!(
            restored.contains_hex_in_ref("refs/heads/high", &oid),
            value >= 2049
        );
        assert_eq!(
            restored.contains_hex_in_ref("refs/heads/low", &oid),
            value <= 2048
        );
    }
}

#[tokio::test]
async fn locally_built_checkpoint_buffer_matches_final_bytes() {
    let (_, checkpoint, _, _) = fixture(1000, 128 * 1024 * 1024).await;
    assert_eq!(
        checkpoint.owned_buffer_bytes,
        Some(checkpoint.bytes().len()),
        "appending footer data must not double the retained metadata allocation"
    );
}
