use object_store::memory::InMemory;

use super::*;

/// A v2 index for `count` objects packed at 16-byte intervals.
fn synthetic_pack_index(count: u32, pack_checksum: [u8; 20]) -> (Vec<gix_hash::ObjectId>, Bytes) {
    let oids = (0..count)
        .map(|position| {
            let mut oid = [0; 20];
            oid[..4].copy_from_slice(&position.to_be_bytes());
            gix_hash::ObjectId::from(oid)
        })
        .collect::<Vec<_>>();
    let mut bytes = b"\xfftOc\0\0\0\x02".to_vec();
    for byte in 0..=u8::MAX {
        let objects = oids.iter().filter(|oid| oid.as_bytes()[0] <= byte).count() as u32;
        bytes.extend_from_slice(&objects.to_be_bytes());
    }
    for oid in &oids {
        bytes.extend_from_slice(oid.as_bytes());
    }
    for position in 0..count {
        bytes.extend_from_slice(&position.to_be_bytes());
    }
    for position in 0..count {
        bytes.extend_from_slice(&(12 + 16 * position).to_be_bytes());
    }
    bytes.extend_from_slice(&pack_checksum);
    let digest = Sha1::digest(&bytes);
    bytes.extend_from_slice(&digest);
    (oids, Bytes::from(bytes))
}

#[tokio::test]
async fn parsed_pack_index_retains_only_its_resident_bytes() {
    let count = 4_096;
    let checksum = [7; 20];
    let base = gix_hash::ObjectId::from([9; 20]);
    let (oids, index_bytes) = synthetic_pack_index(count, checksum);
    let mut kinds = vec![(gix_object::Kind::Blob, None); count as usize];
    kinds[1].1 = Some(base);
    let kind_bytes = crab_git::encode_pack_kind_metadata_with_external_deltas(
        gix_hash::ObjectId::from(checksum),
        &kinds,
    )
    .unwrap();
    let pack_id = MerkleHash::from_hex(&"33".repeat(32)).unwrap();
    let store = Store::new(Arc::new(InMemory::new()));
    store
        .put(&repo_pack_index_path("repository", &pack_id), index_bytes)
        .await
        .unwrap();
    store
        .put(
            &repo_pack_kind_metadata_path("repository", &pack_id),
            Bytes::from(kind_bytes),
        )
        .await
        .unwrap();
    let runtime = Arc::new(RemoteGitRuntime::default());
    let reader = RemoteGitReader::from_pinned(
        store,
        "repository",
        [GitPackInventoryEntry {
            pack_id,
            object_count: u64::from(count),
            pack_size: 12 + 16 * u64::from(count) + 20,
        }],
        ReaderLimits::default(),
        runtime.clone(),
        RepositoryIdentity::new("provider", "repository", 1).unwrap(),
        1,
    )
    .unwrap();
    let budget = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
    let index = reader
        .load_pack_index(pack_id, &budget, &CancellationToken::new())
        .await
        .unwrap();
    // Source and sidecar buffers are released; the cached index is the only
    // owner left, and it must hold what its cache entry charges.
    let used = runtime.resident.used();
    let decoded = index.external_delta_base(&oids[1]);
    runtime.shutdown().await;
    assert_eq!(
        (used, decoded),
        (
            index.resident_bytes() + crate::resident::OWNER_BYTES,
            Some(base)
        )
    );
}

#[test]
fn default_envelope_admits_the_largest_permitted_pack_index() {
    // Beyond its fixed tables, a v2 index stores at least an object ID, CRC
    // and 32-bit offset for each object.
    let source = ReaderLimits::default().max_pack_index_bytes;
    let objects = (source - crab_git::max_pack_index_size(0).unwrap()) / 28;
    let sidecar = Bytes::from(vec![
        0;
        crab_git::pack_kind_metadata_size(objects).unwrap()
            as usize
    ]);
    let inventory = GitPackInventoryEntry {
        pack_id: MerkleHash::from_hex(&"44".repeat(32)).unwrap(),
        object_count: objects,
        pack_size: u64::MAX,
    };
    // Sidecar admission covers its maximum until the response reveals its size.
    let fetch_peak = source + crab_git::max_pack_kind_metadata_size(objects).unwrap();
    let parse_peak = source
        + sidecar.len() as u64
        + pack_index_allocation(inventory, Some(&sidecar)).unwrap() as u64;
    let envelope = RemoteGitRuntime::default().resident.maximum() as u64;
    assert!(
        fetch_peak.max(parse_peak) <= envelope,
        "fetch {fetch_peak}, parse {parse_peak}, envelope {envelope}"
    );
}
