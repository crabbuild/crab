use std::cell::Cell;

use object_store::memory::InMemory;
use proptest::prelude::*;

use super::*;

proptest! {
    #[test]
    fn index_matches_preserve_duplicates_misses_and_caller_positions(
        requested in prop::collection::vec(0_u16..256, 0..256),
        mut indexed in prop::collection::vec(0_u16..256, 0..256),
    ) {
        indexed.sort_unstable();
        indexed.dedup();
        let mut sorted = requested.iter().copied().zip(0..requested.len()).collect::<Vec<_>>();
        sorted.sort_unstable();
        let expected = requested.iter().enumerate().filter_map(|(position, oid)| {
            indexed.binary_search(oid).ok().map(|index| (position, index))
        }).collect::<Vec<_>>();
        let mut actual = Vec::new();
        visit_index_matches(&sorted, &indexed, &CancellationToken::new(), |position, index| {
            actual.push((position, index));
            Ok(())
        }).unwrap();
        actual.sort_unstable();
        prop_assert_eq!(actual, expected);
    }
}

#[test]
fn index_matches_stop_on_cancellation_and_consumer_error() {
    let cancellation = CancellationToken::new();
    let mut visited = 0;
    let result = visit_index_matches(&[(1, 0), (2, 1)], &[1, 2], &cancellation, |_, _| {
        visited += 1;
        cancellation.cancel();
        Ok(())
    });
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(visited, 1);
    for (requested, indexed) in [(vec![(1, 0)], vec![1, 2]), (vec![(1, 0), (1, 1)], vec![1])] {
        let result =
            visit_index_matches(&requested, &indexed, &CancellationToken::new(), |_, _| {
                Err(Error::Corrupt {
                    stage: CorruptionStage::PackIndex,
                })
            });
        assert!(matches!(
            result,
            Err(Error::Corrupt {
                stage: CorruptionStage::PackIndex
            })
        ));
    }
}

#[test]
fn index_matching_work_scales_with_the_smaller_side() {
    struct CountedOid<'a>(usize, &'a Cell<usize>);
    impl PartialEq for CountedOid<'_> {
        fn eq(&self, other: &Self) -> bool {
            self.0 == other.0
        }
    }
    impl Eq for CountedOid<'_> {}
    impl PartialOrd for CountedOid<'_> {
        fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
            Some(self.cmp(other))
        }
    }
    impl Ord for CountedOid<'_> {
        fn cmp(&self, other: &Self) -> std::cmp::Ordering {
            self.1.set(self.1.get() + 1);
            self.0.cmp(&other.0)
        }
    }
    let comparisons = Cell::new(0);
    let count = 8192;
    let requested = (0..count)
        .map(|oid| (CountedOid(oid, &comparisons), oid))
        .collect::<Vec<_>>();
    let mut matches = 0;
    for start in (0..count).step_by(32) {
        let indexed = (start..start + 32)
            .map(|oid| CountedOid(oid, &comparisons))
            .collect::<Vec<_>>();
        visit_index_matches(&requested, &indexed, &CancellationToken::new(), |_, _| {
            matches += 1;
            Ok(())
        })
        .unwrap();
    }
    assert_eq!(matches, count);
    assert!(
        comparisons.get() < count * 32,
        "{} comparisons for {count} objects",
        comparisons.get()
    );

    comparisons.set(0);
    let indexed = (0..count)
        .map(|oid| CountedOid(oid, &comparisons))
        .collect::<Vec<_>>();
    for request in requested.chunks(1) {
        visit_index_matches(request, &indexed, &CancellationToken::new(), |_, _| Ok(())).unwrap();
    }
    assert!(
        comparisons.get() < count * 32,
        "point reads must not scan the complete index"
    );
}

#[tokio::test]
async fn index_windows_bound_gaps_span_overread_and_member_count() {
    for (name, count, length, gap, separate_sources, expected) in [
        ("gap limit", 2, 1, MAX_COALESCED_SOURCE_GAP_BYTES, false, 1),
        (
            "large gap",
            2,
            1,
            MAX_COALESCED_SOURCE_GAP_BYTES + 1,
            false,
            2,
        ),
        (
            "span limit",
            2,
            MAX_COALESCED_SOURCE_RANGE_BYTES / 2,
            0,
            false,
            1,
        ),
        (
            "large span",
            2,
            MAX_COALESCED_SOURCE_RANGE_BYTES / 2,
            1,
            false,
            2,
        ),
        (
            "large individual index",
            1,
            MAX_COALESCED_SOURCE_RANGE_BYTES + 1,
            0,
            false,
            1,
        ),
        (
            "overread limit",
            65,
            1,
            MAX_COALESCED_SOURCE_GAP_BYTES,
            false,
            1,
        ),
        (
            "excess overread",
            66,
            1,
            MAX_COALESCED_SOURCE_GAP_BYTES,
            false,
            2,
        ),
        ("member limit", MAX_INDEXES_PER_WINDOW, 1, 0, false, 1),
        ("excess members", MAX_INDEXES_PER_WINDOW + 1, 1, 0, false, 2),
        ("different sources", 2, 1, 0, true, 2),
    ] {
        let mut sources = HashMap::new();
        let mut inventory = Vec::new();
        for ordinal in 0..count {
            let pack_id = MerkleHash::from(*blake3::hash(&ordinal.to_le_bytes()).as_bytes());
            let offset = 32 + ordinal as u64 * (length + gap);
            let range = RemoteGitSidecarRange {
                offset,
                length,
                blake3: blake3::hash(b"index").to_hex().to_string(),
            };
            let path = if separate_sources {
                format!("source/{ordinal}")
            } else {
                "source/one".to_owned()
            };
            sources.insert(
                pack_id,
                RemoteGitPackSource::embedded_lazy_index(
                    ObjectPath::from(path),
                    0,
                    32,
                    offset + length,
                    range.clone(),
                    range,
                )
                .unwrap(),
            );
            inventory.push(GitPackInventoryEntry {
                pack_id,
                object_count: 1,
                pack_size: 32,
            });
        }
        let runtime = Arc::new(RemoteGitRuntime::default());
        let reader = RemoteGitReader::from_pinned_with_preferred_pack_indexes(
            Store::new(Arc::new(InMemory::new())),
            "repository",
            inventory,
            SnapshotLookupSources::default().with_pack_sources(sources),
            ReaderLimits::default(),
            runtime.clone(),
            RepositoryIdentity::new("provider", "repository", 1).unwrap(),
            1,
        )
        .unwrap();
        let packs = reader.inventory.values().copied().collect();
        let reads = reader
            .plan_pack_index_reads(packs, &CancellationToken::new())
            .unwrap();
        runtime.shutdown().await;
        assert_eq!(reads.len(), expected, "{name}");
        let retained = reads
            .iter()
            .map(|read| match read {
                PackIndexRead::Individual(_) => 1,
                PackIndexRead::Window(window) => window.members.len(),
            })
            .sum::<usize>();
        assert_eq!(retained, count, "{name}: no admitted index may be lost");
    }
}
