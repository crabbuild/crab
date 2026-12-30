use super::*;
use crate::AgentProvider::{ClaudeSonnet46, Gpt53Codex};

#[test]
fn multiple_models_require_separate_credentials_and_one_repository_policy() {
    let (_key, mut deepseek) = profile();
    deepseek.execution = Some(execution_config());
    let mut codex = deepseek.clone();
    codex.id = "codex".into();
    codex.provider = Gpt53Codex;
    assert!(validate(&[deepseek.clone(), codex.clone()]).is_err());
    codex.credential_file = "/fixture/openai".into();
    validate(&[deepseek.clone(), codex.clone()]).unwrap();
    assert_ne!(codex.digest().unwrap(), deepseek.digest().unwrap());
    let exec = codex.execution.as_mut().unwrap();
    exec.actor_spend_microusd += 1;
    assert!(validate(&[deepseek.clone(), codex.clone()]).is_err());
    codex.execution = deepseek.execution.clone();
    codex.execution.as_mut().unwrap().review_context = true;
    assert!(validate(&[deepseek, codex]).is_err());
}

#[test]
fn parallel_incomplete_and_unmetered_decisions_are_withheld() {
    let text = json!({"type":"text","text":"done"});
    let mut claude = json!({"type":"message","role":"assistant","stop_reason":"end_turn",
        "usage":{"input_tokens":1,"output_tokens":2},"content":[text,text]});
    assert!(providers::claude_response(&claude).is_none());
    claude["content"] = json!([text]);
    claude["usage"]["cache_creation_input_tokens"] = json!(9);
    assert!(providers::claude_response(&claude).is_none());
    let message = json!({"type":"message","role":"assistant","status":"completed",
        "content":[{"type":"output_text","text":"done"}]});
    let mut codex = json!({"status":"incomplete","usage":{"input_tokens":100,"output_tokens":50},"output":[message]});
    assert!(providers::codex_response(&codex).is_none());
    codex["status"] = json!("completed");
    codex["output"] = json!([message, message]);
    assert!(providers::codex_response(&codex).is_none());
    codex["output"] = json!([{"type":"reasoning","id":"rs_1"},message]);
    assert!(providers::codex_response(&codex).is_none());
    codex["output"] = json!([message]);
    codex["usage"]["output_tokens"] = Value::Null;
    assert!(providers::codex_response(&codex).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24 and pinned Pi dependencies"]
async fn pi_native_providers_replay_private_tool_state_and_meter_the_follow_up() {
    for provider in [Gpt53Codex, ClaudeSonnet46] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (_key, mut p) = profile();
        p.provider = provider;
        p.execution = Some(execution(listener.local_addr().unwrap().port()));
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let handler = move |headers: axum::http::HeaderMap, Json(body): Json<Value>| {
            let tx = tx.clone();
            async move {
                assert_eq!(body["model"], provider.model());
                let args = json!({"path":"asset","start":2,"end":2});
                let response = if matches!(provider, Gpt53Codex) {
                    assert_eq!(headers["authorization"], "Bearer fixture-only");
                    assert!(!headers.contains_key("x-api-key"));
                    assert_eq!(body["store"], false);
                    assert_eq!(body["parallel_tool_calls"], false);
                    assert_eq!(body["tools"][0]["name"], "search_code");
                    let output = if body["input"].as_array().unwrap().len() == 1 {
                        json!([{"type":"reasoning","id":"rs_1","encrypted_content":"opaque-fixture"},
                            {"type":"function_call","status":"completed","id":"fc_1","call_id":"call_1",
                             "name":"read_file","arguments":args.to_string()}])
                    } else {
                        assert_eq!(body["input"][1]["encrypted_content"], "opaque-fixture");
                        assert_eq!(body["input"][2]["id"], "fc_1");
                        assert_eq!(body["input"][3]["call_id"], "call_1");
                        assert!(
                            body["input"][3]["output"]
                                .as_str()
                                .unwrap()
                                .contains("needle and thread")
                        );
                        json!([{"type":"message","status":"completed","role":"assistant",
                            "content":[{"type":"output_text","text":"Found it."}]}])
                    };
                    json!({"status":"completed","output":output,"usage":{"input_tokens":100,"output_tokens":50}})
                } else {
                    assert!(!headers.contains_key("authorization"));
                    assert_eq!(headers["x-api-key"], "fixture-only");
                    assert_eq!(headers["anthropic-version"], "2023-06-01");
                    assert_eq!(body["tool_choice"]["disable_parallel_tool_use"], true);
                    assert_eq!(body["tools"][0]["input_schema"]["type"], "object");
                    let (reason, block) = if body["messages"].as_array().unwrap().len() == 1 {
                        (
                            "tool_use",
                            json!({"type":"tool_use","id":"toolu_1","name":"read_file","input":args}),
                        )
                    } else {
                        assert_eq!(body["messages"][1]["content"][0]["input"], args);
                        let result = &body["messages"][2]["content"][0];
                        assert_eq!(result["tool_use_id"], "toolu_1");
                        assert!(
                            result["content"]
                                .as_str()
                                .unwrap()
                                .contains("needle and thread")
                        );
                        ("end_turn", json!({"type":"text","text":"Found it."}))
                    };
                    json!({"type":"message","role":"assistant","stop_reason":reason,"content":[block],
                        "usage":{"input_tokens":80,"cache_read_input_tokens":20,"output_tokens":50}})
                };
                tx.send(body).await.unwrap();
                Json(response)
            }
        };
        let url = reqwest::Url::parse(provider.endpoint()).unwrap();
        let router = Router::new().route(url.path(), post(handler));
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let h = Harness::with_agent(
            p,
            crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new())),
        )
        .await;
        let alice = h.login().await;
        let caps = h.json(CAPS, &alice).await;
        assert_eq!(caps["profiles"][0]["destination"], provider.endpoint());
        let mut input = request(&h).await;
        let denied = h.write(Method::POST, SESSIONS, &alice, input.clone()).await;
        assert_eq!(denied.status(), StatusCode::CONFLICT);
        assert!(rx.is_empty());
        input["expected_model"] = json!(provider.model());
        let path = submit(&h, &alice, input).await;
        let events = stream(&h, &alice, &path, 0).await;
        assert!(
            events.contains("Found it.") && !events.contains("opaque-fixture"),
            "{events}"
        );
        let revision = h.json(&path, &alice).await["revision"].as_u64().unwrap();
        let turn = json!({"request_id":Uuid::now_v7(),"revision":revision,"prompt":"Explain it."});
        assert_eq!(
            h.write(Method::POST, &format!("{path}/turns"), &alice, turn)
                .await
                .status(),
            StatusCode::ACCEPTED
        );
        assert!(
            stream(&h, &alice, &path, revision as usize)
                .await
                .contains("completed")
        );
        assert_eq!(
            h.json(&path, &alice).await["usage"],
            json!({"input":300,"output":150,"microusd":6})
        );
        assert_eq!(rx.len(), 3);
        h.close().await;
        task.abort();
    }
}
