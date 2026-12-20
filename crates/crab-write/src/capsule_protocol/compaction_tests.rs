use super::*;
use crab_metadata::capsule_protocol::{Capsule, CapsuleRefEdit, CapsuleTransaction};
use object_store::memory::InMemory;
use std::sync::Arc;

async fn publish_small_history(
    router: &StoreLayout<Store>,
    name: &str,
    versions: usize,
) -> Vec<bytes::Bytes> {
    use crate::capsule_protocol::{open_root, publish};
    use crab_metadata::capsule_protocol::{
        CapsuleSection, CapsuleSectionKind, CapsuleVisibilityDelta,
    };
    use crab_metadata::git_visibility::GitVisibilityEdit;

    let mut original = Vec::new();
    for version in 1..=versions {
        let base = open_root(router).await.unwrap();
        let old = (version > 1).then(|| format!("{:040x}", version - 1));
        let new = format!("{version:040x}");
        let transaction = CapsuleTransaction::new(
            base.record().digest(),
            vec![CapsuleRefEdit::new(
                name,
                old.clone(),
                Some(new.clone()),
                None,
            )],
        )
        .unwrap();
        let edit = if old.is_none() {
            GitVisibilityEdit::from_replacement_objects(None, new.clone(), vec![new])
        } else {
            GitVisibilityEdit::from_delta_objects(old, new.clone(), vec![new], Vec::new())
        };
        let visibility = CapsuleVisibilityDelta::new(std::collections::BTreeMap::from([(
            name.to_owned(),
            edit,
        )]))
        .unwrap();
        let capsule = Capsule::build(
            &transaction,
            Vec::new(),
            vec![
                CapsuleSection::new(
                    CapsuleSectionKind::VisibilityDelta,
                    visibility.encode().unwrap(),
                ),
                CapsuleSection::new(
                    CapsuleSectionKind::FileData,
                    bytes::Bytes::from(vec![version as u8; 16 * 1024]),
                ),
            ],
        )
        .unwrap();
        original.push(capsule.bytes().clone());
        publish(router, base, &transaction, capsule).await.unwrap();
    }
    original
}

