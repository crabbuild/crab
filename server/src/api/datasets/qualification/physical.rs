use super::*;
use futures_util::{TryStreamExt as _, stream::BoxStream};
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    PutMultipartOptions, PutOptions, PutPayload, PutResult, memory::InMemory, path::Path,
};
use std::{
    collections::{BTreeMap, HashSet},
    io::BufRead,
    sync::atomic::{AtomicUsize, Ordering},
};

// The file backend lacks conditional updates. Keep the HTTP fixture
// catalog and other writable objects in memory. Only immutable LFS
// objects are linked from disk, and their checksums are verified on read.
#[derive(Debug)]
pub(super) struct FixtureStore {
    inner: InMemory,
    pub(super) files: Arc<object_store::local::LocalFileSystem>,
    active: AtomicUsize,
    peak: AtomicUsize,
    operations: Arc<std::sync::Mutex<BTreeMap<String, usize>>>,
}

impl FixtureStore {
    pub(super) fn new(directory: &std::path::Path) -> Arc<Self> {
        let local =
            Arc::new(object_store::local::LocalFileSystem::new_with_prefix(directory).unwrap());
        Arc::new(Self {
            inner: InMemory::new(),
            files: local,
            active: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            operations: Default::default(),
        })
    }

    pub(super) fn take_operations(&self) -> BTreeMap<String, usize> {
        std::mem::take(&mut *self.operations.lock().unwrap())
    }
}

// The router also persists metadata during a long client scan. Attribute
// writes and directory operations without storing repository paths in evidence.
fn record(counts: &std::sync::Mutex<BTreeMap<String, usize>>, method: &str, path: Option<&Path>) {
    let key = path.map_or("", |p| p.as_ref());
    let scope = if key.contains("/managed/lance/") {
        "managed"
    } else if key.contains("/lfs/objects") || key.contains("/derived/dataset-") {
        "dataset"
    } else if key.contains("/cellar/") {
        "cellar"
    } else {
        "metadata"
    };
    *counts
        .lock()
        .unwrap()
        .entry(format!("{scope}_{method}"))
        .or_default() += 1;
}

impl std::fmt::Display for FixtureStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("physical-dataset")
    }
}

#[async_trait::async_trait]
impl ObjectStore for FixtureStore {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        options: PutOptions,
    ) -> object_store::Result<PutResult> {
        record(&self.operations, "put", Some(location));
        self.inner.put_opts(location, payload, options).await
    }

    async fn put_multipart_opts(
        &self,
        location: &Path,
        options: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        record(&self.operations, "multipart", Some(location));
        self.inner.put_multipart_opts(location, options).await
    }

    async fn get_opts(
        &self,
        location: &Path,
        options: GetOptions,
    ) -> object_store::Result<GetResult> {
        if location.as_ref().contains("/managed/lance/")
            || location.as_ref().contains("/derived/dataset-shards-v1/")
        {
            let kind = if options.head {
                "head"
            } else if options.range.is_some() {
                "range"
            } else {
                "get"
            };
            record(&self.operations, kind, Some(location));
        }
        if location.as_ref().contains("/lfs/objects/") {
            let active = self.active.fetch_add(1, Ordering::Relaxed) + 1;
            self.peak.fetch_max(active, Ordering::Relaxed);
            let result = self.files.get_opts(location, options.clone()).await;
            self.active.fetch_sub(1, Ordering::Relaxed);
            // Seeded shards are linked from disk. Browser uploads and copies
            // land in the writable store, with their own byte validators.
            match result {
                Err(object_store::Error::NotFound { .. }) => {
                    self.inner.get_opts(location, options).await
                }
                other => other,
            }
        } else {
            self.inner.get_opts(location, options).await
        }
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, object_store::Result<Path>>,
    ) -> BoxStream<'static, object_store::Result<Path>> {
        let operations = Arc::clone(&self.operations);
        let locations = locations.inspect_ok(move |path| record(&operations, "delete", Some(path)));
        self.inner.delete_stream(Box::pin(locations))
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        record(&self.operations, "list", prefix);
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> object_store::Result<ListResult> {
        record(&self.operations, "list", prefix);
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &Path,
        to: &Path,
        options: CopyOptions,
    ) -> object_store::Result<()> {
        record(&self.operations, "copy", Some(to));
        self.inner.copy_opts(from, to, options).await
    }
}

