use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use futures_util::stream::BoxStream;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    ObjectStoreExt, PutMultipartOptions, PutOptions, PutPayload, PutResult, Result,
    memory::InMemory, path::Path,
};

use super::{Index, Record, Store, indexed};

// InMemory assigns an incrementing generation to each put but exposes
// it only as an ETag. Model a provider that returns it on GET and HEAD.
#[derive(Debug, PartialEq)]
enum Mode {
    All,
    Native,
    TableData,
    NativeTableData,
    Shuffle,
}

#[derive(Debug)]
pub(in crate::iceberg) struct Provider {
    mode: Mode,
    inner: Arc<dyn ObjectStore>,
    physical: Option<Arc<dyn ObjectStore>>,
    read_delay: std::time::Duration,
    output_puts: AtomicUsize,
    output_gets: AtomicUsize,
    gets: AtomicUsize,
    heads: AtomicUsize,
    lists: AtomicUsize,
    suspended: AtomicBool,
    pub(super) gate: Option<tokio::sync::Semaphore>,
}

impl Default for Provider {
    fn default() -> Self {
        Self {
            mode: Mode::All,
            inner: Arc::new(InMemory::new()),
            physical: None,
            read_delay: std::time::Duration::ZERO,
            output_puts: AtomicUsize::new(0),
            output_gets: AtomicUsize::new(0),
            gets: AtomicUsize::new(0),
            heads: AtomicUsize::new(0),
            lists: AtomicUsize::new(0),
            suspended: AtomicBool::new(false),
            gate: None,
        }
    }
}

impl Provider {
    #[cfg(unix)]
    pub(in crate::iceberg) fn physical(
        store: Arc<dyn ObjectStore>,
        read_delay: std::time::Duration,
    ) -> Self {
        Self {
            physical: Some(store),
            read_delay,
            mode: Mode::NativeTableData,
            ..Default::default()
        }
    }

    pub(in crate::iceberg) fn native(origin: &Store) -> Self {
        Self {
            mode: Mode::Native,
            inner: origin.inner().clone(),
            ..Default::default()
        }
    }

    pub(in crate::iceberg) fn shuffle() -> Self {
        Self {
            mode: Mode::Shuffle,
            ..Default::default()
        }
    }

    pub(super) fn paused() -> Self {
        Self {
            gate: Some(tokio::sync::Semaphore::new(0)),
            ..Default::default()
        }
    }

    pub(in crate::iceberg) fn tables(origin: Option<&Store>) -> Self {
        match origin {
            Some(store) => Self {
                mode: Mode::NativeTableData,
                inner: store.inner().clone(),
                ..Default::default()
            },
            None => Self {
                mode: Mode::TableData,
                ..Default::default()
            },
        }
    }

    pub(in crate::iceberg) fn take_lists(&self) -> usize {
        self.lists.swap(0, Ordering::Relaxed)
    }

    pub(in crate::iceberg) fn take_output_requests(&self) -> (usize, usize) {
        (
            self.output_puts.swap(0, Ordering::Relaxed),
            self.output_gets.swap(0, Ordering::Relaxed),
        )
    }

    pub(in crate::iceberg) fn take_requests(&self) -> (usize, usize) {
        (
            self.gets.swap(0, Ordering::Relaxed),
            self.heads.swap(0, Ordering::Relaxed),
        )
    }
}

impl std::fmt::Display for Provider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("versioned fixture")
    }
}

#[async_trait::async_trait]
impl ObjectStore for Provider {
    async fn get_opts(&self, path: &Path, opts: GetOptions) -> Result<GetResult> {
        if path.as_ref().contains("/sql-results/v1/") {
            self.output_gets.fetch_add(1, Ordering::Relaxed);
        }
        // Leave metadata CAS and all non-data traffic on the native fixture.
        let tracked = match self.mode {
            Mode::All | Mode::Native => true,
            Mode::Shuffle => path.as_ref().contains("/table-uploads/shuffle-v1/"),
            _ => path.as_ref().contains("/tables/") && path.as_ref().contains("/data/"),
        };
        if !tracked {
            return self.inner.get_opts(path, opts).await;
        }
        let counter = if opts.head { &self.heads } else { &self.gets };
        counter.fetch_add(1, Ordering::Relaxed);
        if let Some(gate) = &self.gate {
            gate.acquire().await.unwrap().forget();
        }
        // The physical fixture keeps only immutable Parquet inputs on disk.
        // Catalog CAS and manifest publication still need a mutable provider.
        if !opts.head && !self.read_delay.is_zero() {
            tokio::time::sleep(self.read_delay).await;
        }
        let source = self.physical.as_ref().unwrap_or(&self.inner);
        let mut result = source.get_opts(path, opts).await?;
        // In provider qualification the wrapper only counts requests.
        // Preserve the backend's own version, range metadata and payload.
        if matches!(
            self.mode,
            Mode::Native | Mode::NativeTableData | Mode::Shuffle
        ) {
            return Ok(result);
        }
        result.meta.version = if self.suspended.load(Ordering::Relaxed) {
            Some("null".into())
        } else if self.mode == Mode::TableData {
            result.meta.e_tag.clone()
        } else {
            result.meta.e_tag.take()
        };
        Ok(result)
    }

    async fn put_opts(&self, path: &Path, body: PutPayload, opts: PutOptions) -> Result<PutResult> {
        if path.as_ref().contains("/sql-results/v1/") {
            self.output_puts.fetch_add(1, Ordering::Relaxed);
        }
        self.inner.put_opts(path, body, opts).await
    }

