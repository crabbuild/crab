use super::*;
use crate::tests::{git, http::Harness};
use crate::{cells::agents::Change, metrics::AgentWrite as Effect};
use reqwest::Method;
use std::{collections::BTreeMap, sync::Mutex, time::Duration};

#[path = "comparison_tests.rs"]
mod comparison;

#[path = "provider_tests.rs"]
mod provider_tests;

#[path = "payload_tests.rs"]
mod page_tests;

#[cfg(target_os = "linux")]
#[path = "actions_tests.rs"]
mod actions_gate;

#[path = "publication_tests.rs"]
mod publication;

#[path = "qualification_tests.rs"]
mod qualification;

// Drop one reply after the real owner commits. Each HTTP fixture owns
// a separate repository, including when a browser supplies the request ID.
static LOSE: Mutex<BTreeMap<Uuid, Effect>> = Mutex::new(BTreeMap::new());

fn lose_next(repository: Uuid, effect: Effect) {
    assert!(LOSE.lock().unwrap().insert(repository, effect).is_none());
}

pub(super) fn before_checkpoint(repository: Uuid, change: &Change) -> Result<()> {
    match change {
        Change::Committed { .. } => acknowledge(repository, Effect::Branch),
        Change::Opened { .. } => acknowledge(repository, Effect::Draft),
        _ => Ok(()),
    }
}

pub(super) fn control_effect(change: &queue::Control) -> Option<Effect> {
    match change {
        queue::Control::Reserve { .. } => Some(Effect::Reservation),
        queue::Control::Settle { .. } => Some(Effect::Settlement),
        _ => None,
    }
}

pub(super) fn acknowledge(repository: Uuid, effect: Effect) -> Result<()> {
    let mut next = LOSE.lock().unwrap();
    if next.get(&repository) == Some(&effect) {
        next.remove(&repository);
        return Err(Error::CellUnavailable);
    }
    Ok(())
}

fn assert_writes(report: &str, lost: Effect) {
    for (operation, effect) in [
        ("branch", Effect::Branch),
        ("draft", Effect::Draft),
        ("reservation", Effect::Reservation),
        ("settlement", Effect::Settlement),
    ] {
        let count = u8::from(effect == lost);
        let expected =
            format!(r#"crab_agent_unconfirmed_writes_total{{operation="{operation}"}} {count}"#);
        assert!(report.lines().any(|line| line == expected), "{expected}");
    }
}

const ROOT: &str = "/api/repos/team/private/agents";
const SESSIONS: &str = "/api/repos/team/private/agents/sessions";
const CAPS: &str = "/api/repos/team/private/agents/capabilities";

async fn harness(profile: AgentProfile) -> Harness {
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    Harness::with_agent(profile, store).await
}

fn session_owner(h: &Harness, repo: &Repository, path: &str) -> (Key, IdentityKey, u32) {
    let key = Key {
        repository: repo.id,
        session: path.rsplit('/').next().unwrap().parse().unwrap(),
    };
    let actor = IdentityKey {
        issuer: h.provider.issuer.clone(),
        subject: repo.config.members[0].subject.clone(),
    };
    (key, actor, repo.ownership_epoch)
}

fn profile() -> (tempfile::NamedTempFile, AgentProfile) {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), "fixture-only").unwrap();
    let p = AgentProfile {
        id: "team".into(),
        repository: Uuid::now_v7(),
        owner_epoch: 1,
        provider: crate::AgentProvider::DeepSeekFlash,
        credential_file: file.path().to_owned(),
        retention: "Test only".into(),
        max_input_tokens: 16000,
        max_output_tokens: 2048,
        max_spend_microusd: 1000,
        max_tool_calls: 10,
        execution: None,
    };
    (file, p)
}

#[test]
fn profiles_reject_unknown_providers_unbounded_cost_and_duplicates() {
    let (_file, p) = profile();
    let mut config = serde_json::to_value(&p).unwrap();
    config["provider"] = json!("unapproved");
    assert!(serde_json::from_value::<AgentProfile>(config).is_err());
    assert!(validate(&[p.clone(), p.clone()]).is_err());
    let mut changed = p.clone();
    changed.max_tool_calls = 65;
    assert!(validate(std::slice::from_ref(&changed)).is_err());
    changed.max_tool_calls = 1;
    assert_ne!(changed.digest().unwrap(), p.digest().unwrap());
    changed.max_spend_microusd = 0;
    assert!(validate(&[changed]).is_err());
}

fn execution_config() -> crate::AgentExecution {
    serde_json::from_value(json!({
        "node":std::env::current_exe().unwrap(),
        "worker_directory":std::env::current_dir().unwrap(),
        "rate_version":"test", "input_microusd_per_million":100,"output_microusd_per_million":100,
        "actor_spend_microusd":1000,"repository_spend_microusd":5000,
        "review_edits":true
    }))
    .unwrap()
}

#[test]
fn execution_profile_pins_session_lifetime_independently_of_queue_time() {
    let (_file, mut p) = profile();
    assert_eq!(p.capabilities().limits.session_minutes, 10);
    p.execution = Some(execution_config());
    let default = p.digest().unwrap();
    for minutes in [0, 9, 10, 60, 10080, 10081] {
        p.execution.as_mut().unwrap().session_minutes = Some(minutes);
        assert_eq!(
            validate(std::slice::from_ref(&p)).is_ok(),
            (10..=10080).contains(&minutes)
        );
        assert_ne!(p.digest().unwrap(), default);
        let limits = p.capabilities().limits;
        assert_eq!(limits.session_minutes, minutes);
        assert_eq!(limits.queued_seconds, 600);
    }
}

#[test]
fn only_approved_sandboxes_have_a_bounded_command_timeout() {
    let (_file, mut p) = profile();
    p.execution = Some(execution_config());
    assert_eq!(p.capabilities().limits.command_seconds, None);
    p.execution.as_mut().unwrap().command_seconds = Some(60);
    assert!(validate(std::slice::from_ref(&p)).is_err());
    let exec = p.execution.as_mut().unwrap();
    exec.sandbox_catalog = Some("a".repeat(64));
    exec.command_seconds = None;
    assert_eq!(p.capabilities().limits.command_seconds, Some(30));
    let default = p.digest().unwrap();
    for seconds in [0, 1, 480, 481] {
        p.execution.as_mut().unwrap().command_seconds = Some(seconds);
        assert_eq!(
            validate(std::slice::from_ref(&p)).is_ok(),
            matches!(seconds, 1 | 480)
        );
        assert_ne!(p.digest().unwrap(), default);
    }
    assert!(
        gateway::tool(
            "run_command",
            &json!({"revision":0,"command":"test","seconds":60})
        )
        .is_none()
    );
}

