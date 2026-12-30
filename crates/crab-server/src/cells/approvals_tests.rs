use super::*;
use crate::{
    cells::{
        actions::Key,
        repository::actions::{pull, push},
    },
    tests::actions::approve,
};
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};

const BRANCH: &str = "refs/heads/main";
const CI: &str = ".github/workflows/ci.yml";
const NOW: i64 = 1_000;
const END: i64 = 2_000;

fn digest(digit: char) -> String {
    digit.to_string().repeat(64)
}

fn issuer() -> SigningKey {
    SigningKey::from_bytes(&[11; 32])
}

fn terms() -> Terms {
    Terms {
        issuer: issuer().verifying_key(),
        catalog_sha256: digest('c'),
        executor: digest('e'),
        image: format!("sha256:{}", digest('5')),
        fence_image: format!("sha256:{}", digest('6')),
        slots: 1,
        expires_ms: END,
    }
}

// Approves requested runs of one commit.
fn manual() -> Value {
    json!({
        "profile":"crab-steps-v7","catalog_sha256":digest('c'),"executor":digest('e'),
        "image":format!("sha256:{}", digest('5')),
        "fence_image":format!("sha256:{}", digest('6')),
        "repository":Uuid::from_u128(1),"owner_epoch":1,"commit":"a".repeat(40),
        "plan_digest":digest('1'),"expires_ms":END
    })
}

// Approves runs of a trusted branch instead. `events` adds to its fields.
fn trusted(events: Value) -> Value {
    let mut document = manual();
    document.as_object_mut().unwrap().remove("commit");
    let mut branch = json!({"reference":BRANCH,"path":CI});
    let events = events.as_object().unwrap().clone();
    branch.as_object_mut().unwrap().extend(events);
    document["trusted_branch"] = branch;
    document
}

fn accept(document: &Value) -> std::result::Result<(String, Approval), String> {
    let bytes = serde_json::to_vec(document).unwrap();
    terms().accept(&bytes, &issuer().sign(&bytes).to_bytes())
}

