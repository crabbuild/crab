use super::*;
use crate::catalog::{
    BrowserNamespace, GitImportReservation, MembershipActor, PullMirror, visibility::Visibility,
};
use crate::git_import::{ImportAccount, ImportError, ValidatedImport, jobs, workflow};
use crate::{RepositoryAccess, RepositoryMember};
use async_trait::async_trait;
use futures_util::{StreamExt, stream::BoxStream};
use object_store::path::Path as ObjectPath;
use object_store::{
    GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    PutMultipartOptions, PutOptions, PutPayload, PutResult,
};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Default)]
struct Writes {
    inner: object_store::memory::InMemory,
    paths: Arc<std::sync::Mutex<Vec<ObjectPath>>>,
}

impl std::fmt::Display for Writes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("import test writes")
    }
}

#[async_trait]
impl ObjectStore for Writes {
    async fn put_opts(
        &self,
        path: &ObjectPath,
        body: PutPayload,
        options: PutOptions,
    ) -> object_store::Result<PutResult> {
        self.paths.lock().unwrap().push(path.clone());
        self.inner.put_opts(path, body, options).await
    }

    async fn put_multipart_opts(
        &self,
        path: &ObjectPath,
        options: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.paths.lock().unwrap().push(path.clone());
        self.inner.put_multipart_opts(path, options).await
    }

    async fn get_opts(
        &self,
        path: &ObjectPath,
        options: GetOptions,
    ) -> object_store::Result<GetResult> {
        self.inner.get_opts(path, options).await
    }

