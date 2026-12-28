use super::*;
use crate::tests::{auth_state::DelayedAuth, git, http::Harness};
use reqwest::Method;
use serde_json::Value;

#[test]
fn a_ticket_admits_its_commits_to_one_sandbox() {
    let key = SigningKey::from_bytes(&rand::random());
    let source = Source {
        repository: Uuid::now_v7(),
        owner_epoch: Some(3),
        commit: "a".repeat(40),
        reference: Some("refs/heads/main".into()),
        depth: 1,
        comparison: None,
    };
    let action = Source {
        owner_epoch: None,
        commit: "c".repeat(40),
        reference: None,
        ..source.clone()
    };
    let sources = [source, action];
    let ticket = Source::ticket(&sources, "ActionSandbox:1", &key).unwrap();
    let verify = |ticket: &[u8], scope, key: &SigningKey| {
        Source::verify(ticket, scope, &key.verifying_key()).ok()
    };
    assert_eq!(
        verify(&ticket, "ActionSandbox:1", &key),
        Some(sources.into())
    );
    assert_eq!(verify(&ticket, "ActionSandbox:2", &key), None);
    let another = String::from_utf8(ticket.clone()).unwrap();
    let another = another.replace("cccc", "bbbb");
    assert_eq!(verify(another.as_bytes(), "ActionSandbox:1", &key), None);
    let stranger = SigningKey::from_bytes(&rand::random());
    assert_eq!(verify(&ticket, "ActionSandbox:1", &stranger), None);
}

#[test]
fn a_checkout_selects_the_branch_unless_it_asks_for_the_commit() {
    let (id, commit) = (Uuid::now_v7(), "c".repeat(40));
    let mut run: Run = serde_json::from_value(json!({
        "key": {"repository": id, "run": id, "attempt": 1},
        "workflow": id, "event": id, "source_transaction": "t",
        "full_name": "team/private", "path": ".github/workflows/ci.yml",
        "reference": "refs/heads/main", "commit": commit, "owner_epoch": 1,
        "plan_digest": "", "queued_ms": 0, "source_expires_ms": 0,
        "queue_deadline_ms": 0, "deadline_ms": 0,
    }))
    .unwrap();
    for (name, selected) in [
        ("", "refs/heads/main"),
        ("refs/heads/main", "refs/heads/main"),
        (commit.as_str(), commit.as_str()),
    ] {
        let step = json!({"uses": "actions/checkout@v4", "with": {"ref": name}});
        let mut first = Instruction::default();
        first.step = step.as_object().cloned();
        let sources = Source::all(&run, &first).unwrap();
        assert_eq!(sources[0].reference.as_deref(), Some(selected));
        assert_eq!(sources[0].commit, commit);
    }
    let previous = "b".repeat(40);
    run.push = Some(crate::cells::repository::actions::push::Origin {
        plan: "p".into(),
        previous: Some(previous.clone()),
        comparison: None,
    });
    for depth in [0, 1, 2] {
        let step = json!({"uses":"actions/checkout@v4", "with":{"fetch-depth":depth}});
        let mut first = Instruction::default();
        first.step = step.as_object().cloned();
        let sources = Source::all(&run, &first).unwrap();
        assert_eq!(
            sources[0].comparison.as_ref(),
            (depth == 0).then_some(&previous)
        );
    }
}

async fn pushed(h: &Harness, path: &std::path::Path, refs: &[&str]) {
    let alice = h.login().await;
    let body = json!({"owner":"team","repository":"private","access":"write"});
    let token = h
        .write(Method::POST, "/api/git-token", &alice, body)
        .await
        .json::<Value>()
        .await
        .unwrap();
    let remote = format!("{}/git/team/private.git", h.origin);
    let push = [&["push", &remote], refs].concat();
    let token = token["token"].as_str().unwrap();
    assert!(git::with_http_token(path, token, &push).await);
}

// As in a job, where Git can ask nobody for a missing object.
async fn checked_out(checkout: &Checkout) -> tempfile::TempDir {
    let job = tempfile::tempdir().unwrap();
    let path = job.path();
    git::success(path, &["init", "."]).await;
    let pack = ".git/objects/pack/pack-1.pack";
    std::fs::copy(checkout.pack.path(), path.join(pack)).unwrap();
    git::success(path, &["index-pack", pack]).await;
    let files: BTreeMap<String, Option<String>> = serde_json::from_slice(&checkout.files).unwrap();
    for (name, text) in files {
        if let Some(text) = text.filter(|text| !text.is_empty()) {
            std::fs::write(path.join(".git").join(name), text).unwrap();
        }
    }
    git::success(path, &["reset", "--quiet", "--hard"]).await;
    job
}

