//! Exercise the public PR and Actions contracts without granting Agent a check publisher.
use super::*;
use crate::{
    actions::plan::{Event, fixture_event},
    tests::actions::{CI, Checkout, enable_pushes, image, signed},
};
use ed25519_dalek::SigningKey;

async fn push_workflow_with_asset(h: &Harness, alice: &str, workflow: &str) -> String {
    let checkout = Checkout::new(h, enable_pushes(h, alice).await).await;
    std::fs::write(
        checkout.dir.path().join("asset"),
        "first\nneedle and thread\nlast\n",
    )
    .unwrap();
    let head = checkout.commit(CI, workflow).await;
    checkout.push("main").await;
    head
}

const ROOT: &str = "/api/repos/team/private";
const WORKFLOW: &str = r#"on: {pull_request: {branches: [main], types: [opened, reopened, synchronize]}}
permissions: {contents: read}
jobs:
  verify:
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@v4
      - run: |
          set -e
          test "$(git rev-parse HEAD)" = "${{ github.sha }}"
          git cat-file -p HEAD | {
            read -r tree
            read -r base
            read -r head
            test "$base" = "parent ${{ github.event.pull_request.base.sha }}"
            test "$head" = "parent ${{ github.event.pull_request.head.sha }}"
          }
          test -f test.md
          if ! grep -qx validated asset; then
            echo 'missing validation'
            echo 'withheld output'
            exit 7
          fi
          echo verified
"#;

async fn ready_draft(h: &Harness, alice: &str, number: u64) -> Value {
    let pull = format!("{ROOT}/pulls/{number}");
    let draft = h.json(&pull, alice).await;
    assert_eq!(draft["draft"], true);
    assert_eq!(draft["number"], number);
    h.write(
        Method::PUT,
        &format!("{pull}/readiness"),
        alice,
        json!({"version":draft["version"],"draft":false}),
    )
    .await
    .error_for_status()
    .unwrap();
    draft
}

