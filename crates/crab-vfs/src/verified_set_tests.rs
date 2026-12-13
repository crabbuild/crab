use super::*;

fn make_hash(val: u8) -> MerkleHash {
    MerkleHash::from([val; 32])
}

#[test]
fn insert_and_contains() {
    let vs = VerifiedSet::new(10);
    let h = make_hash(0x01);
    assert!(!vs.contains(&h));
    vs.insert(h);
    assert!(vs.contains(&h));
}

#[test]
fn duplicate_insert_is_idempotent() {
    let vs = VerifiedSet::new(10);
    let h = make_hash(0x02);
    vs.insert(h);
    vs.insert(h);
    assert_eq!(vs.len(), 1);
}

#[test]
fn fifo_eviction_when_full() {
    let vs = VerifiedSet::new(3);
    let h1 = make_hash(0x01);
    let h2 = make_hash(0x02);
    let h3 = make_hash(0x03);
    let h4 = make_hash(0x04);

    vs.insert(h1);
    vs.insert(h2);
    vs.insert(h3);
    assert_eq!(vs.len(), 3);

    // Inserting h4 should evict h1 (oldest).
    vs.insert(h4);
    assert_eq!(vs.len(), 3);
    assert!(!vs.contains(&h1), "h1 should be evicted");
    assert!(vs.contains(&h2));
    assert!(vs.contains(&h3));
    assert!(vs.contains(&h4));
}

#[test]
fn size_never_exceeds_capacity() {
    let cap = 5;
    let vs = VerifiedSet::new(cap);
    for i in 0u8..20 {
        vs.insert(make_hash(i));
        assert!(vs.len() <= cap);
    }
}

#[test]
fn default_uses_million_capacity() {
    let vs = VerifiedSet::default();
    assert_eq!(vs.capacity, DEFAULT_CAPACITY);
}