fn approvals(documents: &[Value]) -> Approvals {
    let signed = documents.iter().map(|document| {
        let bytes = serde_json::to_vec(document).unwrap();
        let signature = issuer().sign(&bytes).to_bytes().to_vec();
        Ok((bytes, signature))
    });
    let names = (0..).map(|number: usize| format!("{number:03}"));
    terms().approvals(&names.zip(signed).collect())
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Start {
    Request,
    Push,
    Opened,
    Synchronize,
    Queue,
}

// Every event that has a plan of its own gets another digest.
fn run(start: Start) -> Run {
    let push = (start == Start::Push).then(|| push::Origin {
        plan: digest('e'),
        previous: None,
        comparison: None,
    });
    let group = json!({
        "publication":{"commit":"a".repeat(40),"transaction":digest('d'),"prefix":"group"},
        "attempt":{"candidate":Uuid::nil(),"request":Uuid::nil(),"settings":1},
        "head_event":Uuid::nil()
    });
    let activity = match start {
        Start::Request | Start::Push => None,
        Start::Opened => Some(pull::Activity::Opened),
        Start::Synchronize => Some(pull::Activity::Synchronize),
        Start::Queue => Some(pull::Activity::MergeGroup(
            serde_json::from_value(group).unwrap(),
        )),
    };
    let pull = activity.map(|activity| pull::Origin {
        activity,
        policy_revision: None,
        parents: None,
        transaction: None,
        number: 5,
        version: 1,
        base_ref: BRANCH.into(),
        base_oid: "c".repeat(40),
        head_ref: "refs/heads/topic".into(),
        head_oid: "b".repeat(40),
    });
    let plan = match start {
        Start::Push => '7',
        Start::Queue => '8',
        _ => '1',
    };
    Run {
        key: Key {
            repository: Uuid::from_u128(1),
            run: Uuid::from_u128(2),
            attempt: 1,
        },
        workflow: Uuid::from_u128(3),
        event: Uuid::from_u128(4),
        schedule: None,
        source_transaction: digest('d'),
        reference: pull.as_ref().map_or(BRANCH.into(), pull::Origin::reference),
        push,
        pull,
        full_name: "team/private".into(),
        path: CI.into(),
        commit: "a".repeat(40),
        owner_epoch: 1,
        plan_digest: digest(plan),
        enrollment: None,
        queued_ms: 0,
        source_expires_ms: END,
        queue_deadline_ms: END,
        deadline_ms: END,
    }
}

#[test]
fn lease_tickets_cannot_outlast_the_signed_approval() {
    let approved = approvals(&[manual()]);
    let id = approved.ids().next().unwrap();
    assert!(approved.covers_ticket(id, END));
    assert!(!approved.covers_ticket(id, END + 1));
    assert!(!approved.covers_ticket("removed", END));
}

#[test]
fn a_server_uses_only_approvals_that_match_it() {
    let mirror = json!({"host":"npm.example.com"});
    let line = json!("verified");
    let accepted = |field: &str, value: Value| {
        let mut document = manual();
        document[field] = value;
        accept(&document).is_ok()
    };
    for (field, value, expected) in [
        ("slots", json!(1), true),
        ("slots", json!(2), false),
        ("profile", json!("crab-steps-v6"), false),
        ("catalog_sha256", json!(digest('f')), false),
        ("executor", json!(digest('f')), false),
        ("image", manual()["fence_image"].take(), false),
        ("fence_image", manual()["image"].take(), false),
        ("expires_ms", json!(END - 1), true),
        ("expires_ms", json!(END + 1), false),
        ("repository", json!(Uuid::nil()), false),
        ("commit", json!("a".repeat(39)), false),
        ("plan_digest", json!("1".repeat(63)), false),
        // A manual run of one commit has a single version.
        ("plan_digest", json!(ANY), false),
        ("log_text", json!(true), true),
        ("log_lines", vec![line.clone(); 16].into(), true),
        ("log_lines", vec![line.clone(); 17].into(), false),
        ("log_lines", json!([""]), false),
        ("log_lines", json!(["two\nlines"]), false),
        ("log_lines", json!(["l".repeat(129)]), false),
        ("network", vec![mirror.clone(); 16].into(), true),
        ("network", vec![mirror.clone(); 17].into(), false),
        ("network", json!([mirror, {"host":"github.com"}]), false),
        ("actions", vec![json!(Uuid::from_u128(9)); 16].into(), true),
        ("actions", vec![json!(Uuid::from_u128(9)); 17].into(), false),
        ("actions", json!([Uuid::nil()]), false),
        ("runner_labels", vec![json!("big"); 16].into(), true),
        ("runner_labels", vec![json!("big"); 17].into(), false),
        ("runner_labels", json!(["macOS"]), false),
        ("unknown", json!(true), false),
    ] {
        assert_eq!(accepted(field, value.clone()), expected, "{field}: {value}");
    }
    // A log shows all output or only the approved lines, never both.
    let mut both = manual();
    both["log_text"] = true.into();
    both["log_lines"] = json!([line]);
    assert!(accept(&both).is_err());
}

#[test]
fn only_the_issuer_can_approve() {
    let document = serde_json::to_vec(&manual()).unwrap();
    let another = SigningKey::from_bytes(&[12; 32]);
    let signed = |key: &SigningKey, bytes: &[u8]| {
        let signature = key.sign(&document).to_bytes();
        terms().accept(bytes, &signature).is_ok()
    };
    let changed = String::from_utf8(document.clone()).unwrap();
    let changed = changed.replace(&digest('1'), &digest('2'));
    assert!(signed(&issuer(), &document));
    assert!(!signed(&another, &document));
    assert!(!signed(&issuer(), changed.as_bytes()));
    assert!(terms().accept(&document, b"short").is_err());
}

#[test]
fn every_event_of_a_trusted_branch_needs_a_plan_of_its_own() {
    let pulls = json!({"on_pull_request":true,"include_updates":true});
    let with = |fields: Value| {
        let mut events = pulls.clone();
        let fields = fields.as_object().unwrap().clone();
        events.as_object_mut().unwrap().extend(fields);
        events
    };
    for (events, expected) in [
        (json!({}), true),
        (json!({"reference":"refs/tags/main"}), false),
        (json!({"reference":"refs/heads/*"}), false),
        (json!({"path":".github/workflows/nested/ci.yml"}), false),
        (json!({"path":".github/workflows/ci.txt"}), false),
        (json!({"tags":["v*"]}), true),
        (json!({"tags":["!v*"]}), false),
        (json!({"tags":["v["]}), false),
        (json!({"tags":["v*"],"on_push":true}), false),
        (json!({"tags":["v*"],"schedule":["0 0 * * *"]}), false),
        (json!({"tags":vec!["v*"; 17]}), false),
        (json!({"schedule":["0 0 * * *"]}), true),
        (json!({"schedule":["0 0 30 2 *"]}), false),
        (json!({"schedule":["invalid"]}), false),
        (json!({"schedule":vec!["* * * * *"; 17]}), false),
        (json!({"schedule_plan_digest":digest('3')}), false),
        (with(json!({"schedule":["0 0 * * *"]})), false),
        (
            with(json!({"schedule":["0 0 * * *"], "schedule_plan_digest":digest('1')})),
            false,
        ),
        (
            with(json!({"schedule":["0 0 * * *"], "schedule_plan_digest":digest('3')})),
            true,
        ),
        (json!({"on_push":true}), true),
        (json!({"on_pull_request":true}), true),
        (json!({"include_updates":true}), false),
        (pulls.clone(), true),
        (with(json!({"on_push":true})), false),
        (with(json!({"push_plan_digest":digest('7')})), false),
        (
            with(json!({"on_push":true,"push_plan_digest":digest('7')})),
            true,
        ),
        (
            with(json!({"on_push":true,"push_plan_digest":digest('1')})),
            false,
        ),
        (
            with(json!({"on_push":true,"push_plan_digest":digest('x')})),
            false,
        ),
        (
            with(json!({"on_push":true,"push_plan_digest":"7".repeat(63)})),
            false,
        ),
        (with(json!({"on_push":true,"push_plan_digest":ANY})), true),
        (with(json!({"merge_group_plan_digest":digest('8')})), true),
        (with(json!({"merge_group_plan_digest":digest('1')})), false),
        (
            json!({"on_pull_request":true,"merge_group_plan_digest":digest('8')}),
            false,
        ),
        (
            with(json!({"on_push":true,"push_plan_digest":digest('8'),
                "merge_group_plan_digest":digest('8')})),
            false,
        ),
    ] {
        assert_eq!(
            accept(&trusted(events.clone())).is_ok(),
            expected,
            "{events}"
        );
    }
    let mut both = trusted(json!({}));
    both["commit"] = "a".repeat(40).into();
    assert!(accept(&both).is_err());
    let mut neither = manual();
    neither.as_object_mut().unwrap().remove("commit");
    assert!(accept(&neither).is_err());
}

#[test]
fn tag_approvals_never_cover_branch_pushes_or_manual_runs() {
    let (_, tag) = accept(&trusted(json!({"tags":["v*"]}))).unwrap();
    let (_, branch) = accept(&trusted(json!({"on_push":true}))).unwrap();
    let mut pushed = run(Start::Push);
    pushed.plan_digest = tag.plan_digest.clone();
    assert!(!tag.covers(&pushed, NOW));
    assert!(!tag.covers(&run(Start::Request), NOW));
    pushed.reference = "refs/tags/rc1".into();
    assert!(!tag.covers(&pushed, NOW));
    pushed.reference = "refs/tags/v1".into();
    assert!(tag.covers(&pushed, NOW));
    assert!(!branch.covers(&pushed, NOW));
}

#[test]
fn scheduled_runs_need_the_signed_line_and_its_own_plan() {
    let line = "30 5 * * 1-5";
    let (_, timed) = accept(&trusted(json!({"schedule":[line]}))).unwrap();
    let (_, both) = accept(&trusted(json!({
        "on_push":true,"schedule":[line],"schedule_plan_digest":digest('3')
    })))
    .unwrap();
    let mut scheduled = run(Start::Request);
    assert!(!timed.covers(&scheduled, NOW));
    scheduled.schedule = Some(line.into());
    assert!(timed.covers(&scheduled, NOW));
    assert!(!both.covers(&scheduled, NOW));
    scheduled.plan_digest = digest('3');
    assert!(both.covers(&scheduled, NOW));
    scheduled.schedule = Some("0 5 * * *".into());
    assert!(!both.covers(&scheduled, NOW));
}

#[test]
fn an_approval_covers_only_the_events_that_it_names() {
    use Start::*;

    let mut pushes = trusted(json!({"on_push":true}));
    pushes["plan_digest"] = digest('7').into();
    let every = json!({"on_push":true,"push_plan_digest":digest('7'),"on_pull_request":true,
        "include_updates":true,"merge_group_plan_digest":digest('8')});
    for (document, expected) in [
        (manual(), vec![Request]),
        (trusted(json!({})), vec![Request]),
        (pushes, vec![Push]),
        (trusted(json!({"on_pull_request":true})), vec![Opened]),
        (
            trusted(json!({"on_pull_request":true,"include_updates":true})),
            vec![Opened, Synchronize],
        ),
        (trusted(every), vec![Push, Opened, Synchronize, Queue]),
    ] {
        let (_, approval) = accept(&document).unwrap();
        let mut covered = vec![Request, Push, Opened, Synchronize, Queue];
        covered.retain(|start| approval.covers(&run(*start), NOW));
        assert_eq!(covered, expected, "{document}");
    }
}

#[test]
fn the_plan_of_one_event_does_not_cover_another() {
    let events = json!({"on_push":true,"push_plan_digest":digest('7'),"on_pull_request":true,
        "include_updates":true,"merge_group_plan_digest":digest('8')});
    let (_, approval) = accept(&trusted(events)).unwrap();
    let starts = [Start::Push, Start::Opened, Start::Synchronize, Start::Queue];
    for start in starts {
        let reviewed = run(start).plan_digest;
        for plan in ['1', '7', '8', '9'].map(digest) {
            let mut run = run(start);
            run.plan_digest = plan;
            let covered = approval.covers(&run, NOW);
            assert_eq!(covered, run.plan_digest == reviewed, "{start:?}");
        }
    }
}

#[test]
fn an_approval_covers_only_its_owner_branch_file_and_plan() {
    let (_, branch) = accept(&trusted(json!({}))).unwrap();
    let (_, commit) = accept(&manual()).unwrap();
    assert!(branch.covers(&run(Start::Request), END - 1));
    assert!(!branch.covers(&run(Start::Request), END));
    let mut later = run(Start::Request);
    later.commit = "b".repeat(40);
    assert!(branch.covers(&later, NOW));
    assert!(!commit.covers(&later, NOW));
    let changes: [fn(&mut Run); 6] = [
        |run| run.key.repository = Uuid::nil(),
        |run| run.owner_epoch += 1,
        |run| run.reference.push_str("-fork"),
        |run| run.path.push_str(".yml"),
        |run| run.plan_digest = digest('9'),
        // Mixed provenance is never an approved one.
        |run| run.push = self::run(Start::Push).push,
    ];
    for (number, change) in changes.into_iter().enumerate() {
        let mut changed = run(Start::Request);
        change(&mut changed);
        assert!(!branch.covers(&changed, NOW), "{number}");
    }
}

// Only the event that names it accepts every version of the workflow.
#[test]
fn an_operator_can_approve_every_version_of_a_workflow_file() {
    let events = json!({"on_push":true,"push_plan_digest":ANY,"on_pull_request":true,
        "include_updates":true});
    let (_, approval) = accept(&trusted(events)).unwrap();
    let covers = |start, change: fn(&mut Run)| {
        let mut run = run(start);
        run.plan_digest = digest('9');
        change(&mut run);
        approval.covers(&run, NOW)
    };
    assert!(covers(Start::Push, |_| ()));
    assert!(!covers(Start::Opened, |_| ()));
    assert!(!covers(Start::Push, |run| run.path.push_str(".yml")));
    assert!(!covers(Start::Push, |run| run.reference.push_str("-fork")));
}

#[test]
fn a_renewal_keeps_the_name_of_an_approval() {
    let id = |document: &Value| accept(document).unwrap().0;
    let first = trusted(json!({"on_push":true}));
    let mut renewed = first.clone();
    renewed["expires_ms"] = (END - 1).into();
    assert_eq!(id(&renewed), id(&first));
    for (field, value) in [
        ("owner_epoch", json!(2)),
        ("plan_digest", json!(digest('2'))),
        ("log_text", json!(true)),
        ("log_lines", json!(["verified"])),
        ("network", json!([{"host":"npm.example.com"}])),
    ] {
        let mut other = first.clone();
        other[field] = value;
        assert_ne!(id(&other), id(&first), "{field}");
    }
    // Whichever document the server reads last, the later end counts.
    let mut pushed = run(Start::Push);
    pushed.plan_digest = digest('1');
    for documents in [[&first, &renewed], [&renewed, &first]] {
        let approvals = approvals(&documents.map(Clone::clone));
        let approved = approvals.approve(&pushed, &BTreeSet::new(), NOW);
        assert_eq!(approved, Some((id(&first), END)));
        assert_eq!(approvals.ids().count(), 1);
    }
}

#[test]
fn only_an_approval_that_names_its_labels_covers_a_run() {
    let mut pushed = run(Start::Push);
    pushed.plan_digest = digest('1');
    let plain = trusted(json!({"on_push":true}));
    let mut naming = plain.clone();
    naming["runner_labels"] = json!(["Ubuntu-22.04", "big"]);
    naming["expires_ms"] = (END - 1).into();
    let approvals = approvals(&[plain, naming]);
    let ends = |labels: &[&'static str]| {
        let labels = labels.iter().copied().collect();
        approvals.approve(&pushed, &labels, NOW).map(|(_, end)| end)
    };
    assert_eq!(ends(&[]), Some(END));
    assert_eq!(ends(&["big", "ubuntu-22.04"]), Some(END - 1));
    assert_eq!(ends(&["big", "other"]), None);
}

#[test]
fn the_approvals_of_a_repository_start_the_workflows_of_one_branch() {
    let push = |file: &str, change: Value| {
        let path = format!(".github/workflows/{file}.yml");
        let mut document = trusted(json!({"on_push":true,"path":path}));
        document
            .as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        document
    };
    let mut elsewhere = push("next", json!({"expires_ms":END - 1}));
    elsewhere["trusted_branch"]["reference"] = "refs/heads/next".into();
    let mut requested = push("manual", json!({}));
    requested["trusted_branch"]["on_push"] = false.into();
    let approvals = approvals(&[
        push("ci", json!({})),
        // The next version of the same workflow.
        push("ci", json!({"plan_digest":digest('2')})),
        push("lint", json!({})),
        push("old", json!({"owner_epoch":0})),
        elsewhere,
        requested,
        push(
            "ci",
            json!({"repository":Uuid::from_u128(9),"owner_epoch":4}),
        ),
    ]);
    assert_eq!(approvals.ids().count(), 7);
    let names = |repository| {
        let policy = approvals.policy(Uuid::from_u128(repository)).unwrap();
        let paths = policy.select(NOW, |workflow| workflow.on_push);
        let names: Vec<_> = paths.iter().map(|path| path[18..].to_owned()).collect();
        (policy.epoch, policy.reference.clone(), names)
    };
    let found = |epoch, files: &[&str]| {
        let files = files.iter().map(|&file| file.to_owned()).collect();
        (epoch, BRANCH.to_owned(), files)
    };
    assert_eq!(names(1), found(1, &["ci.yml", "lint.yml"]));
    assert_eq!(names(9), found(4, &["ci.yml"]));
}

// Nothing may charge a queue place for an event that no approval names.
#[test]
fn an_event_starts_only_the_workflows_that_are_approved_for_it() {
    let events = |branch: Value| {
        let approvals = approvals(&[trusted(branch)]);
        let policy = approvals.policy(Uuid::from_u128(1)).unwrap();
        let starts = |event: fn(&Workflow) -> bool| !policy.select(NOW, event).is_empty();
        let pushes = starts(|workflow| workflow.on_push);
        let updates = starts(|workflow| workflow.include_updates);
        let names = policy.names(NOW);
        assert_eq!(
            (names.pushes.is_some(), names.updates.is_some()),
            (pushes, updates)
        );
        [
            pushes,
            starts(|workflow| workflow.on_pull_request),
            updates,
            starts(|workflow| workflow.merge_group),
        ]
    };
    assert_eq!(events(json!({"on_push":true})), [true, false, false, false]);
    let mut branch = json!({"on_pull_request":true});
    assert_eq!(events(branch.clone()), [false, true, false, false]);
    branch["include_updates"] = true.into();
    assert_eq!(events(branch.clone()), [false, true, true, false]);
    branch["merge_group_plan_digest"] = digest('8').into();
    assert_eq!(events(branch), [false, true, true, true]);
}

#[test]
fn a_repository_starts_a_limited_number_of_workflows() {
    let documents: Vec<_> = (0..=MAX_WORKFLOWS)
        .map(|n| trusted(json!({"on_push":true,"path":format!(".github/workflows/{n}.yml")})))
        .collect();
    let approvals = approvals(&documents);
    let policy = approvals.policy(Uuid::from_u128(1)).unwrap();
    assert_eq!(policy.select(NOW, |_| true).len(), MAX_WORKFLOWS);
}

// Planning does not know yet which approval will cover the run.
#[test]
fn a_repository_reads_the_private_actions_that_its_approvals_name() {
    let [own, shared, other] = [1, 9, 8].map(Uuid::from_u128);
    let mut naming = manual();
    naming["actions"] = json!([shared]);
    let current = approvals(&[manual(), naming.clone()]);
    assert!(current.shares(own, shared));
    assert!(!current.shares(own, other));
    assert!(!current.shares(shared, own));
    let (id, _) = accept(&naming).unwrap();
    assert_eq!(current.actions(&id), Some(&[shared][..]));
    let (id, _) = accept(&manual()).unwrap();
    assert_eq!(current.actions(&id), Some(&[][..]));
    assert_eq!(current.actions("unknown"), None);
}

#[test]
fn only_current_approvals_have_a_name() {
    let updates = |ends: &[i64], now| {
        let documents: Vec<_> = ends
            .iter()
            .zip(["ci", "lint"])
            .map(|(end, file)| {
                let path = format!(".github/workflows/{file}.yml");
                let events = json!({"path":path,"on_pull_request":true,"include_updates":true});
                let mut document = trusted(events);
                document["expires_ms"] = (*end).into();
                document
            })
            .collect();
        let policy = approvals(&documents).policy(Uuid::from_u128(1)).unwrap();
        policy.names(now).updates
    };
    let both = updates(&[END, END], NOW);
    let one = updates(&[END], NOW);
    assert!(one.is_some());
    assert_eq!(updates(&[END], END), None);
    assert_ne!(both, one);
    assert_eq!(updates(&[END - 1, END - 2], NOW), both);
    assert_eq!(updates(&[END, NOW], NOW), one);
}

async fn directory(path: &Path) -> Directory {
    Directory::open(path.to_owned(), terms()).await.unwrap()
}

fn count(directory: &Directory) -> usize {
    directory.current().ids().count()
}

#[tokio::test]
async fn a_server_follows_the_files_of_its_operator() {
    let dir = tempfile::tempdir().unwrap();
    let path = |file: &str| dir.path().join(file);
    let directory = directory(dir.path()).await;
    let mut counts = vec![count(&directory)];
    let mut then = async || {
        directory.reload().await;
        counts.push(count(&directory));
    };
    approve(dir.path(), "ci", &issuer(), &manual());
    then().await;
    // What the server cannot use must not end the approvals beside it.
    std::fs::write(path("lint.json"), "{}").unwrap();
    std::fs::write(path("notes.txt"), "").unwrap();
    std::fs::write(path(".hidden.json"), "").unwrap();
    then().await;
    approve(dir.path(), "lint", &issuer(), &trusted(json!({})));
    then().await;
    std::fs::write(path("ci.sig"), [0; 64]).unwrap();
    then().await;
    std::fs::remove_file(path("lint.json")).unwrap();
    then().await;
    assert_eq!(counts, [0, 1, 1, 2, 1, 0]);
}

// An operator copies a document and its signature one after the other.
#[tokio::test]
async fn a_change_counts_once_two_reads_agree() {
    let dir = tempfile::tempdir().unwrap();
    let directory = directory(dir.path()).await;
    let changes = directory.subscribe();
    approve(dir.path(), "ci", &issuer(), &manual());
    let first = directory.refresh(None).await;
    approve(dir.path(), "lint", &issuer(), &trusted(json!({})));
    let second = directory.refresh(first).await;
    assert!(second.is_some());
    assert!(!changes.has_changed().unwrap());
    assert!(directory.refresh(second).await.is_none());
    assert!(changes.has_changed().unwrap());
    assert_eq!(count(&directory), 2);
}

#[tokio::test]
async fn an_unreadable_directory_keeps_the_last_approvals() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("approvals");
    assert!(Directory::open(path.clone(), terms()).await.is_err());
    std::fs::create_dir(&path).unwrap();
    approve(&path, "ci", &issuer(), &manual());
    let directory = directory(&path).await;
    std::fs::remove_dir_all(&path).unwrap();
    directory.reload().await;
    assert_eq!(count(&directory), 1);
}

