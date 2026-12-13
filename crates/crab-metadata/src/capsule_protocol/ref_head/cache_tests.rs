use super::*;

fn cache() -> RefHeadCache {
    let heads = ["main", "other"].map(|name| {
        CapsuleRefHead::from_root(&format!("refs/heads/{name}"), "1".repeat(64), None, None)
            .unwrap()
    });
    RefHeadCache::capture(
        "2".repeat(64),
        &"1".repeat(64),
        &"1".repeat(64),
        heads.iter().map(|head| (head, Some("opaque"), None)),
    )
    .unwrap()
    .unwrap()
}

#[test]
fn cache_requires_one_complete_checked_compression_member() {
    let cache = cache();
    let mut checksum = cache.bytes.to_vec();
    let crc_offset = checksum.len() - 8;
    checksum[crc_offset] ^= 1;
    let mut member = cache.bytes.to_vec();
    member.extend_from_slice(&compress(b"[]").unwrap());
    let mut trailing = cache.bytes.to_vec();
    trailing.push(0);
    for (fault, bytes) in [
        ("checksum", checksum),
        ("truncated", cache.bytes[..cache.bytes.len() - 1].to_vec()),
        ("extra member", member),
        ("trailing bytes", trailing),
        ("retired plaintext", expand(&cache.bytes).unwrap()),
    ] {
        assert!(decode(&bytes).is_err(), "accepted {fault}");
    }
}

#[test]
fn cache_limits_decoded_bytes_before_parsing_compressed_input() {
    let encoded = compress(&vec![b' '; MAX_CACHE_BYTES + 1]).unwrap();
    assert!(encoded.len() < MAX_CACHE_BYTES);
    assert!(
        matches!(decode(&encoded), Err(MetadataError::CorruptObject { reason, .. })
        if reason.contains("decoded ref-head cache exceeds"))
    );
}

#[test]
fn cache_retains_canonical_records_across_valid_compression_encodings() {
    let cache = cache();
    let plain = expand(&cache.bytes).unwrap();
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    encoder.write_all(&plain).unwrap();
    let encoded = encoder.finish().unwrap();
    assert_eq!(
        serde_json::to_vec(&decode(&encoded).unwrap()).unwrap(),
        plain
    );
}

#[test]
fn cache_encoding_stops_at_whole_entries_within_the_byte_budget() {
    let heads = ["first", "second", "third"].map(|name| {
        CapsuleRefHead::from_root(&format!("refs/heads/{name}"), "1".repeat(64), None, None)
            .unwrap()
    });
    let token = "a".repeat(MAX_CACHE_BYTES / 3);
    let cache = RefHeadCache::capture(
        "2".repeat(64),
        &"1".repeat(64),
        &"1".repeat(64),
        heads.iter().map(|head| (head, Some(token.as_str()), None)),
    )
    .unwrap()
    .unwrap();
    let record = decode(&cache.bytes).unwrap();
    assert_eq!(
        (cache.bytes.len() <= MAX_CACHE_BYTES, record.4.len()),
        (true, 2)
    );
}

#[test]
fn cache_encoding_and_decoding_bound_entry_counts_independently_of_bytes() {
    let heads = (0..MAX_CACHE_HEADS + 1)
        .map(|index| {
            CapsuleRefHead::from_root(
                &format!("refs/heads/{index:06}"),
                "1".repeat(64),
                None,
                None,
            )
            .unwrap()
        })
        .collect::<Vec<_>>();
    let cache = RefHeadCache::capture(
        "2".repeat(64),
        &"1".repeat(64),
        &"1".repeat(64),
        heads.iter().map(|head| (head, Some("opaque"), None)),
    )
    .unwrap()
    .unwrap();
    let mut record = decode(&cache.bytes).unwrap();
    assert_eq!(record.4.len(), MAX_CACHE_HEADS);
    record.4.push(record.4.last().unwrap().clone());
    let bytes = serde_json::to_vec(&record).unwrap();
    assert!(
        matches!(decode(&compress(&bytes).unwrap()), Err(MetadataError::RefHeadCacheRecord { source }) if source.to_string().contains("entry limit"))
    );
}

#[test]
fn cache_rejects_relabelled_versions_and_unidentified_or_noncanonical_rows() {
    let heads = ["main", "other"].map(|name| {
        CapsuleRefHead::from_root(&format!("refs/heads/{name}"), "1".repeat(64), None, None)
            .unwrap()
    });
    let cache = RefHeadCache::capture(
        "2".repeat(64),
        &"1".repeat(64),
        &"1".repeat(64),
        heads.iter().map(|head| (head, Some("opaque"), None)),
    )
    .unwrap()
    .unwrap();
    for field in ["version", "head_version", "identity", "duplicate", "state"] {
        let mut value: serde_json::Value =
            serde_json::from_slice(&expand(&cache.bytes).unwrap()).unwrap();
        match field {
            "version" => value[0] = 2.into(),
            "head_version" => value[1] = 6.into(),
            "identity" => {
                value[4][0][3] = "".into();
                value[4][0][4] = "null".into();
            }
            "duplicate" => {
                let row = value[4][0].clone();
                value[4].as_array_mut().unwrap().push(row);
            }
            _ => {
                value[4][0][1]["peeled_oid"] = "3".repeat(40).into();
            }
        }
        assert!(
            decode(&compress(&serde_json::to_vec(&value).unwrap()).unwrap()).is_err(),
            "{field}"
        );
    }
}
