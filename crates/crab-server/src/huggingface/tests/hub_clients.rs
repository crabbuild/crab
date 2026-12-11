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

use axum::http::Method;
use sha2::{Digest as _, Sha256};
use tokio_util::sync::CancellationToken;

use super::{Listener, alice};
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
            (&Method::GET, ["", "xet", _, "v1", "reconstructions", _]) => &self.reconstructions,
            (&Method::GET, ["", "xet", _, "chunks", ..]) => &self.chunks,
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
        "downloads take the Xet path"
    );
    eprintln!("download phase: {reconstructions} reconstructions, {chunks} chunk fetches");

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
