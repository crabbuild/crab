//! Delegated LFS data transfers. Ref updates always use Git receive.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::TryStreamExt;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const TTL: Duration = Duration::from_mins(5);
pub(super) const MIN_SIZE: u64 = 1 << 20;

pub(crate) struct Transfers {
    signer: Arc<dyn object_store::signer::Signer>,
    pub(super) origin: crab_storage::Store,
}

impl Transfers {
    pub(crate) fn new(
        bucket: &str,
        region: Option<&str>,
        public: &url::Url,
    ) -> crab_storage::Result<Self> {
        Ok(Self {
            signer: crab_storage::provider_store::build_static_env_s3_signer(
                bucket, region, public,
            )?,
            origin: crab_storage::provider_store::build_s3_transfer_store(bucket, region)?,
        })
    }

    pub(super) fn for_repository<'a>(
        server: &'a Server,
        entry: &Repository,
        principal: &Principal,
    ) -> Option<&'a Self> {
        // Billed repositories retain the server's GC lease through the final
        // byte. A delegated transfer has no server-observable disconnect.
        let transfers = server.lfs_transfers.as_ref()?;
        principal.personal_token()?;
        if server.billing.is_some() && entry.owning_organization().is_some() {
            return None;
        }
        // The copy client must address the same physical target as the
        // repository. A scoped read route cannot establish this binding.
        let prefix = object_store::path::Path::from(entry.config.prefix.as_str());
        let target = transfers.origin.target_identity()?;
        (entry.store.read_prefix_target_identity(&prefix) == Some(target)).then_some(transfers)
    }

    pub(super) async fn verify_download(
        &self,
        lfs: &LfsObjectStore,
        pointer: &LfsPointer,
    ) -> crab_lfs::Result<()> {
        let path = lfs.object_path_for(&pointer.oid);
        if self
            .origin
            .s3_sha256_proof(&path, &pointer.oid, pointer.size)
            .await
            .is_some()
        {
            return Ok(());
        }
        lfs.verify_size(&pointer.oid, pointer.size).await
    }
}

fn action(url: url::Url) -> Result<serde_json::Value> {
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return Err(Error::Request(
            "Direct LFS requires an HTTPS storage endpoint",
        ));
    }
    Ok(json!({"href":url.as_str(),"expires_in":TTL.as_secs()}))
}

pub(super) async fn download(
    transfers: &Transfers,
    entry: &Repository,
    pointer: &LfsPointer,
) -> Result<serde_json::Value> {
    let path = LfsObjectStore::object_path_for_prefix(&entry.config.prefix, &pointer.oid);
    action(
        transfers
            .signer
            .signed_url(Method::GET, &path, TTL)
            .await
            .map_err(Error::Signing)?,
    )
}

pub(super) struct Incoming {
    prefix: object_store::path::Path,
    _cleanup: tokio_util::sync::DropGuard,
}

impl Incoming {
    pub(super) async fn begin(
        transfers: &Transfers,
        server: &Server,
        entry: &Repository,
        pointer: &LfsPointer,
        id: Uuid,
    ) -> Result<(Self, serde_json::Value)> {
        let root = server.catalog().ok_or(Error::NotFound)?;
        let prefix = root.root().path(&format!(
            ".crab/http-server/v1/lfs-staging/{}/{id}",
            entry.id
        ));
        let store = entry.store.clone();
        let key = LfsObjectStore::object_path_for_prefix(prefix.as_ref(), &pointer.oid);
        let checksum = STANDARD
            .encode(pointer.oid)
            .parse()
            .map_err(|_| Error::Request("Invalid LFS checksum"))?;
        let options = object_store::signer::SignedUrlOptions::new()
            .with_signed_header(
                header::IF_NONE_MATCH,
                axum::http::HeaderValue::from_static("*"),
            )
            .with_signed_header(
                header::HeaderName::from_static("x-amz-checksum-sha256"),
                checksum,
            );
        let url = transfers
            .signer
            .signed_url_opts(Method::PUT, &key, TTL, &options)
            .await
            .map_err(Error::Signing)?;
        let upload = action(url)?;
        // The guard follows the staged object into the tracked publisher.
        // Disconnecting the caller must never race cleanup against a copy.
        let done = CancellationToken::new();
        let cleanup = done.clone().drop_guard();
        server.receives.spawn(async move {
            done.cancelled().await;
            match store.delete(&key).await {
                Ok(()) | Err(crab_storage::StorageError::NotFound { .. }) => {}
                Err(error) => tracing::warn!(%error, "could not retire staged LFS upload"),
            }
        });
        Ok((
            Self {
                prefix,
                _cleanup: cleanup,
            },
            upload,
        ))
    }

