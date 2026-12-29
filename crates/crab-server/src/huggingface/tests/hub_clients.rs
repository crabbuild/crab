//! Drives the real Hugging Face clients against the Hub listener:
//!
//! ```sh
//! PATH="/path/to/venv/bin:$PATH" cargo test -p crab-server --lib \
//!     huggingface::tests::hub_clients -- --ignored --nocapture
//! ```
//!
//! `python3` on `PATH` must import `huggingface_hub` and `hf_xet`. Each phase
//! of `hub_clients.py` runs in its own process under one isolated home, so the
//! reupload phase sees the Xet cache an earlier run left, as a user would.

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use axum::http::{Method, StatusCode};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use tokio_util::sync::CancellationToken;

use super::{Listener, alice, personal_token, serve};
use crate::tests::{git, http::Harness};

/// Xet CAS requests the listener served, by route.
#[derive(Default)]
struct Cas {
    xorbs: AtomicUsize,
    shards: AtomicUsize,
    reconstructions: AtomicUsize,
    chunks: AtomicUsize,
}

impl Cas {
    fn count(&self, method: &Method, path: &str) {
        let segments: Vec<&str> = path.split('/').collect();
        let counter = match (method, segments.as_slice()) {
            (&Method::POST, ["", "xet", _, "v1", "xorbs", ..]) => &self.xorbs,
            (&Method::POST, ["", "xet", _, "v1", "shards"]) => &self.shards,
            (&Method::GET, ["", "xet", _, "v2", "reconstructions", _]) => &self.reconstructions,
            (&Method::GET, ["", "xet", _, "v2", "chunks", ..]) => &self.chunks,
            _ => return,
        };
        counter.fetch_add(1, Ordering::SeqCst);
    }

    fn snapshot(&self) -> [usize; 4] {
        [
            self.xorbs.load(Ordering::SeqCst),
            self.shards.load(Ordering::SeqCst),
            self.reconstructions.load(Ordering::SeqCst),
            self.chunks.load(Ordering::SeqCst),
        ]
    }
}

async fn serve_counted(h: &Harness) -> (Listener, Arc<Cas>) {
    let cas = Arc::new(Cas::default());
    let counted = Arc::clone(&cas);
    let app = crate::huggingface::router(
        h.server.clone(),
        crate::server::http::router(h.server.clone()),
    )
    .layer(axum::middleware::from_fn(
        move |request: axum::extract::Request, next: axum::middleware::Next| {
            counted.count(request.method(), request.uri().path());
            next.run(request)
        },
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let stop = CancellationToken::new();
    tokio::spawn(crate::huggingface::serve(
        app,
        listener,
        stop.clone().cancelled_owned(),
    ));
    (Listener { endpoint, stop }, cas)
}

/// Runs one phase of the client script with an environment of its own.
async fn phase(name: &str, work: &Path, endpoint: &str, token: &str) {
    let script = work.join("hub_clients.py");
    let home = work.join("home");
    let output = tokio::process::Command::new("python3")
        .arg("-I")
        .arg(&script)
        .arg(name)
        .arg(work)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("TMPDIR", std::env::temp_dir())
        .env("HOME", &home)
        .env("HF_HOME", home.join("huggingface"))
        .env("HF_ENDPOINT", endpoint)
        .env("HF_TOKEN", token)
        .env("HF_HUB_DISABLE_TELEMETRY", "1")
        .env("HF_HUB_DISABLE_PROGRESS_BARS", "1")
        .output()
        .await
        .expect("python3 must be on PATH");
    assert!(
        output.status.success(),
        "{name} phase failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr).replace(token, "[token]"),
    );
}

fn remote(h: &Harness, token: &str) -> url::Url {
    let mut remote = url::Url::parse(&format!("{}/alice/model.git", h.origin)).unwrap();
    remote.set_username("alice").unwrap();
    remote.set_password(Some(token)).unwrap();
    remote
}

async fn run_git(path: &Path, args: &[&str], token: &str) {
    let output = git::git(path, args).await;
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr).replace(token, "[token]")
    );
}

