use super::super::tests::{Fixture, fixture, fixture_after};
use super::*;
use crab_storage::{LocalBlocks, VerifiedReadCache};
use std::sync::atomic::Ordering;

/// Visit the whole tree, and return the keys that it showed.
async fn visited(f: &Fixture, store: &Store, cache: &PageCache) -> Result<Vec<Vec<u8>>> {
    let keys = visited_together(f, store, cache, &[&f.root]).await?;
    Ok(keys.concat())
}

/// Visit some trees at once, and return the keys that each of them showed.
async fn visited_together(
    f: &Fixture,
    store: &Store,
    cache: &PageCache,
    trees: &[&PageRef],
) -> Result<Vec<Vec<Vec<u8>>>> {
    let mut keys = vec![Vec::new(); trees.len()];
    let mut work = PageWork::new(f.body.len() as u64, 0);
    let (source, kind) = (f.source.clone(), Kind::VisibilityChanges);
    let add = |tree: usize, key: &[u8], value: &[u8]| {
        assert!(value.is_empty());
        keys[tree].push(key.to_vec());
        Ok(())
    };
    let visit = cache.visit(store, &f.path, 0, source, trees, kind, &mut work, add);
    visit.await?;
    Ok(keys)
}

#[tokio::test]
async fn a_visit_reads_each_level_of_a_tree_at_once_unless_it_is_too_large() {
    for (rows, offset, further_reads) in [(256, 0, 0), (10_000, 97, 0), (60_000, 0, 1)] {
        let f = fixture(rows, offset).await;
        let keys = visited(&f, &f.store, &PageCache::default()).await.unwrap();
        let reads = u64::from(f.root.height) + 1 + further_reads;
        assert_eq!(
            (
                keys == f.keys,
                f.reads.load(Ordering::SeqCst),
                f.fetched.load(Ordering::SeqCst),
                f.largest.load(Ordering::SeqCst) <= READ_BYTES,
            ),
            (true, reads, f.body.len() as u64, true),
        );
    }
}

#[tokio::test]
async fn a_visit_follows_the_keys_through_pages_that_two_trees_share() {
    // Below the root, each level has pages beside those of the earlier tree and new ones
    // behind its root. They share a read unless too much lies between them.
    for (earlier, rows, reads) in [(1_000, 1_500, 1), (20_000, 30_000, 2)] {
        let f = fixture_after(earlier, rows, 0).await;
        let keys = visited(&f, &f.store, &PageCache::default()).await.unwrap();
        assert_eq!(
            (keys == f.keys, f.reads.load(Ordering::SeqCst)),
            (true, 1 + reads * u64::from(f.root.height))
        );
    }
}

#[tokio::test]
async fn trees_that_follow_one_another_share_reads_and_keep_their_rows_apart() {
    for (rows, reads) in [(256, 1), (10_000, 2)] {
        let f = fixture(rows, 0).await;
        let trees = f.children.iter().collect::<Vec<_>>();
        let cache = PageCache::default();
        let keys = visited_together(&f, &f.store, &cache, &trees);
        let keys = keys.await.unwrap();
        let counts = keys.iter().map(Vec::len);
        assert_eq!(
            (
                counts.eq(trees.iter().map(|tree| tree.count as usize)),
                keys.concat() == f.keys,
                f.reads.load(Ordering::SeqCst),
            ),
            (true, true, reads),
        );
    }
}

#[tokio::test]
async fn a_visit_keeps_only_the_pages_of_small_levels() {
    let f = fixture(10_000, 0).await;
    let store = f.store.clone().with_target_identity([5; 32]);
    let store = store.with_verified_read_cache(VerifiedReadCache::new(1 << 20));
    let cache = PageCache::default();
    visited(&f, &store, &cache).await.unwrap();
    // The store keeps the leaf of each lookup, so ask for another one the second time.
    for (cache, key) in [
        (cache, &f.keys[..1]),
        (PageCache::default(), &f.keys[9_999..]),
    ] {
        let before = f.reads.load(Ordering::SeqCst);
        let mut work = PageWork::new(f.body.len() as u64, 0);
        let (source, kind) = (f.source.clone(), Kind::VisibilityChanges);
        let found = cache.lookup(&store, &f.path, 0, source, &f.root, kind, key, &mut work);
        found.await.unwrap();
        // The directories are there, and the leaf comes alone.
        assert_eq!(f.reads.load(Ordering::SeqCst) - before, 1);
    }
}

#[tokio::test]
async fn the_store_keeps_every_page_of_a_single_scan() {
    let f = fixture(10_000, 0).await;
    let store = f.store.clone().with_target_identity([5; 32]);
    let store = store.with_verified_read_cache(VerifiedReadCache::new(1 << 20));
    for _ in 0..2 {
        let cache = PageCache::for_scan(f.source.clone());
        visited(&f, &store, &cache).await.unwrap();
    }
    assert_eq!(f.reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_visit_asks_the_origin_again_after_a_damaged_page() {
    let f = fixture(10_000, 0).await;
    let blocks = LocalBlocks::new(tempfile::tempfile().unwrap(), 1 << 20);
    let store = f.store.clone().with_target_identity([5; 32]);
    let store = store.with_local_blocks(blocks);
    let mut damaged = f.body.to_vec();
    damaged[HEADER] ^= 1;
    for (body, is_whole) in [(damaged.into(), false), (f.body.clone(), true)] {
        let options = object_store::PutOptions::default();
        let put = f.store.inner().put_opts(&f.path, body.into(), options);
        put.await.unwrap();
        let visit = visited(&f, &store, &PageCache::default()).await;
        assert_eq!(visit.is_ok(), is_whole);
    }
}