async fn wait_check(
    h: &Harness,
    alice: &str,
    workflow: &Value,
    base: &str,
    head: &Value,
    expected: &str,
) -> Value {
    tokio::time::timeout(Duration::from_secs(100), async {
        loop {
            let pull = h.json(&format!("{ROOT}/pulls/1"), alice).await;
            let requirements = &pull["merge_requirements"];
            let check = &requirements["checks"][0];
            if let Some(id) = check["actions_run_id"].as_str() {
                let detail = h.json(&format!("{ROOT}/actions/runs/{id}"), alice).await;
                let run = &detail["run"];
                assert_eq!(check["workflow_id"], *workflow);
                assert_eq!(run["workflow"], *workflow);
                assert_eq!(run["pull"]["head_oid"], *head);
                assert_eq!(run["pull"]["base_oid"], base);
                assert_eq!(run["commit"], check["tested_sha"]);
                assert_ne!(run["commit"], *head);
                assert_ne!(run["commit"], base);
                if matches!(
                    detail["status"].as_str(),
                    Some("failure" | "success" | "cancelled")
                ) {
                    assert_eq!(detail["status"], expected, "{requirements}");
                    assert_eq!(requirements["checks_satisfied"], expected == "success");
                    return detail;
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("missing required {expected} on {head}"))
}

async fn merge(h: &Harness, alice: &str, number: u64) -> reqwest::Response {
    let pull = format!("{ROOT}/pulls/{number}");
    let current = h.json(&pull, alice).await;
    h.write(
        Method::POST,
        &format!("{pull}/merge"),
        alice,
        json!({
            "request_id":Uuid::now_v7(),"version":current["version"],"method":"fast_forward",
            "base_oid":current["base_oid"],"head_oid":current["head_oid"]
        }),
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires the dedicated Linux runsc host, offline Actions images, Pi and Playwright Chromium"]
async fn signed_actions_repairs_a_failed_required_workflow_through_a_reviewed_follow_up() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (_file, mut profile) = profile();
    let mut exec = execution(listener.local_addr().unwrap().port());
    exec.review_context = true;
    exec.review_edits = true;
    profile.max_input_tokens = 64000;
    profile.execution = Some(exec);
    let model = Router::new().route("/chat/completions", post(development_model));
    let provider = tokio::spawn(async move { axum::serve(listener, model).await.unwrap() });
    let plan = fixture_event(
        WORKFLOW,
        Event::PullRequest {
            base: "main".into(),
            activity: "opened".into(),
            changed_paths: None,
        },
    )
    .unwrap();
    let digest = plan.digest().unwrap();
    let keys = tempfile::tempdir().unwrap();
    let dir = keys.path().to_owned();
    let origin = Arc::new(crate::tests::auth_state::DelayedAuth::default());
    let store = crab_storage::Store::new(origin.clone());
    let mut h = Harness::with_agent_and_actions(profile,store,move |repo,epoch| {
        let issuer = SigningKey::from_bytes(&rand::random());
        let key = SigningKey::from_bytes(&rand::random());
        signed(&dir,&issuer,&key,[json!({
            "repository":repo,"owner_epoch":epoch,
            "trusted_branch":{"reference":"refs/heads/main","path":".github/workflows/ci.yml","on_pull_request":true,"include_updates":true},
            "plan_digest":digest,"image":image("crab-runsc-probe"),"fence_image":image("crab-probe-fence"),
            "log_lines":["missing validation","verified"],"expires_ms":cells::unix_now_ms().unwrap()+420_000
        })])
    }).await;
    let worker = tokio::spawn(crate::server::management::action_sources::run(
        h.server.clone(),
        h.source_work.take().unwrap(),
    ));
    let alice = h.login().await;
    let base = push_workflow_with_asset(&h, &alice, WORKFLOW).await;
    assert!(browser(&h, "develop").await);
    // The first PR seeds the registry on a host with no push approval.
    // Requiring its workflow must start a new run on that same comparison.
    let advisory = tokio::time::timeout(Duration::from_secs(90), async {
        loop {
            let runs = h.json(&format!("{ROOT}/actions/runs"), &alice).await;
            let newest = &runs["runs"][0];
            if newest["status"] == "failure" {
                return newest["id"].clone();
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .unwrap();
    assert!(advisory.is_string());
    let listing = h.json(&format!("{ROOT}/actions/workflows"), &alice).await;
    let workflow = &listing["pull_request_workflows"][0]["id"];
    assert!(workflow.is_string(), "{listing}");
    h.write(
        Method::PUT,
        &format!("{ROOT}/settings/branch-protections"),
        &alice,
        json!({
            "expected_version":1,"rules":[{"branch":"main","required_workflows":[workflow]}]
        }),
    )
    .await
    .error_for_status()
    .unwrap();
    let first = ready_draft(&h, &alice, 1).await;
    assert_eq!(first["base_oid"], base);
    let head = &first["head_oid"];
    let failed = wait_check(&h, &alice, workflow, &base, head, "failure").await;
    assert_ne!(failed["run"]["key"]["run"], advisory);
    let blocked = merge(&h, &alice, 1).await;
    assert_eq!(blocked.status(), StatusCode::CONFLICT);
    assert_eq!(
        blocked.json::<Value>().await.unwrap()["error"]["code"],
        "merge_blocked"
    );
    let repo = h.server.repositories.values()[0].clone();
    assert_eq!(
        repo.ref_oid("refs/heads/main").await.unwrap().as_ref(),
        Some(&base)
    );

    let run = &failed["run"];
    let wrong_merge = json!({"request_id":Uuid::now_v7(),"mode":"develop","profile":"team",
        "branch":first["head_ref"],"expected_head":head,"prompt":"Investigate failure",
        "selection":{"kind":"failure","run":run["key"]["run"],"attempt":run["key"]["attempt"],
            "job":failed["jobs"][0]["id"],"cursor":1,"comparison":{"pull":1,"base":base,"tested":head}}});
    let wrong = submit(&h, &alice, wrong_merge).await;
    let refusal = stream(&h, &alice, &wrong, 0).await;
    assert!(refusal.contains("source_unavailable"), "{refusal}");
    assert_eq!(
        h.write(Method::DELETE, &wrong, &alice, json!({}))
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    // Only a separate reviewed PR can change the failed head. Both browser
    // sessions are deleted before checking the durable public evidence.
    assert!(browser(&h, "failure").await);
    let second = ready_draft(&h, &alice, 2).await;
    assert_eq!(second["base_oid"], *head);
    merge(&h, &alice, 2).await.error_for_status().unwrap();
    let fixed = &second["head_oid"];
    let passed = wait_check(&h, &alice, workflow, &base, fixed, "success").await;
    assert_ne!(passed["run"]["key"]["run"], run["key"]["run"]);
    merge(&h, &alice, 1).await.error_for_status().unwrap();
    assert_eq!(
        json!(repo.ref_oid("refs/heads/main").await.unwrap()),
        *fixed
    );
    h.close().await;
    worker.await.unwrap().unwrap();
    provider.abort();
    let costs = std::mem::take(&mut *origin.requests.lock().unwrap());
    eprintln!("Agent required workflow trial {costs:?}");
    assert!(
        costs.gets + costs.heads <= 8192
            && costs.lists <= 512
            && costs.puts <= 2048
            && costs.deletes <= 768
    );
    assert!(costs.read_bytes <= 64 << 20 && costs.written_bytes <= 16 << 20);
}
