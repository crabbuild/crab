use bytes::Bytes;
use crab_storage::{ETag, ImmutableWriteVerification, StorageError, Store};
use object_store::path::Path;

use crate::{error::Result, validation::corrupt_object};

// Derived indexes can be rebuilt after corruption. Verify the replacement's
// content identity, then condition any repair on the exact corrupt version;
// neither object existence nor an unconditional overwrite proves correctness.
pub(crate) async fn upload(store: &Store, path: &Path, hash: &str, bytes: &[u8]) -> Result<()> {
    if blake3::hash(bytes).to_hex().as_str() != hash {
        return Err(corrupt_object(
            path.as_ref(),
            "derived index write does not match its content identity",
        ));
    }
    let bytes = Bytes::copy_from_slice(bytes);
    write_proven(store, path, &bytes).await?;
    // Readers go from one page to the next, so each page that they have to get from the
    // origin adds a round trip to the first answer.
    store.retain_local_blocks(path, &bytes).await;
    Ok(())
}

/// Return once the origin is known to hold exactly `bytes` at `path`.
async fn write_proven(store: &Store, path: &Path, bytes: &Bytes) -> Result<()> {
    for attempt in 0..3 {
        match store.create_strict(path, bytes.clone()).await {
            // The provider's request checksum proved this create, as for every
            // verified immutable put. Other providers prove it by readback.
            Ok(())
                if store.immutable_write_verification()
                    == ImmutableWriteVerification::Sha256Checksum =>
            {
                return Ok(());
            }
            Ok(()) | Err(StorageError::StateConflict { .. }) => {}
            Err(error) => return Err(error.into()),
        }
        let etag = match store.get_with_etag_bounded(path, bytes.len() as u64).await {
            Ok((existing, _)) if existing == *bytes => return Ok(()),
            Ok((_, etag)) => etag,
            Err(StorageError::NotFound { .. }) if attempt < 2 => continue,
            Err(error @ StorageError::CorruptObject { .. }) => {
                let meta = store.head(path).await?;
                if meta.size <= bytes.len() as u64 {
                    return Err(error.into());
                }
                ETag {
                    e_tag: meta.e_tag,
                    version: meta.version,
                }
            }
            Err(error) => return Err(error.into()),
        };
        let repaired = store.update(path, bytes.clone(), etag).await;
        // Copies can stem from the corrupt body, and new ones never replace them. An update
        // that fails can still have reached the origin.
        store.drop_local_blocks(path, &(0..bytes.len() as u64));
        match repaired {
            Ok(_) => {
                let (stored, _) = store
                    .get_with_etag_bounded(path, bytes.len() as u64)
                    .await?;
                if stored != *bytes {
                    return Err(corrupt_object(
                        path.as_ref(),
                        "derived index repair readback mismatch",
                    ));
                }
                return Ok(());
            }
            Err(StorageError::StateConflict { .. }) if attempt < 2 => {}
            Err(error) => return Err(error.into()),
        }
    }
    Err(corrupt_object(
        path.as_ref(),
        "derived index repair exhausted its conflict budget",
    ))
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    use crab_storage::{
        ImmutableWriteVerification, LocalBlocks, StorageReadKind, Store,
        test_support::CountingObjectStore,
    };
    use object_store::{ObjectStoreExt as _, memory::InMemory, path::Path};

    async fn reads_for_new_upload(
        verification: ImmutableWriteVerification,
    ) -> Vec<StorageReadKind> {
        let observed = Arc::new(Mutex::new(Vec::new()));
        let observer = Arc::clone(&observed);
        let store = Store::new(Arc::new(InMemory::new()))
            .with_immutable_write_verification(verification)
            .with_read_request_observer(Arc::new(move |kind| {
                observer.lock().expect("observer lock").push(kind);
            }));
        let bytes = b"derived index layer";
        let hash = blake3::hash(bytes).to_hex();
        super::upload(&store, &Path::from("layers/new"), hash.as_str(), bytes)
            .await
            .unwrap();
        observed.lock().expect("observer lock").clone()
    }

    #[tokio::test]
    async fn only_unqualified_providers_read_back_a_new_upload() {
        assert_eq!(
            (
                reads_for_new_upload(ImmutableWriteVerification::Sha256Checksum).await,
                reads_for_new_upload(ImmutableWriteVerification::ReadbackRequired).await,
            ),
            (Vec::new(), vec![StorageReadKind::Get])
        );
    }

    /// The origin has a corrupt index at `path`, and the store has a copy of it.
    async fn corrupted(path: &Path) -> (Arc<CountingObjectStore>, Store) {
        let origin = Arc::new(CountingObjectStore::new(Arc::new(InMemory::new())));
        let blocks = LocalBlocks::new(tempfile::tempfile().unwrap(), 1 << 20);
        let store = Store::new(origin.clone())
            .with_target_identity([3; 32])
            .with_local_blocks(blocks);
        origin.put(path, vec![0_u8; 19].into()).await.unwrap();
        store.range_get_immutable(path, 8..13).await.unwrap();
        (origin, store)
    }

    async fn repair(store: &Store, path: &Path) -> super::Result<()> {
        let bytes = b"derived index layer";
        let hash = blake3::hash(bytes).to_hex();
        super::upload(store, path, hash.as_str(), bytes).await
    }

    #[tokio::test]
    async fn an_uploaded_index_is_read_from_its_copy() {
        let path = Path::from("layers/new");
        let (origin, store) = corrupted(&path).await;
        repair(&store, &path).await.unwrap();
        origin.delete(&path).await.unwrap();
        let page = store.range_get_immutable(&path, 8..13).await;
        assert_eq!(page.unwrap(), "index");
    }

    #[tokio::test(start_paused = true)]
    async fn a_repair_without_proof_leaves_no_copy_of_the_corrupt_index() {
        let path = Path::from("layers/new");
        let (origin, store) = corrupted(&path).await;
        // The upload reads the corrupt body before it writes, and the new one afterwards.
        let (reads, written) = (AtomicUsize::new(0), (origin.clone(), path.clone()));
        let writer = store.clone().with_read_request_observer(Arc::new(move |_| {
            if reads.fetch_add(1, Ordering::Relaxed) == 1 {
                written.0.block_body_reads_for(&written.1);
            }
        }));
        let repaired = repair(&writer, &path).await;
        origin.unblock_body_reads_for(&path);
        let page = store.range_get_immutable(&path, 8..13).await;
        assert_eq!((repaired.is_err(), page.unwrap()), (true, "index".into()));
    }
}
