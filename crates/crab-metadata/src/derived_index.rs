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
            Ok((existing, _)) if existing == bytes => return Ok(()),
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
        match store.update(path, bytes.clone(), etag).await {
            Ok(_) => {
                let (stored, _) = store
                    .get_with_etag_bounded(path, bytes.len() as u64)
                    .await?;
                if stored != bytes {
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
    use std::sync::{Arc, Mutex};

    use crab_storage::{ImmutableWriteVerification, StorageReadKind, Store};
    use object_store::{memory::InMemory, path::Path};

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
}
