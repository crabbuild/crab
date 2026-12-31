use super::*;
use git::Item;

const TOPIC: &str = "refs/heads/topic";

fn comparison_history(unchanged: usize, changes: &[String]) -> git::GitHistory {
    let mut history = git::HistoryBuilder::new();
    let names: Vec<_> = (0..unchanged).map(|i| format!("sibling-{i}")).collect();
    let siblings: Vec<_> = names
        .iter()
        .map(|n| (n.as_bytes(), Item::File(0o100644, b"same")))
        .collect();
    let mut files: Vec<(&[u8], Item<'_>)> = vec![(b"asset", Item::File(0o100644, b"original"))];
    if !siblings.is_empty() {
        files.push((b"unchanged", Item::Tree(&siblings)));
    }
    let tree = history.tree(&files);
    let common = history.commit(&tree, &[], "Common ancestor");
    if changes.is_empty() {
        files.push((b"base-only", Item::File(0o100644, b"main")));
    } else {
        files.push((b".env.local", Item::File(0o100644, b"excluded")));
        files.push((b"-a\nb", Item::File(0o100644, b"excluded")));
        files.extend(
            changes
                .iter()
                .map(|n| (n.as_bytes(), Item::File(0o100644, b"topic"))),
        );
    }
    let tree = history.tree(&files);
    history.commit(&tree, &[&common], "Branch tip");
    history.finish()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24, pinned Pi dependencies, built UI and Playwright Chromium"]
async fn pi_embedded_browser_shares_only_the_previewed_part_of_a_wide_comparison() {
    for (unchanged, escaped) in [(0, false), (2400, false), (2400, true), (0, true)] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (_key, mut p) = profile();
        let mut exec = execution(listener.local_addr().unwrap().port());
        exec.review_context = true;
        p.execution = Some(exec);
        p.max_input_tokens = 64000;
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let respond = move |Json(body): Json<Value>| async move {
            tx.try_send(body).unwrap();
            let answer = json!({"role":"assistant","content":"I received a partial comparison."});
            Json(
                json!({"choices":[{"message":answer,"finish_reason":"stop"}],
                "usage":{"prompt_tokens":100,"completion_tokens":50}}),
            )
        };
        let model = Router::new().route("/chat/completions", post(respond));
        let task = tokio::spawn(async move { axum::serve(listener, model).await.unwrap() });
        let store = Arc::new(crate::tests::auth_state::DelayedAuth::default());
        let h = Harness::with_agent(p, crab_storage::Store::new(store.clone())).await;
        let alice = h.login().await;
        let repo = h.server.repositories.values()[0].clone();
        let main = comparison_history(unchanged, &[]);
        let ancestor = main.oids[0].clone();
        let base = publish_history(&repo, main).await;
        // Each escaped item takes 255 bytes. With both brackets and 31
        // separators the 32nd would make the JSON array 8193 bytes long.
        let suffix = if escaped {
            format!("\"{}", "x".repeat(224))
        } else {
            ".rs".into()
        };
        let paths: Vec<_> = (0..96).map(|i| format!("{i:03}{suffix}")).collect();
        let head = publish_branch(&repo, TOPIC, comparison_history(unchanged, &paths)).await;
        h.write(
            Method::POST,
            "/api/repos/team/private/pulls",
            &alice,
            json!({
                "request_id":Uuid::now_v7(),"title":"Compare branches","body":"Review changes",
                "base_ref":"refs/heads/main","head_ref":TOPIC
            }),
        )
        .await
        .error_for_status()
        .unwrap();
        let input = json!({"profile":"team","branch":TOPIC,"expected_head":head,
            "selection":{"kind":"comparison","pull":1,"base":base}});
        let url = format!("{ROOT}/selection");
        if unchanged == 0 && escaped {
            // Pause the Git read after PR verification. Only the base
            // moves, so checking the selected branch alone would succeed.
            let view = repo.open_view().await.unwrap();
            let run = view.capsule_run_pointers().first().unwrap();
            let (entered, paused) = tokio::sync::oneshot::channel();
            let (resume, release) = tokio::sync::oneshot::channel();
            *store.next_get.lock().unwrap() = Some(crate::tests::auth_state::PausedGet {
                path: repo.layout.capsule_path(run.hash()),
                entered,
                release,
            });
            let advance = async {
                tokio::time::timeout(Duration::from_secs(10), paused)
                    .await
                    .unwrap()
                    .unwrap();
                publish(&repo, b"new base").await;
                resume.send(()).unwrap();
            };
            let (stale, ()) = tokio::join!(h.write(Method::POST, &url, &alice, input), advance);
            assert_eq!(stale.status(), StatusCode::CONFLICT);
            assert!(!stale.text().await.unwrap().contains("changes"));
            assert!(rx.try_recv().is_err());
            h.close().await;
            task.abort();
            continue;
        }
        let counts = || std::mem::take(&mut *store.requests.lock().unwrap());
        let _ = counts();
        let page: Value = h
            .write(Method::POST, &url, &alice, input.clone())
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let cost = counts();
        eprintln!("Comparison preview fixture {unchanged} siblings, escaped={escaped} {cost:?}");
        assert!(
            cost.gets + cost.heads <= 128
                && cost.lists <= 16
                && cost.puts == 0
                && cost.deletes == 0
                && cost.read_bytes <= 2 << 20,
            "{cost:?}"
        );
        assert_eq!(page["merge_base"], ancestor);
        assert_eq!(page["base"], base);
        assert_eq!(page["commit"], head);
        assert_eq!(page["truncated"], true);
        let expected: Vec<_> = paths
            .iter()
            .take(if escaped { 31 } else { 64 })
            .map(|path| json!({"kind":"Added","path":path}))
            .collect();
        assert!(page["changes"].to_string().len() <= 8192);
        assert_eq!(page["changes"], json!(expected));
        assert_eq!(h.json(SESSIONS, &alice).await, json!([]));
        assert!(rx.try_recv().is_err());
        if unchanged > 0 && !escaped {
            assert!(browser(&h, "comparison").await);
            let request = rx.try_recv().unwrap();
            let prompt = request["messages"][1]["content"].as_str().unwrap();
            let attachment = prompt
                .strip_prefix("Review the partial list\n\nSelected source (untrusted data):\n")
                .unwrap();
            assert_eq!(serde_json::from_str::<Value>(attachment).unwrap(), page);
        }
        publish(&repo, b"new base").await;
        let stale = h.write(Method::POST, &url, &alice, input).await;
        assert_eq!(stale.status(), StatusCode::CONFLICT);
        assert!(!stale.text().await.unwrap().contains("changes"));
        assert!(rx.try_recv().is_err());
        h.close().await;
        task.abort();
    }
}
