use std::sync::Arc;

use crab_types::pointer::Pointer;
use crab_xet::chunker::GearChunker;
use crab_xet::xorb::builder::{RunId, XorbBuilder};
use object_store::memory::InMemory;
use object_store::path::Path as ObjectPath;

use super::*;

#[tokio::test]
async fn upload_view_crab_objects_uses_view_local_global_prefix() {
    let store = Store::new(Arc::new(InMemory::new()));
    let repo_prefix = "org/repo/acl-views/v2/scope/view";
    let router = super::super::view_store_layout(&store, repo_prefix);
    let content = b"allowed bytes that stay behind a view-local pointer".to_vec();
    let file_hash = MerkleHash::from(*blake3::hash(&content).as_bytes());

    let mut chunker = GearChunker::new();
    let mut chunks = chunker.feed(&content);
    if let Some(last) = chunker.finalize() {
        chunks.push(last);
    }
    let chunk_hashes: Vec<MerkleHash> = chunks.iter().map(|chunk| chunk.hash).collect();
    let mut builder = XorbBuilder::new();
    for chunk in &chunks {
        builder.push(chunk, RunId(0)).unwrap();
    }
    let xorbs = builder.finalize().unwrap();
    let xorb_hash = xorbs[0].hash;
    let objects = ViewCrabObjects {
        files: vec![RepackedFile {
            file_hash,
            size: content.len() as u64,
            chunk_hashes,
        }],
        xorbs,
    };
    let uploaded = upload_view_crab_objects(&store, &router, objects)
        .await
        .unwrap();

    assert_eq!(uploaded.shard_hashes.len(), 1);
    assert_eq!(uploaded.catalog().files().len(), 1);
    assert_eq!(uploaded.catalog().shards().len(), 1);
    assert_eq!(uploaded.catalog().xorbs().len(), 1);
    assert!(
        store
            .head(&ObjectPath::from(format!(
                "{repo_prefix}/.crab/xorbs/{}/{}",
                &xorb_hash.hex()[..2],
                xorb_hash.hex()
            )))
            .await
            .is_ok()
    );
    assert!(matches!(
        store
            .head(&ObjectPath::from(format!(
                ".crab/xorbs/{}/{}",
                &xorb_hash.hex()[..2],
                xorb_hash.hex()
            )))
            .await,
        Err(crab_storage::StorageError::NotFound { .. })
    ));
    let pointer = Pointer {
        file_hash: file_hash.into(),
        size: content.len() as u64,
        shard_hint: None,
    };
    super::super::verify_crab_pointers_backed_by_uploaded_view(
        &store,
        &router,
        &uploaded.shard_hashes,
        &[pointer],
    )
    .await
    .unwrap();
}

#[test]
fn view_shard_partitions_preserve_file_and_xorb_coverage() {
    use crab_xet::xorb::format::Chunk;

    let first = Chunk::new(Bytes::from_static(b"partitioned view first"));
    let second = Chunk::new(Bytes::from_static(b"partitioned view second"));
    let mut builder = XorbBuilder::new();
    builder.push(&first, RunId(0)).unwrap();
    builder.push(&second, RunId(1)).unwrap();
    let xorbs = builder.finalize().unwrap();
    assert_eq!(xorbs.len(), 1, "fixture must share one xorb dependency");

    let files = vec![
        RepackedFile {
            file_hash: MerkleHash::from(*blake3::hash(&first.data).as_bytes()),
            size: first.data.len() as u64,
            chunk_hashes: vec![first.hash],
        },
        RepackedFile {
            file_hash: MerkleHash::from(*blake3::hash(&second.data).as_bytes()),
            size: second.data.len() as u64,
            chunk_hashes: vec![second.hash],
        },
    ];
    let placement = placement_map(&xorbs);
    let plan = build_view_shards_with_session(
        &files,
        &xorbs,
        &placement,
        PushShardSession::with_qualification_size_cap(1),
    )
    .unwrap();
    assert_eq!(plan.shards.len(), 2);
    for (bytes, _) in &plan.shards {
        let recipes = crab_xet::shard_parse::extract_file_recipes(&Bytes::from(bytes.clone()))
            .expect("each protected-view partition must be dependency closed");
        assert_eq!(recipes.len(), 1);
    }

    let objects = ViewCrabObjects { files, xorbs };
    let catalog = build_pointer_catalog(&objects, &plan).unwrap();
    assert_eq!(catalog.files().len(), 2);
    assert_eq!(catalog.shards().len(), 2);
    assert_eq!(catalog.xorbs().len(), 1);
    catalog
        .encode()
        .expect("partitioned catalog must retain complete dependencies");
}
