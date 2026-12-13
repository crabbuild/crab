use super::*;

fn sample_oid() -> [u8; 32] {
    let mut hash = [0u8; 32];
    for (i, byte) in hash.iter_mut().enumerate() {
        *byte = i as u8;
    }
    hash
}

fn sample_oid_hex() -> &'static str {
    "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f"
}

fn pointer_bytes(version: &str, oid_hex: &str, size: &str) -> Vec<u8> {
    format!("version {version}\noid sha256:{oid_hex}\nsize {size}\n").into_bytes()
}

#[test]
fn parse_valid_pointer() {
    let raw = pointer_bytes(LFS_VERSION_URL, sample_oid_hex(), "1048576");
    let pointer = LfsPointer::parse(&raw).unwrap();
    assert_eq!(pointer.oid, sample_oid());
    assert_eq!(pointer.size, 1_048_576);
    assert!(pointer.extensions.is_empty());
}

#[test]
fn parse_empty_input_returns_empty_pointer() {
    let pointer = LfsPointer::parse(b"").unwrap();
    assert_eq!(pointer.oid, EMPTY_SHA256);
    assert_eq!(pointer.size, 0);
    assert!(pointer.extensions.is_empty());
}

#[test]
fn parse_accepts_legacy_version_aliases() {
    for version in LEGACY_VERSION_URLS {
        let raw = pointer_bytes(version, sample_oid_hex(), "42");
        let pointer = LfsPointer::parse(&raw).unwrap();
        assert_eq!(pointer.oid, sample_oid());
        assert_eq!(pointer.size, 42);
    }
}

#[test]
fn parse_rejects_too_large() {
    let mut raw = pointer_bytes(LFS_VERSION_URL, sample_oid_hex(), "1");
    raw.resize(MAX_LFS_POINTER_SIZE + 1, b' ');
    let err = LfsPointer::parse(&raw).unwrap_err();
    assert!(err.reason.contains("too large"));
}

#[test]
fn parse_rejects_bad_shape() {
    let cases = [
        pointer_bytes("https://example.com/v99", sample_oid_hex(), "1"),
        pointer_bytes(LFS_VERSION_URL, "abcd", "1"),
        format!(
            "version {LFS_VERSION_URL}\noid md5:{}\nsize 1\n",
            sample_oid_hex()
        )
        .into_bytes(),
        pointer_bytes(LFS_VERSION_URL, sample_oid_hex(), "-42"),
        format!("version {LFS_VERSION_URL}\nsize 1\n").into_bytes(),
        format!(
            "version {LFS_VERSION_URL}\noid sha256:{}\n",
            sample_oid_hex()
        )
        .into_bytes(),
    ];

    for raw in cases {
        assert!(LfsPointer::parse(&raw).is_err());
    }
}

#[test]
fn parse_rejects_unknown_or_out_of_order_required_lines() {
    let oid = sample_oid_hex();
    let cases = [
        format!("version {LFS_VERSION_URL}\nmeta arbitrary\noid sha256:{oid}\nsize 1\n"),
        format!("version {LFS_VERSION_URL}\nsize 1\noid sha256:{oid}\n"),
        format!("version {LFS_VERSION_URL}\noid sha256:{oid}\nsize 1\nmeta arbitrary\n"),
    ];

    for raw in cases {
        assert!(
            LfsPointer::parse(raw.as_bytes()).is_err(),
            "accepted {raw:?}"
        );
    }
}

#[test]
fn parse_rejects_noncanonical_oid_and_extension_key_shapes() {
    let uppercase_oid = sample_oid_hex().to_ascii_uppercase();
    let ext_oid = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let cases = [
        pointer_bytes(LFS_VERSION_URL, &uppercase_oid, "1"),
        format!(
            "version {LFS_VERSION_URL}\next-10-large sha256:{ext_oid}\noid sha256:{}\nsize 1\n",
            sample_oid_hex(),
        )
        .into_bytes(),
        format!(
            "version {LFS_VERSION_URL}\next-1-large blake3:{ext_oid}\noid sha256:{}\nsize 1\n",
            sample_oid_hex(),
        )
        .into_bytes(),
        pointer_bytes(LFS_VERSION_URL, sample_oid_hex(), "9223372036854775808"),
    ];

    for raw in cases {
        assert!(LfsPointer::parse(&raw).is_err());
    }
}

