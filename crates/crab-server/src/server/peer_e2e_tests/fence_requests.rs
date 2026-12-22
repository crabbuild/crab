use std::sync::{Arc, Mutex};

use crab_storage::Store;
use futures_util::{StreamExt, stream::BoxStream};
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    PutMultipartOptions, PutOptions, PutPayload, PutResult, memory::InMemory, path::Path,
};

use super::{Bucket, Host, ShutdownMode};
use crate::{storage_root::StorageRoot, tests::git::success};

/// In-memory provider that records every request by operation and key.
#[derive(Debug, Default)]
struct Requests {
    inner: InMemory,
    paths: Arc<Mutex<Vec<(&'static str, String)>>>,
}

impl Requests {
    fn record(&self, verb: &'static str, location: &Path) {
        self.paths
            .lock()
            .unwrap()
            .push((verb, location.to_string()));
    }

    fn take(&self) -> Vec<(&'static str, String)> {
        std::mem::take(&mut *self.paths.lock().unwrap())
    }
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
        self.record("PUT", location);
        self.inner.put_opts(location, payload, options).await
    }

    async fn put_multipart_opts(
        &self,
        location: &Path,
        options: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.record("MULTIPART", location);
        self.inner.put_multipart_opts(location, options).await
    }

    async fn get_opts(
        &self,
        location: &Path,
        options: GetOptions,
    ) -> object_store::Result<GetResult> {
        self.record("GET", location);
        self.inner.get_opts(location, options).await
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
        self.inner.delete_stream(locations.boxed())
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        self.record("LIST", prefix.unwrap_or(&Path::default()));
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> object_store::Result<ListResult> {
        self.record("LIST", prefix.unwrap_or(&Path::default()));
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &Path,
        to: &Path,
        options: CopyOptions,
    ) -> object_store::Result<()> {
        self.record("COPY", to);
        self.inner.copy_opts(from, to, options).await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn push_decision_pins_through_the_receive_gc_admission() {
    let local = tempfile::tempdir().unwrap();
    let bucket = Bucket::open_dev(&local.path().join("cellar.sqlite")).unwrap();
    let files = crate::tests::tls::IdentityFiles::generate();
    let requests = Arc::new(Requests::default());
    let host = Host::start_with_catalog(
        local.path(),
        "fence-requests",
        &files,
        (bucket.clone(), bucket),
        crate::CellDurabilityMode::Object,
        Some(StorageRoot::memory(
            Store::new(requests.clone()),
            "fence-requests",
        )),
    )
    .await;
    let server = host.server.as_ref().unwrap();
    let catalog = server.catalog().unwrap();
    let record = catalog
        .create_repository(
            "team".into(),
            "repo".into(),
            "team/repo".into(),
            "main".into(),
            String::new(),
            Vec::new(),
        )
        .await
        .unwrap();
    catalog.initialize_repository(record.id).await.unwrap();
    server
        .install_catalog(catalog.load().await.unwrap().0)
        .await
        .unwrap();
    let repo = server.repositories.by_id(record.id).unwrap();
    // Deferred maintenance keeps its own generation-owner fences out of the window.
    let permits = u32::try_from(server.maintenance_admission.available_permits()).unwrap();
    let maintenance = server
        .maintenance_admission
        .clone()
        .acquire_many_owned(permits)
        .await
        .unwrap();
    let url = format!("{}/git/team/repo.git", host.origin);
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    success(
        path,
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    std::fs::write(path.join("README.md"), "first\n").unwrap();
    success(path, &["add", "README.md"]).await;
    success(path, &["commit", "-m", "first"]).await;
    // The first push creates both fence states; measure a steady-state push.
    success(path, &["push", &url, "main"]).await;
    std::fs::write(path.join("README.md"), "second\n").unwrap();
    success(path, &["commit", "-am", "second"]).await;
    requests.take();

    success(path, &["push", &url, "main"]).await;

    let paths = requests.take();
    let cleanup = server
        .cells()
        .unwrap()
        .query::<crate::cells::repository::git_publication::Admit>(repo.id, None, ())
        .await
        .unwrap()
        .output
        .cleanup
        .unwrap();
    let decision_key = format!("{}/{}", cleanup.epoch, cleanup.attempt);
    // Creating a branch cannot use the group path. Keep proving that
    // independent authorization pins outlive the normal upload admission.
    success(path, &["push", &url, "HEAD:refs/heads/topic"]).await;
    let creation = requests.take();
    let branch =
        crab_coordination::push_lock_path(repo.layout.repo_prefix(), "refs/heads/main").unwrap();
    assert_eq!(
        paths
            .iter()
            .filter(|(verb, path)| *verb == "PUT" && path == &branch)
            .count(),
        1
    );
    let plan_writes = |requests: &[(&str, String)]| {
        requests
            .iter()
            .filter(|(verb, path)| *verb == "PUT" && path.contains("/internal/publication-plan-"))
            .count()
    };
    assert_eq!(plan_writes(&paths), 0);
    assert!(plan_writes(&creation) > 0);
    for domain in [repo.layout.global_prefix(), repo.layout.repo_prefix()] {
        let root = crab_coordination::push_locks_prefix(domain).unwrap();
        let fence = format!("{root}/internal/gc-fence/");
        let pins = format!("{root}/internal/publication-pins/{}/", repo.id);
        // Managed admission reads the sweep gate once, without a writer ledger
        // or clock probe. The pair becomes the exact durable cleanup token.
        let gates: Vec<_> = paths
            .iter()
            .filter_map(|(verb, path)| path.strip_prefix(&fence).map(|key| (*verb, key)))
            .collect();
        assert_eq!(gates, [("GET", "state")]);
        let attempts: Vec<_> = paths
            .iter()
            .filter_map(|(verb, path)| path.strip_prefix(&pins).map(|key| (*verb, key)))
            .collect();
        assert_eq!(
            attempts,
            [
                ("PUT", decision_key.as_str()),
                ("DELETE", decision_key.as_str())
            ]
        );
        let attempts: Vec<_> = creation
            .iter()
            .filter_map(|(verb, path)| path.strip_prefix(&pins).map(|key| (*verb, key)))
            .collect();
        let [
            ("PUT", upload),
            ("PUT", decision),
            ("DELETE", retired),
            ("DELETE", released),
        ] = attempts.as_slice()
        else {
            panic!("unexpected pin operations: {attempts:?}");
        };
        assert_ne!(upload, decision);
        assert_eq!((retired, released), (decision, upload));
    }
    drop(maintenance);
    host.stop(ShutdownMode::Preserve).await;
}
