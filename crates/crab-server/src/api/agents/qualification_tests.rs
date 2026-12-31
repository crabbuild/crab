//! Exercise private issue fixes through Pi. Only the synthetic form may use a paid provider.
use super::*;
use tokio::process::Command;

pub(super) fn configure(profile: &mut AgentProfile, exec: &mut crate::AgentExecution) -> bool {
    exec.actor_spend_microusd = profile.max_spend_microusd;
    exec.repository_spend_microusd = profile.max_spend_microusd;
    exec.rate_version = "flash-1214-peak-uncached".into();
    exec.input_microusd_per_million = 300_000;
    exec.output_microusd_per_million = 1_200_000;
    let Some(path) = std::env::var_os("CRAB_AGENT_QUALIFY_DEEPSEEK_KEY_FILE") else {
        return false;
    };
    // Never dispatch from a broad suite, even if the caller left a key
    // path in the environment. The loopback provider only gets fake keys.
    assert!(std::env::args_os().any(|arg| arg == "--exact"));
    assert_eq!(
        std::env::args()
            .filter(|arg| arg.contains("::qualify_synthetic_"))
            .count(),
        1
    );
    profile.credential_file = path.into();
    assert!(profile.credential_file.is_absolute());
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            "crab_server::api::agents::gateway=info,crab_server::api::agents::worker=warn",
        )
        .with_test_writer()
        .try_init();
    exec.fixture_port = None;
    true
}

