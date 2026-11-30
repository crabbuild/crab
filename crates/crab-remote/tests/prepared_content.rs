#![cfg(feature = "publication")]

use std::{collections::HashMap, sync::Arc};

use bytes::Bytes;
use crab_remote::prepare::{ContentArtifact, ContentFile, PreparedContent};
use crab_xet::{
    hash::MerkleHash,
    shard::{PushShardSession, file_info_from_placements, xorb_info_from_placements},
    xorb::{
        builder::{RunId, XorbBuilder},
        format::Chunk,
    },
};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn prepared_catalog_orders_multi_xorb_closures_by_protocol_identity() {
    let directory = tempfile::tempdir().unwrap();
    let mut artifacts = Vec::new();
    let mut chunks = Vec::new();
    let mut placements = HashMap::new();
    let mut dependencies = Vec::new();
    let mut expected = Vec::new();
    let mut file = Vec::new();
    for seed in 0..8_u8 {
        let data = Bytes::from(vec![seed; 17]);
        file.extend_from_slice(&data);
        let chunk = Chunk::new(data);
        chunks.push(chunk.hash);
        let mut builder = XorbBuilder::new();
        builder.push(&chunk, RunId(0)).unwrap();
        let xorb = builder.finalize().unwrap().pop().unwrap();
        expected.push(xorb.hash.hex());
        for placement in &xorb.placements {
            placements.insert(placement.chunk_hash, placement.clone());
        }
        dependencies.push(Arc::new(
            xorb_info_from_placements(xorb.hash, &xorb.placements).unwrap(),
        ));
        let path = directory.path().join(format!("xorb-{seed}"));
        std::fs::write(&path, &xorb.bytes).unwrap();
        artifacts.push(ContentArtifact::new(
            xorb.hash.into(),
            *blake3::hash(&xorb.bytes).as_bytes(),
            xorb.bytes.len() as u64,
            path,
        ));
    }
    let file_hash = MerkleHash::from(*blake3::hash(&file).as_bytes());
    let info = file_info_from_placements(file_hash, &chunks, &placements).unwrap();
    let mut session = PushShardSession::new();
    session.add_file_bundle(info, &dependencies).unwrap();
    let (shard, shard_hash) = session.finalize().unwrap().pop().unwrap();
    let shard_path = directory.path().join("shard");
    std::fs::write(&shard_path, &shard).unwrap();
    let content = PreparedContent::new(
        artifacts,
        vec![ContentArtifact::new(
            shard_hash.into(),
            *blake3::hash(&shard).as_bytes(),
            shard.len() as u64,
            shard_path,
        )],
        vec![ContentFile::new(
            file_hash.into(),
            file.len() as u64,
            shard_hash.into(),
        )],
        8 * 1024 * 1024,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    expected.sort_unstable();
    assert_eq!(
        content.pointer_catalog().shards()[&shard_hash.hex()].xorb_hashes(),
        expected,
    );
}