    fn delete_stream(
        &self,
        paths: BoxStream<'static, object_store::Result<ObjectPath>>,
    ) -> BoxStream<'static, object_store::Result<ObjectPath>> {
        let recorded = Arc::clone(&self.paths);
        self.inner.delete_stream(
            paths
                .map(move |path| {
                    if let Ok(path) = &path {
                        recorded.lock().unwrap().push(path.clone());
                    }
                    path
                })
                .boxed(),
        )
    }

    fn list(
        &self,
        prefix: Option<&ObjectPath>,
    ) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(
        &self,
        prefix: Option<&ObjectPath>,
    ) -> object_store::Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &ObjectPath,
        to: &ObjectPath,
        options: object_store::CopyOptions,
    ) -> object_store::Result<()> {
        self.paths.lock().unwrap().push(to.clone());
        self.inner.copy_opts(from, to, options).await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pending_tagged_root_refuses_import_before_pack_lfs_or_mirror_credential_writes() {
    let writes = Arc::new(Writes::default());
    let h = Harness::with_ci_key_store(
        "tagged-import-admission",
        crab_storage::Store::new(writes.clone()),
    )
    .await;
    h.server
        .catalog()
        .unwrap()
        .mark_cell_ready(h.server.repositories.values()[0].id)
        .await
        .unwrap();
    let cookie = h.login().await;
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(axum::http::header::COOKIE, cookie.parse().unwrap());
    let principal = h.server.auth.as_ref().unwrap().principal(&headers).await;
    let account = ImportAccount::resolve(&h.server, &principal, None)
        .await
        .unwrap();
    let sources = tempfile::tempdir().unwrap();
    let source = sources.path().join("source");
    std::fs::create_dir(&source).unwrap();
    git(&source, &["init", "--initial-branch=main", "."]).await;
    let host = GitHost::serve(sources.path()).await;
    let payload = b"actual LFS bytes must not be copied before format admission";
    let lfs = host.offer_lfs(payload);
    let pointer = format!(
        "version https://git-lfs.github.com/spec/v1\noid sha256:{lfs}\nsize {}\n",
        payload.len()
    );
    commit(&source, "large.bin", &pointer, "LFS source").await;
    let expected = branches_and_tags(&source).await;
    let token = "synthetic-import-fixture-token";
    host.require_token(token);
    let catalog = h.server.catalog().unwrap();
    let jobs = jobs::Jobs::new(&catalog, &account.identity);
    let id = Uuid::now_v7();
    let repository_id = jobs.repository_id(id).unwrap();
    let request = ValidatedImport {
        fork_source: None,
        fork_head: None,
        default_branch_only: false,
        mirror: true,
        include_issues_and_pulls: false,
        source: host.url("source"),
        owner: "team".into(),
        name: "imported".into(),
        description: String::new(),
        visibility: Visibility::Private,
        properties: Default::default(),
        token: Some(token.into()),
    };
    let job = Arc::new(jobs.create(id, &request, None).await.unwrap().unwrap());
    let snapshot = job
        .capture(&crate::git_import::native::Discovered {
            head: "main".into(),
            refs: expected.clone(),
            peeled: Default::default(),
        })
        .await
        .unwrap();
    job.pin(&snapshot).await.unwrap();
    let record = catalog
        .reserve_git_import(
            BrowserNamespace::Personal(request.owner.clone()),
            GitImportReservation {
                id: repository_id,
                name: request.name.clone(),
                description: request.description.clone(),
                visibility: request.visibility,
                forked_from: None,
                mirror: Some(PullMirror {
                    source: request.source.clone(),
                }),
            },
            MembershipActor {
                issuer: account.identity.issuer.clone(),
                subject: account.identity.subject.clone(),
            },
            vec![RepositoryMember {
                subject: account.identity.subject.clone(),
                name: account.identity.name.clone(),
                access: RepositoryAccess::Admin,
            }],
        )
        .await
        .unwrap();
    let repository = workflow::open_destination(&catalog, &record, &snapshot)
        .await
        .unwrap();
    let root = crab_metadata::capsule_protocol::RepositoryRoot::initial(
        blake3::hash(record.id.as_bytes()).to_hex().as_str(),
        "refs/heads/main",
    )
    .unwrap();
    let mut value = serde_json::to_value(root).unwrap();
    value["version"] = json!(1);
    let legacy =
        crab_metadata::capsule_protocol::RootRecord::encode(serde_json::from_value(value).unwrap())
            .unwrap();
    repository
        .store
        .put_overwrite(
            &repository.layout.capsule_root_path(),
            legacy.bytes().clone(),
        )
        .await
        .unwrap();
    let root = catalog.root();
    let staging = root.path(&format!(
        ".crab/http-server/v1/git-imports/staging/{repository_id}.pack"
    ));
    let credential = root.path(&format!(
        ".crab/http-server/v1/git-mirrors/{repository_id}/credential.json"
    ));
    let lfs_hash: [u8; 32] = Sha256::digest(payload).into();
    let lfs_path = crab_lfs::LfsObjectStore::object_path_for_prefix(
        repository.layout.repo_prefix(),
        &lfs_hash,
    );
    writes.paths.lock().unwrap().clear();
    let result = workflow::import_repository(
        &h.server,
        h.server.git_import.as_ref().unwrap(),
        &job,
        &request,
        &account,
        repository_id,
        &CancellationToken::new(),
    )
    .await;
    assert!(
        matches!(
            &result,
            Err(ImportError::RepositoryFormat(
                crab_metadata::error::MetadataError::RepositoryFormatUpgradeRequired {
                    found: 1,
                    supported: 2
                }
            ))
        ),
        "actual error: {:?}",
        result.as_ref().err()
    );
    let mutations = writes.paths.lock().unwrap().clone();
    let locks = ObjectPath::from(format!("{}/locks", repository.layout.repo_prefix()));
    assert!(
        mutations.iter().all(|path| path != &staging
            && path != &credential
            && path != &lfs_path
            && (!path.prefix_matches(&repository.layout.repo_path(""))
                || path.prefix_matches(&locks))),
        "data writes: {mutations:?}"
    );
    assert_eq!(host.fetches(), 0);
    assert_eq!(branches_and_tags(&source).await, expected);
    assert_eq!(
        crab_write::capsule_protocol::open_root(&repository.layout)
            .await
            .unwrap()
            .record()
            .bytes(),
        legacy.bytes()
    );
    h.close().await;
}
