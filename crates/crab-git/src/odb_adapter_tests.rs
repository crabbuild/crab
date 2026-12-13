use super::*;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use gix_object::FindExt;

// Test fixtures.

/// Stub resolver returning canned bytes for a fixed set of OIDs.
/// Counts slow-path invocations so tests can assert on call counts.
struct StubResolver {
    entries: std::collections::HashMap<ObjectId, Bytes>,
    calls: AtomicUsize,
}

impl StubResolver {
    fn new() -> Self {
        Self {
            entries: std::collections::HashMap::new(),
            calls: AtomicUsize::new(0),
        }
    }

    fn insert(&mut self, id: ObjectId, bytes: Bytes) {
        self.entries.insert(id, bytes);
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::Relaxed)
    }
}

impl XorbBlobResolver for StubResolver {
    fn try_resolve_blob(&self, id: &oid) -> Result<Option<Bytes>> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Ok(self.entries.get(&id.to_owned()).cloned())
    }
}

/// Build a bare git repo at `git_dir` and write a blob containing
/// `content`. Returns the blob's OID (hex string).
fn create_bare_repo_with_blob(
    git_dir: &std::path::Path,
    content: &[u8],
) -> std::io::Result<String> {
    use std::io::Write;

    let output = std::process::Command::new("git")
        .args(["init", "--bare"])
        .arg(git_dir)
        .output()?;
    assert!(output.status.success(), "git init --bare failed");

    let mut child = std::process::Command::new("git")
        .args(["hash-object", "-w", "--stdin"])
        .env("GIT_DIR", git_dir)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()?;
    child.stdin.as_mut().unwrap().write_all(content)?;
    let output = child.wait_with_output()?;
    assert!(output.status.success(), "git hash-object failed");

    Ok(String::from_utf8(output.stdout).unwrap().trim().to_owned())
}

/// Synthesize a random 20-byte SHA-1 OID. The value doesn't have
/// to exist in any ODB — the xorb resolver is keyed on the raw
/// bytes so collision risk against real git OIDs is negligible.
fn synthetic_oid(seed: u8) -> ObjectId {
    let mut bytes = [0u8; 20];
    bytes[0] = seed;
    bytes[1] = 0xAB;
    bytes[2] = 0xCD;
    bytes[3] = 0xEF;
    ObjectId::from_bytes_or_panic(&bytes)
}

// Unit tests.

#[test]
fn resolves_native_git_object_via_gix_path() {
    let tmp = tempfile::tempdir().unwrap();
    let git_dir = tmp.path().join("test.git");
    let content = b"hello from the native git odb";
    let oid_hex = create_bare_repo_with_blob(&git_dir, content).unwrap();
    let oid = ObjectId::from_hex(oid_hex.as_bytes()).unwrap();

    let resolver = Arc::new(StubResolver::new());
    let odb = CrabOdb::new(&git_dir.join("objects"), resolver.clone()).unwrap();

    let mut buf = Vec::new();
    let data = odb.try_find(&oid, &mut buf).unwrap().expect("blob present");
    assert_eq!(data.kind, Kind::Blob);
    assert_eq!(data.data, content);

    // Slow path must not have been consulted — the blob lived in
    // the native git ODB.
    assert_eq!(
        resolver.call_count(),
        0,
        "xorb resolver should not be called when git ODB has the object"
    );
}

#[test]
fn resolves_xorb_blob_via_xorb_path() {
    let tmp = tempfile::tempdir().unwrap();
    let git_dir = tmp.path().join("test.git");
    // Bare repo with no matching blob — the git ODB returns None.
    create_bare_repo_with_blob(&git_dir, b"unrelated blob").unwrap();

    let oid = synthetic_oid(0x01);
    let canned = Bytes::from_static(b"reconstructed xorb content");
    let mut resolver = StubResolver::new();
    resolver.insert(oid, canned.clone());
    let resolver = Arc::new(resolver);

    let odb = CrabOdb::new(&git_dir.join("objects"), resolver.clone()).unwrap();

    let mut buf = Vec::new();
    let data = odb
        .try_find(&oid, &mut buf)
        .unwrap()
        .expect("xorb path should resolve synthesized OID");
    assert_eq!(data.kind, Kind::Blob);
    assert_eq!(data.data, &canned[..]);
    assert_eq!(resolver.call_count(), 1);
}

#[test]
fn returns_none_for_unknown_oid() {
    let tmp = tempfile::tempdir().unwrap();
    let git_dir = tmp.path().join("test.git");
    create_bare_repo_with_blob(&git_dir, b"some unrelated blob").unwrap();

    let resolver = Arc::new(StubResolver::new());
    let odb = CrabOdb::new(&git_dir.join("objects"), resolver.clone()).unwrap();

    let unknown = synthetic_oid(0xFE);
    let mut buf = Vec::new();
    let result = odb.try_find(&unknown, &mut buf).unwrap();
    assert!(result.is_none(), "unknown OID should return None");
    // Slow path was consulted exactly once (fast path missed).
    assert_eq!(resolver.call_count(), 1);
}