/// Pushes `lfs/model.bin` as a Git LFS file with plain Git, as a repository
/// that predates the Hub listener holds one.
async fn seed_lfs(h: &Harness, token: &str) {
    let repository = h
        .server
        .repositories
        .get(&("alice".to_owned(), "model".to_owned()))
        .unwrap();
    let content = vec![7_u8; 1536 * 1024];
    let object = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(object.path(), &content).unwrap();
    let pointer = crab_git::LfsPointer {
        oid: Sha256::digest(&content).into(),
        size: content.len() as u64,
        extensions: Vec::new(),
    };
    crab_lfs::LfsObjectStore::new(repository.store.clone(), &repository.config.prefix)
        .put_stream_with_size(&pointer.oid, Some(pointer.size), object.path())
        .await
        .unwrap();
    let clone = tempfile::tempdir().unwrap();
    let path = clone.path();
    run_git(path, &["clone", remote(h, token).as_str(), "."], token).await;
    std::fs::create_dir(path.join("lfs")).unwrap();
    std::fs::write(path.join("lfs/model.bin"), pointer.serialize()).unwrap();
    let rule = crab_s3_gateway::protocol::lfs_attributes_line(b"model.bin");
    std::fs::write(path.join("lfs/.gitattributes"), format!("{rule}\n")).unwrap();
    run_git(path, &["add", "lfs"], token).await;
    run_git(path, &["commit", "-m", "Seed LFS"], token).await;
    run_git(path, &["push", "origin", "main"], token).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires python3 with huggingface_hub and hf_xet"]
async fn hub_clients_upload_download_and_deduplicate_through_crab() {
    let h = Harness::with_ci_key("huggingface").await;
    let token = alice(&h).await;
    let (listener, cas) = serve_counted(&h).await;
    let work = tempfile::tempdir().unwrap();
    std::fs::write(
        work.path().join("hub_clients.py"),
        include_str!("hub_clients.py"),
    )
    .unwrap();

    phase("upload", work.path(), &listener.endpoint, &token).await;
    let [xorbs, shards, _, _] = cas.snapshot();
    assert!(xorbs > 0 && shards > 0, "uploads take the Xet path");
    eprintln!("upload phase: {xorbs} xorbs, {shards} shards");
    seed_lfs(&h, &token).await;

    // Known content uploads its shard only: the client reuses the xorbs it
    // sent earlier, and the commit rebuilds the file from staging.
    phase("reupload", work.path(), &listener.endpoint, &token).await;
    let [after, more_shards, _, _] = cas.snapshot();
    assert_eq!(after, xorbs, "a reupload sends no xorbs");
    assert!(more_shards > shards, "a reupload registers its file");

    phase("lfs", work.path(), &listener.endpoint, &token).await;
    phase("download", work.path(), &listener.endpoint, &token).await;
    let [_, _, reconstructions, chunks] = cas.snapshot();
    assert!(
        reconstructions > 0 && chunks > 0,
        "stock client downloads use v2 reconstructions and chunk URLs"
    );
    eprintln!("download phase: {reconstructions} reconstructions, {chunks} chunk fetches");

    let [xorbs_before, shards_before, _, _] = cas.snapshot();
    phase("copy", work.path(), &listener.endpoint, &token).await;
    let [xorbs_after, shards_after, _, _] = cas.snapshot();
    assert_eq!((xorbs_after, shards_after), (xorbs_before, shards_before));
    phase("pull-request", work.path(), &listener.endpoint, &token).await;
    let hash = std::fs::read_to_string(work.path().join("mixed-xet-hash")).unwrap();
    let source = copy_catalog(&h, "model", &hash).await;
    let selected = copy_catalog(&h, "isolated-copy", &hash).await;
    assert_ne!(
        source.files()[&hash].shard_hash(),
        selected.files()[&hash].shard_hash(),
        "copying one file must isolate its recipe from the shared source shard",
    );
    assert!(
        source
            .xorbs()
            .keys()
            .any(|hash| !selected.xorbs().contains_key(hash)),
        "the selected file's destination closure must exclude sibling xorbs",
    );

    // Git sees the Hub commits: Crab pointers tracked by literal rules, and
    // the LFS file still in LFS.
    let clone = tempfile::tempdir().unwrap();
    run_git(
        clone.path(),
        &["clone", remote(&h, &token).as_str(), "."],
        &token,
    )
    .await;
    let log = git::success(clone.path(), &["log", "--format=%s"]).await;
    assert_eq!(
        log.lines().collect::<Vec<_>>(),
        [
            "Copy files",
            "Replace LFS weights",
            "Copy weights",
            "Seed LFS",
            "CLI upload",
            "Add big, drop nested",
            "Add folder",
            "Add weights",
            "Add config",
            "Initial commit"
        ]
    );
    assert_eq!(
        std::fs::read(clone.path().join("config.json")).unwrap(),
        br#"{"hidden_size": 8}
"#
    );
    let pointer = std::fs::read(clone.path().join("weights/model.bin")).unwrap();
    assert!(matches!(
        crab_git::classify(&pointer),
        crab_git::PointerKind::Crab(_)
    ));
    let attributes = std::fs::read_to_string(clone.path().join("weights/.gitattributes")).unwrap();
    assert_eq!(
        attributes.trim_end(),
        crab_s3_gateway::protocol::crab_attributes_line(b"model.bin")
    );
    let pointer = std::fs::read(clone.path().join("lfs/model.bin")).unwrap();
    let crab_git::PointerKind::Lfs(pointer) = crab_git::classify(&pointer) else {
        panic!("lfs/model.bin left Git LFS");
    };
    assert_eq!(pointer.size, 600 * 1024 + 9);
    h.close().await;
}

async fn copy_catalog(
    harness: &Harness,
    name: &str,
    hash: &str,
) -> crab_metadata::capsule_protocol::PointerCatalog {
    let repository = harness
        .server
        .repositories
        .get(&("alice".to_owned(), name.to_owned()))
        .unwrap();
    let view = repository.open_git_view(&harness.server).await.unwrap();
    let lookup = view
        .pointer_catalog_lookup(
            &repository.layout,
            crab_metadata::capsule_protocol::MAX_CATALOG_BYTES,
        )
        .unwrap();
    lookup
        .files(repository.layout.store(), &[hash.to_owned()])
        .await
        .unwrap()
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires python3 with huggingface_hub and hf_xet"]
async fn stock_xet_upload_reuses_authorized_chunks_across_private_repositories() {
    use std::time::Duration;

    use axum::http::StatusCode;
    use crab_xet::chunker::GearChunker;
    use serde_json::Value;

    let h = Harness::with_ci_key("huggingface").await;
    let token = alice(&h).await;
    let listener = super::serve(&h).await;
    let seed = tempfile::tempdir().unwrap();
    let reuse = tempfile::tempdir().unwrap();
    for work in [seed.path(), reuse.path()] {
        std::fs::write(work.join("hub_clients.py"), include_str!("hub_clients.py")).unwrap();
    }
    let original: Vec<u8> = (0..524_288_u32)
        .flat_map(|number| Sha256::digest(number.to_le_bytes()))
        .collect();
    let hash = GearChunker::new().feed(&original[..512 * 1024])[0]
        .hash
        .hex();
    std::fs::write(seed.path().join("shared-seed.bin"), &original).unwrap();
    std::fs::hard_link(
        seed.path().join("shared-seed.bin"),
        reuse.path().join("shared-seed.bin"),
    )
    .unwrap();
    phase("shared-seed", seed.path(), &listener.endpoint, &token).await;

    let probe = |token: &str| {
        h.http
            .get(format!(
                "{}/api/models/alice/shared-target/xet-write-token/main",
                listener.endpoint
            ))
            .bearer_auth(token)
    };
    let cas_request = async |grant: reqwest::RequestBuilder| {
        let grant: Value = grant
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let cas = url::Url::parse(grant["casUrl"].as_str().unwrap()).unwrap();
        h.http
            .get(format!(
                "{}{}/v1/chunks/default-merkledb/{hash}",
                listener.endpoint,
                cas.path()
            ))
            .bearer_auth(grant["accessToken"].as_str().unwrap())
    };
    let request = cas_request(probe(&token)).await;
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let status = request.try_clone().unwrap().send().await.unwrap().status();
            if status == StatusCode::OK {
                break;
            }
            assert_eq!(status, StatusCode::NOT_FOUND);
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("source chunk must become discoverable from the destination");

    let catalog = h.server.catalog().unwrap();
    let repositories = &h.server.repositories;
    let source = repositories
        .get(&("alice".into(), "shared-seed".into()))
        .unwrap();
    let target = repositories
        .get(&("alice".into(), "shared-target".into()))
        .unwrap();
    let alice_session = h.login().await;
    *h.provider.mode.lock().await = "member".into();
    let bob_session = h.login().await;
    h.choose_username(&bob_session, "bob").await;
    let bob = super::personal_token(&h, &bob_session).await;
    let member_path = "/api/repos/alice/shared-target/members";
    let access = h.json(member_path, &alice_session).await;
    let mut members = access["members"].as_array().unwrap().clone();
    members.push(serde_json::json!({"subject": "bob-id", "name": "Bob", "access": "write"}));
    let session = h.json("/api/session", &alice_session).await;
    h.http
        .put(format!("{}{member_path}", h.origin))
        .header(axum::http::header::COOKIE, &alice_session)
        .header(axum::http::header::ORIGIN, &h.origin)
        .header("x-csrf-token", session["csrf"].as_str().unwrap())
        .header("x-crab-repository-id", target.id.to_string())
        .json(&serde_json::json!({
            "expected_revision": access["revision"],
            "groups": [],
            "members": members,
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let forbidden = cas_request(probe(&bob)).await.send().await.unwrap();
    assert_eq!(
        forbidden.status(),
        StatusCode::NOT_FOUND,
        "a destination writer cannot discover a private source"
    );
    // Only the fixture file was shared. A fresh Xet home must negotiate dedup.
    phase("shared-reuse", reuse.path(), &listener.endpoint, &token).await;
    let source_bytes = crate::huggingface::staged_xorb_bytes(catalog.root(), source.id).await;
    let target_bytes = crate::huggingface::staged_xorb_bytes(catalog.root(), target.id).await;
    assert!(
        (1..source_bytes / 2).contains(&target_bytes),
        "cross-repository reuse staged {target_bytes} bytes against {source_bytes} seed bytes"
    );
    eprintln!(
        "cross-repository reuse staged {target_bytes} bytes against {source_bytes} seed bytes"
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Playwright Chromium and python3 with datasets, huggingface_hub and hf_xet"]
async fn stock_dataset_push_prepares_private_splits_and_streams_the_viewed_commit() {
    let h = Harness::with_ci_key("huggingface").await;
    let cookie = h.login().await;
    h.choose_username(&cookie, "alice").await;
    let token = personal_token(&h, &cookie).await;
    let listener = serve(&h).await;
    let work = tempfile::tempdir().unwrap();
    std::fs::write(
        work.path().join("hub_clients.py"),
        include_str!("dataset_clients.py"),
    )
    .unwrap();
    phase("push", work.path(), &listener.endpoint, &token).await;
    let rev = std::fs::read_to_string(work.path().join("revision")).unwrap();
    let base = "/api/repos/alice/reviews/datasets";
    let splits = h.json(&format!("{base}/splits?rev={rev}"), &cookie).await;
    assert_eq!(splits["definition"], "readme");
    assert_eq!(splits["splits"].as_array().unwrap().len(), 2);
    assert_eq!(
        h.json("/api/datasets?q=reviews", &cookie).await["items"][0]["commit"],
        rev
    );
    let filtered = h.json("/api/datasets?tag=language%3Afr", &cookie).await;
    assert_eq!(filtered["items"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["items"][0]["name"], "typed");
    let worker = tokio::spawn(crate::api::datasets::run(h.server.clone()));
    let rows = tokio::time::timeout(std::time::Duration::from_secs(45), async {
        loop {
            let response = h
                .http
                .get(format!(
                    "{}{base}/rows?rev={rev}&config=default&split=test",
                    h.origin
                ))
                .header("cookie", &cookie)
                .send()
                .await
                .unwrap();
            if response.status() != StatusCode::ACCEPTED {
                return response.json::<Value>().await.unwrap();
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(rows["commit"], rev, "{rows}");
    assert_eq!(rows["rows"][0]["row"]["id"], 3);
    phase("viewer", work.path(), &listener.endpoint, &token).await;
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/ui/tests/qualification/huggingface-dataset.mjs");
    let status = tokio::process::Command::new("node")
        .arg(script)
        .arg(&h.origin)
        .arg(&rev)
        .arg(work.path().join("dataset-quality.yml"))
        .env("CRAB_TEST_SESSION", &cookie)
        .status()
        .await
        .unwrap();
    assert!(
        status.success(),
        "Data Studio did not show the pushed split"
    );
    use crate::actions::plan::{Event, fixture_event};
    let yaml = std::fs::read_to_string(work.path().join("dataset-quality.yml")).unwrap();
    let events = ["opened", "synchronize", "reopened"].map(|activity| Event::PullRequest {
        base: "main".into(),
        activity: activity.into(),
        changed_paths: None,
    });
    for event in events.into_iter().chain([Event::Schedule {
        cron: Some("30 5 * * *".into()),
    }]) {
        assert!(fixture_event(&yaml, event).unwrap().supports_executor());
    }
    phase("stream", work.path(), &listener.endpoint, &token).await;
    worker.abort();
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Playwright Chromium and Python datasets, huggingface_hub and hf_xet"]
async fn stock_dataset_streams_private_multimodal_shards() {
    let h = Harness::with_ci_key("huggingface").await;
    let cookie = h.login().await;
    h.choose_username(&cookie, "alice").await;
    let token = personal_token(&h, &cookie).await;
    let listener = serve(&h).await;
    let work = tempfile::tempdir().unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    std::fs::copy(
        root.join("src/huggingface/tests/media_stream.py"),
        work.path().join("hub_clients.py"),
    )
    .unwrap();
    phase("push", work.path(), &listener.endpoint, &token).await;
    let rev = std::fs::read_to_string(work.path().join("revision")).unwrap();
    let worker = tokio::spawn(crate::api::datasets::run(h.server.clone()));
    let status = tokio::process::Command::new("node")
        .arg(root.join("../../packages/ui/tests/qualification/dataset-media-stream.mjs"))
        .arg(&h.origin)
        .arg(rev)
        .env("CRAB_TEST_SESSION", &cookie)
        .status()
        .await
        .unwrap();
    assert!(status.success(), "Private media qualification failed");
    phase("stream", work.path(), &listener.endpoint, &token).await;
    worker.abort();
    h.close().await;
}