// Kubernetes replaces a mounted volume with one link and hides its folders.
#[cfg(unix)]
#[tokio::test]
async fn approvals_can_come_from_a_mounted_volume() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let path = |file: &str| dir.path().join(file);
    for (folder, documents) in [("..1", vec!["ci"]), ("..2", vec!["ci", "lint"])] {
        std::fs::create_dir(path(folder)).unwrap();
        for (name, digit) in documents.into_iter().zip(['1', '2']) {
            let mut document = manual();
            document["plan_digest"] = digest(digit).into();
            approve(&path(folder), name, &issuer(), &document);
        }
    }
    let link = |name: &str| {
        for suffix in ["json", "sig"] {
            let file = format!("{name}.{suffix}");
            symlink(format!("..data/{file}"), path(&file)).unwrap();
        }
    };
    symlink("..1", path("..data")).unwrap();
    link("ci");
    let directory = directory(dir.path()).await;
    assert_eq!(count(&directory), 1);
    link("lint");
    std::fs::remove_file(path("..data")).unwrap();
    symlink("..2", path("..data")).unwrap();
    directory.reload().await;
    assert_eq!(count(&directory), 2);
}

#[test]
fn a_server_reads_a_limited_number_of_approvals() {
    let dir = tempfile::tempdir().unwrap();
    for number in 0..=MAX_DOCUMENTS + 1 {
        for suffix in ["json", "sig"] {
            std::fs::write(dir.path().join(format!("{number:03}.{suffix}")), "").unwrap();
        }
    }
    let files = read(dir.path()).unwrap();
    assert_eq!(files.len(), MAX_DOCUMENTS + 1);
    assert_eq!(files.values().filter(|file| file.is_err()).count(), 1);
}

#[test]
fn a_document_has_a_limited_size() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ci.json");
    let limit = usize::try_from(MAX_BYTES).unwrap();
    for (length, expected) in [(limit, true), (limit + 1, false)] {
        std::fs::write(&path, vec![b' '; length]).unwrap();
        assert_eq!(bounded(&path).is_ok(), expected, "{length}");
    }
}

#[tokio::test]
async fn the_watch_ends_with_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let stop = CancellationToken::new();
    let directory = directory(dir.path()).await;
    stop.cancel();
    let ended = tokio::time::timeout(Duration::from_secs(1), directory.watch(&stop));
    assert!(ended.await.is_ok());
}
