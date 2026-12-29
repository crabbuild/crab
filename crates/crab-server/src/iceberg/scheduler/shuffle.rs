//! Private map objects share the staging sweeper's grace period. A fresh
//! object per write keeps a late mapper from overwriting a winning receipt.
use super::*;
use crate::cells::repository::iceberg_query::{Block, Outcome, Spill};
use crate::iceberg::storage_failure;

fn key(repo: &Repository, request: Uuid, id: Uuid) -> object_store::path::Path {
    repo.layout
        .table_upload_prefix()
        .join("shuffle-v1")
        .join(request.simple().to_string())
        .join(id.simple().to_string())
}

pub(in crate::iceberg) async fn store(
    repo: &Repository,
    request: Uuid,
    buckets: &[&[u8]],
) -> Result<Spill, CatalogError> {
    let id = Uuid::now_v7();
    let mut bytes = Vec::with_capacity(buckets.iter().map(|b| b.len()).sum());
    let blocks = buckets
        .iter()
        .map(|block| {
            bytes.extend_from_slice(block);
            Block {
                len: block.len(),
                digest: *blake3::hash(block).as_bytes(),
            }
        })
        .collect();
    repo.store
        .put_if_absent_verified(&key(repo, request, id), bytes.into())
        .await
        .map_err(storage_failure)?;
    Ok(Spill::Map { id, blocks })
}

pub(in crate::iceberg) async fn store_reduced(
    repo: &Repository,
    request: Uuid,
    bytes: Vec<u8>,
) -> Result<(Uuid, Block), CatalogError> {
    let id = Uuid::now_v7();
    let block = Block {
        len: bytes.len(),
        digest: *blake3::hash(&bytes).as_bytes(),
    };
    repo.store
        .put_if_absent_verified(&key(repo, request, id), bytes.into())
        .await
        .map_err(storage_failure)?;
    Ok((id, block))
}

pub(in crate::iceberg) async fn read(
    repo: &Repository,
    request: Uuid,
    id: Uuid,
    offset: u64,
    block: &Block,
) -> Result<bytes::Bytes, CatalogError> {
    let bytes = repo
        .store
        .range_get(&key(repo, request, id), offset..offset + block.len as u64)
        .await
        .map_err(storage_failure)?;
    if bytes.len() != block.len || blake3::hash(&bytes).as_bytes() != &block.digest {
        return Err(CatalogError::Internal(
            "Invalid Iceberg shuffle block".into(),
        ));
    }
    Ok(bytes)
}

pub(in crate::iceberg) async fn reclaim(
    repo: &Repository,
    request: Uuid,
    outcome: Outcome,
) -> Outcome {
    let ids = match outcome {
        Outcome::ReleaseReader(reader, ids) => {
            crate::iceberg::query::retention::release(repo, reader).await;
            ids
        }
        Outcome::Reclaim(ids) => ids,
        other => return other,
    };
    // The release already committed. An ambiguous PUT, a lost release reply
    // or a failed DELETE leaves an orphan for the staging sweeper.
    use futures_util::StreamExt;
    futures_util::stream::iter(ids)
        .for_each_concurrent(8, |id| async move {
            let path = key(repo, request, id);
            if !matches!(
                timeout(Duration::from_secs(2), repo.store.delete(&path)).await,
                Ok(Ok(()))
            ) {
                tracing::warn!(%request, %id, "Iceberg shuffle cleanup deferred");
            }
        })
        .await;
    Outcome::Accepted
}
