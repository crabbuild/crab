//! In-memory object store that records requests and can hold them back.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use crab_read::capsule_protocol::CapsuleRepositoryCapture;
use crab_storage::{Store, StoreLayout};
use futures_util::{StreamExt, stream::BoxStream};
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    PutMultipartOptions, PutOptions, PutPayload, PutResult, memory::InMemory, path::Path,
};
use tokio::sync::watch;

use crate::repository::Repository;

/// One client's requests to a bucket that other clients can share.
#[derive(Debug, Default)]
pub(crate) struct Requests {
    bucket: Arc<InMemory>,
    paths: Arc<Mutex<Vec<(&'static str, String)>>>,
    writes: Held,
    reads: Held,
    refused: Mutex<Option<&'static str>>,
}

/// Part of the keys whose requests wait.
type Held = watch::Sender<Option<String>>;

impl Requests {
    /// Another client of the same bucket, with its own record and holds.
    pub(crate) fn peer(&self) -> Arc<Self> {
        Arc::new(Self {
            bucket: Arc::clone(&self.bucket),
            ..Self::default()
        })
    }

    /// The bucket itself, without recording or holding its requests.
    pub(crate) fn bucket(&self) -> Store {
        Store::new(self.bucket.clone())
    }

    /// Refs that the bucket alone proves, without any server's accepted pushes.
    pub(crate) async fn refs(&self, repo: &Repository) -> BTreeMap<String, String> {
        let layout = StoreLayout::with_global_prefix(
            self.bucket(),
            repo.layout.repo_prefix().to_owned(),
            repo.layout.global_prefix().to_owned(),
        );
        let root = crab_write::capsule_protocol::open_root(&layout)
            .await
            .unwrap();
        let capture = CapsuleRepositoryCapture::capture(layout, root, None)
            .await
            .unwrap();
        capture.ref_view().unwrap().refs().clone()
    }

    /// Requests since the previous call, in order.
    pub(crate) fn take(&self) -> Vec<(&'static str, String)> {
        std::mem::take(&mut *self.paths.lock().unwrap())
    }

    /// Stop writes to keys that contain `key` before they reach the bucket.
    pub(crate) fn hold(&self, key: &str) {
        self.writes.send_replace(Some(key.to_owned()));
    }

    /// Fail writes to keys that contain `key`.
    pub(crate) fn refuse(&self, key: &'static str) {
        *self.refused.lock().unwrap() = Some(key);
    }

    /// Stop reads of keys that contain `key` before they reach the bucket.
    pub(crate) fn hold_reads(&self, key: &str) {
        self.reads.send_replace(Some(key.to_owned()));
    }

    /// Wait for a request of this kind whose key contains `key`, and return that key.
    /// Its hold stops it afterwards.
    pub(crate) async fn arrival(&self, verb: &str, key: &str) -> String {
        loop {
            {
                let mut paths = self.paths.lock().unwrap();
                let matches = |(kind, path): &(&str, String)| *kind == verb && path.contains(key);
                if let Some(index) = paths.iter().position(matches) {
                    // Other requests still count towards the caller's I/O budget.
                    return paths.remove(index).1;
                }
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    pub(crate) fn release(&self) {
        self.writes.send_replace(None);
        self.reads.send_replace(None);
        *self.refused.lock().unwrap() = None;
    }

    fn record(&self, verb: &'static str, location: &Path) {
        self.paths
            .lock()
            .unwrap()
            .push((verb, location.to_string()));
    }

    async fn pass(&self, verb: &'static str, location: &Path, held: &Held) {
        self.record(verb, location);
        wait(held.subscribe(), location).await;
    }
}

async fn wait(mut held: watch::Receiver<Option<String>>, location: &Path) {
    let free = |held: &Option<String>| {
        held.as_deref()
            .is_none_or(|key| !location.as_ref().contains(key))
    };
    held.wait_for(free).await.unwrap();
}

impl std::fmt::Display for Requests {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("request-recording provider")
    }
}

#[async_trait::async_trait]
impl ObjectStore for Requests {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        options: PutOptions,
    ) -> object_store::Result<PutResult> {
        self.pass("PUT", location, &self.writes).await;
        let refused = *self.refused.lock().unwrap();
        if refused.is_some_and(|key| location.as_ref().contains(key)) {
            return Err(object_store::Error::PermissionDenied {
                path: location.to_string(),
                source: "refused by the test".into(),
            });
        }
        self.bucket.put_opts(location, payload, options).await
    }

    async fn put_multipart_opts(
        &self,
        location: &Path,
        options: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.pass("MULTIPART", location, &self.writes).await;
        self.bucket.put_multipart_opts(location, options).await
    }

    async fn get_opts(
        &self,
        location: &Path,
        options: GetOptions,
    ) -> object_store::Result<GetResult> {
        let verb = if options.head { "HEAD" } else { "GET" };
        self.pass(verb, location, &self.reads).await;
        self.bucket.get_opts(location, options).await
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, object_store::Result<Path>>,
    ) -> BoxStream<'static, object_store::Result<Path>> {
        let paths = Arc::clone(&self.paths);
        let locations = locations.inspect(move |location| {
            if let Ok(location) = location {
                paths.lock().unwrap().push(("DELETE", location.to_string()));
            }
        });
        self.bucket.delete_stream(locations.boxed())
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        let prefix = prefix.cloned().unwrap_or_default();
        self.record("LIST", &prefix);
        let held = self.reads.subscribe();
        let bucket = Arc::clone(&self.bucket);
        let listing = async move {
            wait(held, &prefix).await;
            bucket.list(Some(&prefix))
        };
        futures_util::stream::once(listing).flatten().boxed()
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> object_store::Result<ListResult> {
        let location = prefix.cloned().unwrap_or_default();
        self.pass("LIST", &location, &self.reads).await;
        self.bucket.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &Path,
        to: &Path,
        options: CopyOptions,
    ) -> object_store::Result<()> {
        self.record("COPY", to);
        self.bucket.copy_opts(from, to, options).await
    }
}