const SCHEMA: &[u8] = br#"{"version":1,"equality":1,"fields":[
  {"id":1,"name":"id","type":"int64","nullable":true,"source":["id"]},
  {"id":2,"name":"label","type":"utf8","nullable":true,"source":["label"]}
]}"#;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires an independent local Parquet corpus and SHA-256 inventory"]
async fn distinct_physical_shards() {
    let directory = PathBuf::from(std::env::var_os("CRAB_TEST_PHYSICAL_DIR").unwrap());
    let scratch = tempfile::tempdir_in(&directory).unwrap();
    let origin = FixtureStore::new(scratch.path());
    let local = &origin.files;
    let counter = Arc::new(CountingObjectStore::new(origin.clone()));
    let h = Harness::new_with_store(
        false,
        false,
        Store::new(counter.clone()).with_target_identity([7; 32]),
    )
    .await;
    h.initialize_directory().await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let lfs = crab_lfs::LfsObjectStore::new(repo.store.clone(), &repo.config.prefix);
    let mut files = Vec::new();
    let mut seen = HashSet::new();
    let mut bytes = 0u64;
    let input = BufReader::new(File::open(directory.join("inputs.jsonl")).unwrap());
    for (i, line) in input.lines().enumerate() {
        let (name, digest, size): (String, String, u64) =
            serde_json::from_str(&line.unwrap()).unwrap();
        assert_eq!(name, format!("part-{i:04}.parquet"));
        assert!((512 << 20..=530 << 20).contains(&size));
        let oid: [u8; 32] = crate::api::decode_hex(&digest).unwrap().try_into().unwrap();
        assert!(seen.insert(oid));
        let path = local
            .path_to_filesystem(&lfs.object_path_for(&oid))
            .unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let origin = directory.join(&name);
        assert!(origin.symlink_metadata().unwrap().is_file());
        // One link into the isolated store per distinct input. Production
        // receipt creation must hash every byte before any range can be read.
        std::fs::hard_link(origin, path).unwrap();
        lfs.verify_size(&oid, size).await.unwrap();
        files.push((
            name,
            crab_git::LfsPointer {
                oid,
                size,
                extensions: vec![],
            }
            .serialize(),
        ));
        bytes += size;
        if i % 10 == 0 {
            eprintln!("verified {} physical files, {bytes} bytes", i + 1);
        }
    }
    assert!((2..=2048).contains(&files.len()));
    let total = files.len() as u64 * 131_072;
    let pages: Vec<_> = files
        .chunks(1024)
        .enumerate()
        .map(|(i, chunk)| {
            let shards: Vec<_> = chunk.iter().map(|(path, _)| json!({"path":path})).collect();
            (
                format!("page-{i}.json"),
                serde_json::to_vec(&json!({"version":1,"shards":shards})).unwrap(),
            )
        })
        .collect();
    let inventory = serde_json::to_vec(
        &json!({"version":1,"pages":pages.iter().map(|p|&p.0).collect::<Vec<_>>()}),
    )
    .unwrap();
    let file = |body| git::Item::File(0o100644, body);
    let mut entries = vec![
        (
            super::super::MANIFEST.as_bytes(),
            file(super::super::tests::SHARDED_MANIFEST),
        ),
        (b"schema.json", file(SCHEMA)),
        (b"inventory.json", file(&inventory)),
        (b".gitattributes", file(b"*.parquet filter=lfs\n")),
    ];
    entries.extend(
        pages
            .iter()
            .chain(&files)
            .map(|(name, body)| (name.as_bytes(), file(body))),
    );
    let mut builder = git::HistoryBuilder::new();
    let tree = builder.tree(&entries);
    builder.commit(&tree, &[], "Independent Parquet files");
    let commit = publish_history(
        &repo.layout,
        "refs/heads/main",
        builder.finish(),
        PointerCatalog::new(),
    )
    .await;
    repo.invalidate().await;
    let cookie = h.login().await;
    let query = format!("rev={commit}&config=default&split=train");
    super::super::tests::request_preparation(&h, ROOT, &query, &cookie)
        .await
        .error_for_status()
        .unwrap();
    counter.meter_prefix(object_store::path::Path::from(format!(
        "{}/lfs/objects",
        repo.config.prefix.trim_matches('/')
    )));
    counter.reset();
    origin.peak.store(0, Ordering::Relaxed);
    let start = Instant::now();
    for _ in 0..files.len().div_ceil(1024) {
        assert!(
            super::super::index::prepare_due(&h.server, &repo)
                .await
                .unwrap()
        );
    }
    let build = shard_reads(&counter, start);
    let peak = origin.peak.load(Ordering::Relaxed);
    assert!((1..=2).contains(&peak));
    eprintln!(
        "files={} physical_bytes={bytes} rows={total} peak_source_requests={peak} build={build}",
        files.len()
    );
    assert_eq!(build["source_heads"], files.len());
    assert!((1..bytes / 100).contains(&counter.metered_response_bytes()));
    let status = h.json(&format!("{ROOT}/index?{query}"), &cookie).await;
    assert_eq!(status["rows"], total, "{status}");
    for row in [0, total / 2, total - 1] {
        h.server
            .dataset_indexes
            .sharded
            .evict_for_qualification()
            .await;
        counter.reset();
        let start = Instant::now();
        let page = h
            .json(
                &format!("{ROOT}/rows?{query}&offset={row}&length=1&columns=1"),
                &cookie,
            )
            .await;
        let seek = shard_reads(&counter, start);
        eprintln!("row={row} seek={seek}");
        assert_eq!(
            page["rows"],
            json!([{"row_idx":row,"row":{"id":row.to_string()}}])
        );
        assert_eq!(seek["dataset_reads"], 7);
    }
    h.close().await;
}