#[test]
fn lru_reuses_cached_entry_on_hit() {
    let tmp = tempfile::tempdir().unwrap();
    let git_dir = tmp.path().join("test.git");
    create_bare_repo_with_blob(&git_dir, b"unrelated").unwrap();

    let oid = synthetic_oid(0x10);
    let canned = Bytes::from_static(b"cached payload");
    let mut resolver = StubResolver::new();
    resolver.insert(oid, canned.clone());
    let resolver = Arc::new(resolver);

    let odb = CrabOdb::new(&git_dir.join("objects"), resolver.clone()).unwrap();

    let mut buf = Vec::new();
    let first = odb.try_find(&oid, &mut buf).unwrap().unwrap();
    assert_eq!(first.data, &canned[..]);

    let mut buf2 = Vec::new();
    let second = odb.try_find(&oid, &mut buf2).unwrap().unwrap();
    assert_eq!(second.data, &canned[..]);

    assert_eq!(
        resolver.call_count(),
        1,
        "second try_find must hit the LRU, not the resolver"
    );
}

#[test]
fn lru_evicts_when_cache_pressure() {
    let tmp = tempfile::tempdir().unwrap();
    let git_dir = tmp.path().join("test.git");
    create_bare_repo_with_blob(&git_dir, b"unrelated").unwrap();

    // Three 512-byte blobs, budget of 1 KiB. After inserting all
    // three, at most two fit.
    let big = |seed: u8| Bytes::from(vec![seed; 512]);
    let ids: Vec<_> = (0..3).map(|i| synthetic_oid(0x20 + i)).collect();
    let mut resolver = StubResolver::new();
    for (i, id) in ids.iter().enumerate() {
        resolver.insert(*id, big(i as u8));
    }
    let resolver = Arc::new(resolver);

    let odb = CrabOdb::with_cache_size(
        &git_dir.join("objects"),
        resolver.clone(),
        1024, // 1 KiB budget — fits two 512-byte blobs but not three.
    )
    .unwrap();

    // First pass: populate the cache.
    for id in &ids {
        let mut buf = Vec::new();
        odb.try_find(id, &mut buf).unwrap().unwrap();
    }
    assert_eq!(resolver.call_count(), 3);

    // ids[0] should have been evicted (oldest). Reading it again
    // re-calls the resolver; reading ids[2] (still warm) does not.
    let mut buf = Vec::new();
    odb.try_find(&ids[2], &mut buf).unwrap().unwrap();
    assert_eq!(
        resolver.call_count(),
        3,
        "ids[2] must still be cached after three inserts with 1 KiB budget"
    );

    let mut buf = Vec::new();
    odb.try_find(&ids[0], &mut buf).unwrap().unwrap();
    assert_eq!(
        resolver.call_count(),
        4,
        "ids[0] must have been evicted and re-fetched"
    );
}

#[test]
fn lru_honours_byte_budget_invariant() {
    // White-box check: after every put, used_bytes <= budget OR
    // only one oversized entry remains.
    let mut cache = BlobLruCache::new(256);
    for seed in 0u8..8 {
        let id = synthetic_oid(seed);
        cache.put(id, Bytes::from(vec![seed; 100]));
        assert!(
            cache.used_bytes() <= 256 || cache.len() == 1,
            "byte budget violated: used={}, len={}",
            cache.used_bytes(),
            cache.len()
        );
    }
}

// The FindExt blanket impl should resolve a real blob through `find_blob`.

#[test]
fn find_ext_blanket_impl_available() {
    let tmp = tempfile::tempdir().unwrap();
    let git_dir = tmp.path().join("test.git");
    let content = b"blob for find_ext";
    let oid_hex = create_bare_repo_with_blob(&git_dir, content).unwrap();
    let oid = ObjectId::from_hex(oid_hex.as_bytes()).unwrap();

    let resolver: Arc<dyn XorbBlobResolver> = Arc::new(NoopXorbResolver);
    let odb = CrabOdb::new(&git_dir.join("objects"), resolver).unwrap();

    let mut buf = Vec::new();
    let blob = odb.find_blob(&oid, &mut buf).expect("find_blob works");
    assert_eq!(blob.data, content);
}

// Ignored hot-cache microbench.

#[test]
#[ignore = "microbench — run with --ignored"]
fn hot_cache_single_blob_under_20us() {
    let tmp = tempfile::tempdir().unwrap();
    let git_dir = tmp.path().join("test.git");
    create_bare_repo_with_blob(&git_dir, b"seed").unwrap();

    let oid = synthetic_oid(0x7F);
    let payload = Bytes::from(vec![0xAA; 128 * 1024]); // 128 KiB blob.
    let mut resolver = StubResolver::new();
    resolver.insert(oid, payload.clone());
    let resolver = Arc::new(resolver);

    let odb = CrabOdb::new(&git_dir.join("objects"), resolver).unwrap();

    // Warm the cache once.
    let mut warm = Vec::new();
    odb.try_find(&oid, &mut warm).unwrap().unwrap();

    let iters = 10_000u32;
    let start = Instant::now();
    for _ in 0..iters {
        let mut buf = Vec::new();
        let data = odb.try_find(&oid, &mut buf).unwrap().unwrap();
        // Touch the data so the compiler doesn't elide the call.
        std::hint::black_box(data.data);
    }
    let elapsed = start.elapsed();
    let per_call_ns = elapsed.as_nanos() / u128::from(iters);
    let per_call_us = per_call_ns as f64 / 1000.0;

    assert!(
        per_call_us < 20.0,
        "hot-cache try_find exceeded 20 µs budget: {per_call_us:.2} µs/op over {iters} iters"
    );
}