#[tokio::test(flavor = "multi_thread")]
async fn a_commit_with_many_folders_becomes_one_pack_with_few_requests() {
    let origin = std::sync::Arc::new(DelayedAuth::default());
    let store = crab_storage::Store::new(origin.clone());
    let h = Harness::new_with_store(false, false, store).await;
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
    pushed(&h, path, &["main"]).await;

    let repo = h.server.repositories.values()[0].clone();
    let mut source = Source {
        repository: repo.id,
        owner_epoch: Some(repo.ownership_epoch),
        commit,
        reference: Some("refs/pull/1/merge".into()),
        depth: 1,
        comparison: None,
    };
    let cancel = CancellationToken::new();
    let requests = || std::mem::take(&mut *origin.requests.lock().unwrap());
    requests();
    let checkout = source.prepare(&h.server, &[], &cancel).await.unwrap();
    let used = requests();
    source.owner_epoch = Some(repo.ownership_epoch + 1);
    let transferred = source.prepare(&h.server, &[], &cancel).await.err();
    h.close().await;

    let job = checked_out(&checkout).await;
    let job = job.path();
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
    assert!(matches!(transferred, Some(Error::AccessDenied)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "exports the committed Crab tree to a fresh CRAB_AGENT_CHECKOUT directory for the offline guest trial"]
async fn agent_checkout_exports_the_crab_tree_for_the_guest() {
    let export = std::path::PathBuf::from(std::env::var_os("CRAB_AGENT_CHECKOUT").unwrap());
    assert!(export.is_absolute());
    let mut directory = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut directory, 0o700);
    directory.create(&export).unwrap();
    let input = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let pin = git::success(input, &["rev-parse", "HEAD"]).await;
    let tree = git::success(input, &["rev-parse", &format!("{pin}^{{tree}}")]).await;
    // Push only the frozen tree through native receive. No working files,
    // prior commits or source repository configuration enter the guest.
    let tmp = tempfile::tempdir().unwrap();
    let local = tmp.path().join("crab.git");
    git::bare_with_alternates(input, &local).await;
    git::success(&local, &["config", "pack.threads", "1"]).await;
    let commit = git::success(&local, &["commit-tree", &tree, "-m", &pin]).await;
    git::success(&local, &["update-ref", "refs/heads/main", &commit]).await;
    let store = Arc::new(DelayedAuth::default());
    let h = Harness::new_with_store(false, false, crab_storage::Store::new(store.clone())).await;
    pushed(&h, &local, &["main"]).await;
    let repo = h.server.repositories.values()[0].clone();
    // Join the push's background index writes before measuring checkout.
    repo.finish_maintenance().await.unwrap();
    let source = Source {
        repository: repo.id,
        owner_epoch: Some(repo.ownership_epoch),
        reference: Some(commit.clone()),
        commit: commit.clone(),
        depth: 1,
    };
    let counts = || std::mem::take(&mut *store.requests.lock().unwrap());
    let _ = counts();
    let started = std::time::Instant::now();
    let checkout = source
        .prepare(&h.server, &[], &CancellationToken::new())
        .await;
    let used = counts();
    eprintln!("checkout at {pin} in {:?}: {used:?}", started.elapsed());
    h.close().await;
    let checkout = checkout.unwrap();
    assert!(used.gets + used.heads + used.lists <= 8192 && used.read_bytes <= 1 << 30);
    assert_eq!((used.puts, used.deletes), (0, 0));
    let bytes = tokio::fs::copy(checkout.pack.path(), export.join("source.pack"))
        .await
        .unwrap();
    assert_eq!(bytes, checkout.pack.size());
    eprintln!("tree {tree}, {bytes} pack bytes");
    std::fs::write(
        export.join("source.json"),
        json!({"commit":commit,"tree":tree}).to_string(),
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_checkout_brings_the_history_that_its_depth_asks_for() {
    let h = Harness::new(false).await;
    let work = tempfile::tempdir().unwrap();
    let path = work.path();
    git::success(path, &["init", "--initial-branch=main", "."]).await;
    for text in ["one", "two", "three"] {
        std::fs::write(path.join("file"), text).unwrap();
        git::success(path, &["add", "."]).await;
        git::success(path, &["commit", "-m", text]).await;
    }
    let commit = git::success(path, &["rev-parse", "HEAD"]).await;
    git::success(path, &["tag", "-a", "v1", "-m", "first", "HEAD~2"]).await;
    git::success(path, &["checkout", "-b", "topic", "HEAD~1"]).await;
    std::fs::write(path.join("other"), "topic").unwrap();
    git::success(path, &["add", "."]).await;
    git::success(path, &["commit", "-m", "topic"]).await;
    // The run belongs to a commit that its branch has left behind since.
    git::success(path, &["branch", "-f", "next", "main"]).await;
    git::success(path, &["branch", "-f", "main", "main~1"]).await;
    pushed(&h, path, &["main", "topic", "next", "v1"]).await;

    let repo = h.server.repositories.values()[0].clone();
    let mut found = Vec::new();
    for depth in [1, 2, 5, 0] {
        let source = Source {
            repository: repo.id,
            owner_epoch: Some(repo.ownership_epoch),
            commit: commit.clone(),
            reference: Some("refs/heads/main".into()),
            depth,
            comparison: None,
        };
        let cancel = CancellationToken::new();
        let checkout = source.prepare(&h.server, &[], &cancel).await.unwrap();
        let job = checked_out(&checkout).await;
        let job = job.path();
        assert_eq!(std::fs::read_to_string(job.join("file")).unwrap(), "three");
        assert_eq!(git::success(job, &["status", "--porcelain"]).await, "");
        assert_eq!(
            git::success(job, &["branch", "--show-current"]).await,
            "main"
        );
        assert_eq!(
            git::success(job, &["rev-parse", "origin/main"]).await,
            commit
        );
        git::success(job, &["fsck", "--connectivity-only"]).await;
        let commits = git::success(job, &["rev-list", "--count", "HEAD"]).await;
        let names = git::success(job, &["for-each-ref", "--format=%(refname:short)"]).await;
        found.push((commits, names.replace('\n', " ")));
    }
    h.close().await;
    let branch = "main origin/main";
    let all = "main origin/main origin/next origin/topic v1";
    let expected = [("1", branch), ("2", branch), ("3", branch), ("3", all)];
    assert_eq!(found, expected.map(|(n, names)| (n.into(), names.into())));
}

// Everybody can take an action from a public repository. A private one needs
// its ID in the approval of the run.
#[tokio::test(flavor = "multi_thread")]
async fn the_repository_of_a_shared_action_must_let_the_job_read_it() {
    let h = Harness::new(false).await;
    let work = tempfile::tempdir().unwrap();
    let path = work.path();
    git::success(path, &["init", "--initial-branch=main", "."]).await;
    std::fs::write(path.join("action.yml"), "runs:").unwrap();
    git::success(path, &["add", "."]).await;
    git::success(path, &["commit", "-m", "action"]).await;
    pushed(&h, path, &["main"]).await;
    let repo = h.server.repositories.values()[0].clone();
    let source = Source {
        repository: repo.id,
        owner_epoch: None,
        commit: git::success(path, &["rev-parse", "HEAD"]).await,
        reference: None,
        depth: 1,
        comparison: None,
    };
    let cancel = CancellationToken::new();
    let prepare = async |source: &Source, private: &[Uuid]| {
        let found = source.prepare(&h.server, private, &cancel).await;
        found.map_err(|error| match error {
            Error::Invalid(reason) => source.explain(&h.server, reason.into()),
            error => panic!("{error:?}"),
        })
    };
    let reason = async |source: &Source, private: &[Uuid]| {
        let problem = prepare(source, private).await.err();
        problem.unwrap_or_default()
    };
    let other = Uuid::now_v7();
    let hidden = reason(&source, &[other]).await;
    let named = prepare(&source, &[other, repo.id]).await.unwrap();
    let gone = Source {
        commit: "d".repeat(40),
        ..source.clone()
    };
    let gone = reason(&gone, &[repo.id]).await;
    let deleted = Source {
        repository: other,
        ..source.clone()
    };
    let deleted = reason(&deleted, &[other]).await;
    h.publish(repo.id).await;
    prepare(&source, &[]).await.unwrap();
    h.close().await;

    assert!(hidden.starts_with("team/private: This repository is private"));
    assert!(gone.contains("no longer has the commit"), "{gone}");
    assert!(deleted.contains("does not exist anymore"), "{deleted}");
    let job = checked_out(&named).await;
    let files = git::success(job.path(), &["ls-files"]).await;
    assert_eq!(files, "action.yml");
    let detached = std::fs::read_to_string(job.path().join(".git/HEAD")).unwrap();
    assert_eq!(detached.trim(), source.commit);
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the isolated Linux runsc qualification daemon"]
async fn a_commit_reaches_the_disk_of_a_job_unless_it_does_not_fit() {
    use crate::tests::actions::{docker, image};
    use sha2::{Digest, Sha256};
    let h = Harness::new(false).await;
    let work = tempfile::tempdir().unwrap();
    let path = work.path();
    git::success(path, &["init", "--initial-branch=main", "."]).await;
    let noise = (0..5 << 19).flat_map(|_| rand::random::<[u8; 8]>());
    std::fs::write(path.join("noise"), noise.collect::<Vec<_>>()).unwrap();
    git::success(path, &["add", "."]).await;
    git::success(path, &["commit", "-m", "noise"]).await;
    pushed(&h, path, &["main"]).await;
    let repo = h.server.repositories.values()[0].clone();
    let source = Source {
        repository: repo.id,
        owner_epoch: Some(repo.ownership_epoch),
        commit: git::success(path, &["rev-parse", "HEAD"]).await,
        reference: Some("refs/heads/main".into()),
        depth: 1,
        comparison: None,
    };
    let action = Source {
        reference: None,
        ..source.clone()
    };
    let cancel = CancellationToken::new();
    let checkout = source.prepare(&h.server, &[], &cancel).await.unwrap();
    h.close().await;

    let engine = watchdog::engine().unwrap();
    let id = docker(&[
        "run",
        "-d",
        "--network=none",
        "--cap-drop=ALL",
        "--runtime=runsc",
        "--entrypoint",
        "/bin/sleep",
        &image("crab-runsc-probe"),
        "120",
    ]);
    let inside = |script: &str| docker(&["exec", "--user=65534:65534", &id, "sh", "-c", script]);
    // This leaves less than 20 of the 128 MiB.
    inside("head -c 118M /dev/zero > /tmp/job/filler");
    let refused = write(&engine, &id, &source, &checkout).await;
    let left = inside("ls /tmp/job; rm /tmp/job/filler");
    let ready = write(&engine, &id, &source, &checkout).await;
    let copied = inside("sha256sum < /tmp/job/source.pack; cat /tmp/job/source.json");
    // The second commit of a job must not replace the first.
    let shared = write(&engine, &id, &action, &checkout).await;
    let names = inside("cd /tmp/job && ls");
    docker(&["rm", "-f", &id]);

    let sent = Sha256::digest(std::fs::read(checkout.pack.path()).unwrap());
    let files = String::from_utf8(checkout.files).unwrap();
    assert_eq!(refused.unwrap(), Delivery::Refused(FULL.into()));
    assert_eq!(left, "filler");
    assert_eq!(ready.unwrap(), Delivery::Ready);
    assert_eq!(shared.unwrap(), Delivery::Ready);
    let named = format!("source-{0}.json\nsource-{0}.pack", source.commit);
    assert_eq!(names, format!("{named}\nsource.json\nsource.pack"));
    assert_eq!(copied, format!("{sent:x}  -\n{files}"));
}

#[test]
fn agent_ticket_is_bound_to_attempt_generation_command_and_expiry() {
    let key = SigningKey::from_bytes(&rand::random());
    let scope = "AgentSandbox:1";
    let grant = AgentGrant {
        key: crate::cells::agents::Key {
            repository: Uuid::now_v7(),
            session: Uuid::now_v7(),
        },
        epoch: 7,
        attempt: Uuid::now_v7(),
        commit: "a".repeat(40),
        manifest: "b".repeat(64),
        click: None,
        until: 16000,
    };
    let ticket = grant.sign(scope, &key).unwrap();
    let verify = |bytes: &[u8], scope: &str, now| {
        AgentGrant::verify(bytes, scope, &key.verifying_key(), now)
    };
    assert_eq!(verify(&ticket, scope, 1000).unwrap().key, grant.key);
    assert!(verify(&ticket, scope, 999).is_err());
    assert!(verify(&ticket, scope, 16000).is_err());
    assert!(verify(&ticket, "AgentSandbox:2", 1000).is_err());
    assert!(Source::verify(&ticket, scope, &key.verifying_key()).is_err());
    let actions = Source::ticket(&[], scope, &key).unwrap();
    assert!(verify(&actions, scope, 1000).is_err());
    for field in [
        "attempt", "key", "epoch", "manifest", "commit", "until", "click",
    ] {
        let mut altered: Value = serde_json::from_slice(&ticket).unwrap();
        altered[0][field] = match field {
            "attempt" => json!(Uuid::now_v7()),
            "key" => json!({"repository":grant.key.repository,"session":Uuid::now_v7()}),
            "epoch" => json!(8),
            "until" => json!(15500),
            "click" => json!([1, 100, 100]),
            "commit" => json!("b".repeat(40)),
            _ => json!("c".repeat(64)),
        };
        assert!(
            verify(&serde_json::to_vec(&altered).unwrap(), scope, 1000).is_err(),
            "{field}"
        );
    }
}
