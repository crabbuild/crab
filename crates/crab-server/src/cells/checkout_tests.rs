use super::*;
use crate::tests::{auth_state::DelayedAuth, git, http::Harness};
use reqwest::Method;
use serde_json::Value;

#[test]
fn a_ticket_admits_one_commit_to_one_sandbox() {
    let key = SigningKey::from_bytes(&rand::random());
    let source = Source {
        repository: Uuid::now_v7(),
        owner_epoch: 3,
        commit: "a".repeat(40),
    };
    let ticket = source.ticket("ActionSandbox:1", &key).unwrap();
    let verify = |ticket: &[u8], scope, key: &SigningKey| {
        Source::verify(ticket, scope, &key.verifying_key()).ok()
    };
    assert_eq!(verify(&ticket, "ActionSandbox:1", &key), Some(source));
    assert_eq!(verify(&ticket, "ActionSandbox:2", &key), None);
    let another = String::from_utf8(ticket.clone()).unwrap();
    let another = another.replace("aaaa", "bbbb");
    assert_eq!(verify(another.as_bytes(), "ActionSandbox:1", &key), None);
    let stranger = SigningKey::from_bytes(&rand::random());
    assert_eq!(verify(&ticket, "ActionSandbox:1", &stranger), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_commit_with_many_folders_becomes_one_pack_with_few_requests() {
    let origin = std::sync::Arc::new(DelayedAuth::default());
    let store = crab_storage::Store::new(origin.clone());
    let h = Harness::new_with_store(false, false, store).await;
    let alice = h.login().await;
    let body = json!({"owner":"team","repository":"private","access":"write"});
    let token = h
        .write(Method::POST, "/api/git-token", &alice, body)
        .await
        .json::<Value>()
        .await
        .unwrap();
    let work = tempfile::tempdir().unwrap();
    let path = work.path();
    git::success(path, &["init", "--initial-branch=main", "."]).await;
    for i in 0..1200 {
        let folder = path.join(format!("packages/{i}"));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("index"), format!("package {i}")).unwrap();
        std::fs::write(folder.join("version"), "1").unwrap();
    }
    std::os::unix::fs::symlink("packages/7/index", path.join("linked")).unwrap();
    git::success(path, &["add", "."]).await;
    let submodule = format!("160000,{},vendored", "c".repeat(40));
    git::success(path, &["update-index", "--add", "--cacheinfo", &submodule]).await;
    git::success(path, &["commit", "-m", "packages"]).await;
    // The job needs only a part of what the push stored.
    for i in 0..300 {
        std::fs::write(path.join(format!("packages/{i}/version")), format!("2.{i}")).unwrap();
    }
    git::success(path, &["commit", "-m", "versions", "packages"]).await;
    let commit = git::success(path, &["rev-parse", "HEAD"]).await;
    let remote = format!("{}/git/team/private.git", h.origin);
    let token = token["token"].as_str().unwrap();
    assert!(git::with_http_token(path, token, &["push", &remote, "main"]).await);

    let repo = h.server.repositories.values()[0].clone();
    let mut source = Source {
        repository: repo.id,
        owner_epoch: repo.ownership_epoch,
        commit: commit.clone(),
    };
    let requests = || std::mem::take(&mut *origin.requests.lock().unwrap());
    requests();
    let pack = source.pack(&h.server).await.unwrap();
    let used = requests();
    source.owner_epoch += 1;
    let transferred = source.pack(&h.server).await;
    h.close().await;

    // As in a job, where Git can ask nobody for a missing object.
    let job = tempfile::tempdir().unwrap();
    let job = job.path();
    git::success(job, &["init", "."]).await;
    let name = format!(".git/objects/pack/pack-{commit}.pack");
    std::fs::copy(pack.path(), job.join(&name)).unwrap();
    git::success(job, &["index-pack", &name]).await;
    std::fs::write(job.join(".git/shallow"), format!("{commit}\n")).unwrap();
    git::success(job, &["checkout", "--quiet", "--detach", &commit]).await;
    let read = |file: &str| std::fs::read_to_string(job.join(file)).unwrap();
    assert_eq!(
        [
            read("linked"),
            read("packages/299/version"),
            read("packages/1199/version")
        ],
        ["package 7", "2.299", "1"]
    );
    assert_eq!(
        git::success(job, &["rev-list", "--count", "HEAD"]).await,
        "1"
    );
    assert_eq!(git::success(job, &["status", "--porcelain"]).await, "");
    eprintln!("checkout of 1,200 folders: {used:?}");
    // A request per folder would exceed this many times over.
    assert!(used.gets + used.heads <= 64, "{used:?}");
    assert!(matches!(transferred, Err(Error::AccessDenied)));
}
