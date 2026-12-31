use super::*;
use std::io::Cursor;

// --- 5.1 StdioTransport smoke tests ---

#[test]
fn stdio_transport_reports_url_without_io() {
    let reader = Cursor::new(Vec::<u8>::new());
    let writer = Vec::<u8>::new();
    let t = StdioTransport::new(
        BString::from("crab://bucket/repo"),
        BufReader::new(reader),
        writer,
    );
    assert_eq!(t.to_url().as_ref(), b"crab://bucket/repo".as_bstr());
}

#[test]
fn stdio_transport_supports_only_v2() {
    let reader = Cursor::new(Vec::<u8>::new());
    let writer = Vec::<u8>::new();
    let t = StdioTransport::new(
        BString::from("crab://bucket/repo"),
        BufReader::new(reader),
        writer,
    );
    assert_eq!(t.supported_protocol_versions(), &[Protocol::V2]);
}

#[test]
fn stdio_transport_is_stateless() {
    let reader = Cursor::new(Vec::<u8>::new());
    let writer = Vec::<u8>::new();
    let t = StdioTransport::new(
        BString::from("crab://bucket/repo"),
        BufReader::new(reader),
        writer,
    );
    assert!(!t.connection_persists_across_multiple_requests());
}

#[test]
fn stdio_transport_configure_is_noop() {
    let reader = Cursor::new(Vec::<u8>::new());
    let writer = Vec::<u8>::new();
    let mut t = StdioTransport::new(
        BString::from("crab://bucket/repo"),
        BufReader::new(reader),
        writer,
    );
    t.configure(&()).expect("configure should succeed");
}

// --- 5.4 Refspec parse tests ---

#[test]
fn parse_matching_push_refspec() {
    let spec = parse_refspec_gix("refs/heads/main:refs/heads/main").expect("parse should succeed");
    assert!(!spec.force);
    assert_eq!(spec.src, "refs/heads/main");
    assert_eq!(spec.dst, "refs/heads/main");
}

#[test]
fn parse_force_push_refspec() {
    let spec = parse_refspec_gix("+refs/heads/main:refs/heads/main").expect("parse should succeed");
    assert!(spec.force);
    assert_eq!(spec.src, "refs/heads/main");
    assert_eq!(spec.dst, "refs/heads/main");
}

#[test]
fn parse_delete_push_refspec() {
    let spec = parse_refspec_gix(":refs/heads/dead-branch").expect("parse should succeed");
    assert!(!spec.force);
    assert_eq!(spec.src, "");
    assert_eq!(spec.dst, "refs/heads/dead-branch");
}

#[test]
fn parse_rejects_malformed_refspec() {
    let err = parse_refspec_gix("").expect_err("empty refspec should not parse");
    assert!(matches!(err, CrabError::Protocol(_)));
}

// --- 5.2 Typed ref advertisement tests ---

#[test]
fn typed_ref_advertisement_matches_legacy_shape() {
    use gix_hash::ObjectId;
    use gix_ref::{FullName, Target};

    // Construct two concrete refs the same way resolve_refs_typed_batch
    // would hand them back. `FullName::try_from` and
    // `ObjectId::from_bytes_or_panic` (via the gix helper) would
    // both be hit in production; here we go straight through the
    // owned-reference constructor.
    let main_oid = ObjectId::from_hex(b"abc123def456abc123def456abc123def456abcd").unwrap();
    let dev_oid = ObjectId::from_hex(b"111222333444555666777888999000aaabbbcccd").unwrap();

    let main_ref = Reference {
        name: FullName::try_from("refs/heads/main").unwrap(),
        target: Target::Object(main_oid),
        peeled: None,
    };
    let dev_ref = Reference {
        name: FullName::try_from("refs/heads/dev").unwrap(),
        target: Target::Object(dev_oid),
        peeled: None,
    };

    let out = build_ref_advertisement_typed([&main_ref, &dev_ref], Some("refs/heads/main"))
        .expect("format should succeed");

    assert_eq!(
        out,
        "@refs/heads/main HEAD\n\
             abc123def456abc123def456abc123def456abcd refs/heads/main\n\
             111222333444555666777888999000aaabbbcccd refs/heads/dev\n\
             \n"
    );
}

#[test]
fn typed_ref_advertisement_skips_symbolic_targets() {
    use gix_ref::{FullName, Target};

    // A symbolic target should be skipped (the @-line captures
    // HEAD; concrete lines only emit object targets).
    let sym_ref = Reference {
        name: FullName::try_from("HEAD").unwrap(),
        target: Target::Symbolic(FullName::try_from("refs/heads/main").unwrap()),
        peeled: None,
    };

    let out = build_ref_advertisement_typed([&sym_ref], None).expect("format should succeed");
    assert_eq!(out, "\n");
}

// --- 5.3 Negotiation scaffold tests ---

#[test]
fn negotiate_session_constructs_without_panic() {
    // Exercises the gix-negotiate boxed constructor for each
    // algorithm. Proves the crate is compiled in and the API is
    // reachable under the `gix-transport` feature.
    let _noop = negotiate_session(gix_negotiate::Algorithm::Noop);
    let _consecutive = negotiate_session(gix_negotiate::Algorithm::Consecutive);
    let _skipping = negotiate_session(gix_negotiate::Algorithm::Skipping);
}

// --- 5.6 remote_origin_url tests ---

#[test]
fn remote_origin_url_on_missing_origin_returns_none() {
    // Build a bare git-discoverable directory that has no
    // `origin` remote; the helper should fall through to `None`
    // rather than erroring.
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = gix::init_bare(tmp.path()).expect("gix::init_bare");
    drop(repo);

    let url = remote_origin_url(tmp.path()).expect("should not error without origin");
    assert!(url.is_none());
}