#[test]
fn parse_extensions_sorted_by_priority() {
    let ext_oid = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let raw = format!(
        "version {LFS_VERSION_URL}\n\
             ext-3-gamma sha256:{ext_oid}\n\
             ext-1-alpha sha256:{ext_oid}\n\
             ext-2-beta sha256:{ext_oid}\n\
             oid sha256:{}\n\
             size 100\n",
        sample_oid_hex(),
    )
    .into_bytes();
    let pointer = LfsPointer::parse(&raw).unwrap();
    assert_eq!(pointer.extensions.len(), 3);
    assert_eq!(pointer.extensions[0].priority, 1);
    assert_eq!(pointer.extensions[1].priority, 2);
    assert_eq!(pointer.extensions[2].priority, 3);
}

#[test]
fn parse_accepts_extension_between_oid_and_size() {
    let ext_oid = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let raw = format!(
        "version {LFS_VERSION_URL}\n\
             oid sha256:{}\n\
             ext-1-alpha sha256:{ext_oid}\n\
             size 100\n",
        sample_oid_hex(),
    );

    let pointer = LfsPointer::parse(raw.as_bytes()).unwrap();

    assert_eq!(pointer.extensions.len(), 1);
}

#[test]
fn parse_accepts_git_lfs_extension_name_suffixes() {
    let ext_oid = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let raw = format!(
        "version {LFS_VERSION_URL}\n\
             ext-1-alpha-beta sha256:{ext_oid}\n\
             oid sha256:{}\n\
             size 100\n",
        sample_oid_hex(),
    );

    let pointer = LfsPointer::parse(raw.as_bytes()).unwrap();

    assert_eq!(pointer.extensions[0].name, "alpha-beta");
}

#[test]
fn parse_rejects_duplicate_priorities() {
    let ext_oid = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let raw = format!(
        "version {LFS_VERSION_URL}\n\
             ext-1-alpha sha256:{ext_oid}\n\
             ext-1-beta sha256:{ext_oid}\n\
             oid sha256:{}\n\
             size 100\n",
        sample_oid_hex(),
    )
    .into_bytes();
    let err = LfsPointer::parse(&raw).unwrap_err();
    assert!(err.reason.contains("duplicate extension priority"));
}

#[test]
fn serialize_produces_canonical_format() {
    let pointer = LfsPointer {
        oid: sample_oid(),
        size: 1_048_576,
        extensions: Vec::new(),
    };
    let bytes = pointer.serialize();
    let expected = format!(
        "version {LFS_VERSION_URL}\noid sha256:{}\nsize 1048576\n",
        sample_oid_hex(),
    );
    assert_eq!(bytes, expected.as_bytes());
}

#[test]
fn serialize_with_extensions_sorts_by_priority() {
    let ext_oid = [0xaa; 32];
    let ext_oid_hex = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let pointer = LfsPointer {
        oid: sample_oid(),
        size: 100,
        extensions: vec![
            LfsExtension {
                name: "gamma".into(),
                priority: 3,
                oid: ext_oid,
                oid_type: "sha256".into(),
            },
            LfsExtension {
                name: "alpha".into(),
                priority: 1,
                oid: ext_oid,
                oid_type: "sha256".into(),
            },
        ],
    };
    let bytes = pointer.serialize();
    let expected = format!(
        "version {LFS_VERSION_URL}\n\
             ext-1-alpha sha256:{ext_oid_hex}\n\
             ext-3-gamma sha256:{ext_oid_hex}\n\
             oid sha256:{}\n\
             size 100\n",
        sample_oid_hex(),
    );
    assert_eq!(bytes, expected.as_bytes());
}

#[test]
fn serialize_zero_size_returns_empty() {
    let pointer = LfsPointer {
        oid: EMPTY_SHA256,
        size: 0,
        extensions: Vec::new(),
    };
    assert!(pointer.serialize().is_empty());
}

#[test]
fn canonical_form_checks_exact_bytes() {
    let pointer = LfsPointer {
        oid: sample_oid(),
        size: 42,
        extensions: Vec::new(),
    };
    let bytes = pointer.serialize();
    assert!(LfsPointer::is_canonical(&bytes));
    assert!(LfsPointer::is_canonical(b""));
    assert!(!LfsPointer::is_canonical(&bytes[..bytes.len() - 1]));

    let legacy = pointer_bytes("http://git-media.io/v/2", sample_oid_hex(), "1");
    assert!(!LfsPointer::is_canonical(&legacy));
}

#[test]
fn hex_encode_round_trip() {
    let bytes = sample_oid();
    let hex = hex_encode(&bytes);
    assert_eq!(hex, sample_oid_hex());
    let decoded = parse_hex32(&hex).unwrap();
    assert_eq!(decoded, bytes);
}
