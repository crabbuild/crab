//! Imports from a stock Git host over protocol-v2 smart HTTP.

use std::{collections::BTreeMap, path::Path, sync::Arc};

use crab_storage::test_support::{CountingObjectStore, ObjectReadKind};
use reqwest::{Method, StatusCode};
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;

mod github;
mod root_format;

use super::wait_for_state;
use crate::tests::{git::success as git, git_host::GitHost, http::Harness};

pub(super) async fn harness(prefix: &str) -> Harness {
    harness_with_store(prefix, Arc::new(object_store::memory::InMemory::new())).await
}

async fn harness_with_store(prefix: &str, origin: Arc<dyn object_store::ObjectStore>) -> Harness {
    let h =
        Harness::new_with_store_and_prefix(false, false, crab_storage::Store::new(origin), prefix)
            .await;
    h.initialize_directory().await;
    h.server
        .catalog()
        .unwrap()
        .mark_cell_ready(h.server.repositories.values()[0].id)
        .await
        .unwrap();
    h
}

pub(super) async fn commit(path: &Path, file: &str, body: &str, message: &str) {
    std::fs::write(path.join(file), body).unwrap();
    git(path, &["add", file]).await;
    git(path, &["commit", "-m", message]).await;
}

async fn start(h: &Harness, cookie: &str, source: &str) -> String {
    let id = Uuid::now_v7();
    let response = h
        .write(
            Method::POST,
            "/api/imports/git",
            cookie,
            json!({"request_id": id, "source": source, "owner": "team", "name": "imported"}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    format!("/api/imports/git/{id}")
}

/// Every branch and tag of `path`, as `git for-each-ref` reports them.
pub(super) async fn branches_and_tags(path: &Path) -> BTreeMap<String, String> {
    git(
        path,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/heads",
            "refs/tags",
        ],
    )
    .await
    .lines()
    .map(|line| {
        let (name, oid) = line.split_once(' ').unwrap();
        (name.to_owned(), oid.to_owned())
    })
    .collect()
}

async fn clone_url(h: &Harness, cookie: &str) -> String {
    let token: serde_json::Value = h
        .write(
            Method::POST,
            "/api/git-token",
            cookie,
            json!({"owner":"team","repository":"imported","access":"read"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut remote = url::Url::parse(&format!("{}/git/team/imported.git", h.origin)).unwrap();
    remote.set_username("crab").unwrap();
    remote
        .set_password(Some(token["token"].as_str().unwrap()))
        .unwrap();
    remote.into()
}

#[tokio::test(flavor = "multi_thread")]
async fn imports_exactly_the_sources_branches_and_tags_over_smart_http() {
    let h = harness("native-import").await;
    let cookie = h.login().await;
    let sources = tempfile::tempdir().unwrap();
    let source = sources.path().join("source");
    std::fs::create_dir(&source).unwrap();
    git(&source, &["init", "--initial-branch=trunk", "."]).await;
    commit(&source, "a.txt", "one\n", "First").await;
    git(&source, &["checkout", "-b", "feature"]).await;
    commit(&source, "b.txt", "feature\n", "Feature work").await;
    git(&source, &["checkout", "trunk"]).await;
    commit(&source, "c.txt", "two\n", "Second").await;
    git(
        &source,
        &["merge", "--no-ff", "feature", "-m", "Merge feature"],
    )
    .await;
    git(&source, &["tag", "-a", "v1", "-m", "Release one"]).await;
    git(&source, &["tag", "light", "HEAD~1"]).await;
    git(&source, &["tag", "tree", "HEAD^{tree}"]).await;
    // Provider pull refs and notes are outside the imported namespaces; their
    // unique history must not be fetched either.
    git(&source, &["checkout", "--orphan", "hidden"]).await;
    commit(&source, "secret.txt", "hidden\n", "Hidden").await;
    let hidden = git(&source, &["rev-parse", "HEAD"]).await;
    git(&source, &["checkout", "trunk"]).await;
    git(&source, &["branch", "-D", "hidden"]).await;
    git(&source, &["update-ref", "refs/pull/1/head", &hidden]).await;
    git(&source, &["notes", "add", "-m", "Reviewed", "HEAD"]).await;
    let expected = branches_and_tags(&source).await;
    assert_eq!(expected.len(), 5);

    let host = GitHost::serve(sources.path()).await;
    let status = start(&h, &cookie, &host.url("source")).await;
    wait_for_state(&h, &cookie, &status, "succeeded").await;
    assert_eq!(host.fetches(), 1);

    let repository = h
        .server
        .repositories
        .get(&("team".to_owned(), "imported".to_owned()))
        .unwrap();
    let view = repository.open_ref_view().await.unwrap();
    assert_eq!(view.head(), "refs/heads/trunk");
    assert_eq!(view.refs(), &expected);
    let published = crab_write::capsule_protocol::open_root(&repository.layout)
        .await
        .unwrap();
    assert_eq!(published.record().root().refs(), &expected);
    assert_eq!(published.record().root().peeled_refs().len(), 1);
    let heads = repository
        .store
        .list_prefix(&repository.layout.capsule_ref_heads_prefix())
        .await
        .unwrap();
    assert!(
        heads.is_empty(),
        "initial publication wrote per-ref metadata"
    );
    let catalog = h.server.catalog().unwrap();
    let root = catalog.root();
    let staging = root
        .store
        .list_prefix(&root.path(".crab/http-server/v1/git-imports/staging"))
        .await
        .unwrap();
    assert!(
        staging.is_empty(),
        "published imports remove their staged pack"
    );

    let clone = tempfile::tempdir().unwrap();
    git(
        clone.path(),
        &[
            "-c",
            "protocol.version=2",
            "clone",
            "--mirror",
            &clone_url(&h, &cookie).await,
            ".",
        ],
    )
    .await;
    assert_eq!(branches_and_tags(clone.path()).await, expected);
    git(clone.path(), &["fsck", "--strict", "--no-dangling"]).await;
    assert!(
        crate::tests::git::git(clone.path(), &["cat-file", "-e", &hidden])
            .await
            .status
            .code()
            != Some(0),
        "history reachable only from refs/pull must stay behind"
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn imports_pointer_shaped_git_reports_from_non_default_history_without_hydration() {
    let h = harness("native-import-literal-history").await;
    let cookie = h.login().await;
    let sources = tempfile::tempdir().unwrap();
    let source = sources.path().join("source");
    std::fs::create_dir(&source).unwrap();
    git(&source, &["init", "--initial-branch=main", "."]).await;
    commit(&source, "README", "ordinary repository\n", "Initial").await;
    git(&source, &["checkout", "-b", "reports"]).await;
    let report = format!(
        "version https://crab.build/spec/v1\nfile-hash {}\nsize 1024\n",
        "07".repeat(32)
    );
    commit(&source, "report.txt", &report, "Record command output").await;
    let report_commit = git(&source, &["rev-parse", "HEAD"]).await;
    let report_oid = git(&source, &["rev-parse", "HEAD:report.txt"]).await;
    git(&source, &["tag", "report", "HEAD"]).await;
    commit(&source, "report.txt", "new report\n", "Replace report").await;
    git(&source, &["checkout", "main"]).await;
    let expected = branches_and_tags(&source).await;
    let host = GitHost::serve(sources.path()).await;
    let status = start(&h, &cookie, &host.url("source")).await;
    wait_for_state(&h, &cookie, &status, "succeeded").await;
    let repository = h
        .server
        .repositories
        .get(&("team".into(), "imported".into()))
        .unwrap();
    assert_eq!(repository.open_ref_view().await.unwrap().refs(), &expected);
    let clone = tempfile::tempdir().unwrap();
    git(
        clone.path(),
        &["clone", "--mirror", &clone_url(&h, &cookie).await, "."],
    )
    .await;
    assert_eq!(branches_and_tags(clone.path()).await, expected);
    let blob = tokio::process::Command::new("git")
        .arg("-C")
        .arg(clone.path())
        .args(["cat-file", "blob", &report_oid])
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .await
        .unwrap();
    assert!(blob.status.success());
    assert_eq!(blob.stdout, report.as_bytes());
    git(clone.path(), &["fsck", "--strict", "--no-dangling"]).await;
    // The historical path must remain an ordinary Git representation in UI reads.
    let response = h.http.get(format!("{}/api/repos/team/imported/file-preview?rev={report_commit}&path_hex=7265706f72742e747874", h.origin))
        .header("cookie", &cookie).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "private, no-cache");
    let preview: serde_json::Value = response.json().await.unwrap();
    assert_eq!(preview["classification"], "OrdinaryGit");
    let view = crab_read::capsule_protocol::open_view(
        &repository.layout,
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: 16 * 1024 * 1024,
            max_frontier_bytes: 16 * 1024 * 1024,
        },
    )
    .await
    .unwrap();
    crab_read::capsule_protocol::verify_captured_installed_pointer_bytes(
        &repository.layout,
        clone.path(),
        &view,
        crab_git::walk::PointerScanLimits {
            objects: 1000,
            lookups: 10000,
            allocation_bytes: 16 * 1024 * 1024,
        },
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap();

    let token: serde_json::Value = h
        .write(
            Method::POST,
            "/api/git-token",
            &cookie,
            json!({"owner":"team","repository":"imported","access":"write"}),
        )
        .await
        .json()
        .await
        .unwrap();
    let mut push_url = url::Url::parse(&format!("{}/git/team/imported.git", h.origin)).unwrap();
    push_url.set_username("crab").unwrap();
    push_url
        .set_password(Some(token["token"].as_str().unwrap()))
        .unwrap();
    commit(&source, "copied.txt", &report, "Reuse literal Git blob").await;
    let copied_tip = git(&source, &["rev-parse", "HEAD"]).await;
    git(&source, &["push", push_url.as_str(), "HEAD:main"]).await;
    let response = h.http.get(format!("{}/api/repos/team/imported/file-preview?rev={copied_tip}&path_hex=636f706965642e747874", h.origin))
        .header("cookie", &cookie).send().await.unwrap();
    let copied: serde_json::Value = response.json().await.unwrap();
    assert_eq!(copied["classification"], "OrdinaryGit");
    commit(
        &source,
        ".gitattributes",
        "copied.txt filter=crab\n",
        "Attempt managed reuse",
    )
    .await;
    let rejected = crate::tests::git::git(&source, &["push", push_url.as_str(), "HEAD:main"]).await;
    assert!(
        !rejected.status.success(),
        "literal identity cannot bypass managed payload proof"
    );
    assert_eq!(
        repository.open_ref_view().await.unwrap().refs()["refs/heads/main"],
        copied_tip
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn external_import_rejects_managed_native_pointers_without_publishing_refs() {
    let h = harness("native-import-managed-pointer").await;
    let cookie = h.login().await;
    let sources = tempfile::tempdir().unwrap();
    let source = sources.path().join("source");
    std::fs::create_dir(&source).unwrap();
    git(&source, &["init", "--initial-branch=main", "."]).await;
    commit(
        &source,
        ".gitattributes",
        "pointer-report.txt filter=crab\n",
        "Manage native content",
    )
    .await;
    let body = format!(
        "version https://crab.build/spec/v1\nfile-hash {}\nsize 1024\n",
        "07".repeat(32)
    );
    commit(
        &source,
        "ordinary-report.txt",
        &body,
        "Literal occurrence of the same blob",
    )
    .await;
    commit(
        &source,
        "pointer-report.txt",
        &body,
        "Record pointer output",
    )
    .await;
    let host = GitHost::serve(sources.path()).await;
    let status = start(&h, &cookie, &host.url("source")).await;
    wait_for_state(&h, &cookie, &status, "failed").await;
    let failed = h.json(&status, &cookie).await;
    assert_eq!(
        failed["message"],
        "The source history contains managed Crab pointer files. External Git imports cannot copy their backing content; use a Crab-native fork with verified backing content."
    );
    assert!(
        !h.json("/api/repos", &cookie).await["repositories"]
            .as_array()
            .unwrap()
            .iter()
            .any(|repository| repository["name"] == "imported"),
        "managed native content must not bypass payload verification"
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn multipart_import_publishes_without_downloading_staged_bytes() {
    let count = Arc::new(CountingObjectStore::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    let h = harness_with_store("native-import-multipart", count.clone()).await;
    let cookie = h.login().await;
    let sources = tempfile::tempdir().unwrap();
    let source = sources.path().join("source");
    std::fs::create_dir(&source).unwrap();
    git(&source, &["init", "--initial-branch=main", "."]).await;
    // Incompressible contents force a full 16 MiB upload part and a short tail.
    let mut payload = vec![0; 20 * 1024 * 1024];
    blake3::Hasher::new().finalize_xof().fill(&mut payload);
    std::fs::write(source.join("asset"), payload).unwrap();
    git(&source, &["add", "asset"]).await;
    git(&source, &["commit", "-m", "asset"]).await;
    let host = GitHost::serve(sources.path()).await;

    count.reset();
    let status = start(&h, &cookie, &host.url("source")).await;
    wait_for_state(&h, &cookie, &status, "succeeded").await;
    let reads = count.requests();
    let staging = reads
        .iter()
        .filter(|read| read.location.contains("/git-imports/staging/"))
        .map(|read| read.kind)
        .collect::<Vec<_>>();
    assert_eq!(staging, [ObjectReadKind::Head]);
    let repository = h
        .server
        .repositories
        .get(&("team".into(), "imported".into()))
        .unwrap();
    assert_eq!(
        repository.open_ref_view().await.unwrap().refs(),
        &branches_and_tags(&source).await
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "measures Git LFS import against a local store with simulated request latency"]
async fn imports_lfs_batches_with_bounded_object_requests() {
    use object_store::throttle::ThrottledStore;
    use std::time::{Duration, Instant};

    let origin = Arc::new(ThrottledStore::new(
        object_store::memory::InMemory::new(),
        Default::default(),
    ));
    let count = Arc::new(CountingObjectStore::new(origin.clone()));
    let h = harness_with_store("native-import-batches", count.clone()).await;
    let cookie = h.login().await;
    let sources = tempfile::tempdir().unwrap();
    let source = sources.path().join("source");
    std::fs::create_dir(&source).unwrap();
    git(&source, &["init", "--initial-branch=main", "."]).await;
    let host = GitHost::serve(sources.path()).await;
    for i in 0..300 {
        let payload = format!("payload-{i}").repeat(1024);
        host.offer_lfs(payload.as_bytes());
        let pointer = crab_git::LfsPointer {
            oid: Sha256::digest(payload.as_bytes()).into(),
            size: payload.len() as u64,
            extensions: Vec::new(),
        };
        std::fs::write(source.join(format!("{i}.bin")), pointer.serialize()).unwrap();
    }
    git(&source, &["add", "."]).await;
    git(&source, &["commit", "-m", "LFS"]).await;
    origin.config_mut(|config| {
        config.wait_get_per_call = Duration::from_millis(10);
        config.wait_put_per_call = Duration::from_millis(10);
        config.wait_delete_per_call = Duration::from_millis(10);
    });
    count.reset();
    let started = Instant::now();
    let status = start(&h, &cookie, &host.url("source")).await;
    wait_for_state(&h, &cookie, &status, "succeeded").await;
    eprintln!("300 LFS objects imported in {:?}", started.elapsed());
    let reads = count.requests();
    let payload_reads = reads
        .iter()
        .filter(|read| read.location.contains("/lfs/objects/"))
        .collect::<Vec<_>>();
    // One preflight and one race check at upload. Freshly verified uploads
    // prove their contents without an extra read before publication.
    assert_eq!(payload_reads.len(), 600);
    assert!(
        payload_reads
            .iter()
            .all(|read| read.kind == ObjectReadKind::Head)
    );
    let repository = h
        .server
        .repositories
        .get(&("team".into(), "imported".into()))
        .unwrap();
    assert_eq!(
        repository.open_ref_view().await.unwrap().refs(),
        &branches_and_tags(&source).await
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn import_resumes_from_its_staged_pack_once_lfs_payloads_are_available() {
    let count = Arc::new(CountingObjectStore::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    let h = harness_with_store("native-import-lfs", count.clone()).await;
    let cookie = h.login().await;
    let sources = tempfile::tempdir().unwrap();
    let source = sources.path().join("source");
    std::fs::create_dir(&source).unwrap();
    git(&source, &["init", "--initial-branch=main", "."]).await;
    let payload = b"large payload stored outside Git".repeat(1024);
    let pointer = crab_git::LfsPointer {
        oid: Sha256::digest(&payload).into(),
        size: payload.len() as u64,
        extensions: Vec::new(),
    };
    std::fs::write(source.join("asset.bin"), pointer.serialize()).unwrap();
    git(&source, &["add", "asset.bin"]).await;
    git(&source, &["commit", "-m", "Add large file"]).await;
    let host = GitHost::serve(sources.path()).await;

    // Refs stay invisible until every pointer has a verified payload.
    let status = start(&h, &cookie, &host.url("source")).await;
    wait_for_state(&h, &cookie, &status, "failed").await;
    assert!(
        !h.json("/api/repos", &cookie).await["repositories"]
            .as_array()
            .unwrap()
            .iter()
            .any(|repository| repository["name"] == "imported"),
        "a failed import publishes no repository"
    );

    count.reset();
    host.offer_lfs(&payload);
    let resumed = h
        .write(
            Method::POST,
            &format!("{status}/resume"),
            &cookie,
            json!({}),
        )
        .await;
    assert_eq!(resumed.status(), StatusCode::ACCEPTED);
    wait_for_state(&h, &cookie, &status, "succeeded").await;
    assert_eq!(host.fetches(), 1, "the resumed job reuses its staged pack");
    let reads = count.requests();
    for path in ["/snapshots/", "/git-imports/staging/"] {
        let bodies = reads
            .iter()
            .filter(|read| {
                read.location.contains("/git-imports/")
                    && read.location.contains(path)
                    && read.kind != ObjectReadKind::Head
            })
            .count();
        assert_eq!(bodies, 1, "resume should read {path} only once");
    }

    let repository = h
        .server
        .repositories
        .get(&("team".to_owned(), "imported".to_owned()))
        .unwrap();
    let copied = crab_lfs::LfsObjectStore::new(
        repository.layout.store().clone(),
        repository.layout.repo_prefix(),
    );
    assert!(copied.exists(&pointer.oid).await.unwrap());
    let view = repository.open_ref_view().await.unwrap();
    assert_eq!(view.refs(), &branches_and_tags(&source).await);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cached_import_keeps_original_refs_and_peeled_tags_after_source_drift() {
    let h = harness("native-import-source-drift").await;
    let cookie = h.login().await;
    let sources = tempfile::tempdir().unwrap();
    let source = sources.path().join("source");
    std::fs::create_dir(&source).unwrap();
    git(&source, &["init", "--initial-branch=trunk", "."]).await;
    let payload = b"pinned import backing object".repeat(1024);
    let pointer = crab_git::LfsPointer {
        oid: Sha256::digest(&payload).into(),
        size: payload.len() as u64,
        extensions: Vec::new(),
    };
    std::fs::write(source.join("asset.bin"), pointer.serialize()).unwrap();
    git(&source, &["add", "asset.bin"]).await;
    git(&source, &["commit", "-m", "Original snapshot"]).await;
    git(&source, &["branch", "saved"]).await;
    git(&source, &["tag", "-a", "v1", "-m", "Original tag"]).await;
    let original = branches_and_tags(&source).await;
    let peeled = git(&source, &["rev-parse", "v1^{}"]).await;
    let host = GitHost::serve(sources.path()).await;
    let status = start(&h, &cookie, &host.url("source")).await;
    wait_for_state(&h, &cookie, &status, "failed").await;
    assert_eq!(host.fetches(), 1);

    // The complete original pack survives; today's names and HEAD have no
    // authority to replace the already captured import intent.
    commit(&source, "new.txt", "new upstream body\n", "Advance source").await;
    git(&source, &["branch", "-D", "saved"]).await;
    git(&source, &["tag", "-d", "v1"]).await;
    git(&source, &["tag", "-a", "v1", "-m", "Moved tag"]).await;
    git(&source, &["checkout", "-b", "next"]).await;
    host.deny_advertisement();
    host.offer_lfs(&payload);
    let resumed = h
        .write(
            Method::POST,
            &format!("{status}/resume"),
            &cookie,
            json!({}),
        )
        .await;
    assert_eq!(resumed.status(), StatusCode::ACCEPTED);
    wait_for_state(&h, &cookie, &status, "succeeded").await;
    assert_eq!(
        host.fetches(),
        1,
        "cached recovery must not fetch a new snapshot"
    );
    let repository = h
        .server
        .repositories
        .get(&("team".into(), "imported".into()))
        .unwrap();
    let view = repository.open_ref_view().await.unwrap();
    assert_eq!(view.head(), "refs/heads/trunk");
    assert_eq!(view.refs(), &original);
    let heads = repository
        .store
        .list_prefix(&repository.layout.capsule_ref_heads_prefix())
        .await
        .unwrap();
    assert_eq!(
        heads.len(),
        original.len(),
        "resumes use per-ref publication"
    );
    let clone = tempfile::tempdir().unwrap();
    git(
        clone.path(),
        &["clone", "--mirror", &clone_url(&h, &cookie).await, "."],
    )
    .await;
    assert_eq!(branches_and_tags(clone.path()).await, original);
    assert_eq!(git(clone.path(), &["rev-parse", "v1^{}"]).await, peeled);
    git(clone.path(), &["fsck", "--strict", "--no-dangling"]).await;
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_staged_pack_fetches_only_saved_oids_and_provider_refusal_keeps_the_pin() {
    let h = harness("native-import-exact-refetch").await;
    let cookie = h.login().await;
    let sources = tempfile::tempdir().unwrap();
    let source = sources.path().join("source");
    std::fs::create_dir(&source).unwrap();
    git(&source, &["init", "--initial-branch=trunk", "."]).await;
    // This provider explicitly serves old OIDs reachable from its current refs.
    git(
        &source,
        &["config", "uploadpack.allowReachableSHA1InWant", "true"],
    )
    .await;
    let payload = b"saved-object provider retention fixture".repeat(1024);
    let pointer = crab_git::LfsPointer {
        oid: Sha256::digest(&payload).into(),
        size: payload.len() as u64,
        extensions: Vec::new(),
    };
    std::fs::write(source.join("asset.bin"), pointer.serialize()).unwrap();
    git(&source, &["add", "asset.bin"]).await;
    git(&source, &["commit", "-m", "Original import"]).await;
    git(&source, &["branch", "saved"]).await;
    git(&source, &["tag", "-a", "v1", "-m", "Retained original tag"]).await;
    let expected = branches_and_tags(&source).await;
    let host = GitHost::serve(sources.path()).await;
    let status = start(&h, &cookie, &host.url("source")).await;
    wait_for_state(&h, &cookie, &status, "failed").await;
    let id = Uuid::parse_str(status.rsplit('/').next().unwrap()).unwrap();
    let session = h.json("/api/session", &cookie).await;
    let actor = crate::auth::Identity {
        issuer: session["user"]["issuer"].as_str().unwrap().into(),
        subject: session["user"]["subject"].as_str().unwrap().into(),
        name: "Fixture".into(),
    };
    let catalog = h.server.catalog().unwrap();
    let jobs = crate::git_import::jobs::Jobs::new(&catalog, &actor);
    let key = jobs.key(id);
    let job_before: serde_json::Value = serde_json::from_slice(
        &catalog
            .root()
            .store
            .get_with_etag_bounded(&key.path(catalog.root()), 144 * 1024)
            .await
            .unwrap()
            .0,
    )
    .unwrap();
    let destination = jobs.repository_id(id).unwrap();
    let record = catalog
        .load()
        .await
        .unwrap()
        .0
        .repositories
        .into_iter()
        .find(|record| record.id == destination)
        .unwrap();
    let layout = catalog.root().repository_layout(
        record
            .runtime_config(catalog.root(), "trunk")
            .unwrap()
            .prefix,
    );
    catalog
        .root()
        .store
        .delete(&catalog.root().path(&format!(
            ".crab/http-server/v1/git-imports/staging/{destination}.pack"
        )))
        .await
        .unwrap();
    commit(
        &source,
        "new.txt",
        "new visible upstream\n",
        "Advance source",
    )
    .await;
    git(&source, &["branch", "-D", "saved"]).await;
    git(&source, &["checkout", "-b", "next"]).await;
    host.deny_advertisement();
    host.allow_fetch(false);
    host.offer_lfs(&payload);
    let resume_path = format!("{status}/resume");
    let resume = || h.write(Method::POST, &resume_path, &cookie, json!({}));
    assert_eq!(resume().await.status(), StatusCode::ACCEPTED);
    wait_for_state(&h, &cookie, &status, "failed").await;
    let failed = h.json(&status, &cookie).await;
    assert_eq!(failed["resumable"], true);
    let current = crab_read::capsule_protocol::read_visible_refs(&layout)
        .await
        .unwrap();
    assert!(
        current.is_empty(),
        "provider refusal must not publish replacement refs"
    );
    let job_after: serde_json::Value = serde_json::from_slice(
        &catalog
            .root()
            .store
            .get_with_etag_bounded(&key.path(catalog.root()), 144 * 1024)
            .await
            .unwrap()
            .0,
    )
    .unwrap();
    assert_eq!(job_after["snapshot"], job_before["snapshot"]);
    host.allow_fetch(true);
    assert_eq!(resume().await.status(), StatusCode::ACCEPTED);
    wait_for_state(&h, &cookie, &status, "succeeded").await;
    assert_eq!(
        host.fetches(),
        3,
        "only original pack, refused saved wants, then saved wants"
    );
    let repository = h.server.repositories.by_id(destination).unwrap();
    let view = repository.open_ref_view().await.unwrap();
    assert_eq!(view.head(), "refs/heads/trunk");
    assert_eq!(view.refs(), &expected);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "fetches public repositories from github.com"]
async fn mirrors_public_github_repositories_with_exactly_their_branches_and_tags() {
    let h = harness("github-mirror").await;
    let cookie = h.login().await;
    let scratch = tempfile::tempdir().unwrap();
    for (index, source) in ["octocat/Hello-World", "BurntSushi/ripgrep"]
        .into_iter()
        .enumerate()
    {
        let name = format!("live-{index}");
        let url = format!("https://github.com/{source}.git");
        let id = Uuid::now_v7();
        let started = std::time::Instant::now();
        let response = h
            .write(
                Method::POST,
                "/api/imports/git",
                &cookie,
                json!({"request_id": id, "source": source, "owner": "team", "name": name, "mirror": true}),
            )
            .await;
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let status = format!("/api/imports/git/{id}");
        let state = tokio::time::timeout(std::time::Duration::from_secs(600), async {
            loop {
                let job = h.json(&status, &cookie).await;
                match job["state"].as_str().unwrap() {
                    "succeeded" | "failed" => return job,
                    _ => tokio::time::sleep(std::time::Duration::from_millis(250)).await,
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(state["state"], "succeeded", "{source}: {state}");
        eprintln!("{source}: imported in {:?}", started.elapsed());
        let advertised = git(scratch.path(), &["ls-remote", "--heads", "--tags", &url])
            .await
            .lines()
            .filter(|line| !line.ends_with("^{}"))
            .map(|line| {
                let (oid, name) = line.split_once('\t').unwrap();
                (name.to_owned(), oid.to_owned())
            })
            .collect::<BTreeMap<_, _>>();
        let repository = h
            .server
            .repositories
            .get(&("team".to_owned(), name.clone()))
            .unwrap();
        assert_eq!(
            repository.open_ref_view().await.unwrap().refs(),
            &advertised
        );
        let synced: serde_json::Value = h
            .write(
                Method::POST,
                &format!("/api/repositories/{}/mirror/sync", repository.id),
                &cookie,
                json!({}),
            )
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(synced["status"]["updated_refs"], 0, "{source}: {synced}");
        let token: serde_json::Value = h
            .write(
                Method::POST,
                "/api/git-token",
                &cookie,
                json!({"owner":"team","repository":name,"access":"read"}),
            )
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let mut remote = url::Url::parse(&format!("{}/git/team/{name}.git", h.origin)).unwrap();
        remote.set_username("crab").unwrap();
        remote
            .set_password(Some(token["token"].as_str().unwrap()))
            .unwrap();
        let clone = scratch.path().join(&name);
        std::fs::create_dir(&clone).unwrap();
        git(&clone, &["clone", "--mirror", remote.as_str(), "."]).await;
        assert_eq!(branches_and_tags(&clone).await, advertised);
        git(&clone, &["fsck", "--strict", "--no-dangling"]).await;
    }
    h.close().await;
}
