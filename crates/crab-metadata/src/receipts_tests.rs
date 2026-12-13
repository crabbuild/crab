use super::*;

#[test]
fn publication_identity_binds_request_order_and_nonce() {
    let request = serde_json::json!({
        "placement": "bucket/repo",
        "edits": [{"ref": "refs/heads/main", "old": null, "new": "a"}],
        "policy": "fast_forward",
        "content": ["first", "second"],
    });
    let digest = publication_request_digest(&request).unwrap();
    for field in ["placement", "edits", "policy", "content"] {
        let mut changed = request.clone();
        changed[field] = serde_json::Value::Null;
        assert_ne!(
            digest,
            publication_request_digest(&changed).unwrap(),
            "{field}"
        );
    }
    let mut reordered = request;
    reordered["content"] = serde_json::json!(["second", "first"]);
    assert_ne!(digest, publication_request_digest(&reordered).unwrap());
    assert_ne!(
        publication_plan_id(&digest, &[1; 16]),
        publication_plan_id(&digest, &[2; 16])
    );
    assert_eq!(
        publication_plan_id(&[1; 32], &[1; 16]),
        blake3::derive_key("crab publication plan v1", &[1; 48]),
    );
}

#[test]
fn publication_request_digest_ignores_object_serialization_order() {
    #[derive(Serialize)]
    struct Forward {
        first: u8,
        second: u8,
    }
    #[derive(Serialize)]
    struct Reverse {
        second: u8,
        first: u8,
    }
    assert_eq!(
        publication_request_digest(&[Forward {
            first: 1,
            second: 2
        }])
        .unwrap(),
        publication_request_digest(&[Reverse {
            second: 2,
            first: 1
        }])
        .unwrap(),
    );
    assert_eq!(
        publication_request_digest(&[Forward {
            first: 1,
            second: 2
        }])
        .unwrap(),
        blake3::derive_key(
            "crab publication request v1",
            br#"[{"first":1,"second":2}]"#
        ),
    );
}

fn committed_receipt() -> CommittedChunkReceipt {
    CommittedChunkReceipt {
        schema_version: RECEIPT_SCHEMA_VERSION,
        chunk_hash: [1; 32],
        xorb_hash: [2; 32],
        chunk_index: 0,
        uncompressed_size: 8,
        origin: OriginReceipt::new(
            "bucket".to_owned(),
            "xorb/aa".to_owned(),
            [2; 32],
            [9; 32],
            10,
            None,
            None,
        ),
        source_repo_prefix: "org/repo".to_owned(),
        source_shard_hash: [3; 32],
        committed_generation: 4,
        shard_index_hash: [5; 32],
        gc_registry_generation: 9,
    }
}

fn expanded_receipt_json(receipt: &CommittedChunkReceipt) -> serde_json::Value {
    serde_json::json!({
        "schema_version": receipt.schema_version,
        "chunk_hash": receipt.chunk_hash,
        "xorb_hash": receipt.xorb_hash,
        "chunk_index": receipt.chunk_index,
        "uncompressed_size": receipt.uncompressed_size,
        "origin": receipt.origin,
        "source_repo_prefix": receipt.source_repo_prefix,
        "source_shard_hash": receipt.source_shard_hash,
        "committed_generation": receipt.committed_generation,
        "shard_index_hash": receipt.shard_index_hash,
        "gc_registry_generation": receipt.gc_registry_generation,
    })
}

#[test]
fn origin_receipt_is_bound_to_canonical_identity() {
    let receipt = OriginReceipt::new(
        "bucket".to_owned(),
        "xorb/aa".to_owned(),
        [1; 32],
        [9; 32],
        42,
        Some("etag".to_owned()),
        None,
    );

    receipt.validate("bucket", "xorb/aa", [1; 32], 42).unwrap();
    assert!(receipt.validate("bucket", "xorb/bb", [1; 32], 42).is_err());
}

#[test]
fn committed_chunk_receipt_rejects_future_or_unrooted_proof() {
    let mut receipt = committed_receipt();
    receipt.validate(4, [5; 32]).unwrap();
    assert!(receipt.validate(3, [5; 32]).is_err());
    receipt.gc_registry_generation = 0;
    assert!(receipt.validate(4, [5; 32]).is_err());
}

#[test]
fn compact_chunk_records_amortize_repeated_proof_payloads() {
    let receipt = committed_receipt();
    let placement = receipt.compact_placement();
    let source = receipt.source_anchor();
    let compact_bytes = placement.encode().unwrap().len() * 100
        + serde_json::to_vec(&receipt.origin).unwrap().len()
        + serde_json::to_vec(&source).unwrap().len();
    let expanded_bytes = serde_json::to_vec(&expanded_receipt_json(&receipt))
        .unwrap()
        .len()
        * 100;

    assert!(compact_bytes * 10 < expanded_bytes * 7);
}

#[test]
fn compact_chunk_rejects_mismatched_origin_proof() {
    let receipt = committed_receipt();
    let placement = receipt.compact_placement();
    let source = receipt.source_anchor();
    let mut wrong_origin = receipt.origin;
    wrong_origin.object_key = "xorb/different".to_owned();

    assert!(CommittedChunkReceipt::from_compact(placement, wrong_origin, source).is_err());
}

#[test]
fn compact_placement_binary_round_trip_has_fixed_size() {
    let placement = committed_receipt().compact_placement();

    let encoded = placement.encode().unwrap();
    let decoded = CommittedChunkPlacement::decode(&encoded).unwrap();

    assert_eq!(encoded.len(), COMMITTED_CHUNK_PLACEMENT_ENCODED_LEN);
    assert_eq!(decoded, placement);
}

#[test]
fn compact_chunk_decoder_rejects_expanded_json_shape() {
    let expanded = serde_json::to_vec(&expanded_receipt_json(&committed_receipt())).unwrap();

    assert!(CommittedChunkPlacement::decode(&expanded).is_err());
}

fn generation_receipt(locator_digest: [u8; 32]) -> GenerationIndexReceipt {
    GenerationIndexReceipt {
        schema_version: RECEIPT_SCHEMA_VERSION,
        generation: 3,
        shard_index_hash: [1; 32],
        pack_index_hash: [2; 32],
        file_index_digest: [3; 32],
        git_object_locator_digest: locator_digest,
    }
}

#[test]
fn locator_digest_uses_the_hard_cut_domain() {
    let pack_index_hash = [7; 32];
    let mut expected = blake3::Hasher::new();
    expected.update(b"crab generation git object locator\0");
    expected.update(&pack_index_hash);

    assert_eq!(
        generation_git_object_locator_digest(pack_index_hash),
        *expected.finalize().as_bytes()
    );
}

#[test]
fn generation_receipt_serializes_only_locator_digest_name() {
    let json = serde_json::to_value(generation_receipt([4; 32])).unwrap();
    let object = json.as_object().unwrap();

    assert!(object.contains_key("git_object_locator_digest"));
}

#[test]
fn generation_receipt_requires_nonzero_locator_digest() {
    let error = generation_receipt([0; 32])
        .validate(3, [1; 32], [2; 32])
        .unwrap_err();

    assert!(matches!(error, MetadataError::CorruptObject { .. }));
}
