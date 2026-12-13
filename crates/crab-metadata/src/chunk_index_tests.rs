use super::*;

fn hash(seed: u64) -> MerkleHash {
    MerkleHash::from([seed, seed, seed, seed])
}

fn xorb_ref(xorb_seed: u64, idx: u32) -> XorbRef {
    XorbRef {
        xorb_hash: hash(xorb_seed),
        chunk_index: idx,
        uncompressed_size: 0,
    }
}

#[test]
fn new_index_is_empty() {
    let idx = ChunkIndex::new();
    assert!(idx.is_empty());
    assert_eq!(idx.len(), 0);
    assert_eq!(idx.estimated_bytes(), 0);
    assert!(!idx.over_ceiling());
}

#[test]
fn insert_and_get() {
    let mut idx = ChunkIndex::new();
    let ch = hash(1);
    let xr = xorb_ref(100, 0);
    idx.insert(ch, xr);

    assert_eq!(idx.get(&ch), Some(&xr));
    assert_eq!(idx.len(), 1);
    assert!(!idx.is_empty());
}

#[test]
fn get_missing_returns_none() {
    let idx = ChunkIndex::new();
    assert_eq!(idx.get(&hash(42)), None);
}

#[test]
fn install_shard_adds_entries() {
    let mut idx = ChunkIndex::new();
    let shard = hash(999);
    let entries = vec![
        (hash(1), xorb_ref(100, 0)),
        (hash(2), xorb_ref(100, 1)),
        (hash(3), xorb_ref(101, 0)),
    ];

    idx.install_shard(shard, &entries);

    assert_eq!(idx.len(), 3);
    assert_eq!(idx.shard_count(), 1);
    assert!(idx.has_shard(&shard));
    assert_eq!(idx.get(&hash(1)), Some(&xorb_ref(100, 0)));
    assert_eq!(idx.get(&hash(2)), Some(&xorb_ref(100, 1)));
    assert_eq!(idx.get(&hash(3)), Some(&xorb_ref(101, 0)));
}

#[test]
fn install_shard_skips_duplicate() {
    let mut idx = ChunkIndex::new();
    let shard = hash(999);
    let entries = vec![(hash(1), xorb_ref(100, 0))];

    idx.install_shard(shard, &entries);
    assert_eq!(idx.len(), 1);

    // Installing the same shard again should be a no-op.
    let entries2 = vec![(hash(2), xorb_ref(200, 0))];
    idx.install_shard(shard, &entries2);
    assert_eq!(idx.len(), 1); // Still 1, not 2.
    assert!(idx.get(&hash(2)).is_none());
}

#[test]
fn over_ceiling_triggers_at_threshold() {
    // With a ceiling of 80 bytes, 3 entries (3*40=120) should exceed it.
    let mut idx = ChunkIndex::with_ceiling(80);
    idx.insert(hash(1), xorb_ref(100, 0));
    idx.insert(hash(2), xorb_ref(100, 1));
    assert!(!idx.over_ceiling()); // 80 bytes = ceiling, not over

    idx.insert(hash(3), xorb_ref(100, 2));
    assert!(idx.over_ceiling()); // 120 > 80
}

#[test]
fn verify_against_shard_list_reports_missing() {
    let mut idx = ChunkIndex::new();
    let s1 = hash(1);
    let s2 = hash(2);
    let s3 = hash(3);

    idx.install_shard(s1, &[(hash(10), xorb_ref(100, 0))]);
    idx.install_shard(s3, &[(hash(30), xorb_ref(300, 0))]);

    let missing = idx.verify_against_shard_list(&[s1, s2, s3]);
    assert_eq!(missing, vec![s2]);
}

#[test]
fn verify_against_shard_list_all_present() {
    let mut idx = ChunkIndex::new();
    let s1 = hash(1);
    let s2 = hash(2);

    idx.install_shard(s1, &[]);
    idx.install_shard(s2, &[]);

    let missing = idx.verify_against_shard_list(&[s1, s2]);
    assert!(missing.is_empty());
}
