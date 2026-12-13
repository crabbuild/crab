use super::*;
use crate::lfs_pointer::{LFS_VERSION_URL, hex_encode};

fn sample_oid() -> [u8; 32] {
    let mut h = [0u8; 32];
    for (i, byte) in h.iter_mut().enumerate() {
        *byte = i as u8;
    }
    h
}

fn sample_oid_hex() -> &'static str {
    "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f"
}

#[test]
fn classify_lfs_pointer() {
    let raw = format!(
        "version {LFS_VERSION_URL}\noid sha256:{}\nsize 1048576\n",
        sample_oid_hex(),
    );
    match classify(raw.as_bytes()) {
        PointerKind::Lfs(p) => {
            assert_eq!(p.oid, sample_oid());
            assert_eq!(p.size, 1_048_576);
        }
        other => panic!("expected Lfs, got {other:?}"),
    }
}

#[test]
fn classify_lfs_legacy_git_media() {
    let raw = format!(
        "version http://git-media.io/v/2\noid sha256:{}\nsize 42\n",
        sample_oid_hex(),
    );
    assert!(matches!(classify(raw.as_bytes()), PointerKind::Lfs(_)));
}

#[test]
fn classify_lfs_legacy_hawser() {
    let raw = format!(
        "version https://hawser.github.com/spec/v1\noid sha256:{}\nsize 99\n",
        sample_oid_hex(),
    );
    assert!(matches!(classify(raw.as_bytes()), PointerKind::Lfs(_)));
}

#[test]
fn classify_crab_pointer() {
    let hash = sample_oid();
    let raw = format!(
        "version https://crab.build/spec/v1\nfile-hash {}\nsize 512\n",
        hex_encode(&hash),
    );
    match classify(raw.as_bytes()) {
        PointerKind::Crab(p) => {
            assert_eq!(p.file_hash, hash);
            assert_eq!(p.size, 512);
        }
        other => panic!("expected Crab, got {other:?}"),
    }
}

#[test]
fn classify_legacy_crab_pointer() {
    let raw = format!(
        "version https://crab.dev/spec/v1\nfile-hash {}\nsize 512\n",
        sample_oid_hex(),
    );

    assert!(matches!(classify(raw.as_bytes()), PointerKind::Crab(_)));
}

#[test]
fn classify_empty_is_not_a_pointer() {
    assert!(matches!(classify(b""), PointerKind::NotAPointer));
}

#[test]
fn classify_too_large_is_not_a_pointer() {
    let mut raw = format!(
        "version {LFS_VERSION_URL}\noid sha256:{}\nsize 1\n",
        sample_oid_hex(),
    )
    .into_bytes();
    raw.resize(MAX_LFS_POINTER_SIZE + 1, b' ');
    assert!(matches!(classify(&raw), PointerKind::NotAPointer));
}

#[test]
fn classify_at_lfs_blob_size_cutoff_is_not_a_pointer() {
    let mut raw = format!(
        "version {LFS_VERSION_URL}\noid sha256:{}\nsize 1\n",
        sample_oid_hex(),
    )
    .into_bytes();
    raw.resize(MAX_LFS_POINTER_SIZE, b'\n');
    assert!(LfsPointer::parse(&raw).is_ok());
    assert!(matches!(classify(&raw), PointerKind::NotAPointer));
}

#[test]
fn classify_random_bytes_is_not_a_pointer() {
    assert!(matches!(
        classify(b"hello world, this is not a pointer"),
        PointerKind::NotAPointer,
    ));
}

#[test]
fn classify_unknown_version_is_not_a_pointer() {
    let raw = b"version https://example.com/v99\noid sha256:0000000000000000000000000000000000000000000000000000000000000000\nsize 1\n";
    assert!(matches!(classify(raw), PointerKind::NotAPointer));
}

#[test]
fn classify_lfs_with_bad_body_is_not_a_pointer() {
    let raw = format!("version {LFS_VERSION_URL}\ngarbage\n");
    assert!(matches!(classify(raw.as_bytes()), PointerKind::NotAPointer));
}

#[test]
fn classify_lfs_with_unknown_or_out_of_order_lines_is_not_a_pointer() {
    let oid = sample_oid_hex();
    let cases = [
        format!("version {LFS_VERSION_URL}\nmeta arbitrary\noid sha256:{oid}\nsize 1\n"),
        format!("version {LFS_VERSION_URL}\nsize 1\noid sha256:{oid}\n"),
        format!("version {LFS_VERSION_URL}\noid sha256:{oid}\nsize 1\nmeta arbitrary\n"),
    ];

    for raw in cases {
        assert!(
            matches!(classify(raw.as_bytes()), PointerKind::NotAPointer),
            "classified {raw:?} as a pointer",
        );
    }
}

#[test]
fn classify_crab_with_bad_body_is_not_a_pointer() {
    let raw = b"version https://crab.dev/spec/v1\ngarbage\n";
    assert!(matches!(classify(raw), PointerKind::NotAPointer));
}

#[test]
fn classify_no_newline_is_not_a_pointer() {
    let raw = b"version https://git-lfs.github.com/spec/v1";
    assert!(matches!(classify(raw), PointerKind::NotAPointer));
}
