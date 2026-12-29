use super::super::tests::{fixture, prime};
use super::*;
use std::sync::atomic::Ordering;

#[tokio::test]
async fn lookup_batches_adjacent_pages_without_extra_bytes() {
    for (offset, read_ahead) in [(0, false), (97, false), (97, true)] {
        let mut f = fixture(256, offset).await;
        assert_eq!(f.root.height, 1);
        f.keys.push(f.keys[0].clone());
        f.keys.push(vec![255; 20]);
        let cache = if read_ahead {
            PageCache::for_region(f.source.clone())
        } else {
            PageCache::default()
        };
        let mut work = PageWork::new(f.body.len() as u64, 0);
        let found = cache
            .lookup(
                &f.store,
                &f.path,
                0,
                f.source.clone(),
                &f.root,
                Kind::VisibilityChanges,
                &f.keys,
                &mut work,
            )
            .await
            .unwrap();
        let mut expected = vec![Some(vec![]); 257];
        expected.push(None);
        let expected_reads = if read_ahead { 1 } else { 2 };
        assert_eq!(
            (
                found,
                f.reads.load(Ordering::SeqCst),
                f.fetched.load(Ordering::SeqCst)
            ),
            (expected, expected_reads, f.body.len() as u64)
        );
    }
}

#[tokio::test]
async fn cached_pages_and_unselected_gaps_are_not_fetched() {
    let f = fixture(256, 0).await;
    let cache = PageCache::default();
    prime(&f, &cache, &f.root);
    prime(&f, &cache, &f.children[2]);
    let keys = [0, 2, 4].map(|i| f.children[i].first.clone());
    let expected_bytes = u64::from(f.children[0].bytes) + u64::from(f.children[4].bytes);
    for _ in 0..2 {
        let mut work = PageWork::new(f.body.len() as u64, 0);
        let found = cache
            .lookup(
                &f.store,
                &f.path,
                0,
                f.source.clone(),
                &f.root,
                Kind::VisibilityChanges,
                &keys,
                &mut work,
            )
            .await
            .unwrap();
        assert_eq!(
            (
                found,
                f.reads.load(Ordering::SeqCst),
                f.fetched.load(Ordering::SeqCst)
            ),
            (vec![Some(vec![]); 3], 2, expected_bytes)
        );
    }
}

#[tokio::test]
async fn each_coalesced_page_keeps_its_hash_proof() {
    let f = fixture(256, 0).await;
    let cache = PageCache::default();
    prime(&f, &cache, &f.root);
    let mut corrupt = f.body.to_vec();
    corrupt[f.children[1].offset as usize + HEADER] ^= 1;
    // Inject corrupt origin bytes below Store's immutable-write contract.
    f.store
        .inner()
        .put_opts(
            &f.path,
            bytes::Bytes::from(corrupt).into(),
            object_store::PutOptions::default(),
        )
        .await
        .unwrap();
    let keys = [f.children[0].first.clone(), f.children[1].first.clone()];
    let mut work = PageWork::new(f.body.len() as u64, 0);
    let result = cache
        .lookup(
            &f.store,
            &f.path,
            0,
            f.source.clone(),
            &f.root,
            Kind::VisibilityChanges,
            &keys,
            &mut work,
        )
        .await;
    assert_eq!(
        (
            matches!(result, Err(MetadataError::CorruptObject { .. })),
            f.reads.load(Ordering::SeqCst)
        ),
        (true, 1)
    );
}

#[tokio::test]
async fn lookup_admits_the_whole_wave_before_cold_or_warm_reads() {
    let f = fixture(256, 0).await;
    let keys = [f.children[0].first.clone(), f.children[1].first.clone()];
    let maximum =
        u64::from(f.root.bytes) + u64::from(f.children[0].bytes) + u64::from(f.children[1].bytes)
            - 1;
    for warm in [false, true] {
        let cache = PageCache::default();
        prime(&f, &cache, &f.root);
        if warm {
            prime(&f, &cache, &f.children[0]);
            prime(&f, &cache, &f.children[1]);
        }
        let mut work = PageWork::new(maximum, 0);
        let result = cache
            .lookup(
                &f.store,
                &f.path,
                0,
                f.source.clone(),
                &f.root,
                Kind::VisibilityChanges,
                &keys,
                &mut work,
            )
            .await;
        assert_eq!(
            (
                result.is_err(),
                f.reads.load(Ordering::SeqCst),
                f.fetched.load(Ordering::SeqCst)
            ),
            (true, 0, 0)
        );
    }
}

#[tokio::test]
async fn lookup_transfer_groups_are_bounded() {
    let f = fixture(10_000, 0).await;
    let cache = PageCache::default();
    let mut work = PageWork::new(f.body.len() as u64, 0);
    let found = cache
        .lookup(
            &f.store,
            &f.path,
            0,
            f.source.clone(),
            &f.root,
            Kind::VisibilityChanges,
            &f.keys,
            &mut work,
        )
        .await
        .unwrap();
    assert_eq!(
        (
            found,
            f.fetched.load(Ordering::SeqCst),
            f.largest.load(Ordering::SeqCst) <= READ_AHEAD_BYTES
        ),
        (vec![Some(vec![]); f.keys.len()], f.body.len() as u64, true)
    );
}

#[tokio::test]
async fn later_captures_reuse_pages_verified_through_the_store() {
    let f = fixture(256, 97).await;
    let subset = [0, 2, 4].map(|i| f.children[i].first.clone());
    let (scan, all, some) = (None, Some(&f.keys[..]), Some(&subset[..]));
    let read = async |store: &Store, keys: Option<&[Vec<u8>]>, read_ahead: bool| {
        let cache = if read_ahead {
            PageCache::for_region(f.source.clone())
        } else {
            PageCache::default()
        };
        let mut work = PageWork::new(f.body.len() as u64, 0);
        let (source, kind) = (f.source.clone(), Kind::VisibilityChanges);
        match keys {
            Some(keys) => cache
                .lookup(store, &f.path, 0, source, &f.root, kind, keys, &mut work)
                .await
                .map(drop),
            None => cache
                .scan(store, &f.path, 0, source, &f.root, kind, &mut work)
                .await
                .map(drop),
        }
        .unwrap();
    };
    let mut repeated = Vec::new();
    for read_ahead in [false, true] {
        // Exact, grouped and read-ahead transfers all retain individual pages,
        // so a later capture with different groups still reuses them.
        for (first, second) in [(scan, some), (all, scan), (all, some)] {
            let store = f
                .store
                .clone()
                .with_target_identity([5; 32])
                .with_verified_read_cache(crab_storage::VerifiedReadCache::new(1 << 20));
            read(&store, first, read_ahead).await;
            let before = f.reads.load(Ordering::SeqCst);
            read(&store, second, read_ahead).await;
            repeated.push(f.reads.load(Ordering::SeqCst) - before);
        }
    }
    assert_eq!(repeated, [0; 6]);
}