    async fn put_multipart_opts(
        &self,
        path: &Path,
        opts: PutMultipartOptions,
    ) -> Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(path, opts).await
    }

    fn delete_stream(
        &self,
        paths: BoxStream<'static, Result<Path>>,
    ) -> BoxStream<'static, Result<Path>> {
        self.inner.delete_stream(paths)
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        self.lists.fetch_add(1, Ordering::Relaxed);
        let objects = self.inner.list(prefix);
        if let Some(disk) = &self.physical {
            use futures_util::StreamExt;
            return objects.chain(disk.list(prefix)).boxed();
        }
        objects
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(&self, from: &Path, to: &Path, opts: CopyOptions) -> Result<()> {
        self.inner.copy_opts(from, to, opts).await
    }
}

#[tokio::test]
async fn reopening_reuses_only_current_versions_on_the_same_target() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("index");
    let provider = Arc::new(Provider::default());
    let store = Store::new(provider.clone()).with_target_identity([1; 32]);
    let path = Path::from("list.avro");
    let load = async |store: Store| {
        let cache = Index::open(Some(&file)).await;
        indexed(
            &store,
            path.clone(),
            path.as_ref(),
            Record::Manifest { preview: false },
            &cache,
        )
        .await
    };
    use apache_avro::types::Value;
    let schema = apache_avro::Schema::parse_str(
        r#"{"type":"record","name":"manifest","fields":[
        {"name":"manifest_path","type":"string"},{"name":"manifest_length","type":"long"}
    ]}"#,
    )
    .unwrap();
    let mut writer = apache_avro::Writer::new(&schema, Vec::new());
    writer
        .append(Value::Record(vec![
            ("manifest_path".into(), Value::String("data.avro".into())),
            ("manifest_length".into(), Value::Long(9)),
        ]))
        .unwrap();
    let bytes = writer.into_inner().unwrap();
    store.put(&path, bytes.clone().into()).await.unwrap();
    load(store.clone()).await.unwrap();
    assert_eq!(
        load(store.clone()).await.unwrap().manifests["data.avro"].size,
        9
    );
    assert_eq!(provider.gets.load(Ordering::Relaxed), 1);
    assert_eq!(provider.heads.load(Ordering::Relaxed), 1);
    load(store.clone().with_target_identity([2; 32]))
        .await
        .unwrap();
    assert_eq!(provider.gets.load(Ordering::Relaxed), 2);
    // Replace bytes below the create-only Crab API, as an out-of-band
    // restore does. Keep the size fixed to exercise version invalidation.
    let mut corrupt = bytes.clone();
    corrupt[0] = 0;
    provider
        .inner
        .put(&path, corrupt.clone().into())
        .await
        .unwrap();
    assert!(load(store.clone()).await.is_err());
    provider.suspended.store(true, Ordering::Relaxed);
    provider.inner.put(&path, bytes.into()).await.unwrap();
    load(store.clone()).await.unwrap();
    provider.inner.put(&path, corrupt.into()).await.unwrap();
    assert!(load(store.clone()).await.is_err());
}

#[tokio::test]
async fn conflicting_range_generations_and_suspended_versions_never_prove_reuse() {
    use super::source::Source;
    let provider = Arc::new(Provider::default());
    let store = Store::new(provider.clone()).with_target_identity([1; 32]);
    let path = Path::from("data.parquet");
    let file = Source::new(&store, path.clone(), 8);
    store
        .put(&path, bytes::Bytes::from_static(b"abcdefgh"))
        .await
        .unwrap();
    assert_eq!(
        file.read(&store, path.as_ref(), 4..8).await.unwrap(),
        b"efgh"[..]
    );
    let original = file.version().unwrap().to_owned();
    // Routed objects without a reusable target still need range consistency.
    let routed = Store::new(provider.clone());
    let unbound = Source::new(&routed, path.clone(), 8);
    unbound.read(&routed, path.as_ref(), 4..8).await.unwrap();
    assert!(unbound.version().is_none());
    provider
        .inner
        .put(&path, PutPayload::from_static(b"ABCDEFGH"))
        .await
        .unwrap();
    assert!(file.read(&store, path.as_ref(), 0..4).await.is_err());
    assert!(unbound.read(&routed, path.as_ref(), 0..4).await.is_err());
    let next = Source::new(&store, path.clone(), 8);
    assert!(
        !next
            .matches(&store, path.as_ref(), &original)
            .await
            .unwrap()
    );
    provider.suspended.store(true, Ordering::Relaxed);
    let suspended = Source::new(&store, path.clone(), 8);
    suspended.read(&store, path.as_ref(), 4..8).await.unwrap();
    assert!(suspended.version().is_none());
    let wrong_size = Source::new(&store, path.clone(), 9);
    assert!(wrong_size.read(&store, path.as_ref(), 0..4).await.is_err());
}

#[tokio::test]
async fn scan_index_reopens_without_downloading_an_unchanged_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("index");
    let provider = Arc::new(Provider::default());
    let store = Store::new(provider.clone()).with_target_identity([1; 32]);
    let path = Path::from("data.avro");
    let bytes = crate::iceberg::tests::preview::manifest_records(&[("part.parquet", 1, 0, 8)], 2);
    let size = bytes.len() as u64;
    let record = Record::File {
        manifest: super::Manifest {
            content: 0,
            first_row: Some(0),
            size,
            spec_id: 0,
            sequence: 1,
        },
        vectors: true,
        preview: true,
    };
    store.put(&path, bytes.into()).await.unwrap();
    for (requests, reuse) in [((1, 0), (0, 0)), ((0, 1), (1, size))] {
        let cache = Index::open(Some(&file)).await;
        let entries = indexed(&store, path.clone(), path.as_ref(), record, &cache)
            .await
            .unwrap();
        assert!(entries.files.contains_key("part.parquet"));
        assert_eq!(provider.take_requests(), requests);
        assert_eq!(cache.reuse(), reuse);
    }
}
