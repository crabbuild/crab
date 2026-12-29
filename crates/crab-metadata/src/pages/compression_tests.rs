use super::*;

#[test]
fn legacy_page_and_reference_keep_their_wire_encoding() {
    // One v1 leaf record with ordinal zero and the value "x".
    let raw = b"CRABPP01\0\0\x01\0\0\0\0\0\0\0\x01\0\0\0x";
    let fixture = serde_json::json!({
        "offset": 0, "bytes": raw.len(), "hash": *blake3::hash(raw).as_bytes(),
        "height": 0, "count": 1, "first": [0, 0, 0, 0], "last": [0, 0, 0, 0],
    });
    let reference: PageRef = serde_json::from_value(fixture.clone()).unwrap();
    let expected = vec![(0u32.to_be_bytes().to_vec(), b"x".to_vec())];
    assert!(matches!(
        decode(raw, &reference, Kind::Records, raw.len() as u64, "legacy"),
        Ok(Page::Leaf(leaf)) if leaf.to_rows() == expected
    ));
    let mut writer = Writer::default();
    let written = writer.tree(Kind::Records, expected).unwrap();
    assert_eq!(writer.bytes, raw);
    assert_eq!(serde_json::to_value(written).unwrap(), fixture);
}

#[test]
fn a_directory_routes_to_raw_and_zstd_children() {
    let mut writer = Writer {
        leaf_target_bytes: 64,
        ..Writer::for_browse().unwrap()
    };
    let rows = vec![
        (0u32.to_be_bytes().to_vec(), vec![0; 128]),
        (1u32.to_be_bytes().to_vec(), vec![7]),
    ];
    let root = writer.tree(Kind::Records, rows.clone()).unwrap();
    let raw = page_bytes(&writer.bytes, &root, "mixed").unwrap();
    let Page::Branch(children) = decode(
        raw,
        &root,
        Kind::Records,
        writer.bytes.len() as u64,
        "mixed",
    )
    .unwrap() else {
        panic!("expected two child pages");
    };
    assert_eq!(children[0].decoded_bytes, Some(150));
    assert_eq!(children[1].decoded_bytes, None);

    let mut audit = PageAudit::new(writer.decoded_bytes());
    assert_eq!(
        audit
            .scan(&writer.bytes, &root, Kind::Records, "mixed")
            .unwrap(),
        rows
    );
    audit
        .finish_layer(writer.bytes.len() as u64, "mixed")
        .unwrap();

    let mut audit = PageAudit::new(writer.decoded_bytes() - 1);
    assert!(
        audit
            .scan(&writer.bytes, &root, Kind::Records, "mixed")
            .is_err()
    );
}

#[test]
fn zstd_pages_reject_bad_hash_frame_and_decoded_length() {
    let mut writer = Writer::for_browse().unwrap();
    let root = writer
        .tree(Kind::Records, vec![(vec![0; 4], vec![7; 2048])])
        .unwrap();
    let raw = writer.bytes;
    assert_eq!(&raw[..8], ZSTD_MAGIC);
    let mut damaged = raw.clone();
    damaged[HEADER] = 0;
    let resigned = PageRef {
        hash: *blake3::hash(&damaged).as_bytes(),
        ..root.clone()
    };
    for (bytes, reference) in [
        (damaged.as_slice(), root.clone()),
        (damaged.as_slice(), resigned),
        (
            raw.as_slice(),
            PageRef {
                decoded_bytes: Some(MAX_BYTES as u32 + 1),
                ..root.clone()
            },
        ),
        (
            raw.as_slice(),
            PageRef {
                decoded_bytes: Some(root.decoded_bytes() + 1),
                ..root
            },
        ),
    ] {
        assert!(decode(bytes, &reference, Kind::Records, raw.len() as u64, "zstd").is_err());
    }
}
