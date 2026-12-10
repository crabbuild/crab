use std::io::Write as _;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::server::http::router;
use crate::tests::git::{git, success};
use crate::tests::server as fixtures;

/// Git cuts a shallow client's walk only at its own boundaries, so a merge of
/// a branch that forked behind the boundary carries that branch's history.
/// The side history outruns the native producer's 1,024-commit walk budget.
#[tokio::test(flavor = "multi_thread")]
async fn shallow_clone_fetch_follows_merges_past_its_boundary() {
    let server = fixtures::fixture().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop = CancellationToken::new();
    let stopped = stop.clone();
    let app = router(Arc::clone(&server));
    let http = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(stopped.cancelled_owned())
            .await
            .unwrap();
    });
    let url = format!("http://127.0.0.1:{port}/git/team/repo.git");
    let source = tempfile::tempdir().unwrap();
    let path = source.path();
    success(
        path,
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    let mut commits = Vec::new();
    for generation in 1..=3 {
        std::fs::write(
            path.join("history.txt"),
            format!("generation {generation}\n"),
        )
        .unwrap();
        success(path, &["add", "history.txt"]).await;
        success(path, &["commit", "-m", &format!("generation {generation}")]).await;
        commits.push(success(path, &["rev-parse", "HEAD"]).await);
    }
    success(path, &["push", &url, "main"]).await;
    let client = tempfile::tempdir().unwrap();
    success(
        client.path(),
        &[
            "-c",
            "protocol.version=2",
            "clone",
            "--depth=1",
            "--branch",
            "main",
            &url,
            ".",
        ],
    )
    .await;

    let commit = "commit refs/heads/side\ncommitter Crab Test <crab@example.invalid> 1 +0000\ndata 4\nside\n";
    let mut side_history = format!(
        "{commit}from {}\nM 100644 inline side.txt\ndata 5\nside\n\n",
        commits[0]
    );
    side_history.push_str(&format!("{commit}\n").repeat(1_100));
    let mut import = std::process::Command::new("git")
        .args(["fast-import", "--quiet"])
        .current_dir(path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    import
        .stdin
        .take()
        .unwrap()
        .write_all(side_history.as_bytes())
        .unwrap();
    assert!(import.wait().unwrap().success());
    let side = success(path, &["rev-parse", "side"]).await;
    success(path, &["merge", "--no-ff", "-m", "merge side", "side"]).await;
    let merge = success(path, &["rev-parse", "HEAD"]).await;
    success(path, &["push", &url, "main"]).await;

    success(
        client.path(),
        &["-c", "protocol.version=2", "fetch", "origin", "main"],
    )
    .await;
    for (object, expected) in [
        (&merge, true),
        (&side, true),
        (&commits[0], true),
        (&commits[1], false),
    ] {
        let present = git(client.path(), &["cat-file", "-e", object])
            .await
            .status
            .success();
        assert_eq!(present, expected, "{object}");
    }
    assert_eq!(
        std::fs::read_to_string(client.path().join(".git/shallow")).unwrap(),
        format!("{}\n", commits[2])
    );
    success(client.path(), &["fsck", "--connectivity-only"]).await;

    stop.cancel();
    http.await.unwrap();
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}
