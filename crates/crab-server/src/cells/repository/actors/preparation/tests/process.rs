use super::*;
use crate::cells::{MutationIdentity, Receipt, repository::actors::tests::RetainedSnapshot};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::process::{Child, Command};

const CHILD_INPUT: &str = "CRAB_RETAINED_ACTOR_PROCESS_INPUT";
const TEST_NAME: &str =
    "retained_actor_preparation_recovers_after_process_kill_without_recopying_source";
const HANDOFF_BYTES: usize = 1024 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Run {
    resume: bool,
    directory: PathBuf,
    repository: Uuid,
    alice: RepositoryActor,
    bob: RepositoryActor,
    operator: Uuid,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    pid: u32,
    mutation: MutationIdentity,
    input: Input,
    receipt: Receipt,
    audit: serde_json::Value,
    original: RetainedSnapshot,
}

fn save(path: &Path, value: &impl Serialize) {
    use std::io::Write;
    let bytes = serde_json::to_vec(value).unwrap();
    assert!(bytes.len() <= HANDOFF_BYTES);
    let temporary = path.with_extension("pending");
    let mut file = std::fs::File::create(&temporary).unwrap();
    file.write_all(&bytes).unwrap();
    file.sync_all().unwrap();
    std::fs::rename(temporary, path).unwrap();
}

fn load<T: serde::de::DeserializeOwned>(path: &Path) -> T {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .unwrap()
        .take(HANDOFF_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .unwrap();
    assert!(bytes.len() <= HANDOFF_BYTES);
    serde_json::from_slice(&bytes).unwrap()
}

fn log_tail(path: &Path) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else {
        return String::new();
    };
    let length = file.metadata().unwrap().len();
    file.seek(SeekFrom::Start(length.saturating_sub(16 * 1024)))
        .unwrap();
    let mut bytes = Vec::new();
    file.take(16 * 1024).read_to_end(&mut bytes).unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn spawn(input: &Path, log: &Path) -> Child {
    let file = std::fs::File::create(log).unwrap();
    let module = module_path!().split_once("::").unwrap().1;
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &format!("{module}::{TEST_NAME}"), "--nocapture"])
        .env(CHILD_INPUT, input)
        .stdout(Stdio::from(file.try_clone().unwrap()))
        .stderr(Stdio::from(file))
        .kill_on_drop(true)
        .spawn()
        .unwrap()
}