#[tokio::test(flavor = "multi_thread")]
async fn tiny_histories_bound_current_catalog_capture_reads() {
    use crate::capsule_protocol::{initialize, open_root};
    use std::sync::atomic::{AtomicUsize, Ordering};

    for versions in [4, 8, 16] {
        let reads = Arc::new(AtomicUsize::new(0));
        let observed = reads.clone();
        let store =
            Store::new(Arc::new(InMemory::new())).with_read_request_observer(Arc::new(move |_| {
                observed.fetch_add(1, Ordering::SeqCst);
            }));
        let router = StoreLayout::new(store, "repositories/tiny-histories".to_owned());
        initialize(&router, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let refs = 3;
        for index in 0..refs {
            publish_small_history(&router, &format!("refs/heads/branch-{index}"), versions).await;
        }
        let root = open_root(&router).await.unwrap();
        reads.store(0, Ordering::SeqCst);
        crab_metadata::capsule_protocol::load_pointer_catalog_lookup_from_root(&router, &root)
            .await
            .unwrap();
        let actual = reads.load(Ordering::SeqCst);
        assert!(
            actual <= 4 * refs,
            "{versions} versions needed {actual} reads for {refs} refs"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn small_history_compaction_preserves_every_capsule_byte() {
    use crate::capsule_protocol::{initialize, open_root, read_ref_head};

    let router = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "repositories/small-byte-history".to_owned(),
    );
    initialize(&router, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let original = publish_small_history(&router, "refs/heads/main", 16).await;
    let root = open_root(&router).await.unwrap();
    let head = read_ref_head(&router, root.record().root(), "refs/heads/main")
        .await
        .unwrap();
    let mut actual = Vec::new();
    for pointer in head.visible.frontier() {
        let run = crab_metadata::capsule_protocol::load_capsule_run(&router, pointer)
            .await
            .unwrap();
        actual.extend(run.capsules().iter().map(|capsule| capsule.bytes().clone()));
    }
    assert_eq!(actual, original);
}

fn pointer(index: usize, size: u64, count: usize) -> CapsulePointer {
    CapsulePointer::new(
        format!("{:064x}", index + 1),
        size,
        size - 1,
        1,
        "f".repeat(64),
        (usize::BITS - (count - 1).leading_zeros()) as u8,
        (0..count)
            .map(|n| format!("{:064x}", index * 1000 + n + 1))
            .collect(),
        "0".repeat(64),
    )
    .unwrap()
}

#[test]
fn tiny_carries_preserve_larger_historical_runs() {
    let mut frontier = vec![pointer(0, 2 * 1024 * 1024, 4)];
    frontier.extend((1..=4).map(|index| pointer(index, 16 * 1024, 1)));
    assert_eq!(window(&frontier, SMALL_RUN_FAN_IN).unwrap(), Some(1..5));
}

#[test]
fn ordinary_compaction_keeps_original_tier_boundaries() {
    for level in 0..5 {
        let members = 1 << level;
        let segments = CAPSULE_REF_COMPACTION_FAN_IN / members;
        let frontier = (0..segments)
            .map(|index| pointer(index, 512 * 1024, members))
            .collect::<Vec<_>>();
        assert_eq!(
            window(&frontier, SMALL_RUN_FAN_IN).unwrap(),
            Some(0..segments),
            "level {level}"
        );
    }
}

#[test]
fn small_tier_completion_cannot_carry_a_larger_historical_run() {
    let frontier = vec![
        pointer(0, 2 * 1024 * 1024, 32),
        pointer(1, 300 * 1024, 16),
        pointer(2, 300 * 1024, 16),
    ];
    assert_eq!(window(&frontier, SMALL_RUN_FAN_IN).unwrap(), Some(1..3));
}

#[test]
fn large_seed_stays_outside_small_suffix_compaction() {
    let mut frontier = vec![pointer(0, 1024 * 1024 * 1024, 1)];
    frontier.extend((1..=4).map(|index| pointer(index, 1024, 1)));
    assert_eq!(window(&frontier, SMALL_RUN_FAN_IN).unwrap(), Some(1..5));
}

#[test]
fn byte_pressure_compacts_a_bounded_prefix_without_the_newest_leaf() {
    let frontier = (0..6)
        .map(|index| pointer(index, 12 * 1024 * 1024, 1))
        .collect::<Vec<_>>();
    assert_eq!(window(&frontier, SMALL_RUN_FAN_IN).unwrap(), Some(0..5));
}

#[test]
fn large_new_leaf_remains_a_stable_segment() {
    let mut frontier = (0..32)
        .map(|index| pointer(index, 1024, 1))
        .collect::<Vec<_>>();
    frontier.push(pointer(32, 1024 * 1024 * 1024, 1));
    assert_eq!(window(&frontier, SMALL_RUN_FAN_IN).unwrap(), None);
}

#[test]
fn hard_frontier_pressure_merges_the_cheapest_eligible_adjacent_pair() {
    let mut frontier = vec![pointer(0, 1024 * 1024 * 1024, 1)];
    frontier.extend((1..=64).map(|index| pointer(index, 1024, 1)));
    assert_eq!(window(&frontier, SMALL_RUN_FAN_IN).unwrap(), Some(1..3));
}

#[test]
fn hard_frontier_pressure_keeps_run_count_within_the_wire_bound() {
    let frontier = (0..65)
        .map(|index| pointer(index, 1024, MAX_CAPSULES_PER_RUN))
        .collect::<Vec<_>>();
    assert!(window(&frontier, SMALL_RUN_FAN_IN).is_err());
}

#[tokio::test]
async fn compaction_preserves_an_unread_large_source() {
    let router = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "repositories/test".to_owned(),
    );
    let large = pointer(1000, 1024 * 1024 * 1024, 1);
    let mut frontier = vec![large.clone()];
    let mut leaf = None;
    for sequence in 1..=4 {
        let transaction = CapsuleTransaction::new(
            &"0".repeat(64),
            vec![CapsuleRefEdit::new(
                "refs/heads/main",
                None,
                Some(format!("{sequence:040x}")),
                None,
            )],
        )
        .unwrap();
        let capsule = Capsule::build(&transaction, Vec::new(), Vec::new()).unwrap();
        let run = crate::capsule_protocol::capsule_leaf_run(capsule).unwrap();
        frontier.push(
            CapsulePointer::new(
                run.hash(),
                run.bytes().len() as u64,
                run.control_offset(),
                run.control_size(),
                run.footer_hash(),
                run.level(),
                run.transaction_ids(),
                run.newest_base_root_digest(),
            )
            .unwrap(),
        );
        if sequence != 4 {
            router
                .store()
                .put(&router.capsule_path(run.hash()), run.bytes().clone())
                .await
                .unwrap();
        }
        leaf = Some(run);
    }
    // Neither the giant historical body nor the known local leaf exists remotely.
    let compacted = compact_ref_frontier(
        &router,
        &mut frontier,
        leaf.as_ref(),
        &RecentLeaves::default(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(frontier[0], large);
    assert_eq!(frontier.len(), 2);
    assert_eq!(compacted.capsules().len(), 4);
}

#[tokio::test]
async fn byte_pressure_retains_selected_sources_and_preserves_the_newest_leaf() {
    use crate::capsule_protocol::{initialize, open_root, publish, read_ref_head};
    use bytes::Bytes;
    use crab_metadata::capsule_protocol::{CapsuleSection, CapsuleSectionKind};
    let router = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "repositories/test".to_owned(),
    );
    initialize(&router, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let mut transactions = Vec::new();
    let mut leaves = Vec::new();
    for sequence in 1..=6 {
        let base = open_root(&router).await.unwrap();
        let previous = (sequence > 1).then(|| format!("{:040x}", sequence - 1));
        let transaction = CapsuleTransaction::new(
            base.record().digest(),
            vec![CapsuleRefEdit::new(
                "refs/heads/main",
                previous,
                Some(format!("{sequence:040x}")),
                None,
            )],
        )
        .unwrap();
        transactions.push(transaction.id().unwrap());
        let capsule = Capsule::build(
            &transaction,
            Vec::new(),
            vec![CapsuleSection::new(
                CapsuleSectionKind::FileData,
                Bytes::from(vec![sequence; 12 * 1024 * 1024]),
            )],
        )
        .unwrap();
        leaves.push(
            crate::capsule_protocol::capsule_leaf_run(capsule.clone())
                .unwrap()
                .hash()
                .to_owned(),
        );
        publish(&router, base, &transaction, capsule).await.unwrap();
    }
    let base = open_root(&router).await.unwrap();
    let head = read_ref_head(&router, base.record().root(), "refs/heads/main")
        .await
        .unwrap();
    let frontier = head.visible.frontier();
    assert_eq!(frontier.len(), 2);
    assert_eq!(frontier[1].hash(), leaves[5]);
    let compacted = crab_metadata::capsule_protocol::load_capsule_run(&router, &frontier[0])
        .await
        .unwrap();
    assert_eq!(compacted.transaction_ids(), transactions[..5]);
    let heads = router
        .store()
        .list_prefix(&router.capsule_source_heads_prefix())
        .await
        .unwrap()
        .into_iter()
        .map(|object| object.location)
        .collect::<Vec<_>>();
    let retained = crab_metadata::capsule_protocol::load_retained_capsule_sources(&router, &heads)
        .await
        .unwrap();
    let mut actual = retained
        .runs()
        .iter()
        .map(|run| run.hash().to_owned())
        .collect::<Vec<_>>();
    let mut expected = leaves[..5].to_vec();
    actual.sort();
    expected.sort();
    assert_eq!(actual, expected);
}

#[tokio::test(flavor = "multi_thread")]
async fn checkout_ring_reuses_only_verified_leaves_and_falls_back_to_origin() {
    let dir = tempfile::tempdir().unwrap();
    let recent = RecentLeaves {
        directory: Some(dir.path().to_owned()),
        ..Default::default()
    };
    let router = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "repositories/test".to_owned(),
    );
    let mut frontier = Vec::new();
    let mut expected = Vec::new();
    let mut newest = None;
    for position in 1..=STREAM_FAN_IN {
        let transaction = CapsuleTransaction::new(
            &"0".repeat(64),
            vec![CapsuleRefEdit::new(
                "refs/heads/main",
                None,
                Some(format!("{position:040x}")),
                None,
            )],
        )
        .unwrap();
        let capsule = Capsule::build(&transaction, Vec::new(), Vec::new()).unwrap();
        expected.push(capsule.bytes().clone());
        let run = crate::capsule_protocol::capsule_leaf_run(capsule).unwrap();
        frontier.push(crate::capsule_protocol::run_pointer(&run).unwrap());
        if position == STREAM_FAN_IN {
            newest = Some(run);
            break;
        }
        // Only the two evicted inputs have an origin copy in this fixture.
        if position <= 2 {
            router
                .store()
                .put(&router.capsule_path(run.hash()), run.bytes().clone())
                .await
                .unwrap();
        }
        recent.save(position, run).await;
    }
    let replacement = newest.as_ref().unwrap();
    recent.save(STREAM_FAN_IN, replacement.clone()).await;
    assert_eq!(dir.path().read_dir().unwrap().count(), STREAM_FAN_IN - 1);
    let damaged = recent.slot(2).unwrap();
    std::fs::write(damaged, vec![0; frontier[1].size() as usize]).unwrap();
    let folded = compact_ref_frontier(&router, &mut frontier, newest.as_ref(), &recent)
        .await
        .unwrap()
        .unwrap();
    let actual = folded
        .capsules()
        .iter()
        .map(|item| item.bytes().clone())
        .collect::<Vec<_>>();
    assert_eq!(actual, expected);
}