async fn scripted(
    State(fixture): State<Arc<Value>>,
    headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    assert!(headers["authorization"] == "Bearer fixture-only");
    assert_eq!(body["stream"], true);
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages[1]["content"], fixture["prompt"]);
    let receipt =
        |i: usize| serde_json::from_str::<Value>(messages[i]["content"].as_str().unwrap()).unwrap();
    let id = messages.len();
    let call = |name: &str, args: Value| {
        json!({"role":"assistant","content":null,"tool_calls":[
        {"id":format!("turn_{id}"),"type":"function","function":{"name":name,"arguments":args.to_string()}}]})
    };
    let commands = &fixture["commands"];
    let signed = commands.is_array();
    let recovery = fixture["exercise_recovery"] == true;
    // The synthetic trial spends two extra slots on a repeat read and
    // a rejected edit. The signed and real-tree trials stay unchanged.
    let step = if recovery && id >= 12 { id - 4 } else { id };
    let message = match (step, signed) {
        (2, _) => call("read_issue", json!({"number":1})),
        (4, _) => {
            assert_eq!(receipt(3)["body"], fixture["issue"]["body"]);
            call("read_workspace", json!({"path":fixture["paths"][0]}))
        }
        (6, _) => {
            // Replay carries only the tool decision, even after a narrated call.
            assert!(messages[4]["content"].is_null());
            call("read_workspace", json!({"path":fixture["paths"][1]}))
        }
        (8, true) => call("run_command", json!({"revision":0,"command":commands[0]})),
        (8, false) if recovery && id == 8 => {
            call("read_workspace", json!({"path":fixture["paths"][0]}))
        }
        (10, false) if recovery && id == 10 => {
            assert_eq!(receipt(9)["version"], receipt(5)["version"]);
            call(
                "edit_files",
                json!({"revision":0,"edits":[
                    {"path":"discarded.txt","expected":"absent","delete":false,"text":"must not publish"},
                    {"path":fixture["paths"][0],"expected":receipt(7)["version"],"delete":false,"text":"wrong file"}
                ]}),
            )
        }
        (8, false) | (10, true) => {
            if signed {
                let failed = receipt(9);
                assert_eq!(failed["command_revision"], 0);
                assert_eq!(failed["exit"], 7);
                assert_eq!(failed["output"], "excerpt clipped\n");
            }
            let mut edits = Vec::new();
            for i in [5, 7] {
                let page = receipt(i);
                let path = page["workspace_path"].as_str().unwrap();
                assert_eq!(page["text"], fixture["before"][path]);
                assert!(page["version"].as_str().unwrap().starts_with("read-"));
                let change = &fixture["replacements"][path];
                let expected = if recovery && i == 5 {
                    let refused = receipt(11);
                    assert_eq!(refused["omitted"], "stale_file");
                    assert_eq!(refused["revision"], 0);
                    assert_eq!(refused["expected_by_path"], json!({(path):page["version"]}));
                    refused["expected_by_path"][path].clone()
                } else {
                    page["version"].clone()
                };
                edits.push(json!({"path":path,"expected":expected,"find":change[0],"text":change[1],"delete":false}));
            }
            for (path, text) in fixture["after"].as_object().unwrap() {
                if fixture["before"].get(path).is_none() {
                    edits.push(json!({"path":path,"expected":"absent","text":text,"delete":false}));
                }
            }
            call("edit_files", json!({"revision":0,"edits":edits}))
        }
        (12, true) => {
            assert_eq!(receipt(11)["file_count"], 2);
            call("run_command", json!({"revision":1,"command":commands[1]}))
        }
        (10, false) | (14, true) => {
            if signed {
                let built = receipt(13);
                assert_eq!(built["command_revision"], 1);
                assert_eq!(built["exit"], 0);
                let output = built["output"].as_str().unwrap();
                assert!(verified_build(output, true));
                eprintln!("Reviewed workspace build\n{output}");
            } else {
                assert_eq!(
                    receipt(id - 1)["file_count"],
                    fixture["after"].as_object().unwrap().len()
                );
            }
            call(
                "propose_changes",
                json!({"revision":1,"title":fixture["title"],"message":fixture["title"],"body":fixture["body"]}),
            )
        }
        (12, false) | (16, true) => {
            assert_eq!(receipt(id - 1)["accepted"], true);
            json!({"role":"assistant","content":"Ready for review."})
        }
        _ => panic!("unexpected model decision"),
    };
    let mut delta = message;
    let reason = if delta["tool_calls"].is_null() {
        "stop"
    } else {
        delta["tool_calls"][0]["index"] = json!(0);
        "tool_calls"
    };
    let frame = json!({"choices":[{"index":0,"delta":delta,"finish_reason":reason}],"usage":{"prompt_tokens":100,"completion_tokens":50}});
    let preamble = if id == 4 {
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"I will inspect the file.\"}}]}\n\n"
    } else {
        ""
    };
    (
        [("content-type", "text/event-stream")],
        format!("{preamble}data: {frame}\n\ndata: [DONE]\n\n"),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Python 3, Rust, Node 24, Pi, built UI and Chromium. Paid only with an explicitly selected key file"]
async fn qualify_synthetic_develop_in_chromium() {
    let fixture = Command::new("python3")
        .args(["-B", "tests/agent_validation.py", "fixture"])
        .env_remove("CRAB_AGENT_QUALIFY_DEEPSEEK_KEY_FILE")
        .output()
        .await
        .unwrap();
    assert!(fixture.status.success());
    let mut fixture = serde_json::from_slice::<Value>(&fixture.stdout).unwrap();
    fixture["paths"] = json!(["validation.rs", "form.jsx"]);
    fixture["exercise_recovery"] = json!(true);
    fixture["body"] = json!("Show the name error.");
    let checkout = tempfile::tempdir().unwrap();
    let tree = checkout.path();
    git::success(tree, &["init", "-b", "main", "--template="]).await;
    for path in ["validation.rs", "form.jsx"] {
        std::fs::write(tree.join(path), fixture["before"][path].as_str().unwrap()).unwrap();
    }
    git::success(tree, &["add", "validation.rs", "form.jsx"]).await;
    git::success(tree, &["commit", "-m", "Add the name form"]).await;
    let base = git::success(tree, &["rev-parse", "HEAD"]).await;
    develop(tree, &base, &fixture, None, None).await;
    assert_eq!(
        git::success(tree, &["ls-tree", "--name-only", "-r", "FETCH_HEAD"]).await,
        "form.jsx\nvalidation.rs\nvalidation_tests.rs"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "pushes a disposable Crab tree to local Git receive and requires pinned Pi and Chromium"]
async fn qualify_committed_crab_change_in_chromium() {
    // Give each lost reply its own repository and fetch destination. A prior
    // trial's branch or draft must never satisfy the next receipt check.
    for lost in [None, Some(Effect::Branch), Some(Effect::Draft)] {
        committed_issue(false, lost).await;
    }
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires reviewed Crab sources, the signed build executor, Pi and Chromium"]
async fn signed_agent_sandbox_repairs_crab_through_review() {
    committed_issue(true, None).await;
}

async fn committed_issue(signed: bool, lost: Option<Effect>) {
    use std::path::Path;

    let checkout = tempfile::tempdir().unwrap();
    let tree = checkout.path().join("crab.git");
    let pin = git::crab_revision().await;
    git::bare_with_alternates(Path::new("."), &tree).await;
    git::success(&tree, &["config", "pack.threads", "1"]).await;
    let target = git::success(&tree, &["rev-parse", &format!("{pin}^{{tree}}")]).await;
    git::success(&tree, &["read-tree", &target]).await;

    // Reintroduce the boundary bug only in the disposable index. No source
    // history or working files are sent to Crab or used as the expected result.
    let rust = "crates/crab-server/src/api/agents/excerpt.rs";
    let ui = "packages/ui/src/features/agents/issue.tsx";
    let mut fixture = json!({
        "issue":{"title":"Complete issue marked as truncated","body":"🦀".repeat(1024)},
        "prompt":"Fix the 4 KiB boundary in Rust, cover it and label complete issues in React.",
        "title":"Report complete issue previews","body":"Handle exact byte limits.",
        "paths":[rust,ui],"before":{},"after":{},"replacements":{}
    });
    if signed {
        let driver = "python3 -I -S crates/crab-server/tests/agent_build.py";
        fixture["commands"] = json!([
            format!("{driver} regression"),
            format!("{driver} repair {target} {pin}")
        ]);
        fixture["pin"] = json!(pin);
    }
    for path in [rust, ui] {
        let blob = git::git(&tree, &["show", &format!("{pin}:{path}")]).await;
        assert!(blob.status.success());
        let fixed = String::from_utf8(blob.stdout).unwrap();
        let (old, new) = if path == rust {
            let (_, tail) = fixed.split_once("if take < line.len()").unwrap();
            let ending = tail.split_once("#[cfg(test)]").unwrap().0;
            (
                format!("if take < line.len() || out.len() == LIMIT{ending}"),
                format!("if take < line.len(){tail}"),
            )
        } else {
            (
                "Issue preview.".to_owned(),
                "Full issue body shown.".to_owned(),
            )
        };
        assert_eq!(fixed.matches(&new).count(), 1);
        let before = fixed.replace(&new, &old);
        let source = checkout.path().join("input");
        std::fs::write(&source, &before).unwrap();
        let oid = git::success(
            &tree,
            &[
                "hash-object",
                "-w",
                "--no-filters",
                source.to_str().unwrap(),
            ],
        )
        .await;
        git::success(
            &tree,
            &["update-index", "--cacheinfo", "100644", &oid, path],
        )
        .await;
        fixture["before"][path] = json!(before);
        fixture["after"][path] = json!(fixed);
        fixture["replacements"][path] = json!([old, new]);
    }
    let start = git::success(&tree, &["write-tree"]).await;
    assert_ne!(start, target);
    let base = git::success(
        &tree,
        &[
            "commit-tree",
            &start,
            "-m",
            "Reproduce the issue preview bug",
        ],
    )
    .await;
    git::success(&tree, &["update-ref", "refs/heads/main", &base]).await;
    let input = checkout.path().join("fixture.json");
    std::fs::write(&input, serde_json::to_vec(&fixture).unwrap()).unwrap();
    develop(&tree, &base, &fixture, Some(&input), lost).await;
    assert_eq!(
        git::success(&tree, &["rev-parse", "FETCH_HEAD^{tree}"]).await,
        target
    );
    eprintln!("Verified the complete Crab tree {target} from {pin}");
}

async fn develop(
    tree: &std::path::Path,
    base: &str,
    fixture: &Value,
    crab: Option<&std::path::Path>,
    lost: Option<Effect>,
) {
    let (_key, mut p) = profile();
    p.max_input_tokens = 80_000;
    p.max_output_tokens = 3_000;
    p.max_spend_microusd = 30_000;
    let signed = fixture["commands"].is_array();
    p.max_tool_calls = if signed || crab.is_none() { 7 } else { 5 };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut exec = execution(listener.local_addr().unwrap().port());
    exec.review_edits = true;
    // The checkout trial is always loopback, even with a live key configured.
    exec.actor_spend_microusd = p.max_spend_microusd;
    exec.repository_spend_microusd = p.max_spend_microusd;
    let provider = if crab.is_none() && configure(&mut p, &mut exec) {
        eprintln!("Qualifying paid DeepSeek Develop with synthetic context");
        None
    } else {
        eprintln!("Qualifying loopback Develop");
        let model = Router::new()
            .route("/chat/completions", post(scripted))
            .with_state(Arc::new(fixture.clone()));
        Some(tokio::spawn(async move {
            axum::serve(listener, model).await.unwrap()
        }))
    };
    let store = Arc::new(crate::tests::auth_state::DelayedAuth::default());
    let storage = crab_storage::Store::new(store.clone());
    #[cfg(target_os = "linux")]
    let keys = tempfile::tempdir().unwrap();
    let mut h = match signed {
        #[cfg(target_os = "linux")]
        true => {
            let pin = fixture["pin"].as_str().unwrap();
            let config = signed_executor(keys.path(), pin, Trial::Build, &mut exec);
            p.execution = Some(exec);
            Harness::with_agent_executor(p, config, storage).await
        }
        #[cfg(not(target_os = "linux"))]
        true => panic!("signed execution requires Linux"),
        false => {
            p.execution = Some(exec);
            Harness::with_agent(p, storage).await
        }
    };
    let cleanup = tokio::spawn(crate::server::management::action_sources::run(
        h.server.clone(),
        h.source_work.take().unwrap(),
    ));
    let alice = h.login().await;
    let remote = format!("{}/git/team/private.git", h.origin);
    let token = h
        .write(
            Method::POST,
            "/api/git-token",
            &alice,
            json!({"owner":"team","repository":"private","access":"write"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let token = token["token"].as_str().unwrap();
    assert!(git::with_http_token(tree, token, &["push", &remote, "main"]).await);
    h.server.repositories.values()[0]
        .finish_maintenance()
        .await
        .unwrap();
    h.write(Method::POST,"/api/repos/team/private/issues",&alice,
        json!({"request_id":Uuid::now_v7(),"title":fixture["issue"]["title"],"body":fixture["issue"]["body"]}))
        .await.error_for_status().unwrap();
    // Exclude initial Git receive and the independent verification fetch.
    let _ = std::mem::take(&mut *store.requests.lock().unwrap());
    let repo = h.server.repositories.values()[0].clone();
    let interrupted = lost.map(|effect| {
        lose_next(repo.id, effect);
        match effect {
            Effect::Branch => "branch",
            Effect::Draft => "draft",
            _ => unreachable!(),
        }
    });
    let passed = Command::new("node")
        .arg("tests/qualify_agent_develop.mjs")
        .arg(&h.origin)
        .arg(base)
        .args(crab)
        .args(interrupted)
        .env_remove("CRAB_AGENT_QUALIFY_DEEPSEEK_KEY_FILE")
        .kill_on_drop(true)
        .status()
        .await
        .unwrap()
        .success();
    let cost = std::mem::take(&mut *store.requests.lock().unwrap());
    eprintln!("Issue through review, publication and deletion, lost={interrupted:?} {cost:?}");
    let report = agent_metrics(&h.server).await;
    let view = repo.open_ref_view().await.unwrap();
    let branches: Vec<_> = view
        .refs()
        .keys()
        .filter(|k| k.starts_with("refs/heads/agents/"))
        .collect();
    let fetched = if let [branch] = branches.as_slice() {
        git::with_http_token(tree, token, &["fetch", &remote, branch]).await
    } else {
        false
    };
    h.close().await;
    cleanup.await.unwrap().unwrap();
    if let Some(provider) = provider {
        provider.abort();
    }
    assert!(passed && fetched);
    if let Some(effect) = lost {
        assert_writes(&report, effect);
    }
    // A signed trial additionally reads the frozen pack once per guest.
    let read_mib = if signed { 64 + 2 * 48 } else { 64 };
    assert!(
        cost.gets + cost.heads < 4096
            && cost.lists < 512
            && cost.puts < 512
            && cost.read_bytes < read_mib << 20,
        "{cost:?}"
    );
    assert_eq!(view.refs()["refs/heads/main"], base);
    assert_eq!(
        git::success(tree, &["show", "-s", "--format=%P", "FETCH_HEAD"]).await,
        base
    );
    for (path, expected) in fixture["after"].as_object().unwrap() {
        let blob = git::git(tree, &["show", &format!("FETCH_HEAD:{path}")]).await;
        assert!(blob.status.success() && blob.stdout == expected.as_str().unwrap().as_bytes());
    }
}
