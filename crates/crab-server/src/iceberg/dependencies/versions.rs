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
#[derive(Debug, Default)]
struct Provider {
    inner: InMemory,
    gets: AtomicUsize,
    heads: AtomicUsize,
    suspended: AtomicBool,
}

impl std::fmt::Display for Provider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("versioned fixture")
    }
}

#[async_trait::async_trait]
impl ObjectStore for Provider {
    async fn get_opts(&self, path: &Path, opts: GetOptions) -> Result<GetResult> {
        let counter = if opts.head { &self.heads } else { &self.gets };
        counter.fetch_add(1, Ordering::Relaxed);
        let mut result = self.inner.get_opts(path, opts).await?;
        result.meta.version = if self.suspended.load(Ordering::Relaxed) {
            Some("null".into())
        } else {
            result.meta.e_tag.take()
        };
        Ok(result)
    }
    async fn put_opts(&self, path: &Path, body: PutPayload, opts: PutOptions) -> Result<PutResult> {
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
        self.inner.list(prefix)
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
        let mut cache = Index::open(Some(&file)).await;
        indexed(
            &store,
            path.clone(),
            path.as_ref(),
            Record::Manifest { preview: false },
            &mut cache,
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
