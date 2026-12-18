//! Delegated LFS data transfers. Ref updates always use Git receive.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const TTL: Duration = Duration::from_mins(5);
pub(super) const MIN_SIZE: u64 = 1 << 20;

pub(super) fn enabled(server: &Server, entry: &Repository, principal: &Principal) -> bool {
    // Billed repositories retain the server's GC lease through the final
    // byte. A delegated transfer has no server-observable disconnect.
    server.lfs_signer.is_some()
        && principal.personal_token().is_some()
        && (server.billing.is_none() || entry.owning_organization().is_none())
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
    server: &Server,
    entry: &Repository,
    pointer: &LfsPointer,
) -> Result<serde_json::Value> {
    let path = LfsObjectStore::object_path_for_prefix(&entry.config.prefix, &pointer.oid);
    let signer = server.lfs_signer.as_ref().ok_or(Error::NotFound)?;
    action(
        signer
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
        let signer = server.lfs_signer.as_ref().ok_or(Error::NotFound)?;
        let url = signer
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
        staged.verify_origin(&pointer.oid, pointer.size).await?;
        let from = staged.object_path_for(&pointer.oid);
        let to = lfs.object_path_for(&pointer.oid);
        match lfs.store().copy_if_not_exists(&from, &to).await {
            Ok(()) | Err(crab_storage::StorageError::StateConflict { .. }) => {}
            Err(error) => return Err(LfsError::from(error).into()),
        }
        lfs.verify_size(&pointer.oid, pointer.size).await?;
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
        server.shutdown_runtimes().await.unwrap();
    }
}
