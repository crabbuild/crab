//! Object-store decorators shared by storage-backed crate tests.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::stream::BoxStream;
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    PutMultipartOptions, PutOptions, PutPayload, PutResult,
};

/// Delays every read so tests can observe how many reads overlap.
pub(crate) struct DelayedGetStore {
    inner: Arc<InMemory>,
    active_gets: AtomicUsize,
    max_active_gets: AtomicUsize,
}

impl DelayedGetStore {
    pub(crate) fn new(inner: Arc<InMemory>) -> Self {
        Self {
            inner,
            active_gets: AtomicUsize::new(0),
            max_active_gets: AtomicUsize::new(0),
        }
    }

    /// Return the most reads that were in flight at once.
    pub(crate) fn max_active_gets(&self) -> usize {
        self.max_active_gets.load(Ordering::Acquire)
    }
}

impl fmt::Debug for DelayedGetStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("DelayedGetStore")
    }
}

impl fmt::Display for DelayedGetStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("DelayedGetStore")
    }
}

#[async_trait::async_trait]
impl ObjectStore for DelayedGetStore {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        options: PutOptions,
    ) -> object_store::Result<PutResult> {
        self.inner.put_opts(location, payload, options).await
    }

    async fn put_multipart_opts(
        &self,
        location: &Path,
        options: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(location, options).await
    }

    async fn get_opts(
        &self,
        location: &Path,
        options: GetOptions,
    ) -> object_store::Result<GetResult> {
        let active = self.active_gets.fetch_add(1, Ordering::AcqRel) + 1;
        self.max_active_gets.fetch_max(active, Ordering::AcqRel);
        tokio::time::sleep(Duration::from_millis(10)).await;
        let result = self.inner.get_opts(location, options).await;
        self.active_gets.fetch_sub(1, Ordering::AcqRel);
        result
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, object_store::Result<Path>>,
    ) -> BoxStream<'static, object_store::Result<Path>> {
        self.inner.delete_stream(locations)
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> object_store::Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &Path,
        to: &Path,
        options: CopyOptions,
    ) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}
