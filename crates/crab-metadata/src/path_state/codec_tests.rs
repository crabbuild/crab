use super::*;

fn fixture() -> PathStateLayer {
    let name: Arc<[u8]> = Arc::from(b"repeated-component-\xff".as_slice());
    let mut nodes = vec![PathStateNode {
        value: Some(0),
        reset: None,
        children: BTreeMap::new(),
    }];
    nodes.extend((0..1024).map(|_| PathStateNode {
        value: None,
        reset: None,
        children: BTreeMap::from([(name.clone(), PathStateNodeRef { layer: 0, index: 0 })]),
    }));
    PathStateLayer {
        base_ordinal: 0,
        records: vec![PathStateRecord {
            oid: [1; 20],
            first_parent: None,
            author_seconds: 1,
            author: Vec::new(),
            message: Vec::new(),
            root: PathStateNodeRef {
                layer: 0,
                index: 1024,
            },
        }],
        nodes,
    }
}

fn reference(encoded: &EncodedLayer, layer: &PathStateLayer) -> PathStateLayerRef {
    PathStateLayerRef {
        hash: blake3::hash(&encoded.bytes).to_hex().to_string(),
        path: "layer".to_owned(),
        base_ordinal: 0,
        commit_count: layer.records.len() as u32,
        node_count: layer.nodes.len() as u32,
        bytes: encoded.bytes.len() as u64,
        decoded_bytes: (encoded.decoded_bytes > encoded.bytes.len() as u64)
            .then_some(encoded.decoded_bytes),
        pages: encoded.pages.clone(),
    }
}

#[test]
fn repeated_raw_components_remain_shared_and_encoded_once() {
    let layer = fixture();
    let encoded = encode_layer(&layer).unwrap();
    let decoded = decode_layer(
        &encoded.bytes,
        &reference(&encoded, &layer),
        "layer",
        &mut paged::PageAudit::new(u64::MAX),
    )
    .unwrap();
    let name = layer.nodes[1].children.keys().next().unwrap();
    assert_eq!(
        (
            decoded == layer,
            encoded
                .bytes
                .windows(name.len())
                .filter(|bytes| *bytes == name.as_ref())
                .count(),
            Arc::ptr_eq(
                decoded.nodes[1].children.keys().next().unwrap(),
                decoded.nodes[1024].children.keys().next().unwrap()
            )
        ),
        (true, 1, true)
    );
}

#[test]
fn full_validation_rejects_trailing_unreferenced_bytes() {
    let layer = fixture();
    let mut encoded = encode_layer(&layer).unwrap();
    encoded.bytes.extend_from_slice(b"unreferenced");
    let reference = reference(&encoded, &layer);
    assert!(
        decode_layer(
            &encoded.bytes,
            &reference,
            "layer",
            &mut paged::PageAudit::new(u64::MAX)
        )
        .is_err()
    );
}

#[test]
fn stored_layers_reject_corruption_and_truncation() {
    let layer = fixture();
    let encoded = encode_layer(&layer).unwrap();
    let reference = reference(&encoded, &layer);
    for cut in [0, 13, encoded.bytes.len() - 1] {
        assert!(
            decode_layer(
                &encoded.bytes[..cut],
                &reference,
                "layer",
                &mut paged::PageAudit::new(u64::MAX)
            )
            .is_err()
        );
    }
    let mut damaged = encoded.bytes;
    damaged[20] ^= 1;
    assert!(
        decode_layer(
            &damaged,
            &reference,
            "layer",
            &mut paged::PageAudit::new(u64::MAX)
        )
        .is_err()
    );
}
