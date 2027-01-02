//! Isolate Cellule's storage probe on custom S3 endpoints.

use std::{fmt, sync::Arc};

use cellule::bucket::Bucket;
use cellule_object_store::{
    GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    PutMultipartOptions, PutOptions, PutPayload, PutResult, Result, path::Path,
};
use futures_util::stream::BoxStream;

type Client = Arc<dyn ObjectStore>;

pub(super) fn isolate(
    bucket: &mut Bucket,
    open: impl Fn() -> Result<Client> + Send + Sync + 'static,
) {
    bucket.cas_store = Arc::new(ProbeTransport {
        shared: Arc::clone(&bucket.cas_store),
        prefix: format!("{}probe/", bucket.prefix),
        open: Box::new(open),
    });
}

struct ProbeTransport {
    shared: Client,
    prefix: String,
    open: Box<dyn Fn() -> Result<Client> + Send + Sync>,
}

impl fmt::Debug for ProbeTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProbeTransport")
    }
}

impl fmt::Display for ProbeTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.shared, f)
    }
}

#[async_trait::async_trait]
impl ObjectStore for ProbeTransport {
    async fn put_opts(
        &self,
        key: &Path,
        payload: PutPayload,
        opts: PutOptions,
    ) -> Result<PutResult> {
        // MinIO can close the connection after the intentional duplicate create.
        // Use a fresh pool for each probe step, never retry an ambiguous CAS.
        if key.as_ref().starts_with(&self.prefix) {
            return (self.open)()?.put_opts(key, payload, opts).await;
        }
        self.shared.put_opts(key, payload, opts).await
    }

    async fn put_multipart_opts(
        &self,
        key: &Path,
        opts: PutMultipartOptions,
    ) -> Result<Box<dyn MultipartUpload>> {
        self.shared.put_multipart_opts(key, opts).await
    }

    async fn get_opts(&self, key: &Path, opts: GetOptions) -> Result<GetResult> {
        self.shared.get_opts(key, opts).await
    }

    async fn delete(&self, key: &Path) -> Result<()> {
        self.shared.delete(key).await
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        self.shared.list(prefix)
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult> {
        self.shared.list_with_delimiter(prefix).await
    }

    async fn copy(&self, from: &Path, to: &Path) -> Result<()> {
        self.shared.copy(from, to).await
    }

    async fn copy_if_not_exists(&self, from: &Path, to: &Path) -> Result<()> {
        self.shared.copy_if_not_exists(from, to).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[tokio::test]
    async fn only_probe_writes_open_a_client_per_step() {
        let directory = tempfile::tempdir().unwrap();
        let mut bucket = Bucket::open_dev(&directory.path().join("store.sqlite")).unwrap();
        let opened = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&opened);
        let client = Arc::clone(&bucket.cas_store);
        isolate(&mut bucket, move || {
            count.fetch_add(1, Ordering::Relaxed);
            Ok(Arc::clone(&client))
        });

        let domain = cellule::sdk::ExecutionDomain::new(tokio::runtime::Handle::current());
        let probe = domain.run(bucket.probe_cas()).await;
        let probe_clients = opened.load(Ordering::Relaxed);
        let write = domain
            .run(bucket.put_cas("cells/probe/state", vec![1], None))
            .await;
        domain.shutdown().await;
        probe.unwrap().unwrap();
        assert_eq!(probe_clients, 4);
        assert!(write.unwrap().unwrap().is_some());
        assert_eq!(opened.load(Ordering::Relaxed), 4);
    }
}
