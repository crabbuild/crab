use std::{sync::Arc, time::Duration};

use crab_coordination::PublicationPin;
use crab_storage::Store;
use futures_util::StreamExt;

use super::{Bucket, Host, ShutdownMode};
use crate::{
    git::receive::fence,
    repository::Repository,
    storage_root::StorageRoot,
    tests::{git::success, requests::Requests, tls::IdentityFiles},
};

async fn start(
    local: &std::path::Path,
    files: &IdentityFiles,
    checkout: &std::path::Path,
) -> (Host, Arc<Repository>, Arc<Requests>) {
    let bucket = Bucket::open_dev(&local.join("cellar.sqlite")).unwrap();
    let requests = Arc::new(Requests::default());
    let host = Host::start_with_catalog(
        local,
        "fence-requests",
        files,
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
    success(
        checkout,
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    (host, repo, requests)
}

#[tokio::test(flavor = "multi_thread")]
async fn push_decision_pins_through_the_receive_gc_admission() {
    let local = tempfile::tempdir().unwrap();
    let files = IdentityFiles::generate();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let (host, repo, requests) = start(local.path(), &files, path).await;
    let server = host.server.as_ref().unwrap();
    // Deferred maintenance keeps its own generation-owner fences out of the window.
    let permits = u32::try_from(server.maintenance_admission.available_permits()).unwrap();
    let maintenance = server
        .maintenance_admission
        .clone()
        .acquire_many_owned(permits)
        .await
        .unwrap();
    let url = format!("{}/git/team/repo.git", host.origin);
    std::fs::write(path.join("README.md"), "first\n").unwrap();
    success(path, &["add", "README.md"]).await;
    success(path, &["commit", "-m", "first"]).await;
    // The first push creates both fence states; measure a steady-state push.
    success(path, &["push", &url, "main"]).await;
    std::fs::write(path.join("README.md"), "second\n").unwrap();
    success(path, &["commit", "-am", "second"]).await;
    // The owner would log this push. Another direct publication sends it here.
    let _direct = fence::hold_refs(server, &repo).await.unwrap();
    // The log that took the first push closes first, and then retires its own pins.
    let bucket = requests.bucket();
    for domain in [repo.layout.global_prefix(), repo.layout.repo_prefix()] {
        let pins = || PublicationPin::repositories(bucket.inner(), domain).unwrap();
        while pins().next().await.is_some() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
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

#[tokio::test(flavor = "multi_thread")]
async fn git_recreation_replaces_only_the_deleted_workflow_id() {
    let local = tempfile::tempdir().unwrap();
    let files = IdentityFiles::generate();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let (host, repo, _) = start(local.path(), &files, path).await;
    let url = format!("{}/git/team/repo.git", host.origin);
    // Exercise continuity through a real owner and two pushes with no dispatch between.
    let workflows = path.join(".github/workflows");
    std::fs::create_dir_all(&workflows).unwrap();
    let source = "on: workflow_dispatch\njobs: {build: {runs-on: ubuntu-latest, steps: [{run: echo build}]}}";
    std::fs::write(workflows.join("keep.yml"), source).unwrap();
    let publish = async |present: bool| {
        let file = workflows.join("ci.yml");
        if present {
            std::fs::write(file, source).unwrap();
        } else {
            std::fs::remove_file(file).unwrap();
        }
        success(path, &["add", ".github"]).await;
        success(path, &["commit", "-m", "update workflows"]).await;
        success(path, &["push", &url, "main"]).await;
    };
    let client = reqwest::Client::new();
    let dispatch = async |name: &str| {
        let commit = success(path, &["rev-parse", "HEAD"]).await;
        let response = client
            .post(format!(
                "{}/api/repos/team/repo/actions/workflows/{name}/dispatch",
                host.origin
            ))
            .header("origin", &host.origin)
            .header("x-crab-repository-id", repo.id.to_string())
            .json(
                &serde_json::json!({"submission_id":uuid::Uuid::now_v7(),"expected_commit":commit}),
            )
            .send()
            .await
            .unwrap();
        let status = response.status();
        let body = response.text().await.unwrap();
        assert_eq!(status, reqwest::StatusCode::ACCEPTED, "{body}");
        serde_json::from_str::<serde_json::Value>(&body).unwrap()["run"]["workflow"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    publish(true).await;
    let prior = dispatch("ci.yml").await;
    let stable = dispatch("keep.yml").await;
    publish(false).await;
    publish(true).await;
    assert_ne!(dispatch("ci.yml").await, prior);
    assert_eq!(dispatch("keep.yml").await, stable);
    host.stop(ShutdownMode::Preserve).await;
}
