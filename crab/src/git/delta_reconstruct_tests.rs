use super::*;
use crate::git::smudge::XorbFetcher;

/// Test xorb fetcher that serves pre-loaded chunk data keyed by
/// `(xorb_hash, offset, length)`.
struct TestXorbFetcher {
    data: HashMap<([u8; 32], u64, u64), Vec<u8>>,
}

impl TestXorbFetcher {
    fn new() -> Self {
        Self {
            data: HashMap::new(),
        }
    }

    fn insert(&mut self, xorb_hash: [u8; 32], offset: u64, data: Vec<u8>) {
        let length = data.len() as u64;
        self.data.insert((xorb_hash, offset, length), data);
    }
}

impl XorbFetcher for TestXorbFetcher {
    fn fetch_range(&self, xorb_hash: &[u8; 32], range: Range<u64>) -> crab_vfs::Result<Vec<u8>> {
        let key = (*xorb_hash, range.start, range.end - range.start);
        self.data
            .get(&key)
            .cloned()
            .ok_or_else(|| crab_vfs::VfsError::NotFound {
                path: format!("xorb/{}", hex_encode(xorb_hash)),
            })
    }
}

fn make_term(xorb_seed: u8, offset: u64, data: &[u8]) -> ReconstructionTerm {
    let mut xorb_hash = [0u8; 32];
    xorb_hash[0] = xorb_seed;
    let chunk_hash = *blake3::hash(data).as_bytes();
    ReconstructionTerm {
        xorb_hash,
        offset,
        length: data.len() as u64,
        chunk_hash,
    }
}

#[test]
fn identical_versions_reuse_everything() {
    let chunk_a = b"hello world chunk A";
    let chunk_b = b"another chunk B here";

    let terms = vec![make_term(1, 0, chunk_a), make_term(2, 0, chunk_b)];

    let base_content: Vec<u8> = [&chunk_a[..], &chunk_b[..]].concat();
    let fetcher = TestXorbFetcher::new();

    let result = reconstruct_from_delta(&terms, &base_content, &terms, &fetcher, None).unwrap();

    assert_eq!(result.content, base_content);
    assert_eq!(result.reused_segments, 2);
    assert_eq!(result.fetched_segments, 0);
    assert_eq!(result.fetched_bytes, 0);
    assert_eq!(result.reused_bytes, base_content.len() as u64);
}

#[test]
fn completely_different_versions_fetch_everything() {
    let chunk_a = b"base chunk A";
    let chunk_b = b"base chunk B";
    let chunk_c = b"new chunk C!!";
    let chunk_d = b"new chunk D!!";

    let base_terms = vec![make_term(1, 0, chunk_a), make_term(2, 0, chunk_b)];
    let target_terms = vec![make_term(3, 0, chunk_c), make_term(4, 0, chunk_d)];

    let base_content: Vec<u8> = [&chunk_a[..], &chunk_b[..]].concat();

    let mut fetcher = TestXorbFetcher::new();
    fetcher.insert(target_terms[0].xorb_hash, 0, chunk_c.to_vec());
    fetcher.insert(target_terms[1].xorb_hash, 0, chunk_d.to_vec());

    let result =
        reconstruct_from_delta(&base_terms, &base_content, &target_terms, &fetcher, None).unwrap();

    let expected: Vec<u8> = [&chunk_c[..], &chunk_d[..]].concat();
    assert_eq!(result.content, expected);
    assert_eq!(result.reused_segments, 0);
    assert_eq!(result.fetched_segments, 2);
}

#[test]
fn partial_overlap_reuses_shared_chunks() {
    let chunk_a = b"shared chunk A stays the same";
    let chunk_b = b"old chunk B will be replaced";
    let chunk_c = b"shared chunk C stays the same";
    let chunk_new = b"brand new chunk replacing B";

    let base_terms = vec![
        make_term(1, 0, chunk_a),
        make_term(2, 0, chunk_b),
        make_term(3, 0, chunk_c),
    ];
    let target_terms = vec![
        make_term(1, 0, chunk_a),   // same as base
        make_term(9, 0, chunk_new), // new
        make_term(3, 0, chunk_c),   // same as base
    ];

    let base_content: Vec<u8> = [&chunk_a[..], &chunk_b[..], &chunk_c[..]].concat();

    let mut fetcher = TestXorbFetcher::new();
    fetcher.insert(target_terms[1].xorb_hash, 0, chunk_new.to_vec());

    let result =
        reconstruct_from_delta(&base_terms, &base_content, &target_terms, &fetcher, None).unwrap();

    let expected: Vec<u8> = [&chunk_a[..], &chunk_new[..], &chunk_c[..]].concat();
    assert_eq!(result.content, expected);
    assert_eq!(result.reused_segments, 2);
    assert_eq!(result.fetched_segments, 1);
    assert_eq!(result.reused_bytes, (chunk_a.len() + chunk_c.len()) as u64);
    assert_eq!(result.fetched_bytes, chunk_new.len() as u64);
}

