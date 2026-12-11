use std::sync::Arc;

use reqwest::{StatusCode, header, redirect::Policy};
use serde_json::{Value, json};

use super::{
    Bucket, Host, ShutdownMode,
    process::{get_session, git, git_authenticated, login, run},
};
use crate::{
    cells::{Address, directory::security_audit},
    storage_root::StorageRoot,
    tests::{http::start_provider, tls::IdentityFiles},
};

#[tokio::test(flavor = "multi_thread")]
async fn mints_and_uses_git_token_before_replica_catalog_refresh() {
    let local = tempfile::tempdir().unwrap();
    let bucket = Bucket::open_dev(&local.path().join("cellar.sqlite")).unwrap();
    let files = IdentityFiles::generate();
    let root = StorageRoot::memory(
        crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new())),
        "git-token-refresh",
    );
    let (provider, provider_task) = start_provider(0).await;
    *provider.mode.lock().await = "valid".into();
    let start = |name| {
        Host::start_with_catalog(
            local.path(),
            name,
            &files,
            (bucket.clone(), bucket.clone()),
            crate::CellDurabilityMode::Object,
            Some(root.clone()),
            Some(&provider.issuer),
        )
    };
    let owner = start("repository-owner").await;
    let issuer = start("token-issuer").await;
    let owner_server = owner.server.as_ref().unwrap();
    let issuer_server = issuer.server.as_ref().unwrap();
    let auth = issuer_server.auth.as_ref().unwrap();
    owner
        .cells
        .client
        .initialize(Address::Directory)
        .await
        .unwrap();
    owner
        .cells
        .client
        .command::<security_audit::Prepare>(
            Address::Directory,
            crate::app::mutation_identity().unwrap(),
            (),
        )
        .await
        .unwrap();
    for frame in 0..100 {
        if serde_json::to_value(auth.prepare_account_audit().await.unwrap()).unwrap()["state"]
            == "ready"
        {
            break;
        }
        assert!(
            frame < 99,
            "fresh authentication preparation did not finish"
        );
    }

    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .build()
        .unwrap();
    let cookie = login(&http, &issuer.origin, "/").await;
    let session = get_session(&http, &issuer.origin, &cookie).await;
    let audit = auth
        .reconcile_account_audit(&issuer.cells.client)
        .await
        .unwrap();
    assert_eq!(audit.failed, 0);

    let catalog = owner_server.catalog().unwrap();
    let repo = catalog
        .create_repository(
            "team".into(),
            "private".into(),
            "team/private".into(),
            "main".into(),
            String::new(),
            vec![crate::RepositoryMember {
                subject: "alice-id".into(),
                name: "Alice".into(),
                access: crate::RepositoryAccess::Admin,
            }],
        )
        .await
        .unwrap();
    let issue = || {
        http.post(format!("{}/api/git-token", issuer.origin))
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, &issuer.origin)
            .header("x-csrf-token", session["csrf"].as_str().unwrap())
            .json(&json!({"owner":"team", "repository":"private", "access":"write"}))
            .send()
    };
    assert_eq!(issue().await.unwrap().status(), StatusCode::FORBIDDEN);
    catalog.initialize_repository(repo.id).await.unwrap();
    owner_server
        .install_catalog(catalog.load().await.unwrap().0)
        .await
        .unwrap();

    // Host has no background catalog refresh. Only the writer installs the
    // new record, so issuance cannot pass by winning a refresh race.
    assert!(issuer_server.repositories.by_id(repo.id).is_none());
    let issued = issue().await.unwrap();
    assert_eq!(issued.status(), StatusCode::OK);
    let issued: Value = issued.json().await.unwrap();
    let token = issued["token"].as_str().unwrap();

    let remote = format!("{}/git/team/private.git", owner.origin);
    let source = local.path().join("source");
    std::fs::create_dir(&source).unwrap();
    run(git().current_dir(&source).args(["init", "-b", "main"])).await;
    run(git().current_dir(&source).args([
        "-c",
        "user.name=Alice",
        "-c",
        "user.email=alice@example.test",
        "commit",
        "--allow-empty",
        "-m",
        "First authenticated push",
    ]))
    .await;
    let commit = run(git().current_dir(&source).args(["rev-parse", "HEAD"])).await;
    run(git_authenticated(token).current_dir(&source).args([
        "push",
        &remote,
        "HEAD:refs/heads/main",
    ]))
    .await;
    let advertised =
        run(git_authenticated(token).args(["ls-remote", &remote, "refs/heads/main"])).await;
    assert_eq!(advertised, format!("{commit}\trefs/heads/main"));
    assert!(issuer_server.repositories.by_id(repo.id).is_none());

    issuer.stop(ShutdownMode::Preserve).await;
    owner.stop(ShutdownMode::Preserve).await;
    provider_task.abort();
    let _ = provider_task.await;
}