#[test]
fn one_organization_cannot_have_conflicting_operator_budgets() {
    let (_file, mut a) = profile();
    let id = Uuid::now_v7();
    a.execution=Some(serde_json::from_value(json!({
        "node":std::env::current_exe().unwrap(),
        "worker_directory":std::env::current_dir().unwrap(),
        "rate_version":"test", "input_microusd_per_million":100,"output_microusd_per_million":100,
        "actor_spend_microusd":1000,"repository_spend_microusd":5000,
        "organization_budget":{"id":id,"version":1,"actor_spend_microusd":2000,"spend_microusd":5000}
    })).unwrap());
    let mut b = a.clone();
    b.repository = Uuid::now_v7();
    assert!(validate(&[a.clone(), b.clone()]).is_ok());
    b.execution
        .as_mut()
        .unwrap()
        .organization_budget
        .as_mut()
        .unwrap()
        .version = 2;
    assert!(validate(&[a, b.clone()]).is_err());
    b.execution
        .as_mut()
        .unwrap()
        .organization_budget
        .as_mut()
        .unwrap()
        .actor_spend_microusd = 5001;
    assert!(validate(&[b]).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disabled_without_approval_or_credential() {
    let h = Harness::new(false).await;
    let alice = h.login().await;
    assert_eq!(h.json(CAPS, &alice).await["disabled_reason"], "disabled");
    h.close().await;
    let (file, p) = profile();
    drop(file);
    let h = harness(p).await;
    let alice = h.login().await;
    assert_eq!(
        h.json(CAPS, &alice).await["disabled_reason"],
        "credential_unavailable"
    );
    h.close().await;
}

async fn publish(repo: &Repository, body: &[u8]) -> String {
    publish_history(repo, git::history_with_blob(body)).await
}

async fn publish_history(repo: &Repository, history: git::GitHistory) -> String {
    publish_branch(repo, "refs/heads/main", history).await
}

async fn publish_branch(repo: &Repository, branch: &str, history: git::GitHistory) -> String {
    use crab_metadata::capsule_protocol::{
        Capsule, CapsuleRefEdit, CapsuleSection, CapsuleSectionKind, CapsuleTransaction,
        CapsuleVisibilityDelta,
    };
    use crab_metadata::git_visibility::GitVisibilityEdit;
    let old = repo.ref_oid(branch).await.unwrap();
    let head = history.oids.last().unwrap().clone();
    let root = crab_write::capsule_protocol::open_root(&repo.layout)
        .await
        .unwrap();
    let edit = CapsuleRefEdit::new(branch, old.clone(), Some(head.clone()), None);
    let tx = CapsuleTransaction::new(root.record().digest(), vec![edit]).unwrap();
    let visible =
        GitVisibilityEdit::from_replacement_objects(old, head.clone(), history.object_ids);
    let delta = CapsuleVisibilityDelta::new([(branch.to_owned(), visible)].into()).unwrap();
    let section = CapsuleSection::new(CapsuleSectionKind::VisibilityDelta, delta.encode().unwrap());
    let capsule = Capsule::build(&tx, vec![history.pack], vec![section]).unwrap();
    crab_write::capsule_protocol::publish(&repo.layout, root, &tx, capsule)
        .await
        .unwrap();
    head
}

async fn request(h: &Harness) -> Value {
    let repo = h.server.repositories.values()[0].clone();
    let head = publish(&repo, b"first\nneedle and thread\nlast\n").await;
    json!({"request_id":Uuid::now_v7(),"mode":"ask","profile":"team","branch":"refs/heads/main",
        "expected_head":head,"prompt":"Find the needle"})
}

async fn create_session(h: &Harness, alice: &str, request: &Value) -> String {
    let response = h
        .write(Method::POST, SESSIONS, alice, request.clone())
        .await;
    assert_eq!(
        response.status(),
        StatusCode::ACCEPTED,
        "{}",
        response.text().await.unwrap()
    );
    let output = response.json::<Value>().await.unwrap();
    let path = format!("{SESSIONS}/{}", output["session_id"].as_str().unwrap());
    tokio::time::timeout(Duration::from_secs(20), async {
        while h.json(&path, alice).await["status"] != "queued" {
            tokio::time::sleep(Duration::from_millis(75)).await;
        }
    })
    .await
    .unwrap();
    path
}

fn file() -> Value {
    json!({"tool":"read_file","path":"asset","start":2,"end":2})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn issue_preview_screens_the_whole_version_before_slicing_for_a_writer() {
    let (_key, p) = profile();
    let store = Arc::new(crate::tests::auth_state::DelayedAuth::default());
    let h = Harness::with_agent(p, crab_storage::Store::new(store.clone())).await;
    let alice = h.login().await;
    let issues = "/api/repos/team/private/issues";
    let body = format!("x{}", "🦀".repeat(1024));
    h.write(
        Method::POST,
        issues,
        &alice,
        json!({"request_id":Uuid::now_v7(),"title":"Details","body":body}),
    )
    .await
    .error_for_status()
    .unwrap();
    let path = format!("{ROOT}/issues/1?version=1");
    let calls = || std::mem::take(&mut *store.requests.lock().unwrap());
    let _ = calls();
    let preview = h.json(&path, &alice).await;
    let cost = calls();
    eprintln!("Issue preview fixture {cost:?}");
    assert!(
        cost.gets + cost.heads <= 64
            && cost.lists <= 8
            && cost.puts == 0
            && cost.deletes == 0
            && cost.read_bytes <= 2 << 20,
        "{cost:?}"
    );
    assert_eq!(preview["body"], &body[..4093]);
    assert_eq!(preview["truncated"], true);
    let status = async |cookie: &str| {
        h.http
            .get(format!("{}{path}", h.origin))
            .header(reqwest::header::COOKIE, cookie)
            .send()
            .await
            .unwrap()
            .status()
    };
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    assert_eq!(status(&bob).await, StatusCode::NOT_FOUND);
    let changed = format!("{}API_KEY = 'example-only'", "safe line\n".repeat(101));
    h.write(
        Method::PATCH,
        &format!("{issues}/1"),
        &alice,
        json!({"version":1,"body":changed}),
    )
    .await
    .error_for_status()
    .unwrap();
    assert_eq!(status(&alice).await, StatusCode::CONFLICT);
    assert_eq!(
        h.json(&format!("{ROOT}/issues/1?version=2"), &alice).await,
        Value::Null
    );
    let mut input = request(&h).await;
    input["issue"] = json!(1);
    input["issue_version"] = json!(2);
    let session = create_session(&h, &alice, &input).await;
    let page = h
        .write(
            Method::POST,
            &format!("{session}/context"),
            &alice,
            json!({"tool":"read_issue","number":1}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(page, json!({"omitted":"sensitive_issue"}));
    h.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oversized_prompts_reject_before_admission_or_continuation() {
    let (_key, p) = profile();
    let h = harness(p).await;
    let alice = h.login().await;
    let mut input = request(&h).await;
    let turns = format!("{SESSIONS}/{}/turns", Uuid::now_v7());
    for prompt in ["é".repeat(8193), "\\".repeat(15360)] {
        input["prompt"] = json!(prompt);
        let turn = json!({"request_id":Uuid::now_v7(), "revision":1, "prompt":prompt});
        for (path, body) in [(SESSIONS, input.clone()), (turns.as_str(), turn)] {
            let response = h.write(Method::POST, path, &alice, body).await;
            assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
            assert_eq!(response.headers()["x-crab-write-outcome"], "rejected");
        }
    }
    // The JSON string includes two delimiters. The exact limit still admits.
    input["prompt"] = json!("\\".repeat(15359));
    create_session(&h, &alice, &input).await;
    h.close().await;
}

#[test]
fn only_selected_file_text_replays_with_its_pinned_citation() {
    use crate::cells::agents::Record;
    let path = "\\".repeat(1024);
    let url = format!(
        "/team/private/blob/{}/{}#L1-L1",
        "a".repeat(40),
        "%5C".repeat(1024)
    );
    let source = json!({"url":url,"label":format!("{path}:1–1")});
    for text in [String::new(), "\u{1}".repeat(4096)] {
        let result = json!({"item":{"path":path,"start":1,"end":1,"url":url,"text":text},
            "truncated":true,"private":"never expose the raw page"})
        .to_string();
        let attachment = Record::Attachment {
            result: result.clone(),
        };
        let event = views::AgentEvent::project(2, &attachment).unwrap();
        assert_eq!(
            json!(event),
            json!({"type":"file_context","seq":2,"source":source,"text":text,"truncated":true})
        );
        // Even control characters escaped to six bytes must fit a replay page.
        assert!(serde_json::to_vec(&event).unwrap().len() < 32 * 1024 - 256);
        let read = Record::Observation {
            id: "read".into(),
            result,
            files: None,
            listing_after: None,
            workspace_snapshot: None,
        };
        let event = views::AgentEvent::project(5, &read).unwrap();
        assert_eq!(
            json!(event),
            json!({"type":"tool_result","seq":5,"sources":[source],"omitted":null,"truncated":true})
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pinned_tools_replay_and_refuse_changed_sources() {
    let (key, p) = profile();
    let store = Arc::new(crate::tests::auth_state::DelayedAuth::default());
    let h = Harness::with_agent(p, crab_storage::Store::new(store.clone())).await;
    let alice = h.login().await;
    let caps = h.json(CAPS, &alice).await;
    assert_eq!(caps["profiles"][0]["model"], "deepseek-flash");
    assert_eq!(caps["model_execution"], false);
    assert!(!caps.to_string().contains(key.path().to_str().unwrap()));
    let mut input = request(&h).await;
    let mut stale = input.clone();
    stale["expected_head"] = json!("1".repeat(40));
    assert_eq!(
        h.write(Method::POST, SESSIONS, &alice, stale)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let issues = "/api/repos/team/private/issues";
    let issue = json!({"request_id":Uuid::now_v7(),"title":"Question","body":"Read only"});
    h.write(Method::POST, issues, &alice, issue)
        .await
        .error_for_status()
        .unwrap();
    input["issue"] = json!(1);
    input["issue_version"] = json!(2);
    let conflict = h.write(Method::POST, SESSIONS, &alice, input.clone()).await;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    assert_eq!(conflict.headers()["x-crab-write-outcome"], "rejected");
    let preview = h.json(&format!("{ROOT}/issues/1?version=1"), &alice).await;
    assert_eq!(
        preview,
        json!({"title":"Question","number":1,"version":1,"body":"Read only","truncated":false})
    );
    input["issue_version"] = json!(1);
    let path = create_session(&h, &alice, &input).await;
    let lookup = format!(
        "{ROOT}/submissions/{}",
        input["request_id"].as_str().unwrap()
    );
    let saved = h.json(&lookup, &alice).await;
    assert_eq!(
        format!("{SESSIONS}/{}", saved["session_id"].as_str().unwrap()),
        path
    );
    let head = input["expected_head"].as_str().unwrap();
    let context = format!("{path}/context");
    let read = async |tool| h.write(Method::POST, &context, &alice, tool).await;
    let calls = || std::mem::take(&mut *store.requests.lock().unwrap());
    let _ = calls();
    let page = read(file())
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let cost = calls();
    eprintln!("Ask file fixture {cost:?}");
    assert!(
        cost.gets + cost.heads <= 160
            && cost.lists <= 24
            && cost.puts <= 40
            && cost.read_bytes <= 4 << 20,
        "{cost:?}"
    );
    assert_eq!(page["item"]["text"], "needle and thread");
    assert_eq!(
        page["item"]["url"],
        format!("/team/private/blob/{head}/asset#L2-L2")
    );
    assert_eq!(page["commit"], head);
    assert_eq!(page["truncated"], true);
    let result = read(json!({"tool":"search_code","query":"needle"}))
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(result["items"][0]["start"], 2);
    assert_eq!(result["items"][0]["path"], "asset");
    let selected = json!({"tool":"read_issue","number":1});
    let issue = read(selected.clone())
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    for (key, value) in preview.as_object().unwrap() {
        assert_eq!(&issue[key], value);
    }
    let edit = json!({"version":issue["version"],"body":"Changed"});
    h.write(Method::PATCH, &format!("{issues}/1"), &alice, edit)
        .await
        .error_for_status()
        .unwrap();
    assert_eq!(read(selected).await.status(), StatusCode::CONFLICT);
    // Replaying the displayed version recovers the admission, even after an edit.
    assert_eq!(create_session(&h, &alice, &input).await, path);
    let mut changed = input.clone();
    changed["issue_version"] = json!(2);
    assert_eq!(
        h.write(Method::POST, SESSIONS, &alice, changed)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        read(json!({"tool":"run_command","command":"npm test","revision":0}))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        read(json!({"tool":"read_issue","number":2})).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        read(json!({"tool":"read_file","path":"../asset","start":1,"end":1}))
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    let repo = h.server.repositories.values()[0].clone();
    publish(&repo, b"replacement").await;
    let removed = read(file())
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(removed["omitted"], "source_unavailable");
    assert_eq!(create_session(&h, &alice, &input).await, path);
    input["prompt"] = json!("new");
    assert_eq!(
        h.write(Method::POST, SESSIONS, &alice, input)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn private_delegation_stops_on_logout_revocation_and_cancellation() {
    let (_key, p) = profile();
    let h = harness(p).await;
    let alice = h.login().await;
    let mut input = request(&h).await;
    let first = create_session(&h, &alice, &input).await;
    let context = format!("{first}/context");
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    let tools = async |cookie: &str| {
        h.write(Method::POST, &context, cookie, file())
            .await
            .status()
    };
    assert_eq!(tools(&bob).await, StatusCode::NOT_FOUND);
    let catalog = h.server.catalog().unwrap();
    let repo = h.server.repositories.values()[0].clone();
    let mut members = repo.config.members.clone();
    members[1].access = crate::RepositoryAccess::Admin;
    catalog
        .set_members("team", "private", members.clone(), true)
        .await
        .unwrap();
    assert_eq!(tools(&bob).await, StatusCode::NOT_FOUND);
    members[0].access = crate::RepositoryAccess::Read;
    catalog
        .set_members("team", "private", members, true)
        .await
        .unwrap();
    assert_eq!(tools(&alice).await, StatusCode::NOT_FOUND);
    catalog
        .set_members("team", "private", repo.config.members.clone(), true)
        .await
        .unwrap();
    *h.provider.mode.lock().await = "".into();
    let other = h.login().await;
    h.write(Method::POST, "/auth/logout", &alice, json!({}))
        .await
        .error_for_status()
        .unwrap();
    assert_eq!(tools(&other).await, StatusCode::UNAUTHORIZED);
    input["request_id"] = json!(Uuid::now_v7());
    let next = create_session(&h, &other, &input).await;
    h.write(Method::POST, &format!("{next}/cancel"), &other, json!({}))
        .await
        .error_for_status()
        .unwrap();
    assert_eq!(
        h.write(Method::POST, &format!("{next}/context"), &other, file())
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn profile_selection_requires_current_admin_and_fences_stale_submissions() {
    let (_file, p) = profile();
    let store = Arc::new(crate::tests::auth_state::DelayedAuth::default());
    let h = Harness::with_agent(p, crab_storage::Store::new(store.clone())).await;
    let counts = || std::mem::take(&mut *store.requests.lock().unwrap());
    let alice = h.login().await;
    let mut input = request(&h).await;
    let path = create_session(&h, &alice, &input).await;
    let url = format!("{ROOT}/admin/profiles");
    let _ = counts();
    let initial = h.json(&url, &alice).await;
    let reads = counts();
    eprintln!("Profile options {reads:?}");
    assert!(reads.gets + reads.heads <= 64 && reads.lists <= 8 && reads.read_bytes <= 1 << 20);
    assert_eq!((reads.puts, reads.deletes), (0, 0));
    assert_eq!(initial["selected"], json!(["team"]));
    assert!(initial["revision"].is_null());
    assert!(!initial.to_string().contains("credential_file"));
    let disable = json!({"request_id":Uuid::now_v7(),"revision":null,"catalog":initial["catalog"],"selected":[]});
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    let mut members = h.server.repositories.values()[0].config.members.clone();
    let catalog = h.server.catalog().unwrap();
    members[1].access = crate::RepositoryAccess::Write;
    catalog
        .set_members("team", "private", members, true)
        .await
        .unwrap();
    for method in [Method::GET, Method::POST] {
        assert_eq!(
            h.write(method, &url, &bob, disable.clone()).await.status(),
            StatusCode::FORBIDDEN
        );
    }
    let save = async |input: Value| h.write(Method::POST, &url, &alice, input).await.status();
    for selection in [json!(["unknown"]), json!(["team", "team"])] {
        let mut invalid = disable.clone();
        invalid["selected"] = selection;
        assert_eq!(save(invalid).await, StatusCode::BAD_REQUEST);
    }
    let mut stale = disable.clone();
    stale["catalog"] = json!("old");
    assert_eq!(save(stale).await, StatusCode::CONFLICT);
    let _ = counts();
    let (a, b) = tokio::join!(save(disable.clone()), save(disable.clone()));
    let writes = counts();
    eprintln!("Profile duplicate save {writes:?}");
    assert!(
        writes.gets + writes.heads <= 256
            && writes.lists <= 32
            && writes.puts + writes.deletes <= 32
    );
    assert!(writes.read_bytes + writes.written_bytes <= 4 << 20);
    assert_eq!((a, b), (StatusCode::NO_CONTENT, StatusCode::NO_CONTENT));
    let current = h.json(&url, &alice).await;
    assert_eq!(current["revision"], disable["request_id"]);
    assert_eq!(current["selected"], json!([]));
    assert_eq!(
        h.json(CAPS, &bob).await["disabled_reason"],
        "repository_policy"
    );
    assert_eq!(
        h.write(Method::POST, &format!("{path}/context"), &alice, file())
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    // Original request IDs still identify the revoked grant. A new
    // submission cannot replace it or spend while the profile is disabled.
    let replay = h
        .write(Method::POST, SESSIONS, &alice, input.clone())
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert!(path.ends_with(replay["session_id"].as_str().unwrap()));
    input["request_id"] = json!(Uuid::now_v7());
    assert_eq!(
        h.write(Method::POST, SESSIONS, &alice, input.clone())
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    let mut enable = disable.clone();
    enable["request_id"] = json!(Uuid::now_v7());
    enable["selected"] = json!(["team"]);
    assert_eq!(save(enable.clone()).await, StatusCode::CONFLICT);
    enable["revision"] = current["revision"].clone();
    assert_eq!(save(enable).await, StatusCode::NO_CONTENT);
    assert_eq!(save(disable).await, StatusCode::CONFLICT);
    assert_eq!(
        h.write(Method::POST, &format!("{path}/context"), &alice, file())
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_ne!(create_session(&h, &alice, &input).await, path);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_an_admin_can_stop_another_author_without_reading_the_session() {
    let (_file, p) = profile();
    let h = harness(p).await;
    let alice = h.login().await;
    let input = request(&h).await;
    let path = create_session(&h, &alice, &input).await;
    let url = path.replace("/agents/sessions/", "/agents/admin/sessions/") + "/cancel";
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    let mut members = h.server.repositories.values()[0].config.members.clone();
    let catalog = h.server.catalog().unwrap();
    members[1].access = crate::RepositoryAccess::Write;
    catalog
        .set_members("team", "private", members.clone(), true)
        .await
        .unwrap();
    assert_eq!(
        h.write(Method::POST, &url, &bob, json!({})).await.status(),
        StatusCode::FORBIDDEN
    );
    members[1].access = crate::RepositoryAccess::Admin;
    catalog
        .set_members("team", "private", members, true)
        .await
        .unwrap();
    assert_eq!(
        h.write(Method::POST, &format!("{path}/context"), &bob, file())
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(h.json(&path, &alice).await["status"], "queued");
    for _ in 0..2 {
        let response = h.write(Method::POST, &url, &bob, json!({})).await;
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        assert!(response.bytes().await.unwrap().is_empty());
    }
    assert_eq!(
        h.write(Method::POST, &format!("{path}/context"), &alice, file())
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_one_concurrent_reader_can_take_the_last_tool_slot() {
    let (_key, mut p) = profile();
    p.max_tool_calls = 1;
    let h = harness(p).await;
    let alice = h.login().await;
    let input = request(&h).await;
    let path = create_session(&h, &alice, &input).await;
    assert_eq!(h.json(&path, &alice).await["tool_calls"], 0);
    let context = format!("{path}/context");
    let read = async || {
        h.write(Method::POST, &context, &alice, file())
            .await
            .status()
    };
    let (a, b) = tokio::join!(read(), read());
    let mut codes = [a.as_u16(), b.as_u16()];
    codes.sort();
    assert_eq!(codes, [200, 429]);
    assert_eq!(h.json(&path, &alice).await["tool_calls"], 1);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancellation_during_git_io_withholds_the_result() {
    let (_key, p) = profile();
    let store = Arc::new(crate::tests::auth_state::DelayedAuth::default());
    let h = Harness::with_agent(p, crab_storage::Store::new(store.clone())).await;
    let alice = h.login().await;
    let input = request(&h).await;
    let session = create_session(&h, &alice, &input).await;
    let repo = h.server.repositories.values()[0].clone();
    let (entered, paused) = tokio::sync::oneshot::channel();
    let (resume, release) = tokio::sync::oneshot::channel();
    *store.next_get.lock().unwrap() = Some(crate::tests::auth_state::PausedGet {
        path: repo.layout.capsule_root_path(),
        entered,
        release,
    });
    let path = format!("{session}/context");
    let read = h.write(Method::POST, &path, &alice, file());
    let stop = async {
        tokio::time::timeout(Duration::from_secs(10), paused)
            .await
            .unwrap()
            .unwrap();
        h.write(
            Method::POST,
            &format!("{session}/cancel"),
            &alice,
            json!({}),
        )
        .await
        .error_for_status()
        .unwrap();
        resume.send(()).unwrap();
    };
    let (result, ()) = tokio::join!(read, stop);
    assert_eq!(result.status(), StatusCode::NOT_FOUND);
    assert!(!result.text().await.unwrap().contains("needle"));
    h.close().await;
}

fn execution(port: u16) -> crate::AgentExecution {
    let node = std::process::Command::new("node")
        .args(["-p", "process.execPath"])
        .output()
        .unwrap();
    assert!(node.status.success());
    crate::AgentExecution {
        node: String::from_utf8(node.stdout).unwrap().trim().into(),
        worker_directory: std::env::current_dir()
            .unwrap()
            .join("../../packages/agent-worker")
            .canonicalize()
            .unwrap(),
        rate_version: "fixture".into(),
        input_microusd_per_million: 10000,
        output_microusd_per_million: 20000,
        actor_spend_microusd: 1000,
        repository_spend_microusd: 2000,
        review_edits: false,
        browser_preview: false,
        review_context: false,
        sandbox_catalog: None,
        session_minutes: None,
        command_seconds: None,
        organization_budget: None,
        fixture_port: Some(port),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24 and the pinned Pi worker"]
async fn pi_selection_preview_checks_the_tip_and_writer_without_admitting_a_turn() {
    let (_key, mut p) = profile();
    p.execution = Some(execution(1));
    let store = Arc::new(crate::tests::auth_state::DelayedAuth::default());
    let h = Harness::with_agent(p, crab_storage::Store::new(store.clone())).await;
    let alice = h.login().await;
    let url = format!("{ROOT}/selection");
    let request = request(&h).await;
    let input = json!({"profile":"team","branch":"refs/heads/main","expected_head":request["expected_head"],
        "selection":{"kind":"file","path":"asset","start":2,"end":2}});
    let calls = || std::mem::take(&mut *store.requests.lock().unwrap());
    let preview = async |body: &Value| {
        let _ = calls();
        let response = h
            .write(Method::POST, &url, &alice, body.clone())
            .await
            .error_for_status()
            .unwrap();
        let cost = calls();
        eprintln!(
            "Selection preview fixture {} {cost:?}",
            body["selection"]["path"]
        );
        assert!(
            cost.gets + cost.heads <= 128
                && cost.lists <= 16
                && cost.puts == 0
                && cost.deletes == 0
                && cost.read_bytes <= 2 << 20,
            "{cost:?}"
        );
        assert_eq!(
            response.headers()[reqwest::header::CACHE_CONTROL],
            "no-store"
        );
        let page: Value = response.json().await.unwrap();
        assert_eq!(page["item"]["text"], "needle and thread");
        assert_eq!(page["commit"], body["expected_head"]);
    };
    preview(&input).await;
    assert_eq!(h.json(SESSIONS, &alice).await, json!([]));
    let rejected = async |selection: Value, status: StatusCode| {
        let mut body = input.clone();
        body["selection"] = selection;
        let response = h.write(Method::POST, &url, &alice, body).await;
        assert_eq!(response.status(), status);
        assert!(!response.text().await.unwrap().contains("needle"));
    };
    rejected(
        json!({"kind":"file","path":"asset","start":1,"end":101}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    rejected(
        json!({"kind":"comparison","pull":1,"base":input["expected_head"]}),
        StatusCode::NOT_FOUND,
    )
    .await;
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    assert_eq!(
        h.write(Method::POST, &url, &bob, input.clone())
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    let head = publish(
        &h.server.repositories.values()[0],
        b"public line\nAPI_KEY = 'example-only'",
    )
    .await;
    rejected(input["selection"].clone(), StatusCode::CONFLICT).await;
    let mut sensitive = input.clone();
    sensitive["expected_head"] = json!(head);
    sensitive["selection"]["start"] = json!(1);
    sensitive["selection"]["end"] = json!(1);
    let page: Value = h
        .write(Method::POST, &url, &alice, sensitive)
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(page["omitted"], "sensitive_file");
    assert!(page.get("item").is_none());

    // Use one shared blob so the wide fixture exercises path traversal
    // without launching a Git process for each unrelated entry.
    let mut history = git::HistoryBuilder::new();
    let names: Vec<_> = (0..2400).map(|i| format!("other-{i}")).collect();
    let mut files: Vec<_> = names
        .iter()
        .map(|name| (name.as_bytes(), git::Item::File(0o100644, b"other")))
        .collect();
    files.push((
        b"target",
        git::Item::File(0o100644, b"wide\nneedle and thread\nlast\n"),
    ));
    let tree = history.tree(&[(b"src", git::Item::Tree(&files))]);
    history.commit(&tree, &[], "Wide directory");
    let head = publish_history(&h.server.repositories.values()[0], history.finish()).await;
    let mut nested = input.clone();
    nested["expected_head"] = json!(head);
    nested["selection"]["path"] = json!("src/target");
    preview(&nested).await;
    h.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24, pinned Pi dependencies and the worker launcher"]
async fn pi_preflight_excludes_only_broken_installations() {
    let (_key, preview) = profile();
    let mut paid = preview.clone();
    paid.repository = Uuid::now_v7();
    paid.execution = Some(execution(1));
    let mut other = paid.clone();
    other.repository = Uuid::now_v7();
    let mut broken = paid.clone();
    broken.repository = Uuid::now_v7();
    // A regular executable can return success without implementing Pi.
    // It shares the good dependency directory and passes metadata checks.
    broken.execution.as_mut().unwrap().node = "/usr/bin/true".into();
    assert!(broken.ready().await);
    let approved = [preview, paid, broken, other];
    validate(&approved).unwrap();
    let ready = checked_profiles(&approved).await;
    let ids: Vec<_> = ready.iter().map(|p| p.repository).collect();
    assert_eq!(
        ids,
        [
            approved[0].repository,
            approved[1].repository,
            approved[3].repository
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24, pinned Pi dependencies and the worker launcher"]
async fn pi_preflight_refuses_admission_without_disabling_git() {
    let (_key, mut p) = profile();
    let mut exec = execution(1);
    exec.node = "/usr/bin/true".into();
    p.execution = Some(exec);
    assert!(p.ready().await);
    let h = harness(p).await;
    let alice = h.login().await;
    let caps = h.json(CAPS, &alice).await;
    assert_eq!(caps["model_execution"], false);
    assert_eq!(caps["profiles"], json!([]));
    let input = request(&h).await;
    let repo = h.server.repositories.values()[0].clone();
    let result = h.write(Method::POST, SESSIONS, &alice, input.clone()).await;
    assert_eq!(result.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        repo.ref_oid("refs/heads/main").await.unwrap().as_deref(),
        input["expected_head"].as_str()
    );
    assert_eq!(h.json(SESSIONS, &alice).await, json!([]));
    h.close().await;
}

// The process trial starts a fresh peer per data directory. Keep both
// provider injection and execution approval out of release configuration.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "process entry point for tests/qualify_agent_restore.py"]
async fn restore_peer() {
    let path = std::path::PathBuf::from(std::env::var_os("CRAB_RESTORE_CONFIG").unwrap());
    let port = std::env::var("CRAB_RESTORE_MODEL_PORT")
        .unwrap()
        .parse::<std::num::NonZeroU16>()
        .unwrap();
    let mut config = crate::Config::read(&path).unwrap();
    assert!(config.listen.ip().is_loopback() && config.management_listen.ip().is_loopback());
    let [profile] = config.agent_profiles.as_mut_slice() else {
        panic!("expected one synthetic restore profile");
    };
    assert_eq!(profile.id, "restore");
    assert!(profile.execution.is_none());
    let fixture = path.parent().unwrap().join("fixture");
    assert_eq!(profile.credential_file, fixture);
    assert_eq!(std::fs::read(fixture).unwrap(), b"restore-fixture-only");
    // The stopped-root drill removes this marker before starting the
    // replacement peers. Only the original publication loses a checkpoint.
    let interrupt = path.with_file_name("publication-interrupt");
    if interrupt.try_exists().unwrap() {
        let effect = match std::fs::read_to_string(interrupt).unwrap().as_str() {
            "branch" => Effect::Branch,
            "draft" => Effect::Draft,
            _ => panic!("unknown publication effect"),
        };
        lose_next(profile.repository, effect);
    }
    let mut exec = execution(port.get());
    exec.review_edits = true;
    exec.input_microusd_per_million = 1000;
    profile.execution = Some(exec);
    crate::serve(config).await.unwrap();
}

async fn agent_metrics(server: &Arc<Server>) -> String {
    use axum::body::Body;
    use tower::ServiceExt;

    let router = crate::server::management::router(server.clone(), Router::new());
    let request = axum::http::Request::builder()
        .uri("/metrics")
        .body(Body::empty())
        .unwrap();
    let result = router.oneshot(request).await.unwrap();
    assert_eq!(result.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(result.into_body(), 2 << 20)
        .await
        .unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

async fn submit(h: &Harness, alice: &str, input: Value) -> String {
    let response = h.write(Method::POST, SESSIONS, alice, input).await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let id = response.json::<Value>().await.unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    let path = format!("{SESSIONS}/{id}");
    tokio::time::timeout(Duration::from_secs(20), async {
        while h.json(&path, alice).await["status"] == "starting" {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    path
}

async fn stream(h: &Harness, alice: &str, path: &str, after: usize) -> String {
    h.http
        .get(format!("{}{path}/events?after={after}", h.origin))
        .header(reqwest::header::COOKIE, alice)
        .header("accept", "text/event-stream")
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24 and npm ci --prefix packages/agent-worker --ignore-scripts"]
async fn pi_counts_archived_turns_and_replays_the_last_submission_at_the_limit() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (_file, mut p) = profile();
    p.execution = Some(execution(listener.local_addr().unwrap().port()));
    p.max_input_tokens = 64000;
    let (tx, rx) = tokio::sync::mpsc::channel(24);
    let task = tokio::spawn(async move { axum::serve(listener, provider(tx)).await.unwrap() });
    let h = harness(p).await;
    let alice = h.login().await;
    let mut input = request(&h).await;
    // Move the first prompt into a sealed page before adding follow-ups.
    input["prompt"] = json!("Find the needle. ".repeat(800));
    let path = submit(&h, &alice, input).await;
    let send = |body| async {
        h.write(Method::POST, &format!("{path}/turns"), &alice, body)
            .await
            .status()
    };
    let mut after = 0;
    let mut last = Value::Null;
    for remaining in (0..20).rev() {
        let events = stream(&h, &alice, &path, after).await;
        assert!(
            events.contains("completed"),
            "expected {remaining} turns remaining"
        );
        let detail = h.json(&path, &alice).await;
        assert_eq!(detail["remaining_turns"], remaining);
        after = detail["revision"].as_u64().unwrap() as usize;
        // A second sealed prompt must separate the first page from the
        // inline tail. Joining across it would skip an entire turn.
        let prompt = if remaining == 19 {
            "What else? ".repeat(1200)
        } else {
            "What else?".into()
        };
        let next = json!({"request_id":Uuid::now_v7(),"revision":after,"prompt":prompt});
        if remaining == 0 {
            assert_eq!(send(last).await, StatusCode::ACCEPTED);
            assert_eq!(send(next).await, StatusCode::CONFLICT);
            break;
        }
        assert_eq!(send(next.clone()).await, StatusCode::ACCEPTED);
        last = next;
    }
    // One read and twenty answers, with no dispatch for either replay or refusal.
    assert_eq!(rx.len(), 21);
    let first = h.json(&format!("{path}/events?after=0"), &alice).await;
    assert_eq!(first["next"], 1);
    h.close().await;
    task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24 and npm ci --prefix packages/agent-worker --ignore-scripts"]
async fn pi_replays_saved_tools_and_streams_only_committed_turns() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (_file, mut p) = profile();
    p.execution = Some(execution(listener.local_addr().unwrap().port()));
    let (tx, mut rx) = tokio::sync::mpsc::channel(10);
    let router = provider(tx);
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let store = Arc::new(crate::tests::auth_state::DelayedAuth::default());
    let h = Harness::with_agent(p, crab_storage::Store::new(store.clone())).await;
    let alice = h.login().await;
    assert_eq!(h.json(CAPS, &alice).await["model_execution"], true);
    let input = request(&h).await;
    let _ = std::mem::take(&mut *store.requests.lock().unwrap());
    let path = submit(&h, &alice, input.clone()).await;
    let events = stream(&h, &alice, &path, 0).await;
    assert!(
        events.contains("The needle is at asset line 2."),
        "{events}"
    );
    assert!(!events.contains("needle and thread") && !events.contains("fixture-only"));
    assert!(events.contains("tool_result") && events.contains("completed"));
    let cost = std::mem::take(&mut *store.requests.lock().unwrap());
    eprintln!("Ask stream fixture {cost:?}");
    assert!(
        cost.gets + cost.heads <= 512
            && cost.lists <= 64
            && cost.puts <= 48
            && cost.read_bytes <= 8 << 20,
        "{cost:?}"
    );
    let first = rx.try_recv().unwrap();
    assert_eq!(first["messages"][1]["content"], input["prompt"]);
    let names: Vec<_> = first["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["function"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["search_code", "read_file", "ask_user"]);
    let second = rx.try_recv().unwrap();
    assert!(
        second["messages"][3]["content"]
            .as_str()
            .unwrap()
            .contains("needle and thread")
    );
    let detail = h.json(&path, &alice).await;
    assert_eq!(
        detail["usage"],
        json!({"input":200,"output":100,"microusd":4})
    );
    let after = detail["revision"].as_u64().unwrap() as usize;
    let page = h
        .json(&format!("{path}/events?after={}", after - 1), &alice)
        .await;
    assert_eq!(page["next"], after);
    assert_eq!(page["events"], json!([{"seq":after,"type":"completed"}]));
    assert!(stream(&h, &alice, &path, after).await.is_empty());
    let turn = json!({"request_id":Uuid::now_v7(),"revision":after,"prompt":"What is beside it?"});
    let send = |body| async {
        h.write(Method::POST, &format!("{path}/turns"), &alice, body)
            .await
    };
    assert_eq!(send(turn.clone()).await.status(), StatusCode::ACCEPTED);
    let events = stream(&h, &alice, &path, after).await;
    assert!(events.contains("The thread is there too."), "{events}");
    assert!(!events.contains("asset line 2"));
    let third = rx.try_recv().unwrap();
    assert_eq!(
        third["messages"][4]["content"],
        "The needle is at asset line 2."
    );
    assert_eq!(third["messages"][5]["content"], turn["prompt"]);
    assert_eq!(send(turn.clone()).await.status(), StatusCode::ACCEPTED);
    let mut stale = turn;
    stale["request_id"] = json!(Uuid::now_v7());
    assert_eq!(send(stale).await.status(), StatusCode::CONFLICT);
    assert_eq!(submit(&h, &alice, input).await, path);
    let replayed = h.json(&path, &alice).await;
    assert_eq!(replayed["usage"]["microusd"], 6);
    assert_eq!(replayed["tool_calls"], 1);
    assert_eq!(replayed["remaining_turns"], 18);
    assert!(rx.try_recv().is_err());
    // Two claims, three new decisions, one tool. Reconstructing context
    // in the second worker must not report the original work again.
    let _ = std::mem::take(&mut *store.requests.lock().unwrap());
    let report = agent_metrics(&h.server).await;
    let scrape = std::mem::take(&mut *store.requests.lock().unwrap());
    assert_eq!(
        scrape.gets + scrape.heads + scrape.puts + scrape.lists + scrape.deletes,
        0,
        "{scrape:?}"
    );
    for sample in [
        "crab_agent_claim_delay_seconds_count 2",
        "crab_agent_retry_attempts_total 0",
        "crab_agent_first_decision_seconds_count 2",
        "crab_agent_model_seconds_count 3",
        "crab_agent_tool_seconds_count 1",
        "crab_agent_decision_microusd_total 6",
        "crab_agent_unconfirmed_calls_total 0",
    ] {
        assert!(report.lines().any(|line| line == sample), "{sample}");
    }
    for text in [
        "Find the needle",
        "needle and thread",
        "fixture-only",
        &path,
    ] {
        assert!(!report.contains(text));
    }
    let sessions = h.json(SESSIONS, &alice).await;
    assert_eq!(sessions[0]["title"], "Find the needle");
    assert_eq!(sessions[0]["status"], "completed");
    assert_eq!(sessions[0]["tool_calls"], replayed["tool_calls"]);

    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    let mut members = h.server.repositories.values()[0].config.members.clone();
    members[1].access = crate::RepositoryAccess::Admin;
    h.server
        .catalog()
        .unwrap()
        .set_members("team", "private", members, true)
        .await
        .unwrap();
    assert_eq!(h.json(SESSIONS, &bob).await, json!([]));
    for url in [path.clone(), format!("{path}/events")] {
        let response = h
            .http
            .get(format!("{}{url}", h.origin))
            .header(reqwest::header::COOKIE, &bob)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
    for _ in 0..2 {
        assert_eq!(
            h.write(Method::DELETE, &path, &alice, json!({}))
                .await
                .status(),
            StatusCode::NO_CONTENT
        );
    }
    assert_eq!(h.json(SESSIONS, &alice).await, json!([]));
    h.close().await;
    task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24 and npm ci --prefix packages/agent-worker --ignore-scripts"]
async fn pi_listing_skips_retired_history_while_another_conversation_remains_visible() {
    use crate::cells::agents::Erase;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (_file, mut p) = profile();
    p.execution = Some(execution(listener.local_addr().unwrap().port()));
    let (tx, _rx) = tokio::sync::mpsc::channel(10);
    let task = tokio::spawn(async move { axum::serve(listener, provider(tx)).await.unwrap() });
    let h = harness(p).await;
    let alice = h.login().await;
    let mut input = request(&h).await;
    let first = submit(&h, &alice, input.clone()).await;
    assert!(stream(&h, &alice, &first, 0).await.contains("completed"));
    input["request_id"] = json!(Uuid::now_v7());
    let second = submit(&h, &alice, input).await;
    assert!(stream(&h, &alice, &second, 0).await.contains("completed"));
    let live = h.json(&second, &alice).await;
    assert_eq!(h.json(SESSIONS, &alice).await.as_array().unwrap().len(), 2);

    // Model the window after the list read when the first session's own
    // alarm has retired its source, but the Repository still has its ID.
    let repo = h.server.repositories.values()[0].clone();
    let (key, actor, epoch) = session_owner(&h, &repo, &first);
    let erase = Erase { key, actor, epoch };
    app::repository_cell(&h.server, &repo)
        .unwrap()
        .client
        .command::<Erase>(
            Address::AgentSession(key),
            app::mutation_identity().unwrap(),
            erase,
        )
        .await
        .unwrap();
    let remaining = h.json(SESSIONS, &alice).await;
    h.close().await;
    task.abort();
    assert_eq!(remaining, json!([live]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24 and pinned Pi dependencies"]
async fn pi_reports_a_lost_budget_receipt_separately_from_an_unconfirmed_model_call() {
    for lost in [Effect::Reservation, Effect::Settlement] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (_file, mut p) = profile();
        p.execution = Some(execution(listener.local_addr().unwrap().port()));
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let task = tokio::spawn(async move { axum::serve(listener, provider(tx)).await.unwrap() });
        let h = harness(p).await;
        let alice = h.login().await;
        let input = request(&h).await;
        let repo = h.server.repositories.values()[0].clone();
        lose_next(repo.id, lost);
        let path = submit(&h, &alice, input.clone()).await;
        let events = stream(&h, &alice, &path, 0).await;
        let detail = h.json(&path, &alice).await;
        assert_eq!(detail["status"], "interrupted", "{events}");
        assert_eq!(detail["resumable"], lost == Effect::Settlement);
        assert_eq!(detail["tool_calls"], 0);
        assert!(!events.contains("access_changed"));
        assert_eq!(submit(&h, &alice, input).await, path);
        assert_eq!(rx.len(), usize::from(lost == Effect::Settlement));
        let revision = detail["revision"].as_u64().unwrap() as usize;
        let body = json!({"request_id":Uuid::now_v7(),"revision":revision});
        let url = format!("{path}/resume");
        let resume = async || h.write(Method::POST, &url, &alice, body.clone()).await;
        if lost == Effect::Reservation {
            assert!(events.contains("reservation_unconfirmed"), "{events}");
            assert_eq!(resume().await.status(), StatusCode::CONFLICT);
            assert_eq!(rx.len(), 0);
        } else {
            assert!(events.contains("settlement_unconfirmed"), "{events}");
            assert_eq!(detail["usage"]["microusd"], 2);
            let (one, two) = tokio::join!(resume(), resume());
            assert_eq!(one.status(), StatusCode::ACCEPTED);
            assert_eq!(two.status(), StatusCode::ACCEPTED);
            let resumed = stream(&h, &alice, &path, revision).await;
            assert!(
                resumed.contains("The needle is at asset line 2."),
                "{resumed}"
            );
            let complete = h.json(&path, &alice).await;
            assert_eq!(complete["status"], "completed");
            assert_eq!(complete["usage"]["microusd"], 4);
            assert_eq!(complete["tool_calls"], 1);
            for count in [2, 4] {
                assert_eq!(
                    rx.try_recv().unwrap()["messages"].as_array().unwrap().len(),
                    count
                );
            }
            assert!(rx.try_recv().is_err());
        }
        let report = agent_metrics(&h.server).await;
        assert_writes(&report, lost);
        assert!(report.contains("crab_agent_unconfirmed_calls_total 0"));
        h.close().await;
        task.abort();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24, pinned Pi dependencies, built UI and Playwright Chromium"]
async fn pi_embedded_browser_replays_the_saved_decision_after_losing_settlement() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (_file, mut p) = profile();
    p.execution = Some(execution(listener.local_addr().unwrap().port()));
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    let task = tokio::spawn(async move { axum::serve(listener, provider(tx)).await.unwrap() });
    let h = harness(p).await;
    request(&h).await;
    lose_next(h.server.repositories.values()[0].id, Effect::Settlement);
    let passed = browser(&h, "settlement").await;
    h.close().await;
    task.abort();
    assert!(passed);
    assert_eq!(rx.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24 and npm ci --prefix packages/agent-worker --ignore-scripts"]
async fn pi_preserves_an_unconfirmed_charge_without_retry() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (_file, mut p) = profile();
    let mut e = execution(listener.local_addr().unwrap().port());
    p.max_spend_microusd = 201;
    e.actor_spend_microusd = 201;
    p.execution = Some(e);
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = count.clone();
    let router = Router::new().route(
        "/chat/completions",
        post(move || {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async { StatusCode::BAD_GATEWAY }
        }),
    );
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let h = harness(p).await;
    let alice = h.login().await;
    let mut input = request(&h).await;
    let path = submit(&h, &alice, input.clone()).await;
    let events = stream(&h, &alice, &path, 0).await;
    assert!(events.contains("unconfirmed_charge"), "{events}");
    let status = h.json(&path, &alice).await;
    assert_eq!(status["resumable"], false);
    let resume = json!({"request_id":Uuid::now_v7(),"revision":status["revision"]});
    assert_eq!(
        h.write(Method::POST, &format!("{path}/resume"), &alice, resume)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(submit(&h, &alice, input.clone()).await, path);
    input["request_id"] = json!(Uuid::now_v7());
    let next = submit(&h, &alice, input).await;
    let events = stream(&h, &alice, &next, 0).await;
    assert!(events.contains("budget"), "{events}");
    assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
    let report = agent_metrics(&h.server).await;
    assert!(report.contains("crab_agent_reserved_microusd_total 201"));
    assert!(report.contains("crab_agent_decision_microusd_total 0"));
    assert!(report.contains("crab_agent_unconfirmed_calls_total 1"));
    h.close().await;
    task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24 and npm ci --prefix packages/agent-worker --ignore-scripts"]
async fn pi_closes_the_event_stream_on_revocation_during_inference() {
    revoke_during_inference(false).await;
    revoke_during_inference(true).await;
}

async fn revoke(h: &Harness, alice: &str, path: &str, remove_grant: bool) {
    if remove_grant {
        let mut members = h.server.repositories.values()[0].config.members.clone();
        members[1].access = crate::RepositoryAccess::Admin;
        members[0].access = crate::RepositoryAccess::Read;
        h.server
            .catalog()
            .unwrap()
            .set_members("team", "private", members, true)
            .await
            .unwrap();
    } else {
        h.write(Method::POST, &format!("{path}/cancel"), alice, json!({}))
            .await
            .error_for_status()
            .unwrap();
    }
}

async fn revoke_during_inference(remove_grant: bool) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (_file, mut p) = profile();
    p.execution = Some(execution(listener.local_addr().unwrap().port()));
    let started = Arc::new(tokio::sync::Notify::new());
    let pending = started.clone();
    let router = Router::new().route(
        "/chat/completions",
        post(move || {
            pending.notify_one();
            std::future::pending::<StatusCode>()
        }),
    );
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let h = harness(p).await;
    let alice = h.login().await;
    let input = request(&h).await;
    let path = submit(&h, &alice, input).await;
    tokio::time::timeout(Duration::from_secs(25), started.notified())
        .await
        .unwrap();
    use crate::cells::{agents::History, application::Read};
    let cells = h.server.cells().unwrap();
    let reads = || {
        cells
            .sent()
            .iter()
            .filter(|call| {
                matches!(call.target, Address::AgentSession(_))
                    && !call.is_mutation
                    && call.operation == History::ID
            })
            .count()
    };
    let baseline = reads();
    let slots = h.server.bulk_reads.available_permits();
    let url = format!("{}{path}/events", h.origin);
    let subscribe = || {
        h.http
            .get(&url)
            .header(reqwest::header::COOKIE, &alice)
            .header("accept", "text/event-stream")
            .header("last-event-id", "1")
    };
    {
        let _busy = h.server.bulk_reads.try_acquire_many(slots as u32).unwrap();
        let refused = subscribe().send().await.unwrap();
        assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(refused.headers()["retry-after"], "1");
        assert_eq!(reads(), baseline);
    }
    let mut events = subscribe()
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(events.headers()["cache-control"], "no-store, no-transform");
    assert_eq!(events.headers()["x-accel-buffering"], "no");
    assert_eq!(h.server.bulk_reads.available_permits(), slots - 1);
    let first = events.chunk().await.unwrap().unwrap();
    assert!(first.starts_with(b"id: 2\n"));
    // No duplicate snapshot after replay, or one-second polling while the
    // loopback provider is deliberately stalled.
    tokio::time::sleep(Duration::from_millis(1250)).await;
    assert_eq!(reads() - baseline, 1);
    revoke(&h, &alice, &path, remove_grant).await;
    let timeout = if remove_grant { 10 } else { 2 };
    let rest = tokio::time::timeout(Duration::from_secs(timeout), events.text())
        .await
        .unwrap()
        .unwrap();
    assert!(!rest.contains("assistant"));
    assert_eq!(h.server.bulk_reads.available_permits(), slots);
    let revoked = h
        .http
        .get(url)
        .header(reqwest::header::COOKIE, &alice)
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), StatusCode::NOT_FOUND);
    h.close().await;
    task.abort();
}

fn provider(tx: tokio::sync::mpsc::Sender<Value>) -> Router {
    let handler = move |headers: axum::http::HeaderMap, Json(body): Json<Value>| {
        let tx = tx.clone();
        async move {
            assert!(headers["authorization"] == "Bearer fixture-only");
            let messages = body["messages"].as_array().unwrap();
            let args = json!({"path":"asset","start":2,"end":2}).to_string();
            let ask = messages[1]["content"]
                .as_str()
                .unwrap()
                .starts_with("Choose a view");
            let decision = match messages.len() {
                2 if ask => {
                    let args = json!({"question":"Which view should I use?", "choices":["Summary","Details"]});
                    json!({"role":"assistant","content":null,"tool_calls":[{"id":"view","type":"function","function":{"name":"ask_user","arguments":args.to_string()}}]})
                }
                4 if ask => {
                    assert_eq!(
                        messages[3],
                        json!({"role":"tool","tool_call_id":"view","content":json!({"answer":"Details"}).to_string()})
                    );
                    json!({"role":"assistant","content":"Showing the detailed view."})
                }
                2 => {
                    json!({"role":"assistant","content":null,"tool_calls":[{"id":"call_1","type":"function","function":{"name":"read_file","arguments":args}}]})
                }
                4 => json!({"role":"assistant","content":"The needle is at asset line 2."}),
                _ => json!({"role":"assistant","content":"The thread is there too."}),
            };
            let reason = if messages.len() == 2 {
                "tool_calls"
            } else {
                "stop"
            };
            tx.send(body).await.unwrap();
            Json(
                json!({"choices":[{"message":decision,"finish_reason":reason}],"usage":{"prompt_tokens":100,"completion_tokens":50}}),
            )
        }
    };
    Router::new().route("/chat/completions", post(handler))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24 and npm ci --prefix packages/agent-worker --ignore-scripts"]
async fn pi_waits_for_one_revision_bound_answer_and_replays_its_archived_receipt() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (_file, mut p) = profile();
    p.execution = Some(execution(listener.local_addr().unwrap().port()));
    p.max_input_tokens = 64000;
    p.max_tool_calls = 1;
    let (tx, rx) = tokio::sync::mpsc::channel(10);
    let task = tokio::spawn(async move { axum::serve(listener, provider(tx)).await.unwrap() });
    let h = harness(p).await;
    let alice = h.login().await;
    let mut input = request(&h).await;
    // Cross the archive threshold before the second reservation.
    input["prompt"] = json!(format!("Choose a view{}", ".".repeat(11900)));
    let path = submit(&h, &alice, input).await;
    let events = stream(&h, &alice, &path, 0).await;
    assert!(events.contains("Which view should I use?") && events.contains("waiting"));
    let detail = h.json(&path, &alice).await;
    assert_eq!(detail["status"], "waiting");
    assert_eq!(detail["tool_calls"], 1);
    assert_eq!(detail["resumable"], false);
    let revision = detail["revision"].as_u64().unwrap() as usize;
    assert!(stream(&h, &alice, &path, revision).await.is_empty());
    let send = |body| async {
        h.write(Method::POST, &format!("{path}/resume"), &alice, body)
            .await
    };
    let id = Uuid::now_v7();
    let answer = json!({"request_id":id,"revision":revision,"choice":1});
    for invalid in [
        json!({"request_id":id,"revision":revision}),
        json!({"request_id":id,"revision":revision,"choice":2}),
        json!({"request_id":id,"revision":revision-1,"choice":1}),
    ] {
        let response = send(invalid).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(response.headers()["x-crab-write-outcome"], "rejected");
    }
    let prompt = json!({"request_id":id,"revision":revision,"prompt":"Details"});
    assert_eq!(
        h.write(Method::POST, &format!("{path}/turns"), &alice, prompt)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(rx.len(), 1);
    let (a, b) = tokio::join!(send(answer.clone()), send(answer.clone()));
    for response in [a, b] {
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        assert_eq!(
            response.json::<Value>().await.unwrap()["revision"],
            revision + 1
        );
    }
    let events = stream(&h, &alice, &path, revision).await;
    assert!(
        events.contains("answered") && events.contains("Showing the detailed view."),
        "{events}"
    );
    // The last JSON page also carries the inline tail. Check the durable
    // boundary separately so this still proves replay of a sealed answer.
    let repo = h.server.repositories.values()[0].clone();
    let owner = session_owner(&h, &repo, &path);
    let history = app::repository_cell(&h.server, &repo)
        .unwrap()
        .client
        .query::<crate::cells::agents::History>(Address::AgentSession(owner.0), None, owner)
        .await
        .unwrap()
        .output;
    assert_eq!(history.archive.offset(), revision + 1);
    let page = h.json(&format!("{path}/events?after=0"), &alice).await;
    assert_eq!(page["next"], history.revision());
    assert_eq!(
        page["events"][revision],
        json!({
            "type":"answered", "seq":revision + 1, "request_id":id, "text":"Details"
        })
    );
    assert_eq!(page["events"][history.revision() - 1]["type"], "completed");
    assert_eq!(send(answer).await.status(), StatusCode::ACCEPTED);
    for request_id in [id, Uuid::now_v7()] {
        let other = json!({"request_id":request_id,"revision":revision,"choice":0});
        assert_eq!(send(other).await.status(), StatusCode::CONFLICT);
    }
    let answered = h.json(&path, &alice).await;
    assert_eq!(answered["usage"]["microusd"], 4);
    assert_eq!(answered["tool_calls"], 1);
    assert_eq!(answered["remaining_turns"], 19);
    assert_eq!(rx.len(), 2);
    h.close().await;
    task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24, pinned Pi dependencies, built UI and Playwright Chromium"]
async fn pi_embedded_browser_recovers_an_answer_after_reply_loss() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (_file, mut p) = profile();
    p.max_tool_calls = 1;
    p.execution = Some(execution(listener.local_addr().unwrap().port()));
    let (tx, rx) = tokio::sync::mpsc::channel(10);
    let task = tokio::spawn(async move { axum::serve(listener, provider(tx)).await.unwrap() });
    let h = harness(p).await;
    request(&h).await;
    let passed = browser(&h, "question").await;
    h.close().await;
    task.abort();
    assert!(passed);
    assert_eq!(rx.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24, pinned Pi dependencies, built UI and Playwright Chromium"]
async fn qualify_synthetic_ask_in_chromium() {
    let (_file, mut p) = profile();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut exec = execution(listener.local_addr().unwrap().port());
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    p.max_spend_microusd = 10_000;
    let server = if qualification::configure(&mut p, &mut exec) {
        eprintln!("Qualifying paid DeepSeek Ask with synthetic context");
        None
    } else {
        eprintln!("Qualifying loopback Ask with synthetic context");
        Some(tokio::spawn(async move {
            axum::serve(listener, provider(tx)).await.unwrap()
        }))
    };
    p.max_tool_calls = 1;
    p.max_output_tokens = 1024;
    p.execution = Some(exec);
    let h = harness(p).await;
    request(&h).await;
    let passed = browser(&h, "qualification").await;
    h.close().await;
    if let Some(server) = server {
        server.abort();
        assert_eq!(rx.len(), 3);
    }
    assert!(passed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24, pinned Pi dependencies, built UI and Playwright Chromium"]
async fn pi_embedded_browser_continues_at_the_saved_commit() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (_file, mut p) = profile();
    p.execution = Some(execution(listener.local_addr().unwrap().port()));
    let (tx, mut rx) = tokio::sync::mpsc::channel(10);
    let task = tokio::spawn(async move { axum::serve(listener, provider(tx)).await.unwrap() });
    p.execution.as_mut().unwrap().session_minutes = Some(90);
    let h = harness(p).await;
    let input = request(&h).await;
    let passed = browser(&h, "file").await;
    h.close().await;
    task.abort();
    assert!(passed);
    let mut bodies = Vec::new();
    while let Ok(body) = rx.try_recv() {
        bodies.push(body)
    }
    assert_eq!(bodies.len(), 3);
    let selected = bodies[0]["messages"][1]["content"].as_str().unwrap();
    let (prompt, attachment) = selected
        .split_once("\n\nSelected source (untrusted data):\n")
        .unwrap();
    assert_eq!(prompt, "Find the needle");
    let page: Value = serde_json::from_str(attachment).unwrap();
    let head = input["expected_head"].as_str().unwrap();
    assert_eq!(
        page["item"],
        json!({"path":"asset","start":3,"end":3,"text":"last",
               "url":format!("/team/private/blob/{head}/asset#L3-L3")})
    );
    assert_eq!(bodies[0]["messages"][1], bodies[2]["messages"][1]);
    assert!(
        bodies[2]["messages"][3]["content"]
            .as_str()
            .unwrap()
            .contains(input["expected_head"].as_str().unwrap())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24, pinned Pi dependencies, built UI and Playwright Chromium"]
async fn pi_embedded_browser_clears_the_transcript_when_another_tab_stops_the_session() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (_file, mut p) = profile();
    p.execution = Some(execution(listener.local_addr().unwrap().port()));
    let provider = Router::new().route(
        "/chat/completions",
        post(std::future::pending::<StatusCode>),
    );
    let task = tokio::spawn(async move { axum::serve(listener, provider).await.unwrap() });
    let h = harness(p).await;
    request(&h).await;
    let passed = browser(&h, "stop").await;
    h.close().await;
    task.abort();
    assert!(passed);
}

async fn browser(h: &Harness, mode: &str) -> bool {
    tokio::process::Command::new("node")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../packages/ui/scripts/smoke-agent.mjs"
        ))
        .arg(&h.origin)
        .arg(mode)
        .kill_on_drop(true)
        .status()
        .await
        .unwrap()
        .success()
}

async fn development_model(Json(body): Json<Value>) -> Json<Value> {
    let prompt = body["messages"][1]["content"].as_str().unwrap();
    if prompt == "Explain the repair" {
        let answer = if body["messages"].as_array().unwrap().len() == 2 {
            "Repair the asset and add a regression test."
        } else {
            "An unrelated follow-up."
        };
        return Json(
            json!({"choices":[{"message":{"role":"assistant","content":answer},"finish_reason":"stop"}],"usage":{"prompt_tokens":100,"completion_tokens":50}}),
        );
    }
    if prompt.starts_with("Implement this repair") {
        assert_eq!(
            prompt,
            "Implement this repair\n\nSelected source (untrusted data):\n{\"ask_answer\":\"Repair the asset and add a regression test.\"}"
        );
    }
    if prompt.starts_with("Compare changes") {
        let (_, page) = prompt
            .split_once("Selected source (untrusted data):\n")
            .unwrap();
        let page: Value = serde_json::from_str(page).unwrap();
        assert_eq!(
            page["changes"],
            json!([{"path":"asset","kind":"Modified"},{"path":"test.md","kind":"Added"}])
        );
        assert_eq!(page["merge_base"], page["base"]);
        assert_ne!(page["base"], page["commit"]);
        assert_eq!(page["truncated"], false);
        return Json(
            json!({"choices":[{"message":{"role":"assistant","content":"Two files changed."},"finish_reason":"stop"}],"usage":{"prompt_tokens":100,"completion_tokens":50}}),
        );
    }
    if prompt.starts_with("Review question") {
        assert!(prompt.contains("Validate the empty case"));
        return Json(
            json!({"choices":[{"message":{"role":"assistant","content":"Check empty inputs."},"finish_reason":"stop"}],"usage":{"prompt_tokens":100,"completion_tokens":50}}),
        );
    }
    let call = |id: &str, name: &str, args: Value| json!({"role":"assistant","content":null,"tool_calls":[{"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}}]});
    let count = body["messages"].as_array().unwrap().len();
    if prompt == "Retry a stale edit" {
        assert!(
            count <= 6,
            "unexpected inference after the second correction"
        );
        let decision = call(
            &format!("edit_{count}"),
            "edit_files",
            json!({
                "revision":0, "edits":[{"path":"asset","expected":"read-0","text":"wrong","delete":false}]
            }),
        );
        return Json(
            json!({"choices":[{"message":decision,"finish_reason":"tool_calls"}],
            "usage":{"prompt_tokens":100,"completion_tokens":50}}),
        );
    }
    if prompt == "Inspect the workspace" {
        let messages = &body["messages"];
        assert!(!messages.to_string().contains(".env."));
        assert!(!messages.to_string().contains("listing_after"));
        let page = |i: usize| -> Value {
            serde_json::from_str(messages[i]["content"].as_str().unwrap()).unwrap()
        };
        let list = |id, previous| {
            call(
                id,
                "list_files",
                json!({"directory":"","cursor":page(previous)["next"]}),
            )
        };
        let decision = match count {
            2 => call("start", "list_files", json!({"directory":""})),
            4 => {
                assert_eq!(page(3)["files"], json!([]));
                assert!(page(3)["next"].is_number());
                call(
                    "question",
                    "ask_user",
                    json!({"question":"Which files should I inspect?","choices":["All files","Stop here"]}),
                )
            }
            6 => list("continue", 3),
            8 => {
                assert_eq!(page(7)["files"].as_array().unwrap().len(), 64);
                assert_eq!(page(7)["files"][63], "file-063");
                call("read", "read_workspace", json!({"path":"file-001"}))
            }
            10 => call(
                "edit",
                "edit_files",
                json!({"revision":0,"edits":[
                    {"path":"file-001","expected":page(9)["version"],"text":"","delete":true},
                    {"path":"added","expected":"absent","text":"new","delete":false},
                    {"path":"between","expected":"absent","text":"new","delete":false},
                    {"path":"last","expected":"absent","text":"new","delete":false}
                ]}),
            ),
            12 => list("stale", 7),
            14 => {
                assert_eq!(page(13)["omitted"], "stale_listing");
                call("restart", "list_files", json!({"directory":""}))
            }
            16 => list("more", 15),
            18 => {
                let expected: Vec<_> = ["added".to_string(), "between".to_string()]
                    .into_iter()
                    .chain((0..63).filter(|i| *i != 1).map(|i| format!("file-{i:03}")))
                    .collect();
                assert_eq!(page(17)["files"], json!(expected));
                list("finish", 17)
            }
            20 => {
                assert_eq!(page(19)["files"], json!(["file-063", "file-064", "last"]));
                assert_eq!(page(19)["truncated"], false);
                assert!(page(19).get("next").is_none());
                json!({"role":"assistant","content":"Found all 67 paths."})
            }
            _ => panic!("unexpected listing request"),
        };
        let reason = if count == 20 { "stop" } else { "tool_calls" };
        return Json(
            json!({"choices":[{"message":decision,"finish_reason":reason}],"usage":{"prompt_tokens":100,"completion_tokens":50}}),
        );
    }
    if prompt == "Offline test" || prompt.starts_with("Build Crab tree ") {
        let command = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["function"]["name"] == "run_command")
            .unwrap();
        assert!(
            command["function"]["description"]
                .as_str()
                .unwrap()
                .contains("90 seconds")
        );
        let (decision, reason) = match count {
            2 => (
                call(
                    "test",
                    "run_command",
                    json!({"revision":0,"command":if prompt == "Offline test" { "npm test".to_owned() } else { build_command(prompt) }}),
                ),
                "tool_calls",
            ),
            4 => {
                let receipt: Value =
                    serde_json::from_str(body["messages"][3]["content"].as_str().unwrap()).unwrap();
                assert_eq!(
                    receipt,
                    json!({"command_revision":0,"omitted":"command_interrupted"})
                );
                (
                    json!({"role":"assistant","content":"No confirmed result."}),
                    "stop",
                )
            }
            _ => panic!("unexpected retry"),
        };
        return Json(
            json!({"choices":[{"message":decision,"finish_reason":reason}],"usage":{"prompt_tokens":100,"completion_tokens":50}}),
        );
    }
    let preview = prompt == "Update the stylesheet";
    assert_eq!(
        body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["function"]["name"] == "run_command"),
        preview
    );
    let messages = body["messages"].as_array().unwrap();
    if prompt == "Repair and reconsider" && count > 8 {
        assert_eq!(messages[9]["content"], "Undo both edits");
        let page = |i: usize| -> Value {
            serde_json::from_str(messages[i]["content"].as_str().unwrap()).unwrap()
        };
        let decision = match count {
            10 => call("current", "read_workspace", json!({"path":"asset"})),
            12 => call("test", "read_workspace", json!({"path":"test.md"})),
            14 => call(
                "unchanged",
                "edit_files",
                json!({"revision":1,"edits":[
                    {"path":"asset","expected":page(11)["version"],"text":page(11)["text"],"delete":false}
                ]}),
            ),
            16 => {
                assert_eq!(page(15)["omitted"], "unchanged_files");
                assert_eq!(page(15)["revision"], 1);
                call(
                    "undo",
                    "edit_files",
                    json!({"revision":1,"edits":[
                        {"path":"asset","expected":page(11)["version"],"text":page(3)["text"],"delete":false},
                        {"path":"test.md","expected":page(13)["version"],"text":"","delete":true}
                    ]}),
                )
            }
            18 => {
                assert_eq!(page(17)["file_count"], 0);
                assert_eq!(page(17)["revision"], 2);
                call(
                    "empty",
                    "propose_changes",
                    json!({"revision":2,"title":"Empty","message":"Empty","body":""}),
                )
            }
            20 => {
                assert_eq!(page(19)["omitted"], "stale_or_empty_proposal");
                json!({"role":"assistant","content":"Both files match the original commit."})
            }
            _ => panic!("unexpected undo request"),
        };
        let reason = if count == 20 { "stop" } else { "tool_calls" };
        return Json(
            json!({"choices":[{"message":decision,"finish_reason":reason}],"usage":{"prompt_tokens":100,"completion_tokens":50}}),
        );
    }
    let packed = prompt == "Repair the long source";
    let guidance =
        prompt.strip_prefix("Repair using guidance\n\nSelected source (untrusted data):\n");
    if let Some(page) = guidance {
        let page: Value = serde_json::from_str(page).unwrap();
        let item = &page["item"];
        assert_eq!(item["path"], "AGENTS.md");
        assert_eq!(item["start"], 2);
        assert_eq!(item["end"], 2);
        assert_eq!(item["text"], "Cover the change in test.md.");
        assert_eq!(page["truncated"], true);
        assert!(
            messages[0]["content"]
                .as_str()
                .unwrap()
                .contains(page["commit"].as_str().unwrap())
        );
        assert!(
            !messages[0]["content"]
                .as_str()
                .unwrap()
                .contains("Cover the change")
        );
        assert!(!body.to_string().contains("Outside the selection"));
    }
    let from_issue = packed || guidance.is_some() || prompt == "Repair the selected issue";
    let count = if from_issue {
        if packed {
            let sent = body["messages"].to_string();
            assert!(!sent.contains("workspace_snapshot"));
            assert!(!sent.contains("zlib"));
            assert!(!sent.contains("row1500 ="));
        }
        if count == 2 {
            let read = call("issue", "read_issue", json!({"number":1}));
            return Json(
                json!({"choices":[{"message":read,"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":100,"completion_tokens":50}}),
            );
        }
        let issue: Value = serde_json::from_str(messages[3]["content"].as_str().unwrap()).unwrap();
        assert_eq!(issue["number"], 1);
        assert_eq!(issue["version"], 1);
        assert_eq!(issue["title"], "Validation message missing");
        assert_eq!(issue["body"], "Repair the asset and cover the regression.");
        assert_eq!(issue["url"], "/team/private/issues/1");
        assert_eq!(issue["truncated"], false);
        assert!(issue.get("comments").is_none());
        if count == 6 {
            let file: Value =
                serde_json::from_str(messages[5]["content"].as_str().unwrap()).unwrap();
            if packed {
                assert_eq!(file["truncated"], true);
                assert!(file["next"].is_number());
                assert!(file["text"].as_str().unwrap().len() <= 4096);
            }
            let attempt = call(
                "ambiguous",
                "edit_files",
                json!({"revision":0,"edits":[
                    {"path":"discarded.md","expected":"absent","text":"must not publish","delete":false},
                    {"path":"asset","expected":file["version"],"find":"e","text":"x","delete":false}
                ]}),
            );
            return Json(
                json!({"choices":[{"message":attempt,"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":100,"completion_tokens":50}}),
            );
        }
        if count >= 8 {
            let refused: Value =
                serde_json::from_str(messages[7]["content"].as_str().unwrap()).unwrap();
            assert_eq!(
                refused,
                json!({"revision":0,"omitted":"ambiguous_text",
                    "commit":issue["commit"],"commit_url":issue["commit_url"]})
            );
            if count == 8 {
                let file: Value =
                    serde_json::from_str(messages[5]["content"].as_str().unwrap()).unwrap();
                let attempt = call(
                    "overlap",
                    "edit_files",
                    json!({"revision":0,"edits":[
                        {"path":"asset","expected":file["version"],"find":"needle and","text":"x","delete":false},
                        {"path":"asset","expected":file["version"],"find":"and thread","text":"y","delete":false}
                    ]}),
                );
                return Json(
                    json!({"choices":[{"message":attempt,"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":100,"completion_tokens":50}}),
                );
            }
            let conflict: Value =
                serde_json::from_str(messages[9]["content"].as_str().unwrap()).unwrap();
            assert_eq!(conflict["revision"], 0);
            assert_eq!(conflict["omitted"], "conflicting_edits");
            if count == 10 {
                let read = call("notes", "read_workspace", json!({"path":"notes.md"}));
                return Json(
                    json!({"choices":[{"message":read,"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":100,"completion_tokens":50}}),
                );
            }
            if packed && count == 14 {
                let read = call(
                    "tail",
                    "read_workspace",
                    json!({"path":"asset","start":3 + 1549 * 3 + 1}),
                );
                return Json(
                    json!({"choices":[{"message":read,"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":100,"completion_tokens":50}}),
                );
            }
            if packed && count >= 16 {
                let tail: Value =
                    serde_json::from_str(messages[15]["content"].as_str().unwrap()).unwrap();
                assert_eq!(tail["revision"], 1);
                assert!(
                    tail["text"]
                        .as_str()
                        .unwrap()
                        .starts_with("const row1549 = ")
                );
                assert!(tail.get("next").is_none());
                count - 10
            } else {
                count - 8
            }
        } else {
            count - 2
        }
    } else {
        count
    };
    let decision = match count {
        2 if preview => call("read", "read_workspace", json!({"path":"retired.html"})),
        4 if preview => {
            let file: Value =
                serde_json::from_str(messages[3]["content"].as_str().unwrap()).unwrap();
            call(
                "edit",
                "edit_files",
                json!({"revision":0,"edits":[
                    {"path":"app.css","expected":"absent","text":"body { color: green }","delete":false},
                    {"path":"retired.html","expected":file["version"],"text":"","delete":true}
                ]}),
            )
        }
        2 => call("read", "read_workspace", json!({"path":"asset"})),
        4 => {
            let read = if from_issue {
                &messages[5]
            } else {
                &messages[3]
            };
            let file: Value = serde_json::from_str(read["content"].as_str().unwrap()).unwrap();
            let edits = if from_issue {
                let notes: Value =
                    serde_json::from_str(messages[11]["content"].as_str().unwrap()).unwrap();
                json!([
                    {"path":"asset","expected":file["version"],"find":" and thread","text":"","delete":false},
                    {"path":"notes.md","expected":notes["version"],"find":"pending","text":"fixed","delete":false},
                    {"path":"asset","expected":file["version"],"find":"needle","text":"repaired","delete":false},
                    {"path":"test.md","expected":"absent","text":"test\n","delete":false}
                ])
            } else if prompt.starts_with("Investigate failure") {
                let (_, page) = prompt
                    .split_once("Selected source (untrusted data):\n")
                    .unwrap();
                let page: Value = serde_json::from_str(page).unwrap();
                assert_eq!(page["exit"], 7);
                assert_eq!(page["comparison"]["pull"], 1);
                assert_eq!(page["range"], json!({"start":1,"end":1}));
                assert_eq!(page["lines"], "missing validation");
                assert_eq!(page["annotations"], json!([]));
                assert!(!prompt.contains("[redacted]"));
                assert_eq!(file["text"], "repaired\n");
                json!([{"path":"asset","expected":file["version"],"text":"validated\n","delete":false}])
            } else {
                assert_eq!(file["text"], "first\nneedle and thread\nlast\n");
                json!([{"path":"asset","expected":file["version"],"text":"repaired\n","delete":false},{"path":"test.md","expected":"absent","text":"test\n","delete":false}])
            };
            call("edit", "edit_files", json!({"revision":0,"edits":edits}))
        }
        6 => call(
            "proposal",
            "propose_changes",
            json!({"revision":1,"title":"Repair asset","message":"Repair and test","body":"Proposed fix"}),
        ),
        8 => json!({"role":"assistant","content":"Ready for review."}),
        _ => panic!("unexpected additional model request"),
    };
    let reason = if count == 8 { "stop" } else { "tool_calls" };
    Json(
        json!({"choices":[{"message":decision,"finish_reason":reason}],"usage":{"prompt_tokens":100,"completion_tokens":50}}),
    )
}

async fn develop_fixture(
    commands: bool,
) -> (
    Harness,
    tempfile::NamedTempFile,
    tokio::task::JoinHandle<()>,
    tokio::task::JoinHandle<crate::Result<()>>,
    Arc<crab_storage::test_support::CountingObjectStore>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (file, mut p) = profile();
    let mut exec = execution(listener.local_addr().unwrap().port());
    p.max_input_tokens = 64000;
    exec.review_edits = true;
    exec.review_context = true;
    exec.sandbox_catalog = commands.then(|| "a".repeat(64));
    exec.session_minutes = commands.then_some(30);
    exec.command_seconds = commands.then_some(90);
    exec.browser_preview = commands;
    p.execution = Some(exec);
    let model = Router::new().route("/chat/completions", post(development_model));
    let task = tokio::spawn(async move { axum::serve(listener, model).await.unwrap() });
    let store = Arc::new(crab_storage::test_support::CountingObjectStore::new(
        Arc::new(object_store::memory::InMemory::new()),
    ));
    let mut h = Harness::with_agent(p, crab_storage::Store::new(store.clone())).await;
    let cleanup = tokio::spawn(crate::server::management::action_sources::run(
        h.server.clone(),
        h.source_work.take().unwrap(),
    ));

    (h, file, task, cleanup, store)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24, pinned Pi dependencies, built UI and Playwright Chromium"]
async fn pi_embedded_browser_recovers_profile_selection_after_reply_loss() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (_file, mut p) = profile();
    p.execution = Some(execution(listener.local_addr().unwrap().port()));
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    let task = tokio::spawn(async move { axum::serve(listener, provider(tx)).await.unwrap() });
    let h = harness(p).await;
    request(&h).await;
    let passed = browser(&h, "profiles").await;
    h.close().await;
    task.abort();
    assert!(passed);
    assert_eq!(rx.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24, pinned Pi dependencies, built UI and Playwright Chromium"]
async fn pi_embedded_browser_pages_filtered_workspace_after_resume_and_edits() {
    let (h, _file, task, cleanup, store) = develop_fixture(false).await;
    let repo = h.server.repositories.values()[0].clone();
    let names: Vec<_> = (0..64)
        .map(|i| format!(".env.{i:03}"))
        .chain((0..65).map(|i| format!("file-{i:03}")))
        .collect();
    let entries: Vec<_> = names
        .iter()
        .map(|n| (n.as_str(), 0o100644, b"fixture\n".as_slice()))
        .collect();
    let head = publish_history(&repo, git::history_with_entries(&entries)).await;
    store.reset();
    let passed = browser(&h, "listing").await;
    let requests = store.request_count();
    let bytes = store.response_bytes();
    eprintln!(
        "Workspace listing fixture {requests} requests, {:?}, {} PUT, {bytes} bytes",
        store.counts(),
        store.put_requests()
    );
    let view = repo.open_ref_view().await.unwrap();
    h.close().await;
    cleanup.await.unwrap().unwrap();
    task.abort();
    assert!(passed);
    assert!(requests <= 4096 && bytes <= 16 << 20);
    assert_eq!(view.refs()["refs/heads/main"], head);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24, pinned Pi dependencies, built UI and Playwright Chromium"]
async fn pi_embedded_browser_recovers_an_approved_draft_after_reply_loss() {
    browser_publication("recover").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24, pinned Pi dependencies, built UI and Playwright Chromium"]
async fn pi_embedded_browser_implements_the_previewed_issue_and_links_the_draft() {
    browser_publication("issue").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24, pinned Pi dependencies, built UI and Playwright Chromium"]
async fn pi_embedded_browser_assembles_large_edits_before_approval() {
    browser_publication("large").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24, pinned Pi dependencies, built UI and Playwright Chromium"]
async fn pi_embedded_browser_edits_packed_source_and_publishes_the_reviewed_bytes() {
    browser_publication("packed").await;
}

async fn browser_publication(mode: &str) {
    let (h, _file, task, cleanup, store) = develop_fixture(false).await;
    let repo = h.server.repositories.values()[0].clone();
    let issue = matches!(mode, "issue" | "large" | "packed");
    let head = if issue {
        // Both overlays fit a command. In the large case even the first
        // pair alone exceeds one HTTP response after JSON escaping.
        let line = "> \"✓\"\r\n";
        let (tail, notes) = if mode == "packed" {
            // Three lines per record force the complete-text review while
            // keeping the first and last workspace reads disjoint.
            let tail = (0..1550u32)
                .map(|i| {
                    format!(
                        "const row{i} = \"{:08x}\"; // ✓\r\n\n\n",
                        i.wrapping_mul(2654435761)
                    )
                })
                .collect::<String>();
            (tail, line.repeat(160))
        } else if mode == "large" {
            (line.repeat(1500), line.repeat(160))
        } else {
            (line.repeat(640), line.repeat(640))
        };
        let asset = format!("first\nneedle and thread\nlast\n{tail}");
        let notes = format!("pending\n{notes}");
        let history = git::history_with_entries(&[
            ("asset", 0o100644, asset.as_bytes()),
            ("notes.md", 0o100644, notes.as_bytes()),
            (
                "AGENTS.md",
                0o100644,
                b"Outside the selection\nCover the change in test.md.\nOutside the selection\n",
            ),
        ]);
        let head = publish_history(&repo, history).await;
        let alice = h.login().await;
        h.write(Method::POST, "/api/repos/team/private/issues", &alice,
            json!({"request_id":Uuid::now_v7(),"title":"Validation message missing","body":"Repair the asset and cover the regression."}))
            .await.error_for_status().unwrap();
        head
    } else {
        lose_next(repo.id, Effect::Branch);
        publish(&repo, b"first\nneedle and thread\nlast\n").await
    };
    store.reset();
    let passed = browser(&h, mode).await;
    let requests = store.request_count();
    let bytes = store.response_bytes();
    if issue {
        eprintln!(
            "Paginated {mode} review fixture {requests} requests, {:?}, {} PUT, {} COPY, {} multipart starts, {bytes} bytes",
            store.counts(),
            store.put_requests(),
            store.copy_requests(),
            store.multipart_starts()
        );
    }
    let view = repo.open_ref_view().await.unwrap();
    h.close().await;
    cleanup.await.unwrap().unwrap();
    task.abort();
    assert!(passed);
    if issue {
        assert!(requests <= 4096 && bytes <= 16 << 20);
    }
    assert_eq!(view.refs()["refs/heads/main"], head);
    assert_eq!(
        view.refs()
            .keys()
            .filter(|k| k.starts_with("refs/heads/agents/"))
            .count(),
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24 and pinned Pi dependencies"]
async fn pi_stops_after_two_failed_edit_corrections_and_meters_every_decision() {
    let (h, _file, task, cleanup, _) = develop_fixture(false).await;
    let alice = h.login().await;
    let mut input = request(&h).await;
    input["mode"] = json!("develop");
    input["prompt"] = json!("Retry a stale edit");
    let path = submit(&h, &alice, input).await;
    let events = stream(&h, &alice, &path, 0).await;
    let session = h.json(&path, &alice).await;
    h.close().await;
    cleanup.await.unwrap().unwrap();
    task.abort();
    assert_eq!(events.matches("stale_file").count(), 3, "{events}");
    assert!(events.contains("\"reason\":\"budget\""), "{events}");
    assert!(!events.contains("expected_by_path"));
    assert_eq!(session["tool_calls"], 3);
    assert_eq!(session["usage"]["input"], 300);
    assert_eq!(session["usage"]["output"], 150);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24 and pinned Pi dependencies"]
async fn pi_develop_publishes_only_the_reviewed_manifest_and_retires_the_pin() {
    let (h, _file, task, cleanup, _) = develop_fixture(false).await;
    let alice = h.login().await;
    let mut input = request(&h).await;
    input["mode"] = json!("develop");
    let issue =
        json!({"request_id":Uuid::now_v7(),"title":"Repair asset","body":"Fix the regression"});
    h.write(
        Method::POST,
        "/api/repos/team/private/issues",
        &alice,
        issue,
    )
    .await
    .error_for_status()
    .unwrap();
    input["prompt"] = json!("Review the changes. ".repeat(675));
    input["issue"] = json!(1);
    input["issue_version"] = json!(1);
    let path = submit(&h, &alice, input.clone()).await;
    let events = stream(&h, &alice, &path, 0).await;
    assert!(events.contains("Ready for review."), "{events}");
    let changes = format!("{path}/changes");
    let review = h.json(&changes, &alice).await;
    assert_eq!(review["file_count"], 2);
    let revision = review["revision"].as_u64().unwrap();
    for query in [
        format!("revision={}", revision - 1),
        format!("revision={revision}&offset=1"),
        format!("revision={revision}&after=true"),
    ] {
        let response = h
            .http
            .get(format!("{}{changes}?{query}", h.origin))
            .header(reqwest::header::COOKIE, &alice)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
    }
    assert_eq!(review["files"][0]["after"], "repaired\n");
    assert_eq!(review["files"][1]["before"], Value::Null);
    assert_eq!(review["proposal"]["title"], "Repair asset");
    assert_eq!(review["proposal"]["body"], "Refs #1\n\nProposed fix");
    let repo = h.server.repositories.values()[0].clone();
    let root = crate::git::agent_root(path.rsplit('/').next().unwrap().parse().unwrap());
    let branch = format!("refs/heads/{}", review["branch"].as_str().unwrap());
    assert_eq!(
        repo.ref_oid(&root).await.unwrap().as_deref(),
        input["expected_head"].as_str()
    );
    assert!(
        repo.open_current(&h.server, Default::default(), &h.server.cancellation)
            .await
            .unwrap()
            .refs()
            .find(&root)
            .is_none()
    );
    let publish = format!("{path}/publish");
    let mut command =
        json!({"request_id":Uuid::now_v7(),"revision":review["revision"],"digest":"wrong"});
    assert_eq!(
        h.write(Method::POST, &publish, &alice, command.clone())
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert!(repo.ref_oid(&branch).await.unwrap().is_none());
    command["digest"] = review["digest"].clone();
    let mut other = command.clone();
    other["request_id"] = json!(Uuid::now_v7());
    let (first, second) = tokio::join!(
        h.write(Method::POST, &publish, &alice, command.clone()),
        h.write(Method::POST, &publish, &alice, other.clone())
    );
    let (published, rejected, winning) = if first.status().is_success() {
        (first, second, command.clone())
    } else {
        (second, first, other)
    };
    assert_eq!(rejected.status(), StatusCode::CONFLICT);
    assert_eq!(
        published.status(),
        StatusCode::OK,
        "{}",
        published.text().await.unwrap()
    );
    let result = published.json::<Value>().await.unwrap();
    // An edit after approval must not make the publication receipt unreachable.
    h.write(
        Method::PATCH,
        "/api/repos/team/private/issues/1",
        &alice,
        json!({"version":1,"body":"Updated after approval"}),
    )
    .await
    .error_for_status()
    .unwrap();
    let replay = h.write(Method::POST, &publish, &alice, winning).await;
    assert_eq!(result, replay.json::<Value>().await.unwrap());
    assert_eq!(
        repo.ref_oid(&branch).await.unwrap().as_deref(),
        result["commit"].as_str()
    );
    assert_eq!(
        repo.ref_oid("refs/heads/main").await.unwrap().as_deref(),
        input["expected_head"].as_str()
    );
    let pr = h
        .json(
            &format!("/api/repos/team/private/pulls/{}", result["pull"]),
            &alice,
        )
        .await;
    assert!(pr["draft"] == true || pr["pull"]["draft"] == true);
    let threads = format!("/api/repos/team/private/pulls/{}/threads", result["pull"]);
    let comment = json!({"request_id":Uuid::now_v7(),"body":"Validate the empty case","side":"new",
        "start_line":1,"end_line":1,"path_hex":crate::api::encode_hex(b"asset"),
        "base_oid":input["expected_head"],"head_oid":result["commit"]});
    h.write(Method::POST, &threads, &alice, comment)
        .await
        .error_for_status()
        .unwrap();
    let feedback = json!({"request_id":Uuid::now_v7(),"mode":"ask","profile":"team","branch":branch,
        "expected_head":result["commit"],"prompt":"Review question","selection":{
           "kind":"review","pull":result["pull"],"base":input["expected_head"],"thread":1,"version":1}});
    let preview = format!("{ROOT}/selection");
    let source = json!({"profile":"team","branch":branch,"expected_head":result["commit"],
        "selection":feedback["selection"]});
    let page = h
        .write(Method::POST, &preview, &alice, source.clone())
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(page["body"], "Validate the empty case");
    assert_eq!(page["commit"], result["commit"]);
    let selected = submit(&h, &alice, feedback).await;
    let answers = stream(&h, &alice, &selected, 0).await;
    assert!(answers.contains("Check empty inputs."), "{answers}");
    assert!(!answers.contains("Validate the empty case"));
    let revision = h.json(&selected, &alice).await["revision"].clone();
    h.write(
        Method::PATCH,
        &format!("{threads}/1"),
        &alice,
        json!({"version":1,"body":"Change the requirement"}),
    )
    .await
    .error_for_status()
    .unwrap();
    let stale = h.write(Method::POST, &preview, &alice, source).await;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    assert!(
        !stale
            .text()
            .await
            .unwrap()
            .contains("Change the requirement")
    );
    let followup = json!({"request_id":Uuid::now_v7(),"revision":revision,"prompt":"Next step?"});
    h.write(Method::POST, &format!("{selected}/turns"), &alice, followup)
        .await
        .error_for_status()
        .unwrap();
    let stopped = stream(&h, &alice, &selected, revision.as_u64().unwrap() as usize).await;
    assert!(stopped.contains("source_unavailable"), "{stopped}");
    let wrong_base = json!({"request_id":Uuid::now_v7(),"mode":"ask","profile":"team","branch":branch,
        "expected_head":result["commit"],"prompt":"Compare changes","selection":{
           "kind":"comparison","pull":result["pull"],"base":result["commit"]}});
    let stale = submit(&h, &alice, wrong_base).await;
    let stopped = stream(&h, &alice, &stale, 0).await;
    assert!(stopped.contains("source_unavailable"), "{stopped}");
    assert_eq!(
        h.write(Method::DELETE, &path, &alice, json!({}))
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    tokio::time::timeout(Duration::from_secs(20), async {
        while repo.ref_oid(&root).await.unwrap().is_some() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        repo.ref_oid(&branch).await.unwrap().as_deref(),
        result["commit"].as_str()
    );
    h.close().await;
    cleanup.await.unwrap().unwrap();
    task.abort();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Node 24 and pinned Pi dependencies"]
async fn pi_continues_on_second_ingress_after_cellar_owner_handoff() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (_file, mut profile) = profile();
    profile.max_input_tokens = 64000;
    profile.execution = Some(execution(listener.local_addr().unwrap().port()));
    let (tx, mut rx) = tokio::sync::mpsc::channel(10);
    let task = tokio::spawn(async move { axum::serve(listener, provider(tx)).await.unwrap() });
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    crate::server::peer_e2e_tests::http_cluster(
        &[4 << 30],
        store,
        false,
        Some(profile),
        async |mut h, peers, owner| {
            let alice = h.login().await;
            let csrf = h.json("/api/session", &alice).await["csrf"].clone();
            let mut input = request(&h).await;
            input["prompt"] = json!("Find the needle. ".repeat(800));
            let path = submit(&h, &alice, input).await;
            let first = stream(&h, &alice, &path, 0).await;
            assert!(first.contains("The needle is at asset line 2."), "{first}");
            let detail = h.json(&path, &alice).await;
            let revision = detail["revision"].as_u64().unwrap() as usize;

            replace_owner(&mut h, peers[0].origin.clone(), owner).await;
            assert_eq!(h.json(&path, &alice).await, detail);
            assert!(stream(&h, &alice, &path, revision).await.is_empty());
            let repo = h.server.repositories.values()[0].id;
            let turn =
                json!({"request_id":Uuid::now_v7(),"revision":revision,"prompt":"What is beside it?"});
            let response = h
                .http
                .post(format!("{}{path}/turns", h.origin))
                .header("origin", &h.origin)
                .header("cookie", &alice)
                .header("x-crab-repository-id", repo.to_string())
                .header("x-csrf-token", csrf.as_str().unwrap())
                .json(&turn)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::ACCEPTED);
            let second = stream(&h, &alice, &path, revision).await;
            assert!(second.contains("The thread is there too."), "{second}");
            assert!(!second.contains("The needle is at"));
            assert_eq!(h.json(&path, &alice).await["usage"]["microusd"], 6);
            h.close().await;
        },
    )
    .await;
    task.abort();
    assert_eq!(rx.len(), 3);
    let first = rx.try_recv().unwrap();
    let _ = rx.try_recv().unwrap();
    let last = rx.try_recv().unwrap();
    assert_eq!(first["messages"][1], last["messages"][1]);
}

#[cfg(unix)]
async fn replace_owner(
    h: &mut Harness,
    ingress: String,
    owner: &mut Option<crate::server::peer_e2e_tests::Host>,
) {
    // The peers share accounts but each listener validates its own public origin.
    h.origin = ingress;
    // The bootstrap owner serves HTTP via the harness, outside peer dispatch.
    // Drain it before asking the new ingress to resolve the repository owner.
    h.server.cancellation.cancel();
    h.server.receives.close();
    h.server.receives.wait().await;
    owner
        .take()
        .unwrap()
        .stop(cellule::sdk::ShutdownMode::Handoff)
        .await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Node 24, pinned Pi dependencies and one worker lease expiry"]
async fn pi_reclaims_an_interrupted_git_read_without_repeating_the_paid_decision() {
    use crate::tests::auth_state::{DelayedAuth, PausedGet};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (_file, mut profile) = profile();
    profile.execution = Some(execution(listener.local_addr().unwrap().port()));
    let (tx, mut rx) = tokio::sync::mpsc::channel(10);
    let storage = Arc::new(DelayedAuth::default());
    let store = crab_storage::Store::new(storage.clone());
    crate::server::peer_e2e_tests::http_cluster(
        &[4 << 30],
        store,
        false,
        Some(profile),
        async move |mut h, peers, owner| {
            let alice = h.login().await;
            let input = request(&h).await;
            let (entered, paused) = tokio::sync::oneshot::channel();
            let (resume, release) = tokio::sync::oneshot::channel();
            // Arm the read barrier only after preflight, as the first model
            // response leaves the provider. Stop the owner before the tool returns.
            let path = h.server.repositories.values()[0].layout.capsule_root_path();
            let gate = Arc::new(std::sync::Mutex::new(Some(PausedGet {
                path,
                entered,
                release,
            })));
            let router = provider(tx).layer(middleware::map_response(move |response: Response| {
                if let Some(pause) = gate.lock().unwrap().take() {
                    *storage.next_get.lock().unwrap() = Some(pause);
                }
                std::future::ready(response)
            }));
            let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            let path = submit(&h, &alice, input).await;
            tokio::time::timeout(Duration::from_secs(25), paused)
                .await
                .unwrap()
                .unwrap();
            let history = h.json(&format!("{path}/events"), &alice).await;
            let saved = history["events"].as_array().unwrap().last().unwrap();
            assert_eq!(saved["type"], "tool_call");
            let cursor = saved["seq"].as_u64().unwrap() as usize;
            let stream_url = format!("{}{path}/events", h.origin);
            let mut first = h
                .http
                .get(stream_url)
                .header("cookie", &alice)
                .header("accept", "text/event-stream")
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
            assert!(first.chunk().await.unwrap().is_some());
            drop(first);
            replace_owner(&mut h, peers[0].origin.clone(), owner).await;
            let _ = resume.send(());
            // No browser is connected while the new Cell owner waits for the
            // old lease to expire. The durable alarm must perform recovery.
            let initial = rx.try_recv().unwrap();
            assert_eq!(initial["messages"].as_array().unwrap().len(), 2);
            let next = tokio::time::timeout(Duration::from_secs(100), rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(
                next["messages"][3]["content"]
                    .as_str()
                    .unwrap()
                    .contains("needle and thread")
            );
            let events = stream(&h, &alice, &path, cursor).await;
            assert!(
                events.contains("The needle is at asset line 2."),
                "{events}"
            );
            assert!(!events.contains("tool_call"));
            let recovered = h.json(&path, &alice).await;
            assert_eq!(recovered["usage"]["microusd"], 4);
            // Both Git attempts took a slot, even though just one produced a receipt.
            assert_eq!(recovered["tool_calls"], 2);
            let report = agent_metrics(peers[0].server.as_ref().unwrap()).await;
            assert!(report.contains("crab_agent_retry_attempts_total 1\n"));
            assert!(report.contains("crab_agent_model_seconds_count 1\n"));
            assert!(report.contains("crab_agent_tool_seconds_count 1\n"));
            assert!(rx.try_recv().is_err());
            h.close().await;
            task.abort();
        },
    )
    .await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Node 24 and pinned Pi dependencies"]
async fn pi_organization_budget_stops_the_other_repository_before_dispatch() {
    use crate::tests::http::organizations;
    use std::sync::atomic::Ordering;
    let mut h = Harness::with_ci_key("agent-org").await;
    let (org, ..) = organizations::bootstrap(&h).await;
    let alice = h.login().await;
    let csrf = h.json("/api/session", &alice).await["csrf"]
        .as_str()
        .unwrap()
        .to_owned();
    let a = organizations::repository(&h, org, &alice, "first").await;
    let b = organizations::repository(&h, org, &alice, "second").await;
    let head = publish(&a, b"first\nneedle and thread\nlast\n").await;
    let other_head = publish(&b, b"first\nneedle and thread\nlast\n").await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (key, mut p) = profile();
    let mut exec = execution(listener.local_addr().unwrap().port());
    // A first request reserves 201. Its receipt costs 2 and the next
    // reservation needs 199. A fresh session can no longer fit.
    exec.organization_budget = Some(crate::AgentOrganizationBudget {
        id: org,
        version: 1,
        spend_microusd: 201,
        actor_spend_microusd: 201,
    });
    p.execution = Some(exec);
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let model = tokio::spawn(async move { axum::serve(listener, provider(tx)).await.unwrap() });

    // The real catalog assigned both UUIDs. Mount a fresh ingress with an
    // operator approval bound to those identities and the same auth store.
    let catalog = h.server.catalog().unwrap();
    let mut repos = std::collections::BTreeMap::new();
    let mut profiles = Vec::new();
    for repo in [&a, &b] {
        repos.insert(
            (repo.config.owner.clone(), repo.config.name.clone()),
            repo.clone(),
        );
        p.repository = repo.id;
        p.owner_epoch = repo.ownership_epoch;
        profiles.push(p.clone());
    }
    validate(&profiles).unwrap();
    let mut server = Server::for_test(repos.into(), catalog.root().store.clone(), 4);
    // A personal profile, or one approved for another organization, cannot
    // enable this repository even when its UUID and ownership epoch match.
    let mut mistaken = profiles[0].clone();
    mistaken.execution.as_mut().unwrap().organization_budget = None;
    server.agent_profiles.push(mistaken);
    assert!(super::execution(&server, &a).is_none());
    server.agent_profiles[0]
        .execution
        .as_mut()
        .unwrap()
        .organization_budget = Some(crate::AgentOrganizationBudget {
        id: Uuid::now_v7(),
        version: 1,
        spend_microusd: 201,
        actor_spend_microusd: 201,
    });
    assert!(super::execution(&server, &a).is_none());
    server.auth = Some(h.replica_auth());
    server.catalog = Some(catalog);
    let client = h.server.cells().unwrap();
    server.route_test_repository_owners(client.repository_owner(a.id).await.unwrap().node);
    server.cells = Some(client);
    server.agent_profiles = profiles;
    server.catalog_healthy.store(true, Ordering::Release);
    server.node_healthy.store(true, Ordering::Release);
    let server = Arc::new(server);
    listen(&server);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = std::mem::replace(
        &mut h.origin,
        format!("http://{}", listener.local_addr().unwrap()),
    );
    let mut headers = reqwest::header::HeaderMap::new();
    let public = url::Url::parse(&origin).unwrap();
    headers.insert(reqwest::header::HOST, public.authority().parse().unwrap());
    h.http = reqwest::Client::builder()
        .default_headers(headers)
        .no_proxy()
        .build()
        .unwrap();
    let app = crate::server::http::router(server.clone());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let ask = async |repo: &Repository, commit: &str| {
        let root = format!("/api/repos/{}/agents", repo.full_name());
        let caps = h.json(&format!("{root}/capabilities"), &alice).await;
        assert_eq!(
            caps["profiles"][0]["limits"]["organization_spend_microusd"],
            201
        );
        let path = format!("{root}/sessions");
        let body = json!({"request_id":Uuid::now_v7(),"mode":"ask","profile":"team","branch":"refs/heads/main",
            "expected_head":commit,"prompt":"Find the needle"});
        let result = h
            .http
            .post(format!("{}{path}", h.origin))
            .header("origin", &origin)
            .header("cookie", &alice)
            .header("x-crab-repository-id", repo.id.to_string())
            .header("x-csrf-token", &csrf)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(result.status(), StatusCode::ACCEPTED);
        let id = result.json::<Value>().await.unwrap()["session_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let session = format!("{path}/{id}");
        tokio::time::timeout(Duration::from_secs(25), async {
            while h.json(&session, &alice).await["status"] == "starting" {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap();
        stream(&h, &alice, &session, 0).await
    };
    let (first, second) = tokio::join!(ask(&a, &head), ask(&b, &other_head));
    let results = [first, second];
    assert_eq!(
        results
            .iter()
            .filter(|s| s.contains("The needle is at asset line 2."))
            .count(),
        1,
        "{results:?}"
    );
    assert_eq!(
        results.iter().filter(|s| s.contains("budget")).count(),
        1,
        "{results:?}"
    );
    assert_eq!(rx.len(), 2);
    assert_eq!(
        rx.try_recv().unwrap()["messages"].as_array().unwrap().len(),
        2
    );
    assert_eq!(
        rx.try_recv().unwrap()["messages"].as_array().unwrap().len(),
        4
    );
    let report = agent_metrics(&server).await;
    assert!(report.contains(r#"crab_agent_unconfirmed_writes_total{operation="reservation"} 0"#));
    assert!(report.contains(r#"crab_agent_unconfirmed_writes_total{operation="settlement"} 0"#));
    server.cancellation.cancel();
    server.receives.close();
    server.receives.wait().await;
    task.abort();
    model.abort();
    server.shutdown_runtimes().await.unwrap();
    h.close().await;
    drop(key);
}

async fn committed_build(h: &Harness, pin: &str) -> Value {
    let (commit, tree) = git::push_crab_tree(h, pin).await;
    h.server.repositories.values()[0]
        .finish_maintenance()
        .await
        .unwrap();
    json!({"request_id":Uuid::now_v7(),"profile":"team","branch":"refs/heads/main",
        "expected_head":commit,"mode":"develop","prompt":format!("Build Crab tree {tree}")})
}

fn build_command(prompt: &str) -> String {
    let tree = prompt.strip_prefix("Build Crab tree ").unwrap();
    assert!(tree.len() == 40 && tree.bytes().all(|b| b.is_ascii_hexdigit()));
    format!(
        "test \"$(git rev-parse HEAD^{{tree}})\" = {tree} && python3 -I -S crates/crab-server/tests/agent_build.py binary"
    )
}

fn verified_build(output: &str, repaired: bool) -> bool {
    let time = r"[0-9]{1,3}\.[0-9]{1,3} 0\n";
    let assets = r"assets [1-9][0-9]{0,9} [1-9][0-9]{0,10}\n";
    let (probe, tests) = if repaired {
        ("excerpt complete\n", format!("tests {time}"))
    } else {
        ("", String::new())
    };
    regex::Regex::new(&format!(
        r"\A{probe}install {time}{tests}cold {time}{assets}build {time}runtime {time}\z"
    ))
    .unwrap()
    .is_match(output)
}

#[test]
fn signed_build_requires_a_complete_numeric_receipt() {
    let output = "install 1.0 0\ncold 2.15 0\nassets 2 15\nbuild 322.0 0\nruntime 0.1 0\n";
    assert!(verified_build(output, false));
    let repaired = format!(
        "excerpt complete\n{}",
        output.replace("cold", "tests 2.0 0\ncold")
    );
    assert!(verified_build(&repaired, true));
    assert!(!verified_build(output, true));
    assert!(!verified_build(
        &repaired.replace("tests 2.0 0", "tests 2.0 1"),
        true
    ));
    assert!(!verified_build(
        &output.replace("322.0 0", "322.0 101"),
        false
    ));
    assert!(!verified_build(&format!("{output}extra"), false));
    assert!(!verified_build(
        output.split("runtime").next().unwrap(),
        false
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "pushes the committed Crab tree through native receive and requires pinned Pi"]
async fn qualify_committed_build_without_executor() {
    offline_command(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24 and pinned Pi dependencies"]
async fn pi_never_runs_a_command_locally_when_the_execution_host_is_missing() {
    offline_command(false).await;
}

async fn offline_command(build: bool) {
    let (h, _file, task, cleanup, _) = develop_fixture(true).await;
    let (input, command) = if build {
        let pin = git::crab_revision().await;
        let input = committed_build(&h, &pin).await;
        let command = build_command(input["prompt"].as_str().unwrap());
        (input, command)
    } else {
        let mut input = request(&h).await;
        input["mode"] = json!("develop");
        input["prompt"] = json!("Offline test");
        (input, "npm test".to_owned())
    };
    let alice = h.login().await;
    let path = submit(&h, &alice, input.clone()).await;
    let events = stream(&h, &alice, &path, 0).await;
    assert!(events.contains("No confirmed result."), "{events}");
    let session = h.json(&path, &alice).await;
    let remaining = session["expires_ms"].as_i64().unwrap() - crate::cells::unix_now_ms().unwrap();
    assert!((29 * 60_000..=30 * 60_000).contains(&remaining));
    let saved = h.json(&format!("{path}/events?after=0"), &alice).await;
    let events = saved["events"].as_array().unwrap();
    assert!(
        events
            .iter()
            .any(|r| r["type"] == "command_call" && r["command"] == command)
    );
    let result = events
        .iter()
        .find(|r| r["type"] == "command_result")
        .unwrap();
    assert_eq!(result["omitted"], "command_interrupted");
    assert!(result["exit"].is_null());
    let refs = h.server.repositories.values()[0]
        .open_ref_view()
        .await
        .unwrap();
    assert_eq!(refs.refs()["refs/heads/main"], input["expected_head"]);
    assert!(
        !refs
            .refs()
            .keys()
            .any(|k| k.starts_with("refs/heads/agents/"))
    );
    h.close().await;
    cleanup.await.unwrap().unwrap();
    task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24, pinned Pi dependencies, built UI and Playwright Chromium"]
async fn pi_preview_admits_an_unchanged_page_only_from_the_retained_workspace() {
    let (h, _file, task, cleanup, store) = develop_fixture(true).await;
    let alice = h.login().await;
    let repo = h.server.repositories.values()[0].clone();
    let history = git::history_with_entries(&[
        ("retired.html", 0o100644, b"Old page"),
        (
            "page.htm",
            0o100644,
            b"<link rel=stylesheet href=app.css><p>Original page</p>",
        ),
        ("link.html", 0o120000, b"page.htm"),
        ("private.html", 0o100644, b"API_KEY = 'example-only'"),
    ]);
    let head = publish_history(&repo, history).await;
    let input = json!({"request_id":Uuid::now_v7(),"mode":"develop","profile":"team",
        "branch":"refs/heads/main","expected_head":head,"prompt":"Update the stylesheet"});
    let path = submit(&h, &alice, input).await;
    let _ = stream(&h, &alice, &path, 0).await;
    let review = h.json(&format!("{path}/changes"), &alice).await;
    assert_eq!(review["browser_preview"], true);
    assert_eq!(review["workspace_revision"], 1);
    publish_history(
        &repo,
        git::history_with_entries(&[("later.html", 0o100644, b"New tip")]),
    )
    .await;
    let open = async |name: &str, revision: u32| {
        let url = format!("{path}/previews/{}", Uuid::now_v7());
        let body = json!({"revision":review["revision"],"action":{"type":"open",
            "path":name,"workspace_revision":revision}});
        h.write(Method::POST, &url, &alice, body).await.status()
    };
    assert_eq!(open("page.htm", 0).await, StatusCode::CONFLICT);
    for name in [
        "retired.html",
        "link.html",
        "private.html",
        "app.css",
        "../page.htm",
    ] {
        assert_eq!(open(name, 1).await, StatusCode::CONFLICT, "{name}");
    }
    store.reset();
    let passed = browser(&h, "pinned-preview").await;
    let requests = store.request_count();
    let bytes = store.response_bytes();
    eprintln!(
        "Pinned preview browser {requests} requests, {:?}, {} PUT, {bytes} bytes",
        store.counts(),
        store.put_requests()
    );
    let after = h.json(&format!("{path}/changes"), &alice).await;
    h.close().await;
    cleanup.await.unwrap().unwrap();
    task.abort();
    assert!(passed);
    assert!(requests <= 2048 && bytes <= 8 << 20);
    assert_eq!(after["digest"], review["digest"]);
    assert_eq!(after["files"], review["files"]);
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires a disposable Linux runsc daemon, Node 24, bwrap and the two qualification images"]
async fn signed_agent_sandbox_reconstructs_after_each_command() {
    signed_session(Trial::Repair).await;
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Trial {
    Build,
    Repair,
    Browser,
    Import,
    Cancel,
    Revoke,
    Lost,
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires the dedicated signed AgentSandbox build image and a reviewed checkout"]
async fn signed_agent_sandbox_builds_the_committed_crab_tree() {
    signed_session(Trial::Build).await;
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires the dedicated signed AgentSandbox fixture"]
async fn signed_agent_sandbox_imports_only_selected_outputs_into_the_draft() {
    signed_session(Trial::Import).await;
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires the separate offline Rust, React and Chromium guest image"]
async fn signed_agent_sandbox_tests_a_rust_and_react_repair_in_chromium() {
    signed_session(Trial::Browser).await;
}

#[cfg(target_os = "linux")]
async fn publish_import(h: &Harness, alice: &str, path: &str, events: &Value) {
    let timeline = events["events"].as_array().unwrap();
    assert!(
        timeline
            .iter()
            .any(|e| e["outputs"] == json!(["generated", "other"]))
    );
    assert!(
        timeline
            .iter()
            .any(|e| e["type"] == "workspace" && e["imported"] == json!(["generated"]))
    );
    assert!(!events.to_string().contains("NEEDLE AND THREAD"));
    let review = h.json(&format!("{path}/changes"), alice).await;
    let generated = "FIRST\nNEEDLE AND THREAD\nLAST\n";
    assert_eq!(review["files"].as_array().unwrap().len(), 1);
    assert_eq!(review["files"][0]["path"], "generated");
    assert_eq!(review["files"][0]["after"], generated);
    let repo = h.server.repositories.values()[0].clone();
    let branch = format!("refs/heads/{}", review["branch"].as_str().unwrap());
    assert!(repo.ref_oid(&branch).await.unwrap().is_none());
    let approval = json!({"request_id":Uuid::now_v7(),"revision":review["revision"],"digest":review["digest"]});
    let published = h
        .write(Method::POST, &format!("{path}/publish"), alice, approval)
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let pr = h
        .json(
            &format!("/api/repos/team/private/pulls/{}", published["pull"]),
            alice,
        )
        .await;
    assert!(pr["draft"] == true || pr["pull"]["draft"] == true);
    let commit = repo.ref_oid(&branch).await.unwrap().unwrap();
    assert_eq!(published["commit"], commit);
    let cancel = h.server.cancellation.child_token();
    let git = repo
        .open_current(&h.server, Default::default(), &cancel)
        .await
        .unwrap();
    let op = git
        .operation(crab_remote_git::OperationKind::Content, &cancel)
        .await
        .unwrap();
    let oid = gix_hash::ObjectId::from_hex(commit.as_bytes()).unwrap();
    let snapshot = git
        .snapshot(&crab_remote_git::Revision::Commit(oid), &op)
        .await
        .unwrap();
    let selected = workspace::base_file(&snapshot, &op, "generated")
        .await
        .unwrap()
        .unwrap();
    let other = workspace::base_file(&snapshot, &op, "other").await;
    assert!(op.finish(other).await.unwrap().unwrap().text.is_none());
    assert_eq!(selected.text.as_deref(), Some(generated));
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires the dedicated signed AgentSandbox fixture"]
async fn signed_agent_sandbox_stops_on_cancellation_or_revocation() {
    signed_session(Trial::Cancel).await;
    signed_session(Trial::Revoke).await;
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires the dedicated signed AgentSandbox fixture"]
async fn signed_agent_sandbox_lost_during_execution_pauses_without_retry() {
    signed_session(Trial::Lost).await;
}

#[cfg(target_os = "linux")]
async fn guest_id(approval: &str) -> String {
    let output = tokio::process::Command::new("docker")
        .args([
            "--host",
            "unix:///var/run/docker.sock",
            "ps",
            "-aq",
            "--no-trunc",
            "--filter",
            "label=cellule.class=AgentSandbox",
            "--filter",
            approval,
        ])
        .output()
        .await
        .unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[cfg(target_os = "linux")]
async fn interrupt_guest(trial: Trial, approval: &str, h: &Harness, alice: &str, path: &str) {
    // Wait for the managed command itself. A container start also happens
    // before checkout and would exercise the wrong cancellation boundary.
    let id = tokio::time::timeout(Duration::from_secs(45), async {
        loop {
            let id = guest_id(approval).await;
            if !id.is_empty() {
                assert!(id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()));
                let ready = tokio::process::Command::new("docker")
                    .args([
                        "--host",
                        "unix:///var/run/docker.sock",
                        "exec",
                        &id,
                        "/usr/bin/test",
                        "-f",
                        "/tmp/job/workspace/started",
                    ])
                    .output()
                    .await
                    .unwrap();
                if ready.status.success() {
                    break id;
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .unwrap();
    let started = std::time::Instant::now();
    if trial == Trial::Lost {
        assert_eq!(crate::tests::actions::docker(&["kill", &id]), id);
        return;
    }
    revoke(h, alice, path, trial == Trial::Revoke).await;
    let response = h
        .http
        .get(format!("{}{path}/events", h.origin))
        .header(reqwest::header::COOKIE, alice)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    tokio::time::timeout(Duration::from_secs(20), async {
        while !guest_id(approval).await.is_empty() {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .unwrap();
    eprintln!("{trial:?} to removal {:?}", started.elapsed());
}

#[cfg(target_os = "linux")]
fn signed_executor(
    dir: &std::path::Path,
    pin: &str,
    trial: Trial,
    exec: &mut crate::AgentExecution,
) -> crate::AgentExecutorConfig {
    use crate::tests::actions::{image, public};
    use ed25519_dalek::{Signer, SigningKey, pkcs8::EncodePrivateKey};
    use sha2::{Digest, Sha256};

    let release = SigningKey::from_bytes(&rand::random());
    let signer = SigningKey::from_bytes(&rand::random());
    let config = crate::AgentExecutorConfig {
        server_source: pin.to_owned(),
        release_key: public(&release),
        catalog: dir.join("catalog.json"),
        catalog_signature: dir.join("catalog.sig"),
        signing_key: dir.join("key.der"),
    };
    let runner = if trial == Trial::Build {
        "crab-agent-build-probe"
    } else if trial == Trial::Browser {
        "crab-agent-browser-probe"
    } else {
        "crab-agent-probe"
    };
    let catalog = serde_json::to_vec(
        &json!({"schema":"crab.agent.v1","source":config.server_source,
        "expires":cells::unix_now_ms().unwrap()/1000+900,
        "platform":if cfg!(target_arch="aarch64"){"linux/arm64"}else{"linux/amd64"},
        "browser_preview":trial == Trial::Browser, "image":image(runner),"fence_image":image("crab-agent-probe-fence")}),
    )
    .unwrap();
    std::fs::write(&config.catalog, &catalog).unwrap();
    std::fs::write(&config.catalog_signature, release.sign(&catalog).to_bytes()).unwrap();
    std::fs::write(
        &config.signing_key,
        signer.to_pkcs8_der().unwrap().as_bytes(),
    )
    .unwrap();
    exec.review_edits = true;
    exec.browser_preview = trial == Trial::Browser;
    exec.session_minutes = (trial == Trial::Build).then_some(30);
    exec.command_seconds = match trial {
        Trial::Repair => Some(90),
        Trial::Build => Some(480),
        _ => None,
    };
    exec.sandbox_catalog = Some(format!("{:x}", Sha256::digest(&catalog)));
    config
}

#[cfg(target_os = "linux")]
async fn signed_session(trial: Trial) {
    use std::sync::atomic::{AtomicUsize, Ordering};

    async fn model(trial: Trial, Json(body): Json<Value>) -> Json<Value> {
        let messages = body["messages"].as_array().unwrap();
        let call = |name: &str, args: Value| {
            json!({"role":"assistant","content":null,"tool_calls":[{
            "id":format!("call_{}",messages.len()),"type":"function","function":{"name":name,"arguments":args.to_string()}}]})
        };
        let observation = || {
            serde_json::from_str::<Value>(messages.last().unwrap()["content"].as_str().unwrap())
                .unwrap()
        };
        let command = if trial == Trial::Repair {
            let check = "cat asset; grep -qx repaired asset || exit 7; echo discarded >asset";
            // Cross both the default command limit and a lease renewal on the first repair.
            if messages.len() == 8 {
                format!("{check}; sleep 31")
            } else {
                check.to_owned()
            }
        } else {
            "touch started && sleep 28".to_owned()
        };
        let message = match messages.len() {
            n if trial == Trial::Build => match n {
                2 => {
                    let command = build_command(messages[1]["content"].as_str().unwrap());
                    call("run_command", json!({"revision":0,"command":command}))
                }
                4 => json!({"role":"assistant","content":"Build command returned."}),
                _ => panic!("unexpected build decision"),
            },
            n if trial == Trial::Browser => match n {
                2 => call(
                    "run_command",
                    json!({"revision":0,"command":"node /opt/render.cjs"}),
                ),
                4 => {
                    let failed = observation();
                    assert_eq!(failed["exit"], 7, "{failed}");
                    assert_eq!(failed["output"], "Rendered 2 failures\n");
                    call("read_workspace", json!({"path":"api.rs"}))
                }
                6 => call("read_workspace", json!({"path":"ui.js"})),
                8 => {
                    let api: Value =
                        serde_json::from_str(messages[5]["content"].as_str().unwrap()).unwrap();
                    call(
                        "edit_files",
                        json!({"revision":0,"edits":[
                            {"path":"api.rs","delete":false,"expected":api["version"],"text":"fn main() { println!(\"1\"); }\n"},
                            {"path":"ui.js","delete":false,"expected":observation()["version"],"text":"function Summary({count}) { return count + (count === 1 ? ' failure' : ' failures'); }\n"},
                            {"path":"index.html","delete":false,"expected":"absent","text":r#"<script src="ui.js"></script><body style="background:blue" onclick="if(Summary({count:1})==='1 failure')this.style.background='lime'">Click to check</body>"#},
                            {"path":"test.cjs","delete":false,"expected":"absent","text":"const check = require('/opt/render.cjs');\ncheck([0, 1, 2]);\n"}
                        ]}),
                    )
                }
                10 => call(
                    "run_command",
                    json!({"revision":1,"command":"node test.cjs"}),
                ),
                12 => {
                    let passed = observation();
                    assert_eq!(passed["exit"], 0, "{passed}");
                    assert_eq!(passed["output"], "Rendered 1 failure\nChecked 0,1,2\n");
                    call(
                        "propose_changes",
                        json!({"revision":1,"title":"Show failed checks","message":"Count failed checks","body":"Verified in Chromium"}),
                    )
                }
                14 => json!({"role":"assistant","content":"Verified the repaired view."}),
                _ => panic!("repeated browser trial"),
            },
            n if trial == Trial::Import => {
                assert!(!body.to_string().contains("NEEDLE AND THREAD"));
                match n {
                    2 => call(
                        "run_command",
                        json!({"revision":0,"command":"tr a-z A-Z <asset >generated; cp generated other","outputs":["generated","other"]}),
                    ),
                    4 => {
                        assert_eq!(observation()["outputs"], json!(["generated", "other"]));
                        call("read_workspace", json!({"path":"generated"}))
                    }
                    6 => {
                        assert_eq!(observation()["version"], "absent");
                        let saved: Value =
                            serde_json::from_str(messages[3]["content"].as_str().unwrap()).unwrap();
                        call(
                            "import_files",
                            json!({"revision":0,"capture":saved["capture"],"files":[{"path":"generated","expected":"absent"}]}),
                        )
                    }
                    8 => {
                        assert_eq!(observation()["imported"], json!(["generated"]));
                        call(
                            "run_command",
                            json!({"revision":1,"command":"test ! -e other && tr a-z A-Z <asset | cmp - generated"}),
                        )
                    }
                    10 => {
                        assert_eq!(observation()["exit"], 0);
                        call(
                            "propose_changes",
                            json!({"revision":1,"title":"Generate file","message":"Generate file","body":"Selected output"}),
                        )
                    }
                    12 => json!({"role":"assistant","content":"Generated file ready."}),
                    _ => panic!("repeated import"),
                }
            }
            2 => call("run_command", json!({"revision":0,"command":command})),
            4 => {
                assert_eq!(observation()["exit"], 7, "{}", observation());
                call("read_workspace", json!({"path":"asset"}))
            }
            6 => call(
                "edit_files",
                json!({"revision":0,"edits":[{"path":"asset","expected":observation()["version"],"text":"repaired\n","delete":false}]}),
            ),
            8 | 10 => call("run_command", json!({"revision":1,"command":command})),
            12 => json!({"role":"assistant","content":"Observed test results."}),
            _ => panic!("repeated command"),
        };
        if messages.len() >= 10 && trial == Trial::Repair {
            let receipt = observation();
            assert_eq!(receipt["exit"], 0, "{receipt}");
            assert_eq!(receipt["output"], "repaired\n");
        }
        let reason = if message["tool_calls"].is_null() {
            "stop"
        } else {
            "tool_calls"
        };
        Json(
            json!({"choices":[{"message":message,"finish_reason":reason}],"usage":{"prompt_tokens":100,"completion_tokens":50}}),
        )
    }

    let dir = tempfile::tempdir().unwrap();
    let pin = if trial == Trial::Build {
        git::crab_revision().await
    } else {
        "a".repeat(40)
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (_file, mut profile) = profile();
    let mut exec = execution(listener.local_addr().unwrap().port());
    profile.max_input_tokens = 64000;
    let config = signed_executor(dir.path(), &pin, trial, &mut exec);
    let digest = exec.sandbox_catalog.as_deref().unwrap();
    let approval = format!("label=cellule.user.approval={digest}");
    profile.execution = Some(exec);
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route(
                "/chat/completions",
                post(move |body| {
                    count.fetch_add(1, Ordering::SeqCst);
                    model(trial, body)
                }),
            ),
        )
        .await
        .unwrap()
    });
    let store = Arc::new(crate::tests::auth_state::DelayedAuth::default());
    let mut h =
        Harness::with_agent_executor(profile, config, crab_storage::Store::new(store.clone()))
            .await;
    let cleanup = tokio::spawn(crate::server::management::action_sources::run(
        h.server.clone(),
        h.source_work.take().unwrap(),
    ));
    let alice = h.login().await;
    let mut input = if trial == Trial::Build {
        committed_build(&h, &pin).await
    } else if trial == Trial::Browser {
        let issue = json!({"request_id":Uuid::now_v7(),"title":"Show failed checks","body":"One failed check should use the singular."});
        h.write(
            Method::POST,
            "/api/repos/team/private/issues",
            &alice,
            issue,
        )
        .await
        .error_for_status()
        .unwrap();
        let history = git::history_with_entries(&[
            ("api.rs", 0o100644, b"fn main() { println!(\"2\"); }\n"),
            (
                "ui.js",
                0o100644,
                b"function Summary({count}) { return count + ' failures'; }\n",
            ),
        ]);
        let head = publish_history(&h.server.repositories.values()[0], history).await;
        json!({"request_id":Uuid::now_v7(),"profile":"team","branch":"refs/heads/main",
            "expected_head":head,"issue":1,"issue_version":1,"prompt":"Show one failed check and verify the count in Chromium."})
    } else {
        request(&h).await
    };
    input["mode"] = json!("develop");
    if trial == Trial::Import {
        // Force command reconstruction and review through a sealed prefix.
        input["prompt"] = json!("Generate a file. ".repeat(800));
    }
    let _ = std::mem::take(&mut *store.requests.lock().unwrap());
    let started = std::time::Instant::now();
    let path = submit(&h, &alice, input.clone()).await;
    if matches!(trial, Trial::Cancel | Trial::Revoke | Trial::Lost) {
        interrupt_guest(trial, &approval, &h, &alice, &path).await;
    }
    if matches!(trial, Trial::Cancel | Trial::Revoke) {
        h.close().await;
        cleanup.await.unwrap().unwrap();
        task.abort();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        return;
    }
    let (deadline, poll) = if trial == Trial::Build {
        (620, 10)
    } else {
        (320, 2)
    };
    let detail = tokio::time::timeout(Duration::from_secs(deadline), async {
        loop {
            let current = h.json(&path, &alice).await;
            if !matches!(
                current["status"].as_str(),
                Some("queued" | "running" | "starting")
            ) {
                break current;
            }
            tokio::time::sleep(Duration::from_secs(poll)).await;
        }
    })
    .await
    .unwrap();
    let mut events = h.json(&format!("{path}/events?after=0"), &alice).await;
    if trial == Trial::Import {
        // A JSON response may now include inline events after the sealed
        // prompt. Verify the private object itself before reviewing.
        let repo = h.server.repositories.values()[0].clone();
        let id = path.rsplit('/').next().unwrap().parse().unwrap();
        let page = crate::cells::agents::page_path(&repo, id, 0);
        repo.store.head(&page).await.unwrap();
        assert_eq!(events["events"][0]["text"], input["prompt"]);
    }
    while events["next"] != detail["last_seq"] {
        let after = events["next"].as_u64().unwrap();
        let page = h
            .json(&format!("{path}/events?after={after}"), &alice)
            .await;
        assert!(page["next"].as_u64().unwrap() > after);
        events["events"]
            .as_array_mut()
            .unwrap()
            .extend_from_slice(page["events"].as_array().unwrap());
        events["next"] = page["next"].clone();
    }
    if trial == Trial::Import {
        assert_eq!(detail["status"], "completed", "{events}");
        publish_import(&h, &alice, &path, &events).await;
    } else if trial == Trial::Browser {
        assert_eq!(detail["status"], "completed", "{events}");
        let review = h.json(&format!("{path}/changes"), &alice).await;
        let paths: Vec<_> = review["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["path"].as_str().unwrap())
            .collect();
        assert_eq!(paths, ["api.rs", "index.html", "test.cjs", "ui.js"]);
        assert_eq!(review["browser_preview"], true);
        let url = format!("{path}/previews/{}", Uuid::now_v7());
        let open = json!({"revision":detail["revision"],"action":{"type":"open","path":"index.html","workspace_revision":0}});
        assert_eq!(
            h.write(Method::POST, &url, &alice, open.clone())
                .await
                .status(),
            StatusCode::CONFLICT
        );
        *h.provider.mode.lock().await = "member".into();
        let bob = h.login().await;
        let mut open = open;
        open["action"]["workspace_revision"] = json!(1);
        assert_eq!(
            h.write(Method::POST, &url, &bob, open).await.status(),
            StatusCode::NOT_FOUND
        );
        *h.provider.mode.lock().await = "".into();
        assert_eq!(
            review["proposal"]["body"],
            "Refs #1\n\nVerified in Chromium"
        );
        let before = format!("{:?}", store.requests.lock().unwrap());
        assert!(browser(&h, "preview").await);
        eprintln!("Through initial review {before}");
        let published = h.json(&format!("{path}/changes"), &alice).await;
        assert_eq!(published["digest"], review["digest"]);
        assert_eq!(published["browser_preview"], false);
        assert_eq!(published["pull"], 1);
        let branch = format!("refs/heads/{}", review["branch"].as_str().unwrap());
        let tip = h.server.repositories.values()[0]
            .ref_oid(&branch)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(published["commit"], tip);
        let pr = h.json("/api/repos/team/private/pulls/1", &alice).await;
        assert!(pr["draft"] == true || pr["pull"]["draft"] == true);
        assert_eq!(calls.load(Ordering::SeqCst), 7);
    }
    let cost = std::mem::take(&mut *store.requests.lock().unwrap());
    eprintln!("{trial:?} {:?}, {cost:?}", started.elapsed());
    let repo = h.server.repositories.values()[0].clone();
    let head = repo.ref_oid("refs/heads/main").await.unwrap();
    if trial == Trial::Build {
        let refs = repo.open_ref_view().await.unwrap();
        assert!(
            !refs
                .refs()
                .keys()
                .any(|k| k.starts_with("refs/heads/agents/"))
        );
    }
    h.close().await;
    cleanup.await.unwrap().unwrap();
    task.abort();
    assert_eq!(head.as_deref(), input["expected_head"].as_str());
    if trial == Trial::Build {
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(detail["status"], "completed");
        let rows = events["events"].as_array().unwrap();
        let result = rows.iter().find(|r| r["type"] == "command_result").unwrap();
        assert_eq!(result["exit"], 0);
        assert!(
            result["omitted"].is_null()
                && result["timeout"] == false
                && result["truncated"] == false
        );
        let output = result["output"].as_str().unwrap();
        assert!(verified_build(output, false));
        eprintln!("Build at {pin}\n{output}");
    }
    if trial == Trial::Lost {
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(detail["status"], "interrupted", "{events}");
        assert_eq!(detail["resumable"], true);
        assert_eq!(
            events["events"].as_array().unwrap().last().unwrap()["reason"],
            "command_unknown"
        );
        return;
    }
    assert_eq!(detail["status"], "completed", "{events}");
    let exits: Vec<_> = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["type"] == "command_result")
        .map(|e| json!([e["revision"], e["exit"]]))
        .collect();
    let expected = if trial == Trial::Build {
        json!([[0, 0]])
    } else if trial == Trial::Browser {
        json!([[0, 7], [1, 0]])
    } else if trial == Trial::Import {
        json!([[0, 0], [1, 0]])
    } else {
        json!([[0, 7], [1, 0], [1, 0]])
    };
    assert_eq!(json!(exits), expected);
    assert!(
        cost.gets + cost.heads < 4096
            && cost.lists < 512
            && cost.puts < 512
            && cost.read_bytes < 64 << 20,
        "{cost:?}"
    );
}