#[test]
fn hash_mismatch_returns_error() {
    let chunk_a = b"chunk A";
    let base_terms = vec![make_term(1, 0, chunk_a)];
    let base_content = chunk_a.to_vec();

    // Target has a new chunk.
    let chunk_new = b"new chunk";
    let target_terms = vec![make_term(5, 0, chunk_new)];

    // Fetcher returns data with the right length but wrong content.
    let mut corrupted = chunk_new.to_vec();
    corrupted[0] = b'X';
    let mut fetcher = TestXorbFetcher::new();
    fetcher.insert(target_terms[0].xorb_hash, 0, corrupted);

    let result = reconstruct_from_delta(&base_terms, &base_content, &target_terms, &fetcher, None);

    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(
        matches!(err, CrabError::HashMismatch { .. }),
        "expected HashMismatch, got: {err:?}"
    );
}

#[test]
fn empty_target_produces_empty_output() {
    let chunk_a = b"some data";
    let base_terms = vec![make_term(1, 0, chunk_a)];
    let base_content = chunk_a.to_vec();
    let fetcher = TestXorbFetcher::new();

    let result = reconstruct_from_delta(&base_terms, &base_content, &[], &fetcher, None).unwrap();

    assert!(result.content.is_empty());
    assert_eq!(result.reused_segments, 0);
    assert_eq!(result.fetched_segments, 0);
}

#[test]
fn empty_base_fetches_everything() {
    let chunk_a = b"target chunk A";
    let chunk_b = b"target chunk B";
    let target_terms = vec![make_term(1, 0, chunk_a), make_term(2, 0, chunk_b)];

    let mut fetcher = TestXorbFetcher::new();
    fetcher.insert(target_terms[0].xorb_hash, 0, chunk_a.to_vec());
    fetcher.insert(target_terms[1].xorb_hash, 0, chunk_b.to_vec());

    let result = reconstruct_from_delta(&[], &[], &target_terms, &fetcher, None).unwrap();

    let expected: Vec<u8> = [&chunk_a[..], &chunk_b[..]].concat();
    assert_eq!(result.content, expected);
    assert_eq!(result.reused_segments, 0);
    assert_eq!(result.fetched_segments, 2);
}

#[test]
fn estimate_reuse_ratio_identical() {
    let terms = vec![make_term(1, 0, b"chunk A"), make_term(2, 0, b"chunk B")];
    let ratio = estimate_reuse_ratio(&terms, &terms);
    assert!((ratio - 1.0).abs() < f64::EPSILON);
}

#[test]
fn estimate_reuse_ratio_no_overlap() {
    let base = vec![make_term(1, 0, b"chunk A")];
    let target = vec![make_term(2, 0, b"chunk B")];
    let ratio = estimate_reuse_ratio(&base, &target);
    assert!(ratio.abs() < f64::EPSILON);
}

#[test]
fn estimate_reuse_ratio_partial() {
    let shared = make_term(1, 0, b"shared");
    let base = vec![shared.clone(), make_term(2, 0, b"old")];
    let target = vec![shared, make_term(3, 0, b"new")];
    let ratio = estimate_reuse_ratio(&base, &target);
    assert!((ratio - 0.5).abs() < f64::EPSILON);
}

#[test]
fn estimate_reuse_ratio_empty_target() {
    let base = vec![make_term(1, 0, b"chunk")];
    let ratio = estimate_reuse_ratio(&base, &[]);
    assert!(ratio.abs() < f64::EPSILON);
}

#[test]
fn plan_delta_handles_duplicate_segments_in_base() {
    // Base has the same segment twice (can happen with repeated data).
    let chunk_a = b"repeated chunk";
    let term_a = make_term(1, 0, chunk_a);

    let base_terms = vec![term_a.clone(), term_a.clone()];
    let target_terms = vec![term_a.clone()];

    let base_content: Vec<u8> = [&chunk_a[..], &chunk_a[..]].concat();
    let fetcher = TestXorbFetcher::new();

    let result =
        reconstruct_from_delta(&base_terms, &base_content, &target_terms, &fetcher, None).unwrap();

    assert_eq!(result.content, chunk_a);
    assert_eq!(result.reused_segments, 1);
    assert_eq!(result.fetched_segments, 0);
}

#[test]
fn plan_delta_preserves_target_segment_order() {
    let chunk_a = b"chunk A content";
    let chunk_b = b"chunk B content";
    let chunk_c = b"chunk C content";

    let base_terms = vec![
        make_term(1, 0, chunk_a),
        make_term(2, 0, chunk_b),
        make_term(3, 0, chunk_c),
    ];
    // Target reverses the order.
    let target_terms = vec![
        make_term(3, 0, chunk_c),
        make_term(2, 0, chunk_b),
        make_term(1, 0, chunk_a),
    ];

    let base_content: Vec<u8> = [&chunk_a[..], &chunk_b[..], &chunk_c[..]].concat();
    let fetcher = TestXorbFetcher::new();

    let result =
        reconstruct_from_delta(&base_terms, &base_content, &target_terms, &fetcher, None).unwrap();

    let expected: Vec<u8> = [&chunk_c[..], &chunk_b[..], &chunk_a[..]].concat();
    assert_eq!(result.content, expected);
    assert_eq!(result.reused_segments, 3);
    assert_eq!(result.fetched_segments, 0);
}
