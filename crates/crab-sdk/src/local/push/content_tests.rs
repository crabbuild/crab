use super::*;
use bytes::Bytes;
use crab_storage::{Store, StoreLayout};
use crab_xet::hash::{MerkleHash, compute_data_hash};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

struct Fixture {
    origin: StoreLayout<Store>,
    candidate: crab_staging::push_plan::ExistingChunkCandidate,
    hash: MerkleHash,
    body: Bytes,
    encoded: Bytes,
}

async fn fixture() -> Fixture {
    let body = Bytes::from_static(b"verified reused chunk bytes");
    let hash = compute_data_hash(&body);
    let mut builder = crab_xet::xorb::builder::XorbBuilder::new();
    builder
        .push(
            &crab_xet::xorb::format::Chunk {
                hash,
                data: body.clone(),
            },
            crab_xet::xorb::builder::RunId(0),
        )
        .unwrap();
    let xorb = builder.finalize().unwrap().pop().unwrap();
    let origin = StoreLayout::new(
        Store::new(Arc::new(object_store::memory::InMemory::new())),
        "repository".to_owned(),
    );
    origin
        .store()
        .put(&origin.xorb_path(&xorb.hash), xorb.bytes.clone())
        .await
        .unwrap();
    Fixture {
        origin,
        candidate: crab_staging::push_plan::ExistingChunkCandidate {
            xorb_ref: crab_xet::xorb::format::XorbRef {
                xorb_hash: xorb.hash,
                chunk_index: 0,
                uncompressed_size: body.len() as u32,
            },
            placement_id: [0x11; 32],
            origin_proof_id: [0x22; 32],
        },
        hash,
        body,
        encoded: xorb.bytes,
    }
}

#[tokio::test]
async fn reused_chunks_share_verified_origin_bytes_within_preparation() {
    let fixture = fixture().await;
    let mut cache = std::collections::BTreeMap::new();
    let cancel = CancellationToken::new();
    let first = reused_chunk(
        &fixture.origin,
        &fixture.candidate,
        fixture.hash,
        fixture.body.len() as u64,
        &mut cache,
        &cancel,
    )
    .await
    .unwrap();
    fixture
        .origin
        .store()
        .delete(
            &fixture
                .origin
                .xorb_path(&fixture.candidate.xorb_ref.xorb_hash),
        )
        .await
        .unwrap();
    let second = reused_chunk(
        &fixture.origin,
        &fixture.candidate,
        fixture.hash,
        fixture.body.len() as u64,
        &mut cache,
        &cancel,
    )
    .await
    .unwrap();
    assert!(first == fixture.body && second == fixture.body);
}

#[tokio::test]
async fn corrupted_reused_payload_is_rejected() {
    use object_store::ObjectStoreExt as _;
    let fixture = fixture().await;
    let mut bytes = fixture.encoded.to_vec();
    bytes[0] ^= 1;
    fixture
        .origin
        .store()
        .inner()
        .put(
            &fixture
                .origin
                .xorb_path(&fixture.candidate.xorb_ref.xorb_hash),
            Bytes::from(bytes).into(),
        )
        .await
        .unwrap();
    let result = reused_chunk(
        &fixture.origin,
        &fixture.candidate,
        fixture.hash,
        fixture.body.len() as u64,
        &mut std::collections::BTreeMap::new(),
        &CancellationToken::new(),
    )
    .await;
    assert_eq!(result.unwrap_err().kind(), ErrorKind::Corruption);
}

#[tokio::test]
async fn reused_payload_does_not_reset_preparation_admission() {
    let fixture = fixture().await;
    let directory = tempfile::tempdir().unwrap();
    let client = crate::Client::builder()
        .direct_store(crate::DirectStoreOptions::filesystem(directory.path()).unwrap())
        .build()
        .unwrap();
    let options = crate::OperationOptions::default()
        .with_limits(crate::ReadLimits {
            max_storage_requests: 1,
            ..Default::default()
        })
        .unwrap();
    let cancel = CancellationToken::new();
    let store = client
        .0
        .admitted_store(fixture.origin.store(), &options, &cancel)
        .unwrap();
    let origin = StoreLayout::new(store, fixture.origin.repo_prefix().to_owned());
    origin
        .store()
        .head(&origin.xorb_path(&fixture.candidate.xorb_ref.xorb_hash))
        .await
        .unwrap();
    let result = reused_chunk(
        &origin,
        &fixture.candidate,
        fixture.hash,
        fixture.body.len() as u64,
        &mut std::collections::BTreeMap::new(),
        &cancel,
    )
    .await;
    client.close().await.unwrap();
    assert_eq!(result.unwrap_err().kind(), ErrorKind::LimitExceeded);
}
