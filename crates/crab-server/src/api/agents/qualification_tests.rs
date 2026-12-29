//! Exercise the same private, fixed task through Pi with a scripted or explicitly paid provider.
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
    exec.fixture_port = None;
    true
}

async fn scripted(
    State(fixture): State<Arc<Value>>,
    headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    assert!(headers["authorization"] == "Bearer fixture-only");
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages[1]["content"], fixture["prompt"]);
    let receipt =
        |i: usize| serde_json::from_str::<Value>(messages[i]["content"].as_str().unwrap()).unwrap();
    let id = messages.len();
    let call = |name: &str, args: Value| {
        json!({"role":"assistant","content":null,"tool_calls":[
        {"id":format!("turn_{id}"),"type":"function","function":{"name":name,"arguments":args.to_string()}}]})
    };
    let message = match id {
        2 => call("read_issue", json!({"number":1})),
        4 => {
            assert_eq!(receipt(3)["body"], fixture["issue"]["body"]);
            call("read_workspace", json!({"path":"validation.rs"}))
        }
        6 => call("read_workspace", json!({"path":"form.jsx"})),
        8 => {
            let mut edits = Vec::new();
            for i in [5, 7] {
                let page = receipt(i);
                let path = page["workspace_path"].as_str().unwrap();
                assert_eq!(page["text"], fixture["before"][path]);
                let change = &fixture["replacements"][path];
                edits.push(json!({"path":path,"expected":page["version"],"find":change[0],"text":change[1],"delete":false}));
            }
            edits.push(json!({"path":"validation_tests.rs","expected":"absent","text":fixture["after"]["validation_tests.rs"],"delete":false}));
            call("edit_files", json!({"revision":0,"edits":edits}))
        }
        10 => {
            assert_eq!(receipt(9)["file_count"], 3);
            call(
                "propose_changes",
                json!({"revision":1,"title":fixture["title"],"message":fixture["title"],"body":"Show the name error."}),
            )
        }
        12 => {
            assert_eq!(receipt(11)["accepted"], true);
            json!({"role":"assistant","content":"Ready for review."})
        }
        _ => panic!("unexpected model decision"),
    };
    let reason = if id == 12 { "stop" } else { "tool_calls" };
    Json(
        json!({"choices":[{"message":message,"finish_reason":reason}],"usage":{"prompt_tokens":100,"completion_tokens":50}}),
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
    let fixture = Arc::new(serde_json::from_slice::<Value>(&fixture.stdout).unwrap());
    let checkout = tempfile::tempdir().unwrap();
    let tree = checkout.path();
    git::success(tree, &["init", "-b", "main", "--template="]).await;
    for path in ["validation.rs", "form.jsx"] {
        std::fs::write(tree.join(path), fixture["before"][path].as_str().unwrap()).unwrap();
    }
    git::success(tree, &["add", "validation.rs", "form.jsx"]).await;
    git::success(tree, &["commit", "-m", "Add the name form"]).await;
    let base = git::success(tree, &["rev-parse", "HEAD"]).await;
    let (_key, mut p) = profile();
    p.max_input_tokens = 80_000;
    p.max_output_tokens = 3_000;
    p.max_spend_microusd = 30_000;
    p.max_tool_calls = 5;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut exec = execution(listener.local_addr().unwrap().port());
    exec.review_edits = true;
    let provider = if configure(&mut p, &mut exec) {
        eprintln!("Qualifying paid DeepSeek Develop with synthetic context");
        None
    } else {
        eprintln!("Qualifying loopback Develop with synthetic context");
        let model = Router::new()
            .route("/chat/completions", post(scripted))
            .with_state(fixture.clone());
        Some(tokio::spawn(async move {
            axum::serve(listener, model).await.unwrap()
        }))
    };
    p.execution = Some(exec);
    let mut h = harness(p).await;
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
    h.write(Method::POST,"/api/repos/team/private/issues",&alice,
        json!({"request_id":Uuid::now_v7(),"title":fixture["issue"]["title"],"body":fixture["issue"]["body"]}))
        .await.error_for_status().unwrap();
    let passed = Command::new("node")
        .arg("tests/qualify_agent_develop.mjs")
        .arg(&h.origin)
        .arg(&base)
        .env_remove("CRAB_AGENT_QUALIFY_DEEPSEEK_KEY_FILE")
        .kill_on_drop(true)
        .status()
        .await
        .unwrap()
        .success();
    let repo = h.server.repositories.values()[0].clone();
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
    assert_eq!(view.refs()["refs/heads/main"], base);
    assert_eq!(
        git::success(tree, &["rev-parse", "FETCH_HEAD^"]).await,
        base
    );
    assert_eq!(
        git::success(tree, &["ls-tree", "--name-only", "-r", "FETCH_HEAD"]).await,
        "form.jsx\nvalidation.rs\nvalidation_tests.rs"
    );
    for path in ["validation.rs", "form.jsx", "validation_tests.rs"] {
        let blob = git::git(tree, &["show", &format!("FETCH_HEAD:{path}")]).await;
        assert!(
            blob.status.success()
                && blob.stdout == fixture["after"][path].as_str().unwrap().as_bytes()
        );
    }
}
