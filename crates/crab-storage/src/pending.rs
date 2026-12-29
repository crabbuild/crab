//! Reads of immutable bodies that a durable log accepted and the origin may lack.

use std::{fmt, sync::Arc};

use bytes::Bytes;
use futures_util::{FutureExt, StreamExt, TryStreamExt, stream::BoxStream};
use object_store::{
    CopyOptions, GetOptions, GetResult, GetResultPayload, ListResult, MultipartUpload, ObjectMeta,
    ObjectStore, ObjectStoreExt, PutMultipartOptions, PutOptions, PutPayload, PutResult,
    memory::InMemory, path::Path,
};

use crate::{Result, Store, StoreLayout, map_object_store_error};

/// Bodies that a durable log accepted, served from memory.
///
/// Insert only content-addressed bytes that the log still retains. The origin may
/// only ever store them inside a larger object. Whoever names one by its own path
/// therefore keeps the set. Clones share it, and only clones are equal.
///
/// A read of a complete body shares its memory. A ranged read returns a copy, so
/// that a cache can keep the part for longer than anyone needs the body.
#[derive(Clone, Default)]
pub struct PendingObjects(Arc<InMemory>);

impl PartialEq for PendingObjects {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for PendingObjects {}

impl fmt::Debug for PendingObjects {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PendingObjects")
    }
}

impl PendingObjects {
    /// Serve `bytes` at `path` before any origin read.
    pub async fn insert(&self, path: &Path, bytes: Bytes) -> Result<()> {
        self.0
            .put(path, bytes.into())
            .await
            .map(drop)
            .map_err(|error| map_object_store_error(error, path.as_ref()))
    }

    /// Whether a read of `path` must stay on the overlay. Memory reads never
    /// suspend, and an unexpected answer only gives up the signed fast path.
    pub(crate) fn may_hold(&self, path: &Path) -> bool {
        !matches!(
            self.0.head(path).now_or_never(),
            Some(Err(object_store::Error::NotFound { .. }))
        )
    }
}

impl Store {
    /// Read `pending` bodies before the origin. Writes, listings, deletes and
    /// HEAD requests keep describing the origin alone.
    #[must_use]
    pub fn with_pending_objects(mut self, pending: PendingObjects) -> Self {
        if self.pending.as_ref() == Some(&pending) {
            return self;
        }
        // Signed requests skip `inner`. They stay available for paths that
        // `pending` does not hold, unlike under admission or observation.
        let read_wrapped = self.read_wrapped;
        self = self.wrap_reads(|inner| {
            Arc::new(PendingStore {
                inner,
                pending: Arc::clone(&pending.0),
            })
        });
        self.read_wrapped = read_wrapped;
        self.pending = Some(pending);
        self
    }

    /// Bodies that this store reads before the origin, if any.
    #[must_use]
    pub fn pending_objects(&self) -> Option<&PendingObjects> {
        self.pending.as_ref()
    }
}

impl StoreLayout<Store> {
    /// Read `pending` bodies before this layout's origin.
    #[must_use]
    pub fn with_pending_objects(&self, pending: &PendingObjects) -> Self {
        Self::with_global_prefix(
            self.store().clone().with_pending_objects(pending.clone()),
            self.repo_prefix().to_owned(),
            self.global_prefix().to_owned(),
        )
    }
}

/// Copy a part, because a slice of it would keep the complete body in memory.
fn detached(part: GetResult) -> GetResult {
    let payload = match part.payload {
        GetResultPayload::Stream(chunks) => {
            let copies = chunks.map_ok(|chunk| Bytes::copy_from_slice(&chunk));
            GetResultPayload::Stream(copies.boxed())
        }
        payload => payload,
    };
    GetResult { payload, ..part }
}

struct PendingStore {
    inner: Arc<dyn ObjectStore>,
    pending: Arc<InMemory>,
}

impl fmt::Debug for PendingStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PendingStore")
    }
}

impl fmt::Display for PendingStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PendingStore({})", self.inner)
    }
}

#[async_trait::async_trait]
impl ObjectStore for PendingStore {
    async fn get_opts(&self, path: &Path, options: GetOptions) -> object_store::Result<GetResult> {
        // A HEAD answers whether the origin holds the object. Publishers use
        // it to skip an upload, so a pending body must not satisfy it.
        if !options.head {
            match self.pending.get_opts(path, options.clone()).await {
                Err(object_store::Error::NotFound { .. }) => {}
                Ok(part) if options.range.is_some() => return Ok(detached(part)),
                result => return result,
            }
        }
        self.inner.get_opts(path, options).await
    }

    async fn put_opts(
        &self,
        path: &Path,
        payload: PutPayload,
        options: PutOptions,
    ) -> object_store::Result<PutResult> {
        self.inner.put_opts(path, payload, options).await
    }

    async fn put_multipart_opts(
        &self,
        path: &Path,
        options: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(path, options).await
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

    fn list_with_offset(
        &self,
        prefix: Option<&Path>,
        offset: &Path,
    ) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        self.inner.list_with_offset(prefix, offset)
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

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::*;
    use crate::StorageError;

    #[tokio::test]
    async fn pending_bodies_serve_reads_without_claiming_an_origin_object() {
        let origin = Store::new(Arc::new(InMemory::new()));
        let pending = PendingObjects::default();
        let store = origin.clone().with_pending_objects(pending.clone());
        let path = Path::from("repo/v2/capsules/leaf");
        let body = Bytes::from_static(b"accepted leaf");
        pending.insert(&path, body.clone()).await.unwrap();

        assert_eq!(store.get_with_etag(&path).await.unwrap().0, body);
        assert_eq!(store.range_get(&path, 9..13).await.unwrap(), &b"leaf"[..]);
        assert!(matches!(
            store.head(&path).await,
            Err(StorageError::NotFound { .. })
        ));
        let root = Path::from("repo");
        assert!(store.list_prefix(&root).await.unwrap().is_empty());

        assert!(store.put_if_absent(&path, body.clone()).await.unwrap());
        assert_eq!(origin.get_with_etag(&path).await.unwrap().0, body);
    }

    #[tokio::test]
    async fn a_kept_part_does_not_keep_its_pending_body() {
        let pending = PendingObjects::default();
        let store = Store::new(Arc::new(InMemory::new())).with_pending_objects(pending.clone());
        let path = Path::from("repo/v2/capsules/leaf");
        let body = Arc::<[u8]>::from(&b"accepted leaf"[..]);
        let leaf = Bytes::from_owner(Arc::clone(&body));
        pending.insert(&path, leaf).await.unwrap();
        let part = store.range_get(&path, 9..13).await.unwrap();

        drop((store, pending));
        assert_eq!((Arc::strong_count(&body), &part[..]), (1, &b"leaf"[..]));
    }

    #[tokio::test]
    async fn absent_pending_bodies_read_the_origin() {
        let origin = Store::new(Arc::new(InMemory::new()));
        let store = origin.with_pending_objects(PendingObjects::default());
        assert!(matches!(
            store.get_with_etag(&Path::from("missing")).await,
            Err(StorageError::NotFound { .. })
        ));
    }
}