async fn checkpoint(child: &mut Child, path: &Path, log: &Path) {
    let result = tokio::time::timeout(Duration::from_secs(180), async {
        loop {
            if path.exists() {
                return;
            }
            assert!(
                child.try_wait().unwrap().is_none(),
                "child exited before durable checkpoint: {}",
                log_tail(log)
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(result.is_ok(), "checkpoint timeout: {}", log_tail(log));
}

async fn produce(run: &Run) {
    let loss = Arc::new(AtomicUsize::new(0));
    let running = runtime::test_node_with_application(
        &run.directory,
        "127.0.0.1:8788".parse().unwrap(),
        lose_responses(loss.clone()),
    )
    .await;
    let target = Address::Repository(run.repository);
    running.client.initialize(target).await.unwrap();
    seed(&running.client, target, &run.alice, &run.bob, false).await;
    let original = read::<InspectRetained>(&running.client, target, ()).await;
    assert!(matches!(
        read::<GetStatus>(&running.client, target, ()).await,
        PreparationStatus::Outdated
    ));
    let frame = read::<Inspect>(
        &running.client,
        target,
        Query {
            kind: SourceKind::Issue,
            after: None,
        },
    )
    .await;
    let input = input(&frame, &run.alice, &run.bob, run.operator, false);
    let mutation = crate::app::mutation_identity().unwrap();
    loss.store(3, Ordering::SeqCst);
    assert!(matches!(
        running
            .client
            .command::<Prepare>(target, mutation, input.clone())
            .await,
        Err(crate::cells::Error::Pending { .. })
    ));
    loss.store(0, Ordering::SeqCst);
    assert_eq!(version(&running.client, target).await, 1);
    let audit = running
        .client
        .query::<Audit>(target, None, None)
        .await
        .unwrap();
    assert_eq!(audit.output.items.len(), 1);
    assert_eq!(audit.output.items[0].version, 1);
    assert_eq!(audit.output.items[0].actor, run.operator);
    assert_eq!(audit.output.items[0].source, SOURCE);
    assert_eq!(
        read::<InspectRetained>(&running.client, target, ()).await,
        original
    );
    // No mutation follows the lost Prepare. This authoritative read observes
    // its exact revision after the object durability gate, without replaying it.
    save(
        &run.directory.join("checkpoint.json"),
        &Checkpoint {
            pid: std::process::id(),
            mutation,
            input,
            receipt: audit.receipt,
            audit: serde_json::to_value(audit.output).unwrap(),
            original,
        },
    );
    // Keep the actual host and leases alive until the parent sends SIGKILL.
    // A Preserve stop here would test graceful drain instead of crash recovery.
    std::future::pending::<()>().await;
    drop(running);
}

async fn recover(run: &Run) {
    let saved: Checkpoint = load(&run.directory.join("checkpoint.json"));
    assert_ne!(saved.pid, std::process::id());
    let running = runtime::test_node(&run.directory, "127.0.0.1:8788".parse().unwrap()).await;
    let target = Address::Repository(run.repository);
    assert_eq!(version(&running.client, target).await, 1);
    assert!(
        running
            .client
            .query::<repository::GetIssue>(target, None, 1)
            .await
            .is_err()
    );
    assert_eq!(
        read::<InspectRetained>(&running.client, target, ()).await,
        saved.original
    );
    let audit = running
        .client
        .query::<Audit>(target, None, None)
        .await
        .unwrap();
    assert_eq!(audit.receipt, saved.receipt);
    assert_eq!(serde_json::to_value(audit.output).unwrap(), saved.audit);
    let replayed = running
        .client
        .command::<Prepare>(target, saved.mutation, saved.input.clone())
        .await
        .unwrap();
    let again = running
        .client
        .command::<Prepare>(target, saved.mutation, saved.input.clone())
        .await
        .unwrap();
    assert_eq!(replayed.receipt, saved.receipt);
    assert_eq!(again.receipt, saved.receipt);
    assert_eq!(
        serde_json::to_value(&replayed.output).unwrap(),
        serde_json::to_value(&again.output).unwrap()
    );
    assert_eq!(version(&running.client, target).await, 1);
    assert_eq!(
        serde_json::to_value(read::<Audit>(&running.client, target, None).await).unwrap(),
        saved.audit
    );
    let Prepared::Applied(frame) = replayed.output else {
        panic!("lost durable copy not recovered")
    };
    let mut query = source::following(&frame.query, frame.next);
    let mut captures = 1usize;
    while let Some(next) = query {
        assert!(captures < 200, "source capture failed to advance");
        let frame = read::<Inspect>(&running.client, target, next).await;
        let prepared = input(&frame, &run.alice, &run.bob, run.operator, false);
        let Prepared::Applied(frame) = write::<Prepare>(&running.client, target, prepared).await
        else {
            panic!("reviewed source refused")
        };
        query = source::following(&frame.query, frame.next);
        captures += 1;
    }
    let mut certifications = 0usize;
    loop {
        assert!(
            certifications < 200,
            "source certification failed to advance"
        );
        let version = version(&running.client, target).await;
        let result = write::<Certify>(
            &running.client,
            target,
            Certification {
                source: SOURCE.into(),
                expected_version: version,
                actor: run.operator,
                reason: "Verify original source after actual process-kill recovery".into(),
            },
        )
        .await;
        certifications += 1;
        if matches!(result, Certified::Ready) {
            break;
        }
        assert!(matches!(result, Certified::Incomplete));
    }
    assert!(matches!(read::<GetStatus>(&running.client,target,()).await,
        PreparationStatus::Ready { source:Some(source), .. } if source==SOURCE));
    let mut events = Vec::new();
    let mut after = None;
    loop {
        let page = read::<Audit>(&running.client, target, after).await;
        events.extend(page.items);
        after = page.next;
        if after.is_none() {
            break;
        }
    }
    assert_eq!(events.len(), captures + certifications);
    assert!(
        events
            .iter()
            .enumerate()
            .all(|(index, event)| event.version == index as u64 + 1
                && event.actor == run.operator
                && event.source == SOURCE)
    );
    assert_eq!(
        events.iter().filter(|event| event.certification).count(),
        certifications
    );
    let issue = read::<repository::GetIssue>(&running.client, target, 1)
        .await
        .unwrap();
    assert_eq!(issue.author.authority, run.alice.authority);
    assert_eq!(issue.body, "Original issue bytes");
    let comment = read::<repository::GetComment>(
        &running.client,
        target,
        repository::CommentKey {
            issue: 1,
            number: 1,
        },
    )
    .await
    .unwrap();
    assert_eq!(comment.author.authority, run.bob.authority);
    let pull = read::<repository::GetPull>(&running.client, target, 1)
        .await
        .unwrap();
    assert_eq!(pull.review_decisions.len(), 1);
    assert_eq!(pull.review_decisions[0].author.authority, run.bob.authority);
    let alias = RepositoryActor {
        authority: run.alice.authority,
        attribution: RepositoryAuthor {
            issuer: "https://another-qualified-provider.test".into(),
            subject: "same-account-alias".into(),
            name: "Alias display".into(),
        },
    };
    let viewed = read::<repository::pulls::viewed::GetViewedFiles>(
        &running.client,
        target,
        repository::pulls::viewed::ViewedQuery {
            target: repository::pulls::viewed::ViewedKey {
                pull: 1,
                actor: alias,
            },
            cursor: None,
        },
    )
    .await;
    let viewed = serde_json::to_value(viewed).unwrap();
    assert_eq!(viewed["Page"]["version"], 7);
    assert_eq!(viewed["Page"]["files"]["a".repeat(64)], "b".repeat(64));
    assert!(
        !write::<EditFixture>(
            &running.client,
            target,
            Edit::Update {
                actor: actor(Uuid::now_v7(), &run.alice.attribution.subject),
                body: "Unrelated account must not edit".into(),
            }
        )
        .await
    );
    assert_eq!(
        read::<InspectRetained>(&running.client, target, ()).await,
        saved.original
    );
    stop(running).await;
    save(
        &run.directory.join("complete.json"),
        &serde_json::json!({
            "pid":std::process::id(),"repository":run.repository,"alice":run.alice.authority,
            "bob":run.bob.authority,"receipt":saved.receipt,"captures":captures,"certifications":certifications,
        }),
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn retained_actor_preparation_recovers_after_process_kill_without_recopying_source() {
    if let Some(input) = std::env::var_os(CHILD_INPUT) {
        let run: Run = load(Path::new(&input));
        if run.resume {
            recover(&run).await;
        } else {
            produce(&run).await;
        }
        return;
    }
    // Keep evidence on failure; remove only this test's directory after both
    // owned child processes are reaped and the recovered host proves shutdown.
    let directory = tempfile::Builder::new()
        .prefix("retained-actor-process-")
        .tempdir()
        .unwrap()
        .keep();
    let mut run = Run {
        resume: false,
        directory: directory.clone(),
        repository: Uuid::now_v7(),
        alice: actor(Uuid::now_v7(), "original-alice"),
        bob: actor(Uuid::now_v7(), "original-bob"),
        operator: Uuid::now_v7(),
    };
    let input = directory.join("run.json");
    save(&input, &run);
    let first_log = directory.join("killed.log");
    let mut first = spawn(&input, &first_log);
    checkpoint(&mut first, &directory.join("checkpoint.json"), &first_log).await;
    let saved: Checkpoint = load(&directory.join("checkpoint.json"));
    assert_eq!(first.id(), Some(saved.pid));
    first.start_kill().unwrap();
    let status = tokio::time::timeout(Duration::from_secs(30), first.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(!status.success());
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(status.signal(), Some(9));
    }
    run.resume = true;
    save(&input, &run);
    let second_log = directory.join("recovered.log");
    let mut second = spawn(&input, &second_log);
    let second_pid = second.id().unwrap();
    assert_ne!(second_pid, saved.pid);
    let status = tokio::time::timeout(Duration::from_secs(240), second.wait()).await;
    assert!(
        status.is_ok(),
        "recovery timeout; evidence at {}: {}",
        directory.display(),
        log_tail(&second_log)
    );
    assert!(
        status.unwrap().unwrap().success(),
        "recovery failed; evidence at {}: {}",
        directory.display(),
        log_tail(&second_log)
    );
    let complete: serde_json::Value = load(&directory.join("complete.json"));
    assert_eq!(complete["pid"], second_pid);
    assert_eq!(complete["repository"], run.repository.to_string());
    assert_eq!(
        complete["receipt"],
        serde_json::to_value(saved.receipt).unwrap()
    );
    std::fs::remove_dir_all(directory).unwrap();
}
