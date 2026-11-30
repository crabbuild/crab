use super::Harness;
use crate::tests::git;
use reqwest::Method;
use serde_json::{Value, json};

pub(crate) async fn searchable_repository(
    h: &Harness,
    account: &str,
    owner: &str,
    name: &str,
    files: impl IntoIterator<Item = (String, String)>,
) -> (tempfile::TempDir, url::Url, String) {
    let token: Value = h
        .write(
            Method::POST,
            "/api/git-token",
            account,
            json!({"owner":owner,"repository":name,"access":"write"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut remote = url::Url::parse(&format!("{}/git/{owner}/{name}.git", h.origin)).unwrap();
    remote.set_username("crab").unwrap();
    remote.set_password(token["token"].as_str()).unwrap();
    let source = tempfile::tempdir().unwrap();
    let path = source.path();
    git::success(
        path,
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    for (filename, data) in files {
        let file = path.join(filename);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, data).unwrap();
    }
    git::success(path, &["add", "."]).await;
    git::success(path, &["commit", "-m", "Make code searchable"]).await;
    git::push_workspace_fixture(path, &remote).await;
    let oid = git::success(path, &["rev-parse", "HEAD"]).await;
    (source, remote, oid)
}