    pub(super) async fn publish(&self, lfs: &LfsObjectStore, pointer: &LfsPointer) -> Result<()> {
        // Only a create-only PUT is delegated. Verify the private staging
        // object before copying, and bind receipts to the destination itself.
        let staged = LfsObjectStore::new(lfs.store().clone(), self.prefix.as_ref());
        let from = staged.object_path_for(&pointer.oid);
        if staged
            .store()
            .s3_sha256_proof(&from, &pointer.oid, pointer.size)
            .await
            .is_none()
        {
            staged.verify_origin(&pointer.oid, pointer.size).await?;
        }
        let to = lfs.object_path_for(&pointer.oid);
        match lfs.store().copy_if_not_exists(&from, &to).await {
            Ok(()) => lfs.verify_copy(&pointer.oid, pointer.size).await?,
            Err(crab_storage::StorageError::StateConflict { .. }) => {
                // Reuse a valid concurrent upload without opening the source.
                // A corrupt destination needs the ordinary hash-before-commit repair.
                let source = futures_util::stream::once(async {
                    staged
                        .store()
                        .get_stream(&from, None)
                        .await
                        .map(|(_, _, bytes)| bytes)
                })
                .try_flatten()
                .map_err(LfsError::from);
                lfs.put_byte_stream_with_size(&pointer.oid, pointer.size, source)
                    .await?;
            }
            Err(error) => return Err(LfsError::from(error).into()),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Bytes;
    use sha2::{Digest, Sha256};

    #[tokio::test]
    async fn promotion_checks_staged_bytes_before_creating_the_canonical_object() {
        let server = crate::tests::server::fixture().await;
        let repo = server
            .repositories
            .get(&("team".into(), "repo".into()))
            .unwrap();
        let lfs = LfsObjectStore::new(repo.store.clone(), &repo.config.prefix);
        let incoming = Incoming {
            prefix: "test-stage".into(),
            _cleanup: CancellationToken::new().drop_guard(),
        };
        let pointer = LfsPointer {
            oid: Sha256::digest(b"hello").into(),
            size: 5,
            extensions: Vec::new(),
        };
        let key = LfsObjectStore::object_path_for_prefix(incoming.prefix.as_ref(), &pointer.oid);
        repo.store
            .put(&key, Bytes::from_static(b"wrong"))
            .await
            .unwrap();
        assert!(incoming.publish(&lfs, &pointer).await.is_err());
        assert!(matches!(
            repo.store.head(&lfs.object_path_for(&pointer.oid)).await,
            Err(crab_storage::StorageError::NotFound { .. })
        ));
        repo.store
            .put_overwrite(&key, Bytes::from_static(b"hello"))
            .await
            .unwrap();
        incoming.publish(&lfs, &pointer).await.unwrap();
        incoming.publish(&lfs, &pointer).await.unwrap();
        repo.store
            .put_overwrite(
                &lfs.object_path_for(&pointer.oid),
                Bytes::from_static(b"wrong"),
            )
            .await
            .unwrap();
        incoming.publish(&lfs, &pointer).await.unwrap();
        lfs.verify_origin(&pointer.oid, pointer.size).await.unwrap();
        server.shutdown_runtimes().await.unwrap();
    }
}
