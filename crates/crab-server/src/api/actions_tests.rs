use crate::cells::repository::actions::{
    push::Names,
    refresh::Approved,
    tests::{Rely, SetQueue, Settle},
};
use crate::tests::{git, http::Harness};
use reqwest::{Method, StatusCode, header};
use serde_json::{Value, json};

const RUNS: &str = "/api/repos/team/private/actions/runs";
const ROUTE: &str = "/api/repos/team/private/actions/workflows";

async fn enable_pushes(h: &Harness, alice: &str) -> String {
    enable_pushes_to(h, alice, "private").await
}

async fn enable_pushes_to(h: &Harness, alice: &str, name: &str) -> String {
    h.write(
        Method::PUT,
        &format!("/api/repos/team/{name}/settings/branch-protections"),
        alice,
        json!({"expected_version":0,"rules":[]}),
    )
    .await
    .error_for_status()
    .unwrap();
    let token: Value = h
        .write(
            Method::POST,
            "/api/git-token",
            alice,
            json!({"owner":"team","repository":name,"access":"write"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    token["token"].as_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn push_comparisons_expand_replacements_and_reject_partial_path_lists() {
    use crab_remote_git::{OperationKind, RepositoryOptions};
    let h = Harness::new(false).await;
    let token = enable_pushes(&h, &h.login().await).await;
    let remote = format!("{}/git/team/private.git", h.origin);
    let source = tempfile::tempdir().unwrap();
    let path = source.path();
    git::success(
        path,
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    let commit = async || {
        git::success(path, &["add", "."]).await;
        git::success(path, &["commit", "-m", "tree"]).await;
        let id = git::success(path, &["rev-parse", "HEAD"]).await;
        gix_hash::ObjectId::from_hex(id.as_bytes()).unwrap()
    };
    let item = path.join("item");
    std::fs::write(&item, "file").unwrap();
    let file = commit().await;
    std::fs::remove_file(&item).unwrap();
    std::fs::create_dir(&item).unwrap();
    std::fs::write(item.join("child"), "file").unwrap();
    let directory = commit().await;
    for i in 0..299 {
        std::fs::write(path.join(format!("f{i}")), "file").unwrap();
    }
    let full = commit().await;
    std::fs::write(path.join("overflow"), "file").unwrap();
    let overflow = commit().await;
    assert!(git::with_http_token(path, &token, &["push", &remote, "main"]).await);
    let repo = h.server.repositories.values()[0].clone();
    let cancel = h.server.cancellation.child_token();
    let (_, git) = repo
        .open_capsule_repository(&h.server, RepositoryOptions::default(), &cancel)
        .await
        .unwrap();
    let paths = async |head, base| {
        let op = git
            .operation(OperationKind::Compare, &cancel)
            .await
            .unwrap();
        let snapshot = git.snapshot_retained(head, &op).await.unwrap();
        let outcome = crate::actions::changes::paths(&git, &snapshot, base, &op).await;
        op.finish(outcome).await.unwrap()
    };
    for (from, to) in [(file, directory), (directory, file)] {
        let mut names = paths(to, Some(from)).await.unwrap();
        names.sort();
        assert_eq!(names, ["item", "item/child"]);
    }
    assert_eq!(paths(full, None).await.unwrap().len(), 300);
    assert!(paths(overflow, None).await.is_none());
    assert!(paths(full, Some(file)).await.is_none());
    assert_eq!(paths(overflow, Some(full)).await.unwrap(), ["overflow"]);
    drop(git);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn discovery_follows_the_authorized_default_branch_without_running_jobs() {
    let h = Harness::new(false).await;
    let alice = h.login().await;
    assert_eq!(h.json(RUNS, &alice).await, json!({"runs":[],"next":null}));
    for query in [
        "limit=0",
        "limit=21",
        "before=broken",
        "from=2025-02-30",
        "from=2026-01-03&to=2026-01-02",
        "actor=%40",
    ] {
        let response = h
            .http
            .get(format!("{}{RUNS}?{query}", h.origin))
            .header(header::COOKIE, &alice)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    let initial = h.json(ROUTE, &alice).await;
    assert_eq!(initial["workflows"], json!([]));
    let token = enable_pushes(&h, &alice).await;
    let remote = format!("{}/git/team/private.git", h.origin);
    let source = tempfile::tempdir().unwrap();
    let path = source.path();
    git::success(
        path,
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    let workflows = path.join(".github/workflows");
    std::fs::create_dir_all(workflows.join("nested")).unwrap();
    let definition = include_bytes!("../../tests/actions/node.yml");
    std::fs::write(workflows.join("node.yml"), definition).unwrap();
    std::fs::write(workflows.join("nested/hidden.yaml"), definition).unwrap();
    std::fs::write(workflows.join("large.yaml"), vec![b'x'; 65537]).unwrap();
    std::fs::write(path.join("crab.yaml"), definition).unwrap();
    git::success(path, &["add", "."]).await;
    git::success(path, &["commit", "-m", "workflows"]).await;
    let commit = git::success(path, &["rev-parse", "HEAD"]).await;
    let blob = git::success(path, &["rev-parse", "HEAD:.github/workflows/node.yml"]).await;
    let push = async || git::with_http_token(path, &token, &["push", &remote, "main"]).await;
    assert!(push().await);
    assert!(
        git::with_http_token(
            path,
            &token,
            &["push", &remote, "HEAD:refs/heads/release/test"]
        )
        .await
    );
    let result = h.json(ROUTE, &alice).await;
    assert_eq!(result["commit"], commit);
    assert_eq!(result["execution_enabled"], false);
    assert_eq!(result["dispatch_forms"], json!({}));
    let preview = h
        .write(
            Method::POST,
            &format!("{ROUTE}/node.yml/plan"),
            &alice,
            json!({"event":"push","branch":"main"}),
        )
        .await;
    assert_eq!(preview.status(), StatusCode::OK);
    let plan: Value = preview.json().await.unwrap();
    assert_eq!(plan["matched"], true);
    assert_eq!(plan["jobs"][0]["runner"], "ubuntu-latest");
    assert_eq!(plan["unset"], json!([]));
    assert_eq!(plan["commit"], commit);
    assert_eq!(plan["plan_digest"].as_str().unwrap().len(), 64);
    assert_eq!(result["workflows"].as_array().unwrap().len(), 2);
    assert_eq!(result["workflows"][0]["diagnostic"], "workflow_too_large");
    assert_eq!(
        result["workflows"][1],
        json!({"path":".github/workflows/node.yml","oid":blob,"diagnostic":null})
    );
    let hidden = h
        .http
        .get(format!("{}{ROUTE}", h.origin))
        .send()
        .await
        .unwrap();
    assert_eq!(hidden.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(hidden.headers()[header::CACHE_CONTROL], "no-store");
    std::fs::remove_file(workflows.join("node.yml")).unwrap();
    git::success(path, &["commit", "-am", "remove workflow"]).await;
    assert!(push().await);
    let changed = h.json(ROUTE, &alice).await;
    assert_ne!(changed["commit"], commit);
    assert_eq!(changed["workflows"].as_array().unwrap().len(), 1);
    let query = "ref=refs%2Fheads%2Frelease%2Ftest";
    assert_eq!(
        h.json(&format!("{ROUTE}?{query}"), &alice).await["commit"],
        commit
    );
    let preview = h
        .write(
            Method::POST,
            &format!("{ROUTE}/node.yml/plan?{query}"),
            &alice,
            json!({"event":"push","branch":"main"}),
        )
        .await;
    assert_eq!(preview.json::<Value>().await.unwrap()["commit"], commit);
    let private = h
        .write(
            Method::POST,
            &format!("{ROUTE}/node.yml/plan?ref=refs%2Ftags%2Fprivate"),
            &alice,
            json!({"event":"push","branch":"main"}),
        )
        .await;
    assert_eq!(private.status(), StatusCode::NOT_FOUND);
    let matrix = include_str!("../../tests/actions/language/matrix.yml");
    for (source, problem) in [
        (matrix.to_owned(), None),
        (
            matrix.replace("steps.record.", "steps.unknown."),
            Some(("outputs:", "invalid output reference", "step ID")),
        ),
        (
            matrix.replace(
                "checkout@v4",
                "checkout@v4\n        with:\n          lfs: true",
            ),
            Some((
                "lfs: true",
                "unsupported checkout input",
                "persist-credentials",
            )),
        ),
        (
            matrix.replace("actions/checkout@v4", "./local"),
            Some((
                "- uses: ./local",
                "a local action needs the commit in the workspace",
                "Start the job with actions/checkout",
            )),
        ),
        (
            matrix.replace("checkout@v4", "setup-python@v4"),
            Some((
                "- uses: actions/setup-python@v4",
                "unavailable action repository",
                "on this server",
            )),
        ),
        (
            matrix.replace("checkout@v4", "checkout@v9"),
            Some((
                "- uses: actions/checkout@v9",
                "action revision absent from catalog",
                "v4 to v7 for the others",
            )),
        ),
    ] {
        std::fs::write(workflows.join("matrix.yml"), &source).unwrap();
        git::success(path, &["add", "."]).await;
        git::success(path, &["commit", "-m", "matrix"]).await;
        assert!(push().await);
        let response = h
            .write(
                Method::POST,
                &format!("{ROUTE}/matrix.yml/plan"),
                &alice,
                json!({"event":"push","branch":"main"}),
            )
            .await;
        let status = response.status();
        let body = response.json::<Value>().await.unwrap();
        let Some((field, reason, hint)) = problem else {
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["jobs"][0]["runner"], "ubuntu-latest");
            assert_eq!(body["jobs"][1]["runner"], "ubuntu-24.04");
            assert_eq!(body["jobs"][2]["state"], "blocked");
            continue;
        };
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body["path"], ".github/workflows/matrix.yml");
        assert_eq!(body["reason"], reason);
        assert!(
            body["remediation"].as_str().unwrap().contains(hint),
            "{body}"
        );
        assert_eq!(
            body["line"],
            source.lines().position(|l| l.trim() == field).unwrap() + 1
        );
    }
    assert_eq!(h.json(RUNS, &alice).await, json!({"runs":[],"next":null}));
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn schedule_preview_shows_utc_lines_without_dispatching() {
    let h = Harness::new(false).await;
    let alice = h.login().await;
    let checkout = Checkout::new(&h, enable_pushes(&h, &alice).await).await;
    let source = "on:\n  schedule:\n    - cron: '0 1 * * *'\n    - cron: '30 5 * * 1-5'\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps: [{run: 'echo ${{ github.event.schedule }}'}]\n";
    let commit = checkout.commit(CI, source).await;
    checkout.push("main").await;
    let preview = async |event| {
        let route = format!("{ROUTE}/ci.yml/plan");
        let response = h.write(Method::POST, &route, &alice, event).await;
        response
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    let plan = preview(json!({"event":"schedule"})).await;
    assert_eq!(plan["times"], json!(["0 1 * * *", "30 5 * * 1-5"]));
    assert_eq!(plan["commit"], commit);
    assert_eq!(plan["matched"], true);
    let selected = preview(json!({"event":"schedule","cron":"30 5 * * 1-5"})).await;
    assert_eq!(selected["plan_digest"], plan["plan_digest"]);
    let missing = preview(json!({"event":"schedule","cron":"* * * * *"})).await;
    assert_eq!(missing["matched"], false);
    assert_eq!(h.json(RUNS, &alice).await["runs"], json!([]));
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_reads_the_local_actions_of_its_commit() {
    let h = Harness::new(false).await;
    let alice = h.login().await;
    let token = enable_pushes(&h, &alice).await;
    let remote = format!("{}/git/team/private.git", h.origin);
    let source = tempfile::tempdir().unwrap();
    let path = source.path();
    git::success(
        path,
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    let write = |file: &str, text: &str| {
        let file = path.join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    };
    let plan = async || {
        git::success(path, &["add", "--all", "."]).await;
        git::success(path, &["commit", "-m", "actions"]).await;
        assert!(git::with_http_token(path, &token, &["push", &remote, "main"]).await);
        let route = format!("{ROUTE}/ci.yml/plan");
        let event = json!({"event":"push","branch":"main"});
        let response = h.write(Method::POST, &route, &alice, event).await;
        let ok = response.status() == StatusCode::OK;
        let body = response.json::<Value>().await.unwrap();
        assert_eq!(ok, body["reason"].is_null(), "{body}");
        body
    };
    let steps = |steps: &str| format!("runs:\n  using: composite\n  steps:\n    - {steps}\n");
    write(
        ".github/workflows/ci.yml",
        "on: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n      - uses: ./tools/greet\n",
    );
    write("tools/greet/action.yml", &steps("uses: ./tools/print"));
    let print = "tools/print/action.yaml";
    write(print, &steps("{run: echo one, shell: bash}"));
    let first = plan().await;
    write(print, &steps("{run: echo two, shell: bash}"));
    let second = plan().await;
    assert_ne!(first["plan_digest"], second["plan_digest"]);
    write(print, &steps("run: echo two"));
    let problem = plan().await;
    assert_eq!(problem["path"], print);
    assert_eq!(problem["line"], 4);
    assert_eq!(problem["reason"], "missing shell");
    std::fs::remove_file(path.join(print)).unwrap();
    let problem = plan().await;
    assert_eq!(problem["path"], "tools/greet/action.yml");
    assert_eq!(problem["reason"], "unavailable action file");
    h.close().await;
}

const LINT: &str = "runs:\n  using: composite\n  steps: [{run: echo lint, shell: bash}]\n";

// Whoever looks at a plan sees only the actions that they can read.
#[tokio::test(flavor = "multi_thread")]
async fn a_plan_reads_the_actions_of_another_repository() {
    let origin = std::sync::Arc::new(crate::tests::auth_state::DelayedAuth::default());
    let calls = || std::mem::take(&mut *origin.requests.lock().unwrap());
    let h = Harness::new_with_store(false, false, crab_storage::Store::new(origin.clone())).await;
    let alice = h.login().await;
    let (tools, first) = Checkout::tools(&h, &alice).await;
    let id = h.server.repositories.named("TEAM", "tools").unwrap().id;
    let other = LINT.replace("lint", "other");
    let second = tools.commit("lint/action.yml", &other).await;
    tools.push("main").await;
    // Such a tag must not replace the commit that has this name.
    tools.push(&format!("main:refs/tags/{first}")).await;
    let catalog = h.server.catalog().unwrap();
    let alone = vec![crate::RepositoryMember {
        subject: "alice-id".into(),
        name: "Alice".into(),
        access: crate::RepositoryAccess::Admin,
    }];
    let changed = catalog.set_members("team", "tools", alone, true).await;
    changed.unwrap();
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;

    let checkout = Checkout::new(&h, enable_pushes(&h, &alice).await).await;
    let use_action = async |uses: &str| {
        let job = format!("{{runs-on: ubuntu-latest, steps: [{{uses: {uses}}}]}}");
        checkout
            .commit(CI, &format!("on: push\njobs:\n  ci: {job}\n"))
            .await;
        checkout.push("main").await;
    };
    let plan = async |reader: &str| {
        let event = json!({"event":"push","branch":"main"});
        let route = format!("{ROUTE}/ci.yml/plan");
        let plan = h.write(Method::POST, &route, reader, event).await;
        plan.json::<Value>().await.unwrap()
    };
    for (revision, commit) in [("v1", &first), (first.as_str(), &first), ("main", &second)] {
        let uses = format!("Team/Tools/lint@{revision}");
        use_action(&uses).await;
        let expected = json!([{"uses":uses,"repository":id,"commit":commit,"private":true}]);
        let _ = calls();
        assert_eq!(plan(&alice).await["shared_actions"], expected);
        let cost = calls();
        assert!(
            cost.gets + cost.heads <= 160 && cost.lists <= 24 && cost.puts <= 40,
            "plan with a shared action exceeded its storage budget: {cost:?}"
        );
        assert!(cost.read_bytes <= 256 * 1024);
    }
    for (uses, reason) in [
        ("team/tools/lint@v2", "unavailable action revision"),
        ("team/tools/absent@v1", "unavailable action file"),
        ("team/absent/lint@v1", "unavailable action repository"),
    ] {
        use_action(uses).await;
        let problem = plan(&alice).await;
        assert_eq!(problem["reason"], reason);
        assert_eq!(problem["line"], 3);
    }

    use_action("team/tools/lint@v1").await;
    let before = plan(&alice).await;
    let hidden = plan(&bob).await;
    assert_eq!(hidden["reason"], "unavailable action repository");
    h.publish(id).await;
    let visible = plan(&bob).await;
    assert_eq!(visible["shared_actions"][0]["private"], false);
    assert_eq!(visible["plan_digest"], before["plan_digest"]);
    // Another commit under the same tag needs an approval of its own.
    tools.push(":refs/tags/v1").await;
    tools.push("main:refs/tags/v1").await;
    let moved = plan(&bob).await;
    assert_eq!(moved["shared_actions"][0]["commit"], second);
    assert_ne!(moved["plan_digest"], before["plan_digest"]);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires agent-browser and built embedded UI; isolated OIDC and native Cells"]
async fn embedded_browser_dispatches_typed_inputs_at_the_previewed_commit() {
    let h = Harness::new(false).await;
    let alice = h.login().await;
    let token = enable_pushes(&h, &alice).await;
    let remote = format!("{}/git/team/private.git", h.origin);
    let source = tempfile::tempdir().unwrap();
    let path = source.path();
    git::success(
        path,
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    let workflows = path.join(".github/workflows");
    std::fs::create_dir_all(&workflows).unwrap();
    std::fs::write(
        workflows.join("build.yaml"),
        r#"on:
  workflow_dispatch:
    inputs:
      label: {type: string, required: true}
      copies: {type: number, default: 1}
      lint: {type: boolean, default: true}
      runner: {type: choice, options: [ubuntu-latest, ubuntu-24.04], required: true}
jobs:
  build:
    if: inputs.label == 'Test' && inputs.copies == 3 && !inputs.lint
    runs-on: ${{ inputs.runner }}
    steps: [{run: echo build}]
  publish:
    needs: build
    runs-on: ubuntu-latest
    steps: [{run: echo publish}]
"#,
    )
    .unwrap();
    git::success(path, &["add", "."]).await;
    git::success(path, &["commit", "-m", "typed workflow"]).await;
    let commit = git::success(path, &["rev-parse", "HEAD"]).await;
    assert!(git::with_http_token(path, &token, &["push", &remote, "main"]).await);

    let browser = crate::tests::http::browser::Browser::new("typed-inputs");
    browser
        .run(&["open", &format!("{}/team/private/actions", h.origin)])
        .await;
    browser.sign_in().await;
    browser.run(&["wait", "--text", "build.yaml"]).await;
    browser
        .run(&["find", "text", "build.yaml", "click", "--exact"])
        .await;
    browser
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Run workflow options",
            "--exact",
        ])
        .await;
    browser.run(&["fill", "textarea[name=label]", "Test"]).await;
    browser.run(&["fill", "input[name=copies]", "3"]).await;
    for (name, value) in [("lint", "false"), ("runner", "ubuntu-24.04")] {
        browser
            .run(&["find", "role", "combobox", "click", "--name", name])
            .await;
        browser
            .run(&[
                "find", "role", "option", "click", "--name", value, "--exact",
            ])
            .await;
    }
    let click = async |label: &str| {
        browser.run(&["wait", "--text", label]).await;
        browser
            .run(&[
                "find", "role", "button", "click", "--name", label, "--exact",
            ])
            .await;
    };
    click("Preview jobs").await;
    browser
        .run(&["wait", "--text", "Preview only. No run was submitted."])
        .await;
    browser.run(&["wait", "--text", "ubuntu-24.04"]).await;
    assert_eq!(h.json(RUNS, &alice).await["runs"], json!([]));
    // Lose the reply only after the real server accepts the dispatch, then
    // discard the tab's inputs. Recovery must never issue a second POST.
    browser
        .run(&[
            "eval",
            r#"{
      const send = window.fetch;
      window.fetch = async (...args) => {
        const response = await send(...args);
        if (response.status === 202 && new URL(response.url).pathname.endsWith('/dispatch')) {
          throw new TypeError('lost dispatch response');
        }
        return response;
      };
    }"#,
        ])
        .await;
    click("Run workflow").await;
    browser
        .run(&["wait", "--text", "Submission unconfirmed"])
        .await;
    browser.run(&["eval", "sessionStorage.clear()"]).await;
    browser.run(&["reload"]).await;
    click("Check submission").await;
    browser.run(&["wait", "--text", "All workflow runs"]).await;
    browser.run(&["wait", "--text", "ubuntu-24.04"]).await;
    browser.run(&["reload"]).await;
    browser.run(&["wait", "--text", "ubuntu-24.04"]).await;
    let history = h.json(RUNS, &alice).await;
    let runs = history["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["commit"], commit);
    let id = runs[0]["id"].as_str().unwrap();
    let detail = h.json(&format!("{RUNS}/{id}"), &alice).await;
    assert_eq!(detail["jobs"][0]["runner"], "ubuntu-24.04");
    assert_eq!(detail["jobs"][0]["state"], "queued");
    click("publish[0]").await;
    browser
        .run(&["wait", "--text", "publish[0] · ubuntu-latest"])
        .await;
    click("build[0]").await;
    browser
        .run(&["wait", "--text", "build[0] · ubuntu-24.04"])
        .await;
    click("Cancel run").await;
    click("Re-run jobs").await;
    browser.run(&["wait", "--text", "Attempt 2"]).await;
    browser.run(&["wait", "--text", "ubuntu-24.04"]).await;
    click("Attempt 2").await;
    browser
        .run(&[
            "find",
            "role",
            "menuitemradio",
            "click",
            "--name",
            "Attempt 1",
            "--exact",
        ])
        .await;
    browser.run(&["wait", "--text", "Attempt 1"]).await;
    click("Latest attempt").await;
    browser.run(&["wait", "--text", "Attempt 2"]).await;
    let latest = h.json(&format!("{RUNS}/{id}"), &alice).await;
    assert_eq!(latest["run"]["key"]["attempt"], 2);
    assert_eq!(latest["run"]["commit"], commit);
    assert_eq!(latest["jobs"][0]["state"], "queued");
    drop(browser);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn manual_dispatch_freezes_the_plan_and_replays_after_branch_movement() {
    use crate::tests::auth_state::{DelayedAuth, PausedPut};
    let origin = std::sync::Arc::new(DelayedAuth::default());
    let mut h =
        Harness::new_with_store(false, false, crab_storage::Store::new(origin.clone())).await;
    let mut work = h.source_work.take().unwrap();
    let alice = h.login().await;
    let token = enable_pushes(&h, &alice).await;
    let remote = format!("{}/git/team/private.git", h.origin);
    let source = tempfile::tempdir().unwrap();
    let path = source.path();
    git::success(
        path,
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    let workflows = path.join(".github/workflows");
    std::fs::create_dir_all(&workflows).unwrap();
    let push = async || {
        git::success(path, &["add", "."]).await;
        git::success(path, &["commit", "-m", "capture"]).await;
        assert!(git::with_http_token(path, &token, &["push", &remote, "main"]).await);
        git::success(path, &["rev-parse", "HEAD"]).await
    };
    std::fs::write(
        workflows.join("ci.yml"),
        r#"on:
  workflow_dispatch:
    inputs:
      lane: {type: string, default: Blue, description: Build lane}
      build_id: {type: number, default: 9007199254740993}
      linux:
        type: choice
        options: [ubuntu-24.04]
        required: true
concurrency: {group: 'ci-${{ inputs.lane }}', cancel-in-progress: false}
jobs:
  build:
    if: >-
      github.ref == 'refs/heads/main' && inputs.linux == 'ubuntu-24.04'
      && contains(fromJSON('["push","workflow_dispatch"]'), github.event_name)
      && join(fromJSON('["ubuntu","24.04"]'), '-') == inputs.linux
    runs-on: ${{ inputs.linux }}
    concurrency:
      group: "build-${{ matrix.variant }}-${{ matrix.variant == 'a' && 'shared' || inputs.lane }}"
      cancel-in-progress: "${{ startsWith(github.ref, 'refs/heads/') }}"
    strategy:
      matrix: {variant: [a, b]}
    steps: [{run: echo building}]
  publish:
    needs: build
    if: always() && !contains(needs.*.result, 'failure')
    uses: ./.github/workflows/report.yaml
"#,
    )
    .unwrap();
    std::fs::write(workflows.join("report.yaml"),"on: workflow_call\njobs:\n  report:\n    runs-on: ubuntu-latest\n    steps: [{run: echo report}]\n").unwrap();
    let commit = push().await;
    let listing = h.json(ROUTE, &alice).await;
    assert_eq!(listing["commit"], commit);
    assert_eq!(
        listing["dispatch_forms"],
        json!({
            ".github/workflows/ci.yml":{"inputs":{
                "lane":{"type":"string","default":"Blue","description":"Build lane"},
                "build_id":{"type":"number","default":"9007199254740993"},
                "linux":{"type":"choice","options":["ubuntu-24.04"],"required":true}
            }}
        })
    );
    let dispatch = async |mut body: Value| {
        body["short_source"] = json!(true);
        h.write(
            Method::POST,
            &format!("{ROUTE}/ci.yml/dispatch"),
            &alice,
            body,
        )
        .await
    };
    let mut body = json!({"submission_id":uuid::Uuid::now_v7(),"expected_commit":commit,"inputs":{"linux":"windows-latest"}});
    assert_eq!(
        dispatch(body.clone()).await.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    body["inputs"]["linux"] = json!("ubuntu-24.04");
    let repo = h.server.repositories.values()[0].clone();
    let preview = async |inputs: Value| {
        h.write(
            Method::POST,
            &format!("{ROUTE}/ci.yml/plan"),
            &alice,
            json!({"event":"workflow_dispatch","inputs":inputs}),
        )
        .await
    };
    assert_eq!(
        preview(json!({})).await.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let reviewed: Value = preview(body["inputs"].clone()).await.json().await.unwrap();
    assert_eq!(reviewed["commit"], commit);
    assert_eq!(reviewed["execution_enabled"], false);
    assert_eq!(h.json(RUNS, &alice).await["runs"], json!([]));
    let pause_capture = async |request: Value| {
        let (entered, waiting) = tokio::sync::oneshot::channel();
        let (resume, release) = tokio::sync::oneshot::channel();
        *origin.next_create_prefix.lock().unwrap() = Some(PausedPut {
            path: repo.layout.read_retention_prefix(),
            entered,
            release,
        });
        let mut attempt = Box::pin(dispatch(request));
        tokio::select! {
            _ = tokio::time::sleep(std::time::Duration::from_secs(10)) => panic!("capture did not start"),
            ready = waiting => ready.unwrap(),
            result = &mut attempt => panic!("dispatch finished before retaining source: {}", result.status()),
        }
        (resume, attempt)
    };
    // The second request commits after the first has missed its receipt.
    // Both must recover the same run without a second publication.
    let (resume, attempt) = pause_capture(body.clone()).await;
    let first = dispatch(body.clone()).await;
    assert_eq!(first.status(), StatusCode::ACCEPTED);
    let accepted: Value = first.json().await.unwrap();
    let run = &accepted["run"];
    assert_eq!(
        run["queue_deadline_ms"].as_i64().unwrap() - run["queued_ms"].as_i64().unwrap(),
        3_600_000
    );
    assert_eq!(reviewed["repository"], accepted["run"]["key"]["repository"]);
    assert_eq!(reviewed["owner_epoch"], accepted["run"]["owner_epoch"]);
    assert_eq!(reviewed["plan_digest"], accepted["run"]["plan_digest"]);
    resume.send(()).unwrap();
    let replay = attempt.await;
    assert_eq!(replay.status(), StatusCode::ACCEPTED);
    assert_eq!(replay.json::<Value>().await.unwrap(), accepted);
    let key = accepted["run"]["key"]["run"].as_str().unwrap();
    let detail = format!("/api/repos/team/private/actions/runs/{key}");
    let view = tokio::time::timeout(std::time::Duration::from_secs(45), async {
        loop {
            let run = h.json(&detail, &alice).await;
            if run["status"] != "pending" {
                break run;
            }
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(view["status"], "queued");
    assert_eq!(view["execution_enabled"], false);
    assert_eq!(view["jobs"][0]["state"], "queued");
    assert_eq!(view["jobs"][2]["state"], "blocked");
    assert_eq!(view["reserved_jobs"], json!(["build[0]", "build[1]"]));
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        while h.json(&detail, &alice).await["permits_pending"] != false {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(view["jobs"][2]["needs"], json!(["build[0]", "build[1]"]));
    assert_eq!(view["run"]["commit"], commit);
    let submit = async |lane: &str| {
        let mut request = body.clone();
        request["submission_id"] = json!(uuid::Uuid::now_v7());
        request["inputs"]["lane"] = json!(lane);
        let response = dispatch(request).await;
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        response.json::<Value>().await.unwrap()["run"]["key"]["run"].clone()
    };
    let observe = async |id: &Value| {
        let url = format!(
            "/api/repos/team/private/actions/runs/{}",
            id.as_str().unwrap()
        );
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                let view = h.json(&url, &alice).await;
                if !matches!(view["status"].as_str(), Some("cancelling" | "pending")) {
                    break view;
                }
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            }
        })
        .await
        .unwrap()
    };
    let other = submit("green").await;
    let replaced_job = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            let run = h.json(&detail, &alice).await;
            if run["jobs"][0]["state"] == "cancelled" {
                break run;
            }
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(replaced_job["jobs"][0]["superseded_by"], other);
    assert_eq!(replaced_job["jobs"][1]["state"], "queued");
    assert_eq!(replaced_job["jobs"][2]["state"], "blocked");
    let second = submit("BLUE").await;
    let replaced = observe(&accepted["run"]["key"]["run"]).await;
    assert_eq!(replaced["status"], "cancelled");
    assert_eq!(replaced["superseded_by"], second);
    assert_eq!(replaced["jobs"][0]["state"], "cancelled");
    assert_eq!(replaced["jobs"][0]["superseded_by"], other);
    assert_eq!(replaced["jobs"][2]["state"], "cancelled");
    // The first receipt must leave the replacement's group intact.
    let third = submit("blue").await;
    let previous = observe(&second).await;
    assert_eq!(previous["status"], "cancelled");
    assert_eq!(previous["superseded_by"], third);
    assert_eq!(observe(&other).await["status"], "queued");
    assert_eq!(observe(&third).await["status"], "queued");
    let cancel = async |id: &Value| {
        let url = format!(
            "/api/repos/team/private/actions/runs/{}/cancel",
            id.as_str().unwrap()
        );
        h.write(Method::POST, &url, &alice, json!({}))
            .await
            .status()
    };
    assert_eq!(
        cancel(&json!(uuid::Uuid::now_v7())).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(cancel(&other).await, StatusCode::ACCEPTED);
    let cancelled = observe(&other).await;
    assert_eq!(cancelled["status"], "cancelled");
    assert!(cancelled["superseded_by"].is_null());
    assert_eq!(cancelled["jobs"][1]["state"], "cancelled");
    assert_eq!(cancelled["jobs"][2]["state"], "cancelled");
    assert_eq!(cancel(&other).await, StatusCode::NO_CONTENT);
    assert_eq!(observe(&third).await["status"], "queued");
    // A terminal dispatch sharing the active workflow group must release its
    // own charge without displacing the queued attempt.
    std::fs::write(
        workflows.join("ci.yml"),
        r#"on: workflow_dispatch
concurrency: ci-blue
jobs:
  disabled:
    if: false
    runs-on: ubuntu-latest
    steps: [{run: echo disabled}]
  publish:
    needs: disabled
    uses: ./.github/workflows/report.yaml
  release:
    needs: publish
    if: true
    runs-on: ubuntu-latest
    steps: [{run: echo release}]
"#,
    )
    .unwrap();
    let skipped_commit = push().await;
    let request = json!({"submission_id":uuid::Uuid::now_v7(), "expected_commit":skipped_commit, "inputs":{}});
    let response = dispatch(request.clone()).await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let skipped = response.json::<Value>().await.unwrap();
    let id = &skipped["run"]["key"]["run"];
    let terminal = observe(id).await;
    assert_eq!(terminal["status"], "skipped");
    let jobs = terminal["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 3);
    assert!(jobs.iter().all(|job| job["state"] == "skipped"));
    assert_eq!(
        dispatch(request).await.json::<Value>().await.unwrap(),
        skipped
    );
    // The run can be visible before the Repository commits the receipt.
    // Observe release without issuing a cancellation that could cause it.
    let cell = h.server.cells().unwrap().repository(repo.id).unwrap();
    let wait_finished = async |id: &Value| {
        let run = serde_json::from_value(id.clone()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                let entry = cell
                    .client
                    .query::<super::queue::Lookup>(repo.id, None, run)
                    .await
                    .unwrap()
                    .output
                    .unwrap();
                if entry.finished() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            }
        })
        .await
        .unwrap();
    };
    wait_finished(id).await;
    h.initialize_directory().await;
    h.choose_username(&alice, "runner-alice").await;
    let rgb = "AAEC".repeat(1600);
    h.write(
        Method::PUT,
        "/api/profile/photo",
        &alice,
        json!({"rgb":rgb}),
    )
    .await
    .error_for_status()
    .unwrap();
    let page = h.json(&format!("{RUNS}?limit=2"), &alice).await;
    let portrait = &page["runs"][0]["actor"];
    assert_eq!(portrait["profile"]["handle"], "runner-alice");
    assert_eq!(portrait["rgb"], rgb);
    let day = time::OffsetDateTime::from_unix_timestamp(
        page["runs"][0]["queued_ms"].as_i64().unwrap() / 1000,
    )
    .unwrap()
    .date();
    let by_actor = h
        .json(
            &format!("{RUNS}?actor=%40Runner-Alice&from={day}&to={day}"),
            &alice,
        )
        .await;
    assert_eq!(by_actor["runs"][0], page["runs"][0]);
    for filter in ["actor=other", "to=1970-01-01"] {
        let skipped = h.json(&format!("{RUNS}?limit=2&{filter}"), &alice).await;
        assert_eq!(skipped["runs"], json!([]));
        assert_eq!(skipped["next"], page["next"]);
    }
    assert!(!page.to_string().contains("\"issuer\""));
    assert_eq!(
        h.json(&format!("{RUNS}/{}", id.as_str().unwrap()), &alice)
            .await["actor"],
        *portrait
    );
    assert_eq!(page["runs"][0]["id"], *id);
    assert_eq!(page["runs"][0]["status"], "skipped");
    assert_eq!(page["runs"][0]["commit"], skipped_commit);
    assert_eq!(page["runs"][0]["revision"]["title"], "capture");
    assert!(
        page["runs"][0]["revision"]["author"]
            .as_str()
            .is_some_and(|v| !v.is_empty())
    );
    assert_eq!(page["runs"][1]["id"], third);
    assert_eq!(page["next"], third);
    let filtered = h
        .json(
            &format!(
                "{RUNS}?event=workflow_dispatch&status=skipped&branch=main&q={}",
                &skipped_commit[..8]
            ),
            &alice,
        )
        .await;
    assert_eq!(filtered["runs"], json!([page["runs"][0]]));
    let sparse = h
        .json(
            &format!("{RUNS}?limit=2&workflow=.github%2Fworkflows%2Fmissing.yml"),
            &alice,
        )
        .await;
    assert_eq!(sparse["runs"], json!([]));
    assert_eq!(sparse["next"], third);
    let previous = h
        .json(
            &format!("{RUNS}?before={}", page["next"].as_str().unwrap()),
            &alice,
        )
        .await;
    assert_eq!(previous["runs"].as_array().unwrap().len(), 3);
    assert_eq!(previous["runs"][0]["id"], second);
    assert_eq!(previous["runs"][1]["id"], other);
    assert_eq!(previous["runs"][1]["status"], "cancelled");
    assert_eq!(previous["runs"][2]["id"], key);
    assert!(previous["next"].is_null());
    assert_eq!(
        cell.client
            .query::<super::queue::History>(
                repo.id,
                None,
                super::queue::History {
                    repository: repo.id,
                    epoch: repo.ownership_epoch + 1,
                    before: None,
                    workflow: None,
                    event: None,
                    status: None,
                    branch: None,
                    q: None,
                    limit: 20
                }
            )
            .await
            .unwrap()
            .output
            .0,
        json!({"runs":[],"next":null})
    );
    assert_eq!(cancel(id).await, StatusCode::NO_CONTENT);
    assert_eq!(observe(&third).await["status"], "queued");
    std::fs::write(
        workflows.join("ci.yml"),
        r#"on: workflow_dispatch
jobs:
  build:
    concurrency: one-build
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
        with: {path: packages/web, persist-credentials: false}
  publish:
    needs: build
    uses: ./.github/workflows/report.yaml
  release:
    needs: publish
    if: true
    runs-on: ubuntu-latest
    steps: [{run: echo release}]
"#,
    )
    .unwrap();
    let revision = push().await;
    let submit_build = async || {
        let response = dispatch(
            json!({"submission_id":uuid::Uuid::now_v7(), "expected_commit":revision,"inputs":{}}),
        )
        .await;
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        response.json::<Value>().await.unwrap()["run"]["key"]["run"].clone()
    };
    let displaced = submit_build().await;
    let replacement = submit_build().await;
    wait_finished(&displaced).await;
    let ended = observe(&displaced).await;
    assert_eq!(ended["status"], "cancelled");
    assert_eq!(ended["jobs"][0]["state"], "cancelled");
    assert_eq!(ended["jobs"][0]["superseded_by"], replacement);
    assert_eq!(ended["jobs"][1]["state"], "skipped");
    assert_eq!(ended["jobs"][2]["state"], "skipped");
    assert_eq!(observe(&replacement).await["status"], "queued");
    std::fs::write(workflows.join("ci.yml"), "on: push").unwrap();
    // Pause after selecting a valid workflow. The ref must still point at
    // that capture when the submission is committed under publication leases.
    let next = {
        let (resume, attempt) = pause_capture(
            json!({"submission_id":uuid::Uuid::now_v7(), "expected_commit":revision,"inputs":{}}),
        )
        .await;
        let moved = push().await;
        resume.send(()).unwrap();
        assert_eq!(attempt.await.status(), StatusCode::CONFLICT);
        moved
    };
    assert_eq!(observe(&replacement).await["status"], "queued");
    let event = uuid::Uuid::parse_str(body["submission_id"].as_str().unwrap()).unwrap();
    let retained = crate::git::receive::ActionSource::capture(&repo, event, &commit).unwrap();
    assert_eq!(
        retained.receipt(&repo).await.unwrap().unwrap(),
        accepted["run"]["source_transaction"]
    );
    let source = |event: &Value| {
        crate::git::actions_root(
            serde_json::from_value(event.clone()).unwrap(),
            crate::git::ACTIONS_SOURCE,
        )
    };
    let root = source(&body["submission_id"]);
    // The Repository Cell ends the retention of a source on its own. Without a
    // worker the private ref stays.
    let expired = async |id: &Value| {
        let wait = async {
            while observe(id).await["source"] != "expired" {
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(30), wait)
            .await
            .unwrap();
    };
    expired(&accepted["run"]["key"]["run"]).await;
    expired(id).await;
    assert_eq!(observe(&third).await["source"], "retained");
    let view = repo.open_view().await.unwrap();
    assert_eq!(view.refs().get(&root), Some(&commit));
    let rerun_path = format!("{detail}/rerun");
    let rerun = async || {
        h.write(
            Method::POST,
            &rerun_path,
            &alice,
            json!({"submission_id":uuid::Uuid::now_v7(),"expected_attempt":1}),
        )
        .await
        .status()
    };
    assert_eq!(rerun().await, StatusCode::CONFLICT);
    assert_eq!(
        dispatch(body.clone()).await.json::<Value>().await.unwrap(),
        accepted
    );
    let mut stale = body.clone();
    stale["submission_id"] = json!(uuid::Uuid::now_v7());
    assert_eq!(dispatch(stale).await.status(), StatusCode::CONFLICT);
    let mut changed = body.clone();
    changed["expected_commit"] = json!(next);
    assert_eq!(dispatch(changed).await.status(), StatusCode::CONFLICT);
    // Lose the first request for each private ref. The next durable wake must
    // repeat it without another request of a user.
    let mut lost = Vec::new();
    let mut removal = async |root: String| {
        use crate::cells::repository::actions::push::Work;
        let wait = async {
            loop {
                if let Work::RemoveRoot(unused) = work.recv().await.unwrap() {
                    if lost.contains(&unused.line) && unused.root.name == root {
                        return Work::RemoveRoot(unused);
                    }
                    lost.push(unused.line);
                }
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(60), wait)
            .await
            .unwrap()
    };
    h.server.finish_maintenance().await.unwrap();
    let repeated = removal(root.clone()).await;
    let (sender, receiver) = tokio::sync::mpsc::channel(1);
    sender.send(repeated).await.unwrap();
    drop(sender);
    let calls = || std::mem::take(&mut *origin.requests.lock().unwrap());
    calls();
    crate::server::management::action_sources::run(h.server.clone(), receiver)
        .await
        .unwrap();
    let cleanup = calls();
    eprintln!("private ref removal {cleanup:?}");
    assert!(
        cleanup.gets + cleanup.heads <= 192
            && cleanup.puts <= 64
            && cleanup.lists <= 8
            && cleanup.deletes <= 24
    );
    assert!(cleanup.read_bytes <= 4 * 1024 * 1024 && cleanup.written_bytes <= 1024 * 1024);
    let view = repo.open_view().await.unwrap();
    assert!(!view.refs().contains_key(&root));
    assert!(view.refs().contains_key(&source(&skipped["run"]["event"])));
    // The queued runs keep their commits. All other private refs go.
    let worker = tokio::spawn(crate::server::management::action_sources::run(
        h.server.clone(),
        work,
    ));
    let mut queued = [commit.clone(), revision.clone()];
    queued.sort();
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        while kept_commits(&repo).await != queued {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
    })
    .await
    .unwrap();
    let mut members = h.server.repositories.values()[0].config.members.clone();
    members[0].access = crate::RepositoryAccess::Read;
    members[1].access = crate::RepositoryAccess::Admin;
    h.server
        .catalog()
        .unwrap()
        .set_members("team", "private", members, true)
        .await
        .unwrap();
    assert_eq!(dispatch(body).await.status(), StatusCode::FORBIDDEN);
    assert_eq!(rerun().await, StatusCode::FORBIDDEN);
    assert_eq!(cancel(&third).await, StatusCode::FORBIDDEN);
    assert_eq!(observe(&third).await["status"], "queued");
    h.server.cancellation.cancel();
    worker.await.unwrap().unwrap();
    h.close().await;
    for claim in repo
        .store
        .list_prefix(&repo.layout.read_retention_prefix())
        .await
        .unwrap()
    {
        if claim.location.as_ref().ends_with("/claim") {
            assert!(
                crab_coordination::read_retention::load_read_retention_root(
                    repo.store.inner(),
                    &claim.location
                )
                .await
                .unwrap()
                .is_none()
            );
        }
    }
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the dedicated runsc host and offline images from tests/actions"]
async fn artifact_moves_between_isolated_jobs_and_downloads_as_an_authorized_zip() {
    exercise_artifact_transfer(
        include_str!("../../tests/actions/artifacts.yml"),
        |_| "bundle".into(),
        &["artifact"],
    )
    .await;
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the dedicated runsc host and offline images from tests/actions"]
async fn artifact_context_uses_the_admitted_attempt_and_fresh_runner_temp() {
    exercise_artifact_transfer(
        include_str!("../../tests/actions/artifact-context.yml"),
        |id| format!("bundle-{}-1", id.as_u128()),
        &["artifact"],
    )
    .await;
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the dedicated runsc host and offline images from tests/actions"]
async fn signed_rerun_checks_out_retained_commit_and_keeps_attempt_artifacts_separate() {
    exercise_artifact_transfer(
        include_str!("../../tests/actions/artifact-rerun.yml"),
        |_| "bundle".into(),
        &["captured-1", "captured-2"],
    )
    .await;
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the dedicated runsc host and offline images from tests/actions"]
async fn cache_saves_after_success_and_restores_across_jobs_and_attempts() {
    exercise_artifact_transfer(
        include_str!("../../tests/actions/cache.yml"),
        |_| "bundle".into(),
        &["artifact", "artifact"],
    )
    .await;
}

// The HTTP harness leaves the receiver available for lost-delivery tests.
// Ordinary execution needs the same workers as a serving node.
fn start_output_worker(h: &mut Harness) -> tokio::task::JoinHandle<crate::Result<()>> {
    use crate::server::management::action_sources::{report, run};

    let server = h.server.clone();
    let work = run(server.clone(), h.source_work.take().unwrap());
    tokio::spawn(async move { tokio::try_join!(work, report(server)).map(|_| ()) })
}

async fn close_with_worker(h: Harness, worker: tokio::task::JoinHandle<crate::Result<()>>) {
    h.server.cancellation.cancel();
    let result = worker.await;
    h.close().await;
    result.unwrap().unwrap();
}

#[cfg(target_os = "linux")]
async fn exercise_artifact_transfer(
    source: &str,
    expected: fn(uuid::Uuid) -> String,
    notes: &[&str],
) {
    use crate::tests::actions::{image, signed};
    use ed25519_dalek::SigningKey;
    use sha2::{Digest, Sha256};
    use std::{
        io::{Cursor, Read},
        time::Duration,
    };
    crate::tests::server::init_test_tracing();
    let plan = crate::actions::plan::fixture(source).unwrap();
    assert!(plan.supports_executor());
    let checkout = tempfile::tempdir().unwrap();
    let path = checkout.path();
    git::success(
        path,
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    std::fs::create_dir_all(path.join(".github/workflows")).unwrap();
    std::fs::write(path.join(".github/workflows/ci.yml"), source).unwrap();
    if notes.len() > 1 {
        std::fs::write(path.join("message"), "captured").unwrap();
    }
    git::success(path, &["add", "."]).await;
    git::success(path, &["commit", "-m", "build"]).await;
    let commit = git::success(path, &["rev-parse", "HEAD"]).await;
    let reviewed = commit.clone();
    let keys = tempfile::tempdir().unwrap();
    let dir = keys.path().to_owned();
    let origin = std::sync::Arc::new(crate::tests::auth_state::DelayedAuth::default());
    let mut h=Harness::with_executor(crab_storage::Store::new(origin.clone()),move |repo,epoch|{
        let issuer=SigningKey::from_bytes(&rand::random());
        let key=SigningKey::from_bytes(&rand::random());
        signed(&dir,&issuer,&key,[json!({
            "repository":repo,"owner_epoch":epoch,"commit":reviewed,"plan_digest":plan.digest().unwrap(),
            "image":image("crab-runsc-probe"),"fence_image":image("crab-probe-fence"),
            "expires_ms":crate::cells::unix_now_ms().unwrap()+420_000
        })])
    }).await;
    let worker = start_output_worker(&mut h);
    let alice = h.login().await;
    let token = enable_pushes(&h, &alice).await;
    let remote = format!("{}/git/team/private.git", h.origin);
    assert!(git::with_http_token(path, &token, &["push", &remote, "main"]).await);
    let accepted = h
        .write(
            Method::POST,
            &format!("{ROUTE}/ci.yml/dispatch"),
            &alice,
            json!({"submission_id":uuid::Uuid::now_v7(),"expected_commit":commit}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let id = accepted["run"]["key"]["run"].as_str().unwrap();
    let detail = format!("{RUNS}/{id}");
    assert_eq!(accepted["execution_enabled"], true);
    let requests = || std::mem::take(&mut *origin.requests.lock().unwrap());
    let mut records = Vec::new();
    let mut logs = Vec::new();
    for attempt in 1..=notes.len() {
        if attempt > 1 {
            // Never let a rerun succeed by fetching the new tip or reusing
            // the previous workspace. Both attempts export the same name.
            std::fs::write(path.join("message"), "moved").unwrap();
            git::success(path, &["commit", "-am", "move main"]).await;
            assert!(git::with_http_token(path, &token, &["push", &remote, "main"]).await);
            let request =
                json!({"submission_id":uuid::Uuid::now_v7(),"expected_attempt":attempt-1});
            let url = format!("{detail}/rerun");
            let again = async || {
                h.write(Method::POST, &url, &alice, request.clone())
                    .await
                    .error_for_status()
                    .unwrap()
                    .json::<Value>()
                    .await
                    .unwrap()
            };
            let next = again().await;
            assert_eq!(next["execution_enabled"], true);
            assert_eq!(next["run"]["key"]["attempt"], attempt);
            assert_eq!(next["run"]["key"]["run"], id);
            assert_eq!(next["run"]["commit"], commit);
            assert_eq!(next["run"]["plan_digest"], accepted["run"]["plan_digest"]);
            assert_eq!(again().await, next);
        }
        let result = tokio::time::timeout(Duration::from_secs(360), async {
            loop {
                let view = h.json(&detail, &alice).await;
                if view["executor_jobs"] == json!([]) && view["status"] != "queued" {
                    break view;
                }
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        })
        .await;
        let view = match result {
            Ok(view) if view["status"] == "success" => view,
            other => {
                close_with_worker(h, worker).await;
                panic!(
                    "artifact attempt {attempt} failed: {:?}",
                    other.map(|v| v["status"].clone())
                );
            }
        };
        assert_eq!(view["run"]["key"]["attempt"], attempt);
        assert_eq!(view["run"]["commit"], commit);
        assert_eq!(
            view["run"]["source_expires_ms"],
            accepted["run"]["source_expires_ms"]
        );
        assert_eq!(view["artifacts"].as_array().unwrap().len(), 1);
        let record = &view["artifacts"][0];
        assert_eq!(record["name"], expected(id.parse().unwrap()));
        records.push(record.clone());
        for job in view["jobs"].as_array().unwrap() {
            let id = job["id"].as_str().unwrap();
            let encoded: String = url::form_urlencoded::byte_serialize(id.as_bytes()).collect();
            logs.push(format!("{detail}/jobs/{encoded}/logs?attempt={attempt}"));
        }
    }
    // Archived attempts keep their own alarms. Deleting log pages must
    // leave both attempts' longer-lived artifacts available for download.
    assert_eq!(logs.len(), notes.len() * 2);
    let purged = tokio::time::timeout(Duration::from_secs(45), async {
        for url in logs {
            loop {
                let receipt = h.json(&url, &alice).await;
                if receipt["purged"] == true {
                    assert_eq!(receipt["expired"], true);
                    assert!(receipt["pages"].as_u64().unwrap() > 0);
                    break;
                }
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        }
    })
    .await;
    if purged.is_err() {
        close_with_worker(h, worker).await;
        panic!("artifact job log cleanup timed out");
    }
    // Download only after the final success so stale URLs, namespace reuse
    // and overwrite of a prior attempt are observable through HTTP.
    for (i, (record, expected_note)) in records.iter().zip(notes).enumerate() {
        let attempt = i + 1;
        let base = format!(
            "{}{detail}/artifacts/{}",
            h.origin,
            record["id"].as_str().unwrap()
        );
        let url = if notes.len() == 1 {
            base
        } else {
            let wrong = if attempt == 1 { 2 } else { 1 };
            requests();
            let rejected = h
                .http
                .get(format!("{base}?attempt={wrong}"))
                .header(header::COOKIE, &alice)
                .send()
                .await
                .unwrap();
            assert_eq!(rejected.status(), StatusCode::NOT_FOUND);
            assert!(requests().read_bytes < 300_000);
            let archived = h.json(&format!("{detail}?attempt={attempt}"), &alice).await;
            assert_eq!(archived["artifacts"][0], *record);
            format!("{base}?attempt={attempt}")
        };
        requests();
        let denied = h.http.get(&url).send().await.unwrap();
        assert!(!denied.status().is_success());
        assert!(requests().read_bytes < 300_000);
        let response = h
            .http
            .get(&url)
            .header(header::COOKIE, &alice)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/zip");
        let body = response.bytes().await.unwrap();
        let costs = requests();
        eprintln!("Actions artifact HTTP download {costs:?}");
        assert_eq!(record["sha256"], format!("{:x}", Sha256::digest(&body)));
        assert_eq!(record["bytes"], body.len());
        let mut archive = zip::ZipArchive::new(Cursor::new(body)).unwrap();
        assert_eq!(archive.len(), 2);
        let mut note = String::new();
        archive
            .by_name("sub/note")
            .unwrap()
            .read_to_string(&mut note)
            .unwrap();
        assert_eq!(note, *expected_note);
        let mut data = Vec::new();
        archive
            .by_name("data")
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        assert_eq!(data, vec![0u8; 300_000]);
        assert!(costs.read_bytes >= 300_000 && costs.read_bytes < 600_000);
    }
    close_with_worker(h, worker).await;
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the dedicated runsc host and offline images from tests/actions"]
async fn signed_http_dispatch_checks_out_the_pushed_commit_and_runs_node() {
    signed_checkout(false).await;
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the dedicated runsc host and offline images from tests/actions"]
async fn signed_http_dispatch_streams_a_large_checkout() {
    signed_checkout(true).await;
}

#[cfg(target_os = "linux")]
async fn signed_checkout(large: bool) {
    use crate::tests::actions::{image, signed};
    use ed25519_dalek::SigningKey;
    use std::time::Duration;

    crate::tests::server::init_test_tracing();
    let (payload_bytes, text_bytes, files, timeout) = if large {
        (9 * 1024 * 1024, 13 * 1024 * 1024, 2500, 360)
    } else {
        (768 * 1024, 2 * 1024 * 1024, 324, 200)
    };
    let source = r#"on: workflow_dispatch
permissions: {contents: read}
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
        id: source
      - uses: actions/setup-node@v4
        with: {node-version: 22}
      - id: record
        run: |
          test "$(git rev-parse HEAD)" = "${{ steps.source.outputs.commit }}"
          test "$(cat message)" = captured
          test "$(wc -c < payload)" -eq PAYLOAD_BYTES
          test "$(wc -c < compressible)" -eq TEXT_BYTES
          test "$(git ls-files | wc -l)" -eq FILES
          test ! -e "$TMPDIR/source.pack"
          test "$(git rev-parse --is-shallow-repository)" = true
          test "$(cat src/sample-320)" = 320
          for i in {1..512}; do echo private; done
          printf "build ready\n"
          printf "hidden"; printf " diagnostic\n"
          printf "private error\n" >&2
          head -c 2097152 /dev/zero >&2
          sleep 65
          node -e 'if (process.versions.node.split(".")[0] !== "22") process.exit(1)'
          echo built > build.txt
          echo target=bin >> "$GITHUB_OUTPUT"
          echo FLAG=ok >> "$GITHUB_ENV"
      - if: false
        id: skipped
        run: exit 1
      - run: |
          test "$(cat build.txt)" = built
          test -n "${{ hashFiles('build.txt') }}"
          test "${{ steps.record.outputs.target }}" = bin
          test "${{ steps.skipped.conclusion }}" = skipped
          test "$FLAG" = ok
"#
    .replace("PAYLOAD_BYTES", &payload_bytes.to_string())
    .replace("TEXT_BYTES", &text_bytes.to_string())
    .replace("FILES", &files.to_string());
    let checkout = tempfile::tempdir().unwrap();
    let path = checkout.path();
    git::success(
        path,
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    std::fs::create_dir_all(path.join(".github/workflows")).unwrap();
    std::fs::write(path.join(".github/workflows/ci.yml"), &source).unwrap();
    std::fs::write(path.join("message"), "captured").unwrap();
    // Incompressible data is larger than one message to a sandbox.
    let mut payload = vec![0; payload_bytes];
    rand::RngCore::fill_bytes(&mut rand::rng(), &mut payload);
    std::fs::write(path.join("payload"), payload).unwrap();
    std::fs::write(path.join("compressible"), vec![0; text_bytes]).unwrap();
    std::fs::create_dir(path.join("src")).unwrap();
    for i in 1..=320 {
        std::fs::write(path.join(format!("src/sample-{i}")), i.to_string()).unwrap();
    }
    if large {
        for i in 0..136 {
            let dir = path.join(format!("src/dir-{i}"));
            std::fs::create_dir(&dir).unwrap();
            for j in 0..16 {
                std::fs::write(dir.join(format!("file-{j}")), format!("{i}/{j}")).unwrap();
            }
        }
    }
    git::success(path, &["add", "."]).await;
    git::success(path, &["commit", "-m", "approved"]).await;
    let commit = git::success(path, &["rev-parse", "HEAD"]).await;
    let plan = crate::actions::plan::fixture(&source).unwrap();
    let keys = tempfile::tempdir().unwrap();
    let dir = keys.path().to_owned();
    let reviewed = commit.clone();
    let origin = std::sync::Arc::new(crate::tests::auth_state::DelayedAuth::default());
    let store = crab_storage::Store::new(origin.clone());
    let mut h = Harness::with_executor(store, move |repo, epoch| {
        let issuer = SigningKey::from_bytes(&rand::random());
        let key = SigningKey::from_bytes(&rand::random());
        signed(&dir,&issuer,&key,[json!({
            "repository":repo,"owner_epoch":epoch,"commit":reviewed,"plan_digest":plan.digest().unwrap(),
            "image":image("crab-runsc-probe"),"fence_image":image("crab-probe-fence"),
            "log_lines":["build ready"],"expires_ms":crate::cells::unix_now_ms().unwrap()+(timeout as i64 + 40)*1000
        })])
    }).await;
    let worker = start_output_worker(&mut h);
    let alice = h.login().await;
    let token = enable_pushes(&h, &alice).await;
    let remote = format!("{}/git/team/private.git", h.origin);
    let push = async || git::with_http_token(path, &token, &["push", &remote, "main"]).await;
    assert!(push().await);
    let body = json!({"submission_id":uuid::Uuid::now_v7(),"expected_commit":commit});
    let dispatch = async || {
        h.write(
            Method::POST,
            &format!("{ROUTE}/ci.yml/dispatch"),
            &alice,
            body.clone(),
        )
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()
    };
    // Include dispatch, branch movement, replay and polling so every Git
    // request made by the live executor counts against the same budget.
    let calls = || std::mem::take(&mut *origin.requests.lock().unwrap());
    calls();
    let accepted = dispatch().await;
    assert_eq!(accepted["execution_enabled"], true);
    std::fs::write(path.join("message"), "moved").unwrap();
    git::success(path, &["commit", "-am", "move main"]).await;
    assert!(push().await);
    assert_eq!(dispatch().await, accepted);
    let id = accepted["run"]["key"]["run"].as_str().unwrap();
    let detail = format!("/api/repos/team/private/actions/runs/{id}");
    let mut claimed = false;
    let mut live = None;
    let result = tokio::time::timeout(Duration::from_secs(timeout), async {
        loop {
            let view = h.json(&detail, &alice).await;
            claimed |= view["executor_jobs"]
                .as_array()
                .is_some_and(|jobs| !jobs.is_empty());
            if view["executor_jobs"] == json!([]) && view["status"] != "queued" {
                break view;
            }
            if claimed
                && live.is_none()
                && let Some(job) = view["jobs"][0]["id"].as_str()
            {
                let encoded: String =
                    url::form_urlencoded::byte_serialize(job.as_bytes()).collect();
                let response = h
                    .http
                    .get(format!("{}{detail}/jobs/{encoded}/logs?cursor=2", h.origin))
                    .header(header::COOKIE, &alice)
                    .send()
                    .await
                    .unwrap();
                if response.status() == StatusCode::OK {
                    let page: Value = response.json().await.unwrap();
                    if page["step"]["partial"] == true && page["complete"] == false {
                        live = Some(page);
                    }
                } else {
                    assert_eq!(response.status(), StatusCode::NOT_FOUND);
                }
            }
            // The dispatch alarm normally runs every three seconds. Avoid
            // repeated repository reads between ticks during a long step.
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    })
    .await;
    let view = match result {
        Ok(view) if view["status"] == "success" => view,
        other => {
            close_with_worker(h, worker).await;
            panic!(
                "dispatch did not succeed: {:?}",
                other.map(|view| view["status"].clone())
            );
        }
    };
    let job = view["jobs"][0]["id"].as_str().unwrap();
    let encoded: String = url::form_urlencoded::byte_serialize(job.as_bytes()).collect();
    let logs = format!("{detail}/jobs/{encoded}/logs");
    let page = h.json(&format!("{logs}?cursor=4"), &alice).await;
    let end = h.json(&format!("{logs}?cursor=6"), &alice).await;
    let repeated = h.json(&format!("{logs}?cursor=4"), &alice).await;
    let expired = tokio::time::timeout(Duration::from_secs(45), async {
        loop {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let value = h.json(&logs, &alice).await;
            if value["purged"] == true {
                break value;
            }
        }
    })
    .await;
    let history = h.json(RUNS, &alice).await;
    assert_eq!(history["runs"].as_array().unwrap().len(), 1);
    assert_eq!(history["runs"][0]["status"], "success");
    let retained = h.json(&detail, &alice).await;
    close_with_worker(h, worker).await;
    let costs = calls();
    eprintln!("Actions HTTP to sandbox including branch push {costs:?}");
    assert!(claimed);
    let live = live.unwrap();
    assert_eq!(
        live["step"]["stdout"]["lines"],
        json!(vec!["[redacted]"; 256])
    );
    assert_eq!(live["step"]["index"], 2);
    let expired = expired.unwrap();
    assert_eq!(expired["expired"], true);
    assert_eq!(expired["sha256"], page["sha256"]);
    assert_eq!(expired["pages"], end["next"]);
    assert!(costs.deletes as u64 >= expired["pages"].as_u64().unwrap());
    assert!(expired.get("step").is_none());
    assert_eq!(retained["status"], "success");
    assert_eq!(page["job"], job);
    assert_eq!(page, repeated);
    assert_eq!(
        page["step"]["stdout"]["lines"],
        json!(["build ready", "[redacted]"])
    );
    assert_eq!(
        page["step"]["stderr"]["lines"],
        json!(["[redacted]", "[redacted]"])
    );
    assert_eq!(page["step"]["stderr"]["bytes"], 2097152 + 14);
    assert_eq!(page["step"]["part"], 2);
    assert_eq!(page["next"], 5);
    assert_eq!(page["complete"], true);
    assert_eq!(page["eof"], false);
    assert_eq!(page["sha256"], end["sha256"]);
    assert_eq!(end["eof"], true);
    assert_eq!(view["jobs"][0]["state"], "success");
    assert_eq!(view["run"]["commit"], commit);
    // The host builds one pack, so more files add bytes but no requests.
    let read = if large { 24 } else { 4 } * 1024 * 1024;
    assert!(costs.gets + costs.heads <= 768 && costs.lists <= 64);
    assert!(costs.puts <= 192 && costs.deletes <= 32);
    assert!(costs.read_bytes <= read && costs.written_bytes <= 1024 * 1024);
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the dedicated runsc host and offline images from tests/actions"]
async fn base_push_runs_its_own_plan_and_refreshes_the_open_pull_request() {
    use crate::actions::plan::{Event, fixture_event};
    use crate::tests::actions::{image, signed};
    use ed25519_dalek::SigningKey;
    use std::time::Duration;

    let source = r#"on: [push, pull_request]
permissions: {}
jobs:
  ci:
    runs-on: ubuntu-latest
    steps:
      - run: echo "${{ github.event_name }}"
"#;
    let digest = |event| fixture_event(source, event).unwrap().digest().unwrap();
    let push = digest(Event::Push {
        branch: "main".into(),
        changed_paths: None,
    });
    let pull = digest(Event::PullRequest {
        base: "main".into(),
        activity: "opened".into(),
        changed_paths: None,
    });
    assert_ne!(push, pull);
    let keys = tempfile::tempdir().unwrap();
    let dir = keys.path().to_owned();
    let origin = std::sync::Arc::new(crate::tests::auth_state::DelayedAuth::default());
    let store = crab_storage::Store::new(origin.clone());
    let mut h = Harness::with_executor(store, move |repo, epoch| {
        let issuer = SigningKey::from_bytes(&rand::random());
        let key = SigningKey::from_bytes(&rand::random());
        signed(&dir, &issuer, &key, [json!({
            "repository":repo, "owner_epoch":epoch, "plan_digest":pull,
            "trusted_branch":{"reference":"refs/heads/main", "path":".github/workflows/ci.yml",
                "on_push":true, "push_plan_digest":push, "on_pull_request":true, "include_updates":true},
            "image":image("crab-runsc-probe"), "fence_image":image("crab-probe-fence"),
            "log_lines":["push","pull_request"], "expires_ms":crate::cells::unix_now_ms().unwrap()+420_000
        })])
    }).await;
    let worker = start_output_worker(&mut h);
    let alice = h.login().await;
    let token = enable_pushes(&h, &alice).await;
    let remote = format!("{}/git/team/private.git", h.origin);
    let checkout = tempfile::tempdir().unwrap();
    let path = checkout.path();
    git::success(
        path,
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    let file = path.join(".github/workflows/ci.yml");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, source).unwrap();
    let publish = async |branch: &str, name: &str| {
        std::fs::write(path.join(name), name).unwrap();
        git::success(path, &["add", "."]).await;
        git::success(path, &["commit", "-m", name]).await;
        assert!(git::with_http_token(path, &token, &["push", &remote, branch]).await);
        git::success(path, &["rev-parse", "HEAD"]).await
    };
    let verify = async |oid: &str, version: u64, trigger: &str, base: &str, count: usize| {
        let runs = tokio::time::timeout(Duration::from_secs(90), async {
            loop {
                let history = h.json(RUNS, &alice).await;
                if history["runs"].as_array().unwrap().len() >= count {
                    return history;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        })
        .await
        .unwrap();
        let checks = format!("/api/repos/team/private/commits/{oid}/check-runs");
        let check = completed_push_check(&h, &alice, &checks, version).await;
        let id = check["actions_run_id"].as_str().unwrap();
        let rows = runs["runs"].as_array().unwrap();
        assert_eq!(rows.len(), count);
        assert!(
            rows.iter()
                .any(|r| r["id"] == id && r["trigger"] == trigger)
        );
        let detail = format!("{RUNS}/{id}");
        let view = h.json(&detail, &alice).await;
        let run = &view["run"];
        if trigger == "push" {
            assert_eq!(run["commit"], oid);
            assert_eq!(run["reference"], "refs/heads/main");
        } else {
            assert_eq!(run["pull"]["base_oid"], base);
            assert_eq!(run["pull"]["head_oid"], oid);
        }
        let logs = h
            .json(&format!("{detail}/jobs/ci%5B0%5D/logs?cursor=0"), &alice)
            .await;
        assert_eq!(logs["step"]["stdout"]["lines"], json!([trigger]));
        run["workflow"].clone()
    };
    let _ = std::mem::take(&mut *origin.requests.lock().unwrap());
    let base = publish("main", "base").await;
    let workflow = verify(&base, 3, "push", &base, 1).await;
    git::success(path, &["switch", "-c", "feature"]).await;
    let head = publish("feature", "proposal").await;
    h.write(
        Method::POST,
        "/api/repos/team/private/pulls",
        &alice,
        json!({
            "request_id":uuid::Uuid::now_v7(), "title":"Test", "body":"",
            "base_ref":"refs/heads/main", "head_ref":"refs/heads/feature"
        }),
    )
    .await
    .error_for_status()
    .unwrap();
    assert_eq!(verify(&head, 3, "pull_request", &base, 2).await, workflow);
    // Changing visibility grants no new execution rights. The same signed
    // scope must still cover the push and refresh this same-repository PR.
    let repo = h.server.repositories.values()[0].clone();
    h.publish(repo.id).await;
    assert!(
        crate::actions::imports::is_public(&h.server, &repo)
            .await
            .unwrap()
    );
    git::success(path, &["switch", "main"]).await;
    let next = publish("main", "update").await;
    assert_eq!(verify(&next, 3, "push", &next, 4).await, workflow);
    assert_eq!(verify(&head, 6, "pull_request", &next, 4).await, workflow);
    close_with_worker(h, worker).await;
    let costs = std::mem::take(&mut *origin.requests.lock().unwrap());
    eprintln!("Actions combined events trial {costs:?}");
    assert!(
        costs.gets + costs.heads <= 8192
            && costs.lists <= 512
            && costs.puts <= 2048
            && costs.deletes <= 768
    );
    assert!(costs.read_bytes <= 64 * 1024 * 1024 && costs.written_bytes <= 16 * 1024 * 1024);
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the dedicated runsc host and offline images from tests/actions"]
async fn pull_open_runs_only_the_approved_two_parent_merge() {
    use crate::cells::repository::actions::push::Work;
    use crate::tests::actions::{image, signed};
    use ed25519_dalek::SigningKey;
    use std::time::Duration;

    crate::tests::server::init_test_tracing();
    let source = r#"on: {pull_request: {branches: [main], types: [opened, reopened, synchronize], paths: [proposal]}}
permissions: {contents: read}
jobs:
  verify:
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@v4
        id: source
      - run: |
          set -e
          test "$(git rev-parse HEAD)" = "${{ github.sha }}"
          test "${{ github.ref }}" = "refs/pull/5/merge"
          echo "${{ github.event.action }}"
          test "${{ github.sha }}" = "${{ steps.source.outputs.commit }}"
          git cat-file -p HEAD | {
            read -r tree
            read -r base
            read -r head
            test "$base" = "parent ${{ github.event.pull_request.base.sha }}"
            test "$head" = "parent ${{ github.event.pull_request.head.sha }}"
          }
          test "$(cat target)" = "base"
          test "$(cat proposal)" = "head"
          echo verified
"#;
    let plan = crate::actions::plan::fixture_event(
        source,
        crate::actions::plan::Event::PullRequest {
            base: "main".into(),
            activity: "opened".into(),
            changed_paths: Some(vec!["proposal".into()]),
        },
    )
    .unwrap();
    let keys = tempfile::tempdir().unwrap();
    let dir = keys.path().to_owned();
    let origin = std::sync::Arc::new(crate::tests::auth_state::DelayedAuth::default());
    let store = crab_storage::Store::new(origin.clone());
    let mut h = Harness::with_executor(store, move |repo,epoch|{
        let issuer = SigningKey::from_bytes(&rand::random());
        let key = SigningKey::from_bytes(&rand::random());
        signed(&dir,&issuer,&key,[json!({
            "repository":repo,"owner_epoch":epoch,
            "trusted_branch":{"reference":"refs/heads/main","path":".github/workflows/ci.yml","on_pull_request":true,"include_updates":true},
            "plan_digest":plan.digest().unwrap(),
            "image":image("crab-runsc-probe"),"fence_image":image("crab-probe-fence"),
            "log_lines":["verified","opened","synchronize","reopened"],"expires_ms":crate::cells::unix_now_ms().unwrap()+420_000
        })])
    }).await;
    let alice = h.login().await;
    let token = enable_pushes(&h, &alice).await;
    let remote = format!("{}/git/team/private.git", h.origin);
    let checkout = tempfile::tempdir().unwrap();
    let path = checkout.path();
    let repo = h.server.repositories.values()[0].clone();
    let mut work = h.source_work.take().unwrap();
    let _ = std::mem::take(&mut *origin.requests.lock().unwrap());
    git::success(
        path,
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    let file = path.join(".github/workflows/ci.yml");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, source).unwrap();
    let commit = async |name: &str| {
        git::success(path, &["add", "."]).await;
        git::success(path, &["commit", "-m", name]).await;
        git::success(path, &["rev-parse", "HEAD"]).await
    };
    let root = commit("root").await;
    std::fs::write(path.join("target"), "base").unwrap();
    let base = commit("main").await;
    assert!(git::with_http_token(path, &token, &["push", &remote, "main"]).await);
    let open = async |branch: &str| {
        assert!(git::with_http_token(path, &token, &["push", &remote, branch]).await);
        let request = json!({"request_id":uuid::Uuid::now_v7(),"title":"Test proposal","body":"",
            "base_ref":"refs/heads/main","head_ref":format!("refs/heads/{branch}")});
        for _ in 0..2 {
            h.write(
                Method::POST,
                "/api/repos/team/private/pulls",
                &alice,
                request.clone(),
            )
            .await
            .error_for_status()
            .unwrap();
        }
    };
    let deliver = async |item: Work| {
        let (sender, receiver) = tokio::sync::mpsc::channel(1);
        sender.send(item).await.unwrap();
        drop(sender);
        crate::server::management::action_sources::run(h.server.clone(), receiver)
            .await
            .unwrap();
    };
    let mut receive = async || {
        let next = tokio::time::timeout(Duration::from_secs(20), work.recv());
        next.await.unwrap().unwrap()
    };
    let change_state = async |number: u64, version: u64, state: &str| {
        let url = format!("/api/repos/team/private/pulls/{number}");
        h.write(
            Method::PATCH,
            &url,
            &alice,
            json!({"version":version,"state":state}),
        )
        .await
        .error_for_status()
        .unwrap();
    };
    for (index, branch) in ["conflict", "changed", "ignored", "stale"]
        .into_iter()
        .enumerate()
    {
        git::success(path, &["switch", "-c", branch, &root]).await;
        let changed = if branch == "ignored" {
            "other"
        } else {
            "proposal"
        };
        std::fs::write(path.join(changed), "head").unwrap();
        if branch == "conflict" {
            std::fs::write(path.join("target"), "incompatible").unwrap();
        }
        if branch == "changed" {
            std::fs::write(&file, source.replace("echo verified", "exit 1")).unwrap();
        }
        commit(branch).await;
        open(branch).await;
        let next = receive().await;
        let Work::Pull(ref pending) = next else {
            panic!("missing pull work")
        };
        let binding = pending.binding.clone();
        if branch == "stale" {
            std::fs::write(path.join(changed), "advanced").unwrap();
            std::fs::write(&file, source.replace("echo verified", "exit 1")).unwrap();
            commit("advanced").await;
            assert!(git::with_http_token(path, &token, &["push", &remote, branch]).await);
        }
        deliver(next).await;
        if branch == "stale" {
            let newer = receive().await;
            assert!(matches!(&newer,Work::Pull(p) if p.origin.activity.name()=="synchronize"));
            deliver(newer).await;
        }
        // Planning needs the published merge. The next alarm removes a merge
        // that no run tests.
        if branch != "conflict" {
            let unused = receive().await;
            assert!(matches!(unused, Work::RemoveRoot(_)), "{branch}");
            deliver(unused).await;
        }
        change_state(index as u64 + 1, 1, "closed").await;
        let cell = crate::app::repository_cell(&h.server, &repo).unwrap();
        let remaining = crate::app::query_output(
            cell.client
                .query::<crate::cells::repository::actions::Submission>(repo.id, None, binding)
                .await,
        )
        .unwrap();
        assert!(remaining.is_none(), "reservation left for {branch}");
        assert_eq!(h.json(RUNS, &alice).await["runs"], json!([]), "{branch}");
        assert!(kept_commits(&repo).await.is_empty(), "{branch}");
    }
    git::success(path, &["switch", "-c", "feature", &root]).await;
    std::fs::write(path.join("proposal"), "head").unwrap();
    let head = commit("feature").await;
    open("feature").await;
    let Work::Pull(first) = receive().await else {
        panic!("missing pull work")
    };
    assert_eq!(first.origin.head_oid, head);
    assert_eq!(first.origin.base_oid, base);
    // Lose the worker after Git commit but before admission. Only the
    // scheduled alarm knows the prepared SHA. A late original hint must
    // neither start another run nor delete the admitted private root.
    let mut interrupted = first.clone();
    interrupted.interrupt_after_capture = true;
    deliver(Work::Pull(interrupted)).await;
    let captured = kept_commits(&repo).await;
    assert_eq!(captured.len(), 1);
    assert_eq!(h.json(RUNS, &alice).await["runs"], json!([]));
    let worker = tokio::spawn(crate::server::management::action_sources::run(
        h.server.clone(),
        work,
    ));
    let id = tokio::time::timeout(Duration::from_secs(105), async {
        loop {
            let page = h.json(RUNS, &alice).await;
            if let Some(id) = page["runs"][0]["id"].as_str() {
                assert_eq!(page["runs"][0]["trigger"], "pull_request");
                return id.to_owned();
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    })
    .await
    .unwrap();
    let detail = format!("{RUNS}/{id}");
    let execution = h.json(&detail, &alice).await;
    let run = &execution["run"];
    assert_eq!(run["commit"], captured[0]);
    assert_ne!(run["commit"], head);
    assert_ne!(run["commit"], base);
    assert_eq!(run["reference"], "refs/pull/5/merge");
    assert_eq!(run["pull"]["head_oid"], head);
    assert_eq!(run["pull"]["base_oid"], base);
    assert_eq!(execution["execution_enabled"], true);
    deliver(Work::Pull(first)).await;
    let checks = format!("/api/repos/team/private/commits/{head}/check-runs");
    let check = completed_push_check(&h, &alice, &checks, 3).await;
    assert_eq!(check["actions_run_id"], id);
    assert_eq!(check["head_sha"], head);
    let view = h.json(&detail, &alice).await;
    let job: String =
        url::form_urlencoded::byte_serialize(view["jobs"][0]["id"].as_str().unwrap().as_bytes())
            .collect();
    let log = h
        .json(&format!("{detail}/jobs/{job}/logs?cursor=1"), &alice)
        .await;
    assert_eq!(
        log["step"]["stdout"]["lines"],
        json!(["opened", "verified"])
    );
    // Git removes the private ref after the ended run gives up its source.
    tokio::time::timeout(Duration::from_secs(60), async {
        while h.json(&detail, &alice).await["source"] != "expired"
            || !kept_commits(&repo).await.is_empty()
        {
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        h.json(RUNS, &alice).await["runs"].as_array().unwrap().len(),
        1
    );
    let refs = repo.open_view().await.unwrap();
    assert_eq!(refs.refs()["refs/heads/main"], base);
    assert_eq!(refs.refs()["refs/heads/feature"], head);
    drop(refs);
    let costs = std::mem::take(&mut *origin.requests.lock().unwrap());
    eprintln!("Actions pull trial {costs:?}");
    assert!(
        costs.gets + costs.heads <= 6144
            && costs.lists <= 384
            && costs.puts <= 1536
            && costs.deletes <= 576
    );
    assert!(costs.read_bytes <= 64 * 1024 * 1024 && costs.written_bytes <= 16 * 1024 * 1024);

    let verify = async |head: &str, base: &str, activity: &str, count: usize, version: u64| {
        // Git and reopen acknowledge the reservation. The check appears
        // only when the asynchronous merge planner admits the run.
        let run_id = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let history = h.json(RUNS, &alice).await;
                let runs = history["runs"].as_array().unwrap();
                if runs.len() >= count {
                    assert_eq!(runs.len(), count);
                    return runs[0]["id"].clone();
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("missing {activity} run {count}"));
        let checks = format!("/api/repos/team/private/commits/{head}/check-runs");
        let check = completed_push_check(&h, &alice, &checks, version).await;
        assert_eq!(check["actions_run_id"], run_id);
        let id = check["actions_run_id"].as_str().unwrap();
        let detail = format!("{RUNS}/{id}");
        let execution = h.json(&detail, &alice).await;
        let run = &execution["run"];
        assert_eq!(run["pull"]["head_oid"], head);
        assert_eq!(run["pull"]["base_oid"], base);
        assert_eq!(run["reference"], "refs/pull/5/merge");
        let job: String = url::form_urlencoded::byte_serialize(
            execution["jobs"][0]["id"].as_str().unwrap().as_bytes(),
        )
        .collect();
        let log = h
            .json(&format!("{detail}/jobs/{job}/logs?cursor=1"), &alice)
            .await;
        assert_eq!(
            log["step"]["stdout"]["lines"],
            json!([activity, "verified"])
        );
        assert_eq!(
            h.json(RUNS, &alice).await["runs"].as_array().unwrap().len(),
            count
        );
        run.clone()
    };
    let push = async |branch: &str| {
        std::fs::write(path.join("additional"), uuid::Uuid::now_v7().to_string()).unwrap();
        let oid = commit(branch).await;
        assert!(git::with_http_token(path, &token, &["push", &remote, branch]).await);
        oid
    };
    let advanced = push("feature").await;
    verify(&advanced, &base, "synchronize", 2, 3).await;
    change_state(5, 1, "closed").await;
    let resumed = push("feature").await;
    change_state(5, 2, "open").await;
    verify(&resumed, &base, "reopened", 3, 3).await;
    git::success(path, &["switch", "main"]).await;
    std::fs::write(path.join("base-change"), "new").unwrap();
    let updated = commit("update base").await;
    assert!(git::with_http_token(path, &token, &["push", &remote, "main"]).await);
    let advisory = verify(&resumed, &updated, "synchronize", 4, 6).await;
    let updates = std::mem::take(&mut *origin.requests.lock().unwrap());
    eprintln!("Actions pull updates trial {updates:?}");
    assert!(
        updates.gets + updates.heads <= 6144
            && updates.lists <= 384
            && updates.puts <= 1536
            && updates.deletes <= 576
    );
    assert!(updates.read_bytes <= 64 * 1024 * 1024 && updates.written_bytes <= 16 * 1024 * 1024);

    let pull = "/api/repos/team/private/pulls/5";
    let listing = h.json(ROUTE, &alice).await;
    let workflow = &listing["pull_request_workflows"][0]["id"];
    assert!(workflow.is_string());
    assert_eq!(workflow, &advisory["workflow"]);
    let protect = async |ids: Value| {
        h.write(
            Method::PUT,
            "/api/repos/team/private/settings/branch-protections",
            &alice,
            json!({
                "expected_version":1,"rules":[{"branch":"main","required_workflows":ids}]
            }),
        )
        .await
    };
    assert_eq!(
        protect(json!([workflow, workflow])).await.status(),
        StatusCode::BAD_REQUEST
    );
    protect(json!([workflow])).await.error_for_status().unwrap();
    let merge = async |head: &str| {
        let detail = h.json(pull, &alice).await;
        h.write(Method::POST,&format!("{pull}/merge"),&alice,json!({
            "request_id":uuid::Uuid::now_v7(),"version":detail["version"],"method":"merge_commit","base_oid":updated,"head_oid":head,"message":"Merge tested proposal"
        })).await
    };
    // A new requirement fences the existing success and schedules a fresh
    // comparison without a browser, a new push or an external webhook.
    let before = h.json(pull, &alice).await;
    assert_eq!(before["merge_requirements"]["checks_satisfied"], false);
    let required = verify(&resumed, &updated, "synchronize", 5, 9).await;
    let detail = h.json(pull, &alice).await;
    let checks = &detail["merge_requirements"];
    assert_eq!(checks["checks_satisfied"], true, "{checks}");
    assert_eq!(checks["checks"][0]["workflow_id"], *workflow);
    assert_eq!(checks["checks"][0]["tested_sha"], required["commit"]);
    assert_eq!(
        checks["checks"][0]["actions_run_id"],
        required["key"]["run"]
    );
    // A writer's successful status with the exact same name cannot rescue
    // an edited workflow or reuse the previous proposed head.
    git::success(path, &["switch", "feature"]).await;
    std::fs::write(&file, source.replace("echo verified", "exit 1")).unwrap();
    let untrusted = push("feature").await;
    h.write(Method::POST,&format!("/api/repos/team/private/statuses/{untrusted}"),&alice,json!({
        "request_id":uuid::Uuid::now_v7(),"context":checks["checks"][0]["context"],"state":"success"
    })).await.error_for_status().unwrap();
    let blocked = merge(&untrusted).await;
    assert_eq!(blocked.status(), StatusCode::CONFLICT);
    assert_eq!(
        blocked.json::<Value>().await.unwrap()["error"]["code"],
        "merge_blocked"
    );
    assert_eq!(
        repo.open_view().await.unwrap().refs()["refs/heads/main"],
        updated
    );
    std::fs::write(&file, source).unwrap();
    let fixed = push("feature").await;
    verify(&fixed, &updated, "synchronize", 6, 3).await;
    let result = merge(&fixed)
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let published = repo.open_view().await.unwrap().refs()["refs/heads/main"].clone();
    assert_ne!(published, updated);
    assert_eq!(
        h.json(pull, &alice).await["merge"]["commit_oid"],
        published,
        "{result}"
    );
    h.server.cancellation.cancel();
    worker.await.unwrap().unwrap();
    h.close().await;
    let gate = std::mem::take(&mut *origin.requests.lock().unwrap());
    eprintln!("Actions required workflow trial {gate:?}");
    assert!(
        gate.gets + gate.heads <= 8192
            && gate.lists <= 512
            && gate.puts <= 1536
            && gate.deletes <= 576
    );
    assert!(gate.read_bytes <= 64 * 1024 * 1024 && gate.written_bytes <= 16 * 1024 * 1024);
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the dedicated runsc host and offline images from tests/actions"]
async fn trusted_branch_runs_two_commits_but_refuses_workflow_changes() {
    trusted_branch(None).await;
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the dedicated runsc host and offline images from tests/actions"]
async fn push_runs_without_dispatch_and_recovers_after_a_lost_notification() {
    trusted_branch(Some("")).await;
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the dedicated runsc host and offline images from tests/actions"]
async fn push_filters_use_net_changes_even_after_an_intermediate_edit() {
    for filters in [", paths: [message]", ", paths-ignore: ['docs/**']"] {
        trusted_branch(Some(filters)).await;
    }
}

#[cfg(target_os = "linux")]
async fn trusted_branch(push_filters: Option<&str>) {
    let automatic = push_filters.is_some();
    let filtered = push_filters.is_some_and(|filters| !filters.is_empty());
    crate::tests::server::init_test_tracing();
    use crate::tests::actions::{image, signed};
    use ed25519_dalek::SigningKey;
    use std::time::Duration;

    let source = r#"on: workflow_dispatch
permissions: {contents: read}
jobs:
  build:
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@v4
        id: source
      - run: |
          test "$(git rev-parse HEAD)" = "${{ steps.source.outputs.commit }}"
          cat message
"#;
    let (source, plan) = if let Some(filters) = push_filters {
        let source = source.replace(
            "on: workflow_dispatch",
            &format!("on: {{push: {{branches: [main]{filters}}}}}"),
        );
        let source = if filters.is_empty() {
            source.replace(
                "cat message",
                "if test -f slow; then sleep 65; fi\n          cat message",
            )
        } else {
            source
        };
        let plan = crate::actions::plan::fixture_event(
            &source,
            crate::actions::plan::Event::Push {
                branch: "main".into(),
                changed_paths: filtered.then(|| vec!["message".to_owned()]),
            },
        )
        .unwrap();
        (source, plan)
    } else {
        (
            source.to_owned(),
            crate::actions::plan::fixture(source).unwrap(),
        )
    };
    let keys = tempfile::tempdir().unwrap();
    let dir = keys.path().to_owned();
    let origin = std::sync::Arc::new(crate::tests::auth_state::DelayedAuth::default());
    let store = crab_storage::Store::new(origin.clone());
    let mut h = Harness::with_executor(store, move |repo, epoch| {
        let issuer = SigningKey::from_bytes(&rand::random());
        let key = SigningKey::from_bytes(&rand::random());
        signed(&dir,&issuer,&key,[json!({
            "repository":repo,"owner_epoch":epoch,
            "trusted_branch":{"reference":"refs/heads/main","path":".github/workflows/ci.yml","on_push":automatic},
            "plan_digest":plan.digest().unwrap(),
            "image":image("crab-runsc-probe"),"fence_image":image("crab-probe-fence"),
            "log_lines":["first","second"],"expires_ms":crate::cells::unix_now_ms().unwrap()+420_000
        })])
    }).await;
    let alice = h.login().await;
    let token = enable_pushes(&h, &alice).await;
    let remote = format!("{}/git/team/private.git", h.origin);
    let checkout = tempfile::tempdir().unwrap();
    let path = checkout.path();
    git::success(
        path,
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    let file = path.join(".github/workflows/ci.yml");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, &source).unwrap();
    let repo = h.server.repositories.values()[0].clone();
    let calls = || std::mem::take(&mut *origin.requests.lock().unwrap());
    calls();
    let mut worker = None;
    let mut enrollment = None;
    for message in ["first", "ignored", "second", "changed"] {
        if message == "ignored" {
            if !filtered {
                continue;
            }
            std::fs::write(path.join("message"), "transient").unwrap();
            git::success(path, &["commit", "-am", "temporary change"]).await;
            std::fs::create_dir(path.join("docs")).unwrap();
            std::fs::write(path.join("docs/readme"), "notes").unwrap();
        }
        if message == "changed" {
            std::fs::write(&file, source.replace("cat message", "exit 1")).unwrap();
        }
        let content = if message == "ignored" {
            "first"
        } else {
            message
        };
        std::fs::write(path.join("message"), format!("{content}\n")).unwrap();
        git::success(path, &["add", "."]).await;
        git::success(path, &["commit", "-m", message]).await;
        let commit = git::success(path, &["rev-parse", "HEAD"]).await;
        assert!(git::with_http_token(path, &token, &["push", &remote, "main"]).await);
        let checks = format!("/api/repos/team/private/commits/{commit}/check-runs");
        let response: Value = if automatic {
            // The branch itself keeps the commit of a fast-forward.
            assert!(kept_commits(&repo).await.is_empty());
            if worker.is_none() {
                // Drop the first wake to prove that progress does not require
                // an HTTP dispatch or another push after a lost worker hint.
                let mut work = h.source_work.take().unwrap();
                let lost = tokio::time::timeout(Duration::from_secs(15), work.recv())
                    .await
                    .unwrap()
                    .unwrap();
                let crate::cells::repository::actions::push::Work::Plan(pending) = lost else {
                    panic!("expected push planning work");
                };
                let conflict = h.write(
                    Method::POST,
                    &format!("{ROUTE}/ci.yml/dispatch"),
                    &alice,
                    json!({"submission_id": pending.push.binding.submission, "expected_commit":commit}),
                ).await;
                assert_eq!(conflict.status(), StatusCode::CONFLICT);
                drop(pending);
                worker = Some(tokio::spawn(
                    crate::server::management::action_sources::run(h.server.clone(), work),
                ));
            }
            if matches!(message, "changed" | "ignored") {
                let skipped = "/api/repos/team/private/actions/skipped";
                tokio::time::timeout(Duration::from_secs(60), async {
                    while h.json(skipped, &alice).await["events"][0]["commit"] != commit {
                        tokio::time::sleep(Duration::from_secs(2)).await;
                    }
                })
                .await
                .unwrap();
                assert_eq!(
                    h.json(RUNS, &alice).await["runs"].as_array().unwrap().len(),
                    if message == "ignored" { 1 } else { 2 }
                );
                assert_eq!(h.json(&checks, &alice).await["items"], json!([]));
                if message == "ignored" {
                    continue;
                }
                break;
            }
            let id = tokio::time::timeout(Duration::from_secs(70), async {
                loop {
                    let history = h.json(RUNS, &alice).await;
                    if let Some(row) = history["runs"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|r| r["commit"] == commit)
                    {
                        assert_eq!(row["trigger"], "push");
                        return row["id"].as_str().unwrap().to_owned();
                    }
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            })
            .await
            .unwrap();
            h.json(&format!("{RUNS}/{id}"), &alice).await
        } else {
            h.write(
                Method::POST,
                &format!("{ROUTE}/ci.yml/dispatch"),
                &alice,
                json!({"submission_id":uuid::Uuid::now_v7(),"expected_commit":commit}),
            )
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
        };
        let run = &response["run"];
        assert_eq!(run["commit"], commit);
        let detail = format!("{RUNS}/{}", run["key"]["run"].as_str().unwrap());
        if message == "changed" {
            assert_eq!(response["execution_enabled"], false);
            assert!(run["enrollment"].is_null());
            h.write(Method::POST, &format!("{detail}/cancel"), &alice, json!({}))
                .await
                .error_for_status()
                .unwrap();
            break;
        }
        assert_eq!(response["execution_enabled"], true);
        let digest = run["enrollment"].as_str().unwrap();
        assert_eq!(
            enrollment.get_or_insert_with(|| digest.to_owned()).as_str(),
            digest
        );
        let job = tokio::time::timeout(Duration::from_secs(150), async {
            loop {
                let view = h.json(&detail, &alice).await;
                if view["status"] != "pending" && view["status"] != "queued" {
                    assert_eq!(view["status"], "success");
                    return view["jobs"][0]["id"].as_str().unwrap().to_owned();
                }
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        })
        .await
        .unwrap();
        let job: String = url::form_urlencoded::byte_serialize(job.as_bytes()).collect();
        let log = h
            .json(&format!("{detail}/jobs/{job}/logs?cursor=1"), &alice)
            .await;
        assert_eq!(log["step"]["stdout"]["lines"], json!([message]));
        if automatic {
            let check = completed_push_check(&h, &alice, &checks, 3).await;
            assert_eq!(check["actions_run_id"], run["key"]["run"]);
            assert_eq!(check["head_sha"], commit);
            // A native success is never a name-only branch protection proof.
            use crate::cells::repository::required_checks::{Get, Input};
            let cell = crate::app::repository_cell(&h.server, &repo).unwrap();
            let request = Input {
                head: commit,
                pull: 1,
                candidate: None,
                contexts: vec![check["name"].as_str().unwrap().into()],
                workflows: vec![],
                comparison: None,
                connections: vec![],
                pipelines: vec![],
            };
            let reports = crate::app::query_output(
                cell.client.query::<Get>(cell.target, None, request).await,
            )
            .unwrap();
            assert!(reports.head.runs.is_empty());
        } else {
            assert_eq!(h.json(&checks, &alice).await["items"], json!([]));
        }
    }
    if push_filters == Some("") {
        let branch = calls();
        check_republication_and_capacity(&h, &alice, path, &token, &remote).await;
        check_failure_and_cancellation(&h, &alice, path, &token, &remote).await;
        // Account the extra run and 100 public check writes separately. Keep
        // teardown in the original branch trial's request budget.
        let extra = std::mem::replace(&mut *origin.requests.lock().unwrap(), branch);
        eprintln!("Actions check lifecycle trial {extra:?}");
        assert!(
            extra.gets + extra.heads <= 12_288
                && extra.lists <= 640
                && extra.puts <= 1536
                && extra.deletes <= 288
        );
        assert!(extra.read_bytes <= 64 * 1024 * 1024 && extra.written_bytes <= 12 * 1024 * 1024);
    }
    if let Some(worker) = worker {
        h.server.cancellation.cancel();
        worker.await.unwrap().unwrap();
    }
    h.close().await;
    let costs = calls();
    eprintln!("Actions trusted branch trial (push={push_filters:?}) {costs:?}");
    // Budget up to four pushes, two executions, polling and cleanup together.
    assert!(
        costs.gets + costs.heads <= 3072
            && costs.lists <= 192
            && costs.puts <= 768
            && costs.deletes <= 288
    );
    assert!(costs.read_bytes <= 48 * 1024 * 1024 && costs.written_bytes <= 12 * 1024 * 1024);
}

#[cfg(target_os = "linux")]
async fn completed_push_check(h: &Harness, alice: &str, checks: &str, version: u64) -> Value {
    use std::time::Duration;
    tokio::time::timeout(Duration::from_secs(75), async {
        loop {
            let page = h.json(checks, alice).await;
            let items = page["items"].as_array().unwrap();
            assert_eq!(items.len(), 1, "{page}");
            let check = &items[0];
            assert_eq!(check["provider"], "crab_actions");
            assert!(check["integration_id"].is_null());
            if check["version"] == version {
                assert_eq!(check["status"], "completed");
                assert_eq!(check["conclusion"], "success");
                return check.clone();
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    })
    .await
    .unwrap()
}

#[cfg(target_os = "linux")]
async fn check_republication_and_capacity(
    h: &Harness,
    alice: &str,
    path: &std::path::Path,
    token: &str,
    remote: &str,
) {
    use std::time::Duration;
    // Return to the approved second commit after the rejected definition.
    // A fresh attempt must take over its slot, not consume another one.
    let commit = git::success(path, &["rev-parse", "HEAD^"]).await;
    let checks = format!("/api/repos/team/private/commits/{commit}/check-runs");
    let prior = completed_push_check(h, alice, &checks, 3).await;
    let tip = git::success(path, &["rev-parse", "HEAD"]).await;
    let lease = format!("--force-with-lease=refs/heads/main:{tip}");
    let rewind = async || {
        git::with_http_token(
            path,
            token,
            &["push", &lease, remote, "HEAD^:refs/heads/main"],
        )
        .await
    };
    // A signed Actions approval grants no authority to rewrite a Git ref.
    assert!(!rewind().await);
    assert_eq!(h.json(&checks, alice).await["items"], json!([prior]));
    allow_rewrites(h, alice).await;
    assert!(rewind().await);
    let current = completed_push_check(h, alice, &checks, 6).await;
    assert_eq!(current["id"], prior["id"]);
    assert_ne!(current["actions_run_id"], prior["actions_run_id"]);

    // Fill a separate commit via the public reporting API before publishing
    // it to the opted-in branch. Even matching names cannot free a slot.
    git::success(path, &["revert", "--no-edit", "HEAD"]).await;
    let full = git::success(path, &["rev-parse", "HEAD"]).await;
    assert!(git::with_http_token(path, token, &["push", remote, "HEAD:refs/heads/staging"]).await);
    for _ in 0..100 {
        h.write(
            Method::POST,
            "/api/repos/team/private/check-runs",
            alice,
            json!({
                "request_id":uuid::Uuid::now_v7(), "head_sha":full,
                "name":current["name"], "status":"completed", "conclusion":"success",
                "output":{"title":"Manual", "summary":"Reported by a user"}
            }),
        )
        .await
        .error_for_status()
        .unwrap();
    }
    let page = format!("/api/repos/team/private/commits/{full}/check-runs");
    let before = h.json(&page, alice).await;
    assert_eq!(before["items"][0]["provider"], "crab");
    assert!(git::with_http_token(path, token, &["push", remote, "main"]).await);
    tokio::time::timeout(Duration::from_secs(75), async {
        loop {
            let history = h.json(RUNS, alice).await;
            if let Some(run) = history["runs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["commit"] == full)
            {
                assert_eq!(run["status"], "check_limit");
                assert_eq!(run["execution_enabled"], false);
                let detail = format!("{RUNS}/{}", run["id"].as_str().unwrap());
                let view = h.json(&detail, alice).await;
                assert_eq!(view["status"], "check_limit");
                assert!(view.get("jobs").is_none());
                break;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(h.json(&page, alice).await, before);
}

#[cfg(target_os = "linux")]
async fn check_failure_and_cancellation(
    h: &Harness,
    alice: &str,
    path: &std::path::Path,
    token: &str,
    remote: &str,
) {
    use std::time::Duration;
    for expected in ["failure", "cancelled"] {
        if expected == "failure" {
            git::success(path, &["rm", "message"]).await;
        } else {
            std::fs::write(path.join("message"), "first\n").unwrap();
            std::fs::write(path.join("slow"), "").unwrap();
            git::success(path, &["add", "."]).await;
        }
        git::success(path, &["commit", "-m", expected]).await;
        let commit = git::success(path, &["rev-parse", "HEAD"]).await;
        assert!(git::with_http_token(path, token, &["push", remote, "main"]).await);
        let checks = format!("/api/repos/team/private/commits/{commit}/check-runs");
        let mut cancelled = false;
        tokio::time::timeout(Duration::from_secs(110), async {
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                let page = h.json(&checks, alice).await;
                let check = &page["items"][0];
                if check.is_null() || check["status"] == "queued" {
                    continue;
                }
                assert_eq!(check["provider"], "crab_actions");
                let id = check["actions_run_id"].as_str().unwrap();
                let detail = format!("{RUNS}/{id}");
                if check["status"] == "completed" {
                    assert_eq!(check["version"], 3);
                    assert_eq!(check["conclusion"], expected);
                    let view = h.json(&detail, alice).await;
                    assert_eq!(view["status"], expected);
                    assert_eq!(view["executor_jobs"], json!([]));
                    break;
                }
                assert_eq!(check["status"], "in_progress");
                if expected == "cancelled" && !cancelled {
                    // Wait for checkout to finish so this tests cancellation
                    // during execution, not withdrawal from the queue.
                    let view = h.json(&detail, alice).await;
                    let job = view["jobs"][0]["id"].as_str().unwrap();
                    let job: String = url::form_urlencoded::byte_serialize(job.as_bytes()).collect();
                    let logs = h.http.get(format!("{}{detail}/jobs/{job}/logs", h.origin))
                        .header(header::COOKIE, alice).send().await.unwrap();
                    if logs.status() == StatusCode::NOT_FOUND {
                        continue;
                    }
                    let logs: Value = logs.error_for_status().unwrap().json().await.unwrap();
                    if logs["step"].is_null() {
                        continue;
                    }
                    let edit = h.write(Method::PATCH, &format!("{checks}/{}", check["id"]), alice, json!({
                        "request_id":uuid::Uuid::now_v7(), "version":check["version"], "status":"completed",
                        "conclusion":"success","output":{"title":"Manual","summary":"Manual result"}
                    })).await;
                    assert_eq!(edit.status(), StatusCode::FORBIDDEN);
                    let response = h.write(Method::POST, &format!("{detail}/cancel"), alice, json!({})).await;
                    assert_eq!(response.status(), StatusCode::ACCEPTED);
                    cancelled = true;
                }
            }
        }).await.unwrap();
        assert_eq!(cancelled, expected == "cancelled");
    }
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the dedicated runsc host and offline images from tests/actions"]
async fn merge_group_runs_exact_candidates_and_rebuilds_after_removal() {
    queue_candidates(QueueChange::Remove).await;
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the dedicated runsc host and offline images from tests/actions"]
async fn priority_change_cancels_a_live_group_and_tests_the_promoted_commit() {
    queue_candidates(QueueChange::Promote).await;
}

#[cfg(target_os = "linux")]
enum QueueChange {
    Remove,
    Promote,
}

#[cfg(target_os = "linux")]
async fn queue_candidates(change: QueueChange) {
    use crate::actions::plan::{Event, fixture_event};
    use crate::tests::actions::{image, signed};
    use ed25519_dalek::SigningKey;
    use std::time::Duration;
    use uuid::Uuid;

    crate::tests::server::init_test_tracing();
    let mut source = String::from(
        r#"on: [pull_request, merge_group]
permissions: {contents: read}
jobs:
  verify:
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@v4
      - run: |
          set -e
          test "$(git rev-parse HEAD)" = "${{ github.sha }}"
          test -f base
          echo "${{ github.event_name }}"
          echo "${{ github.event.action }}"
"#,
    );
    let promote = matches!(change, QueueChange::Promote);
    if promote {
        // Only the speculative second job sees both files. A full log
        // page proves its shell is running before changing the order.
        source.push_str(
            r#"          if [ -f one ] && [ -f two ]; then
            for i in {1..256}; do echo waiting; done
            sleep 90
          fi
"#,
        );
    }
    let source = source.as_str();
    let head_plan = fixture_event(
        source,
        Event::PullRequest {
            base: "main".into(),
            activity: "opened".into(),
            changed_paths: None,
        },
    )
    .unwrap()
    .digest()
    .unwrap();
    let group_plan = fixture_event(
        source,
        Event::MergeGroup {
            base: "main".into(),
        },
    )
    .unwrap()
    .digest()
    .unwrap();
    assert_ne!(head_plan, group_plan);
    let keys = tempfile::tempdir().unwrap();
    let dir = keys.path().to_owned();
    let origin = std::sync::Arc::new(crate::tests::auth_state::DelayedAuth::default());
    let mut h = Harness::with_executor(crab_storage::Store::new(origin.clone()), move |repo,epoch|{
        let issuer = SigningKey::from_bytes(&rand::random());
        let key = SigningKey::from_bytes(&rand::random());
        signed(&dir,&issuer,&key,[json!({
            "repository":repo,"owner_epoch":epoch,
            "trusted_branch":{"reference":"refs/heads/main","path":".github/workflows/ci.yml",
                "on_pull_request":true,"include_updates":true,"merge_group_plan_digest":group_plan},
            "plan_digest":head_plan,"image":image("crab-runsc-probe"),"fence_image":image("crab-probe-fence"),
            "log_lines":["pull_request","merge_group","checks_requested","opened","synchronize"],
            "expires_ms":crate::cells::unix_now_ms().unwrap()+600_000
        })])
    }).await;
    let alice = h.login().await;
    let token = enable_pushes(&h, &alice).await;
    let work = h.source_work.take().unwrap();
    let worker = tokio::spawn(crate::server::management::action_sources::run(
        h.server.clone(),
        work,
    ));
    let repo = h.server.repositories.values()[0].clone();
    let remote = format!("{}/git/team/private.git", h.origin);
    let checkout = tempfile::tempdir().unwrap();
    let path = checkout.path();
    let git = async |args: &[&str]| git::success(path, args).await;
    let write = async |method, route: &str, body| {
        h.write(method, route, &alice, body)
            .await
            .error_for_status()
            .unwrap()
    };
    let success = async |oid: &str| {
        write(
            Method::POST,
            &format!("/api/repos/team/private/statuses/{oid}"),
            json!({
                "request_id":Uuid::now_v7(),"context":"release","state":"success"
            }),
        )
        .await;
    };
    let _ = std::mem::take(&mut *origin.requests.lock().unwrap());
    git(&["init", "--initial-branch=main", "--object-format=sha1", "."]).await;
    std::fs::create_dir_all(path.join(".github/workflows")).unwrap();
    std::fs::write(path.join(".github/workflows/ci.yml"), source).unwrap();
    std::fs::write(path.join("base"), "base").unwrap();
    git(&["add", "."]).await;
    git(&["commit", "-m", "root"]).await;
    let base = git(&["rev-parse", "HEAD"]).await;
    assert!(git::with_http_token(path, &token, &["push", &remote, "main"]).await);
    let open =
        async |branch: &str| {
            git(&["switch", "-c", branch, "main"]).await;
            std::fs::write(path.join(branch), branch).unwrap();
            git(&["add", branch]).await;
            git(&["commit", "-m", branch]).await;
            assert!(git::with_http_token(path, &token, &["push", &remote, branch]).await);
            let head = git(&["rev-parse", "HEAD"]).await;
            success(&head).await;
            write(Method::POST,"/api/repos/team/private/pulls",json!({
            "request_id":Uuid::now_v7(),"title":branch,"body":"","base_ref":"refs/heads/main",
            "head_ref":format!("refs/heads/{branch}")
        })).await;
            head
        };
    let first = open("one").await;
    let listing = tokio::time::timeout(Duration::from_secs(90), async {
        loop {
            let listing = h.json(ROUTE, &alice).await;
            if listing["pull_request_workflows"][0]["merge_group"] == true
                && h.json(RUNS, &alice).await["runs"][0]["status"] == "success"
            {
                return listing;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    })
    .await
    .unwrap();
    let workflow = &listing["pull_request_workflows"][0]["id"];
    write(Method::PUT,"/api/repos/team/private/settings/merge-methods",json!({
        "expected_version":0,"enabled":["merge_commit"],"merge_queue_branches":[{"branch":"main","builds":2}]
    })).await;
    write(
        Method::PUT,
        "/api/repos/team/private/settings/branch-protections",
        json!({
            "expected_version":1,"rules":[{"branch":"main","require_merge_queue":true,
                "required_checks":["release"],"required_workflows":[workflow]}]
        }),
    )
    .await;
    let enqueue = async |number: u64, head: &str| {
        let route = format!("/api/repos/team/private/pulls/{number}");
        let detail = tokio::time::timeout(Duration::from_secs(105), async {
            loop {
                let detail = h.json(&route, &alice).await;
                if detail["merge_requirements"]["checks_satisfied"] == true {
                    return detail;
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        })
        .await
        .unwrap();
        let id = Uuid::now_v7();
        write(Method::PUT,&format!("{route}/auto-merge"),json!({
            "request_id":id,"version":detail["version"],"base_oid":base,"head_oid":head,"queue":true,"method":"merge_commit"
        })).await;
        id
    };
    let id = enqueue(1, &first).await;
    let second = open("two").await;
    let second_id = enqueue(2, &second).await;
    let preparation = std::mem::take(&mut *origin.requests.lock().unwrap());
    eprintln!("Actions queue preparation {preparation:?}");
    let queue = tokio::spawn(crate::api::auto_merge::run(h.server.clone()));
    let candidate = async |number: u64, parent: &str, live: bool| {
        let route = format!("/api/repos/team/private/pulls/{number}/merge-candidate");
        let mut last = Value::Null;
        tokio::time::timeout(Duration::from_secs(120), async {
            loop {
                last = h.json(&route, &alice).await["candidate"].clone();
                let check = &last["required_checks"][1];
                if last["current"] == true
                    && last["base_oid"] == parent
                    && (live || check["state"] == "success")
                    && let Some(run_id) = check["actions_run_id"].as_str()
                {
                    assert_eq!(check["provider"], "crab_actions");
                    assert_eq!(check["workflow_id"], *workflow);
                    assert_eq!(check["tested_sha"], last["commit"]);
                    let detail = format!("{RUNS}/{run_id}");
                    let run = h.json(&detail, &alice).await;
                    assert_eq!(run["run"]["commit"], last["commit"]);
                    assert_eq!(run["run"]["reference"], last["ref_name"]);
                    if let Some(job) = run["jobs"][0]["id"].as_str() {
                        let response = h
                            .http
                            .get(format!("{}{detail}/jobs/{job}/logs?cursor=1", h.origin))
                            .header(header::COOKIE, &alice)
                            .send()
                            .await
                            .unwrap();
                        if response.status() == StatusCode::OK {
                            let log: Value = response.json().await.unwrap();
                            let lines = &log["step"]["stdout"]["lines"];
                            if live && log["step"]["partial"] == true {
                                assert_eq!(run["executor_jobs"], json!([job]));
                                assert_eq!(lines[0], "merge_group");
                                assert_eq!(lines[1], "checks_requested");
                                return (last["commit"].as_str().unwrap().to_owned(), detail);
                            }
                            if !live {
                                assert_eq!(lines, &json!(["merge_group", "checks_requested"]));
                                return (last["commit"].as_str().unwrap().to_owned(), detail);
                            }
                        } else {
                            assert_eq!(response.status(), StatusCode::NOT_FOUND);
                        }
                    }
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("queue candidate {number}: {last}"))
    };
    let (tip, _) = candidate(1, &base, false).await;
    let (obsolete, detail) = candidate(2, &tip, promote).await;
    success(&obsolete).await;
    if promote {
        let request = Uuid::now_v7();
        for _ in 0..2 {
            write(
                Method::PUT,
                "/api/repos/team/private/pulls/2/merge-queue/priority",
                json!({"request_id":request,"queue_id":second_id}),
            )
            .await;
        }
        tokio::time::timeout(Duration::from_secs(45), async {
            loop {
                let prior = h.json(&detail, &alice).await;
                if prior["status"] == "cancelled" && prior["executor_jobs"] == json!([]) {
                    break;
                }
                assert!(matches!(
                    prior["status"].as_str(),
                    Some("cancelling" | "cancelled")
                ));
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        })
        .await
        .unwrap();
    }
    assert_eq!(
        repo.ref_oid("refs/heads/main").await.unwrap().as_deref(),
        Some(base.as_str())
    );
    // Reconciliation and removal contend for the same PR lease. Only
    // retry an explicit busy refusal, always for the original queue ID.
    let remove = || {
        h.write(
            Method::DELETE,
            "/api/repos/team/private/pulls/1/auto-merge",
            &alice,
            json!({"request_id":id}),
        )
    };
    let mut response = remove().await;
    for _ in 0..5 {
        if response.status() != StatusCode::TOO_MANY_REQUESTS {
            break;
        }
        let refusal = response.json::<Value>().await.unwrap();
        assert_eq!(refusal["error"]["code"], "busy");
        tokio::time::sleep(Duration::from_secs(1)).await;
        response = remove().await;
    }
    response.error_for_status().unwrap();
    let (replacement, _) = candidate(2, &base, false).await;
    assert_ne!(replacement, obsolete);
    assert_eq!(
        repo.ref_oid("refs/heads/main").await.unwrap().as_deref(),
        Some(base.as_str())
    );
    let history = h.json(RUNS, &alice).await;
    assert_eq!(
        history["runs"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["trigger"] == "merge_group"
                && (!promote || r["reference"] == "refs/crab/merge-queue/2"))
            .count(),
        if promote { 2 } else { 3 }
    );
    success(&replacement).await;
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let pull = h.json("/api/repos/team/private/pulls/2", &alice).await;
            if pull["merge"]["commit_oid"] == replacement {
                break;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    })
    .await
    .unwrap();
    assert!(git::with_http_token(path, &token, &["fetch", &remote, "refs/heads/main"]).await);
    assert_eq!(git(&["rev-parse", "FETCH_HEAD"]).await, replacement);
    assert_eq!(git(&["show", "FETCH_HEAD:two"]).await, "two");
    assert!(
        !git(&["ls-tree", "--name-only", "FETCH_HEAD"])
            .await
            .lines()
            .any(|name| name == "one")
    );
    h.server.cancellation.cancel();
    queue.await.unwrap().unwrap();
    worker.await.unwrap().unwrap();
    h.close().await;
    let costs = std::mem::take(&mut *origin.requests.lock().unwrap());
    eprintln!("Actions queue execution {costs:?}");
    for sample in [preparation, costs] {
        assert!(
            sample.gets + sample.heads <= 32768
                && sample.puts <= 3072
                && sample.lists <= 1024
                && sample.deletes <= 1024
        );
        assert!(sample.read_bytes <= 128 * 1024 * 1024 && sample.written_bytes <= 16 * 1024 * 1024);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn manual_rerun_keeps_original_plan_and_fences_stale_attempts() {
    let origin = std::sync::Arc::new(crate::tests::auth_state::DelayedAuth::default());
    let h = Harness::new_with_store(false, false, crab_storage::Store::new(origin.clone())).await;
    let calls = || std::mem::take(&mut *origin.requests.lock().unwrap());
    let alice = h.login().await;
    let token = enable_pushes(&h, &alice).await;
    let source = tempfile::tempdir().unwrap();
    let path = source.path();
    git::success(
        path,
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    let remote = format!("{}/git/team/private.git", h.origin);
    let workflows = path.join(".github/workflows");
    std::fs::create_dir_all(&workflows).unwrap();
    let push = async |job: &str| {
        std::fs::write(workflows.join("ci.yml"), format!("on: workflow_dispatch\njobs:\n  {job}:\n    runs-on: ubuntu-latest\n    steps: [{{run: echo hello}}]\n")).unwrap();
        git::success(path, &["add", "."]).await;
        git::success(path, &["commit", "-m", job]).await;
        assert!(git::with_http_token(path, &token, &["push", &remote, "main"]).await);
        git::success(path, &["rev-parse", "HEAD"]).await
    };
    let commit = push("original").await;
    let body = json!({"submission_id":uuid::Uuid::now_v7(),"expected_commit":commit});
    let dispatch = format!("{ROUTE}/ci.yml/dispatch");
    let first: Value = h
        .write(Method::POST, &dispatch, &alice, body.clone())
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = first["run"]["key"]["run"].as_str().unwrap();
    let detail = format!("{RUNS}/{id}");
    let rerun = format!("{detail}/rerun");
    let cancel = format!("{detail}/cancel");
    let again = async |request: Value| h.write(Method::POST, &rerun, &alice, request).await;
    let request = json!({"submission_id":uuid::Uuid::now_v7(),"expected_attempt":1});
    assert_eq!(again(request.clone()).await.status(), StatusCode::CONFLICT);
    let wait = async |status: &str| {
        tokio::time::timeout(std::time::Duration::from_secs(45), async {
            loop {
                let value = h.json(&detail, &alice).await;
                if value["status"] == status && value["source"] == "retained" {
                    break value;
                }
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            }
        })
        .await
        .unwrap()
    };
    let original = wait("queued").await;
    assert_eq!(original["jobs"][0]["id"], "original[0]");
    assert_eq!(
        h.write(Method::POST, &cancel, &alice, json!({}))
            .await
            .status(),
        StatusCode::ACCEPTED
    );
    wait("cancelled").await;
    let failed =
        json!({"submission_id":uuid::Uuid::now_v7(),"expected_attempt":1,"failed_only":true});
    let mut mixed = failed.clone();
    mixed["job"] = json!("original[0]");
    assert_eq!(again(mixed).await.status(), StatusCode::BAD_REQUEST);
    assert_eq!(again(failed).await.status(), StatusCode::CONFLICT);
    assert_ne!(push("changed").await, commit);
    // Branch moves defer index maintenance past Git acknowledgement. Join it
    // here so the window below charges only the two competing reruns.
    let _ = calls();
    h.server.finish_maintenance().await.unwrap();
    eprintln!("prior push maintenance {:?}", calls());
    let rival = json!({"submission_id":uuid::Uuid::now_v7(),"expected_attempt":1});
    let _ = calls();
    let (a, b) = tokio::join!(again(request.clone()), again(rival.clone()));
    let cost = calls();
    eprintln!("racing manual reruns {cost:?}");
    assert!(
        cost.gets + cost.heads <= 64
            && cost.ranges == 0
            && cost.puts <= 24
            && cost.lists <= 2
            && cost.deletes <= 8
    );
    assert!(cost.read_bytes <= 1024 * 1024 && cost.written_bytes <= 512 * 1024);
    let (winner, loser, replay) = if a.status() == StatusCode::ACCEPTED {
        (a, b, request)
    } else {
        (b, a, rival)
    };
    assert_eq!(winner.status(), StatusCode::ACCEPTED);
    assert_eq!(loser.status(), StatusCode::CONFLICT);
    let accepted: Value = winner.json().await.unwrap();
    for field in [
        "commit",
        "event",
        "source_transaction",
        "source_expires_ms",
        "plan_digest",
        "workflow",
        "reference",
    ] {
        assert_eq!(accepted["run"][field], first["run"][field], "{field}");
    }
    assert_eq!(accepted["run"]["key"]["attempt"], 2);
    assert_eq!(accepted["run"]["key"]["run"], id);
    wait("queued").await;
    check_submission_receipts(&h, &alice, [(&body, &first), (&replay, &accepted)], calls).await;
    let changed_scope =
        json!({"submission_id":replay["submission_id"], "expected_attempt":1, "failed_only":true});
    assert_eq!(again(changed_scope).await.status(), StatusCode::CONFLICT);
    assert_eq!(again(replay).await.json::<Value>().await.unwrap(), accepted);
    assert_eq!(
        h.write(Method::POST, &dispatch, &alice, body)
            .await
            .json::<Value>()
            .await
            .unwrap(),
        first
    );
    assert_eq!(wait("queued").await["jobs"], original["jobs"]);
    assert_eq!(
        h.json(&format!("{detail}?attempt=1"), &alice).await["status"],
        "cancelled"
    );
    assert_eq!(
        h.write(Method::POST, &cancel, &alice, json!({}))
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let page = h.json(RUNS, &alice).await;
    assert_eq!(page["runs"].as_array().unwrap().len(), 1);
    assert_eq!(page["runs"][0]["attempt"], 2);
    assert_eq!(
        h.write(
            Method::POST,
            &format!("{cancel}?attempt=2"),
            &alice,
            json!({})
        )
        .await
        .status(),
        StatusCode::ACCEPTED
    );
    wait("cancelled").await;
    h.close().await;
}

const CI: &str = ".github/workflows/ci.yml";

// Signs the approvals of `approving_host`.
const ISSUER: [u8; 32] = [11; 32];

// A remote host admits approved runs but cannot open a sandbox.
async fn remote_host(
    store: crab_storage::Store,
    keys: &std::path::Path,
    push: String,
    pull: impl Into<Option<String>>,
) -> Harness {
    approving_host(store, keys, vec![(CI, push, pull.into())]).await
}

// Each path has an approval of its own for its push and pull request plans.
async fn approving_host(
    store: crab_storage::Store,
    keys: &std::path::Path,
    plans: Vec<(&'static str, String, Option<String>)>,
) -> Harness {
    use crate::tests::actions::signed;
    use ed25519_dalek::SigningKey;

    let dir = keys.to_owned();
    Harness::with_executor(store, move |repo, epoch| crate::ActionsExecutorConfig {
        placement: crate::ActionsPlacement::Remote,
        ..signed(
            &dir,
            &SigningKey::from_bytes(&ISSUER),
            &SigningKey::from_bytes(&rand::random()),
            plans.iter().map(|(path, push, pull)| {
                // An approval of pushes alone has no second plan.
                let (plan, push) = match pull {
                    Some(pull) => (pull, Some(push)),
                    None => (push, None),
                };
                let pulls = push.is_some();
                json!({
                    "repository":repo,"owner_epoch":epoch,"plan_digest":plan,
                    "trusted_branch":{"reference":"refs/heads/main","path":path,
                        "on_push":true,"push_plan_digest":push,
                        "on_pull_request":pulls,"include_updates":pulls},
                    "image":format!("sha256:{}","5".repeat(64)),
                    "fence_image":format!("sha256:{}","6".repeat(64)),
                    "expires_ms":crate::cells::unix_now_ms().unwrap()+420_000
                })
            }),
        )
    })
    .await
}

struct Checkout {
    dir: tempfile::TempDir,
    remote: String,
    token: String,
}

impl Checkout {
    async fn new(h: &Harness, token: String) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let init = ["init", "--initial-branch=main", "--object-format=sha1", "."];
        git::success(dir.path(), &init).await;
        std::fs::create_dir_all(dir.path().join(".github/workflows")).unwrap();
        let remote = format!("{}/git/team/private.git", h.origin);
        Self { dir, remote, token }
    }

    // A private repository `team/tools` whose tag `v1` has the action `lint`.
    async fn tools(h: &Harness, alice: &str) -> (Self, String) {
        h.add_repository("tools").await;
        let mut tools = Self::new(h, enable_pushes_to(h, alice, "tools").await).await;
        tools.remote = format!("{}/git/team/tools.git", h.origin);
        std::fs::create_dir(tools.dir.path().join("lint")).unwrap();
        let commit = tools.commit("lint/action.yml", LINT).await;
        tools.git(&["tag", "-a", "v1", "-m", "first"]).await;
        tools.push("main").await;
        tools.push("v1").await;
        (tools, commit)
    }

    async fn git(&self, args: &[&str]) -> String {
        git::success(self.dir.path(), args).await
    }

    async fn commit(&self, name: &str, text: &str) -> String {
        std::fs::write(self.dir.path().join(name), text).unwrap();
        self.git(&["add", "."]).await;
        self.git(&["commit", "-m", name]).await;
        self.git(&["rev-parse", "HEAD"]).await
    }

    async fn push(&self, branch: &str) {
        let push = self.try_push(branch).await;
        let answer = String::from_utf8_lossy(&push.stderr);
        assert!(push.status.success(), "{branch}: {answer}");
    }

    async fn try_push(&self, branch: &str) -> std::process::Output {
        let args = ["push", &self.remote, branch];
        git::output_with_http_token(self.dir.path(), &self.token, &args).await
    }

    // Commits a large file and starts to push it. A push proves such content
    // after it has read every branch and before it waits for its turn to
    // publish. This one stops there until the returned sender resumes it.
    async fn hold_push<'a>(
        &'a self,
        h: &Harness,
        origin: &crate::tests::auth_state::DelayedAuth,
        branch: &'a str,
    ) -> (
        String,
        tokio::sync::oneshot::Sender<()>,
        std::pin::Pin<Box<dyn Future<Output = std::process::Output> + 'a>>,
    ) {
        use sha2::Digest;

        let repo = h.server.repositories.values()[0].clone();
        let lfs = crab_lfs::LfsObjectStore::new(repo.store.clone(), repo.layout.repo_prefix());
        let content = bytes::Bytes::from_static(b"second");
        let pointer = crab_git::LfsPointer {
            oid: sha2::Sha256::digest(&content).into(),
            size: content.len() as u64,
            extensions: Vec::new(),
        };
        lfs.put(&pointer.oid, content).await.unwrap();
        let text = String::from_utf8(pointer.serialize()).unwrap();
        let head = self.commit("large", &text).await;
        let (entered, waiting) = tokio::sync::oneshot::channel();
        let (resume, release) = tokio::sync::oneshot::channel();
        *origin.next_get.lock().unwrap() = Some(crate::tests::auth_state::PausedGet {
            path: lfs.object_path_for(&pointer.oid),
            entered,
            release,
        });
        let mut pushing = Box::pin(self.try_push(branch));
        tokio::select! {
            _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => panic!("the push did not prove its content"),
            ready = waiting => ready.unwrap(),
            _ = &mut pushing => panic!("the push ended without a proof"),
        }
        (head, resume, pushing)
    }
}

// Crab refuses to rewrite a branch without such a rule.
async fn allow_rewrites(h: &Harness, alice: &str) {
    h.write(
        Method::PUT,
        "/api/repos/team/private/rulesets",
        alice,
        json!({"expected_version":0,"rulesets":[{
            "id":uuid::Uuid::now_v7(), "name":"Allow the test rewind",
            "target":"branch", "enforcement":"active", "include":["~ALL"], "exclude":[],
            "restrict_creations":false, "restrict_deletions":false, "require_pull_request":false,
            "required_approvals":0, "required_code_owner_reviews":false, "required_checks":[],
            "required_integrations":[], "force_pushes":"allow"
        }]}),
    )
    .await
    .error_for_status()
    .unwrap();
}

async fn propose(h: &Harness, alice: &str, branch: &str) -> Value {
    let request = json!({
        "request_id":uuid::Uuid::now_v7(),"title":branch,"body":"",
        "base_ref":"refs/heads/main","head_ref":format!("refs/heads/{branch}")
    });
    let pulls = "/api/repos/team/private/pulls";
    let created = h.write(Method::POST, pulls, alice, request).await;
    let pull: Value = created.error_for_status().unwrap().json().await.unwrap();
    pull["number"].clone()
}

// Every job of this workflow is skipped, so its runs end without a sandbox.
const SKIPPED: &str = "on: [push, pull_request]\npermissions: {}\njobs:\n  ci:\n    if: false\n    runs-on: ubuntu-latest\n    steps: [{run: exit}]\n";

async fn skipping_host(store: crab_storage::Store, keys: &std::path::Path) -> Harness {
    let (push, pull) = skipped_plans(CI);
    remote_host(store, keys, push, pull).await
}

fn skipped_plans(path: &str) -> (String, String) {
    planned_at(path, SKIPPED)
}

// What an approval of this workflow names for its pushes and pull requests.
fn planned_at(path: &str, source: &str) -> (String, String) {
    use crate::actions::plan::{Event, fixture_at};
    let plan = |event| fixture_at(path, source, event).unwrap();
    let digest = |event| plan(event).digest().unwrap();
    let push = digest(Event::Push {
        branch: "main".into(),
        changed_paths: None,
    });
    let pull = digest(Event::PullRequest {
        base: "main".into(),
        activity: "opened".into(),
        changed_paths: None,
    });
    (push, pull)
}

// The newest run, once exactly this many have ended.
async fn ended(h: &Harness, alice: &str, count: usize) -> Value {
    let wait = async {
        // Each poll reads the session and the catalog from storage. A slow
        // machine must not spend the request ceilings of these tests on that.
        let mut pause = std::time::Duration::from_millis(100);
        loop {
            let runs = h.json(RUNS, alice).await["runs"].take();
            let runs = runs.as_array().unwrap();
            assert!(runs.len() <= count, "{runs:?}");
            if runs.len() == count && runs.iter().all(|r| r["status"] == "skipped") {
                let id = runs[0]["id"].as_str().unwrap();
                return h.json(&format!("{RUNS}/{id}"), alice).await;
            }
            tokio::time::sleep(pause).await;
            pause = (pause * 2).min(std::time::Duration::from_secs(1));
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(60), wait)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn public_tag_events_need_signed_patterns_and_keep_the_peeled_commit() {
    use crate::actions::plan::{Event, fixture_at};
    use crate::tests::actions::signed;
    use ed25519_dalek::SigningKey;

    let keys = tempfile::tempdir().unwrap();
    let dir = keys.path().to_owned();
    let mut h = Harness::with_executor(memory(), move |repo, epoch| crate::ActionsExecutorConfig {
        placement: crate::ActionsPlacement::Remote,
        ..signed(
            &dir,
            &SigningKey::from_bytes(&ISSUER),
            &SigningKey::from_bytes(&rand::random()),
            [None, Some("v1"), Some("v2")].map(|tag| {
                let (event, trusted) = match tag {
                    Some(tag) => (
                        Event::Tag { tag: tag.into() },
                        json!({"reference":"refs/heads/main","path":CI,"tags":["v*"]}),
                    ),
                    None => (
                        Event::Push {
                            branch: "main".into(),
                            changed_paths: None,
                        },
                        json!({"reference":"refs/heads/main","path":CI,"on_push":true}),
                    ),
                };
                let plan = fixture_at(CI, SKIPPED, event).unwrap();
                json!({
                    "repository":repo,"owner_epoch":epoch,"plan_digest":plan.digest().unwrap(),
                    "trusted_branch":trusted,
                    "image":format!("sha256:{}","5".repeat(64)),
                    "fence_image":format!("sha256:{}","6".repeat(64)),
                    "expires_ms":crate::cells::unix_now_ms().unwrap()+420_000
                })
            }),
        )
    })
    .await;
    let alice = h.login().await;
    let repo = h.server.repositories.values()[0].clone();
    h.publish(repo.id).await;
    assert!(
        crate::actions::imports::is_public(&h.server, &repo)
            .await
            .unwrap()
    );
    let checkout = Checkout::new(&h, enable_pushes(&h, &alice).await).await;
    let first = checkout.commit(CI, SKIPPED).await;
    checkout.push("main").await;
    let commit = checkout.commit("release", "contents").await;
    checkout.git(&["tag", "-a", "v1", "-m", "release"]).await;
    checkout.git(&["tag", "v2"]).await;
    checkout.git(&["tag", "other"]).await;
    let cells = h.server.cells().unwrap();
    let next = async || {
        let log = cells
            .query::<crate::cells::repository::git_log::Load>(repo.id, None, 0)
            .await
            .unwrap();
        log.output.state.next
    };
    let before = next().await;
    let args = ["push", &checkout.remote, "main", "--tags"];
    let pushed = git::output_with_http_token(checkout.dir.path(), &checkout.token, &args).await;
    assert!(pushed.status.success());
    assert_eq!(next().await, before + 1);
    // Delete the annotated tag before planning. The event still names its
    // peeled commit, retained by the direct publication that deleted the tag.
    let tag = checkout.git(&["rev-parse", "refs/tags/v1"]).await;
    checkout.push(":refs/tags/v1").await;
    assert_eq!(kept_commits(&repo).await, [tag]);
    let worker = start_output_worker(&mut h);
    ended(&h, &alice, 4).await;
    let history = h.json(RUNS, &alice).await;
    let mut refs = Vec::new();
    for entry in history["runs"].as_array().unwrap() {
        let path = format!("{RUNS}/{}", entry["id"].as_str().unwrap());
        let run = h.json(&path, &alice).await["run"].take();
        if run["commit"] == first {
            assert_eq!(run["reference"], "refs/heads/main");
        } else {
            assert_eq!(run["commit"], commit);
            refs.push(run["reference"].as_str().unwrap().to_owned());
        }
    }
    refs.sort();
    assert_eq!(refs, ["refs/heads/main", "refs/tags/v1", "refs/tags/v2"]);
    close_with_worker(h, worker).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn automatic_run_reruns_the_commit_and_plan_of_its_event() {
    let keys = tempfile::tempdir().unwrap();
    let store =
        crab_storage::Store::new(std::sync::Arc::new(object_store::memory::InMemory::new()));
    let mut h = skipping_host(store, keys.path()).await;
    let worker = start_output_worker(&mut h);
    let alice = h.login().await;
    let checkout = Checkout::new(&h, enable_pushes(&h, &alice).await).await;
    let commit = checkout.commit(CI, SKIPPED).await;
    checkout.push("main").await;
    let first = ended(&h, &alice, 1).await["run"].take();
    assert_eq!(first["commit"], commit);

    // A later push must not change what the retained event runs again. This
    // one also takes the commit off its branch.
    allow_rewrites(&h, &alice).await;
    checkout.git(&["commit", "--amend", "-m", "later"]).await;
    checkout.push("+main").await;
    ended(&h, &alice, 2).await;
    let detail = format!("{RUNS}/{}", first["key"]["run"].as_str().unwrap());
    let request = json!({"submission_id":uuid::Uuid::now_v7(),"expected_attempt":1});
    let accepted = h
        .write(
            Method::POST,
            &format!("{detail}/rerun"),
            &alice,
            request.clone(),
        )
        .await;
    assert_eq!(accepted.status(), StatusCode::ACCEPTED);
    ended(&h, &alice, 2).await;
    let second = h.json(&detail, &alice).await["run"].take();
    assert_eq!(second["key"]["attempt"], 2);
    for field in ["event", "commit", "source_transaction", "plan_digest"] {
        assert_eq!(second[field], first[field], "{field}");
    }
    let earlier = h.json(&format!("{detail}?attempt=1"), &alice).await;
    assert_eq!(earlier["run"], first);
    let kept = kept_commits(&h.server.repositories.values()[0]).await;
    assert_eq!(kept, [commit]);
    close_with_worker(h, worker).await;
}

// The workflows of one event share its commit, and each has a run, a check and
// a reason of its own.
#[tokio::test(flavor = "multi_thread")]
async fn one_event_runs_every_approved_workflow() {
    const LINT: &str = ".github/workflows/lint.yml";
    let keys = tempfile::tempdir().unwrap();
    let plans = [CI, LINT].map(|path| {
        let (push, pull) = skipped_plans(path);
        (path, push, Some(pull))
    });
    let mut h = approving_host(memory(), keys.path(), plans.into()).await;
    let worker = start_output_worker(&mut h);
    let alice = h.login().await;
    let checkout = Checkout::new(&h, enable_pushes(&h, &alice).await).await;
    std::fs::write(checkout.dir.path().join(LINT), SKIPPED).unwrap();
    let commit = checkout.commit(CI, SKIPPED).await;
    checkout.push("main").await;
    let runs = async |count: usize| {
        ended(&h, &alice, count).await;
        let mut runs = Vec::new();
        for run in h.json(RUNS, &alice).await["runs"].as_array().unwrap() {
            let detail = format!("{RUNS}/{}", run["id"].as_str().unwrap());
            runs.push(h.json(&detail, &alice).await["run"].take());
        }
        runs
    };
    let paths = |runs: &[Value]| {
        let mut paths: Vec<_> = runs.iter().map(|run| run["path"].clone()).collect();
        paths.sort_by_key(|path| path.to_string());
        paths
    };
    let pushed = runs(2).await;
    assert_eq!(paths(&pushed), [CI, LINT]);
    assert!(pushed.iter().all(|run| run["commit"] == commit));
    assert_eq!(pushed[0]["event"], pushed[1]["event"]);

    let listing = h.json(ROUTE, &alice).await;
    let required = listing["pull_request_workflows"].as_array().unwrap();
    let names: Vec<_> = required.iter().map(|workflow| &workflow["path"]).collect();
    assert_eq!(names, [CI, LINT]);
    let required = [&required[0]["id"], &required[1]["id"]];
    let rules =
        json!({"expected_version":1,"rules":[{"branch":"main","required_workflows":required}]});
    let path = "/api/repos/team/private/settings/branch-protections";
    let saved = h.write(Method::PUT, path, &alice, rules).await;
    saved.error_for_status().unwrap();
    checkout.git(&["switch", "-c", "topic"]).await;
    checkout.commit("topic", "first").await;
    checkout.push("topic").await;
    let number = propose(&h, &alice, "topic").await;
    let tested = &runs(4).await[..2];
    assert_eq!(paths(tested), [CI, LINT]);
    // The title of the pull request, not that of its test merge.
    let listed = h.json(RUNS, &alice).await;
    assert_eq!(listed["runs"][0]["revision"]["title"], "topic");
    assert_eq!(tested[0]["commit"], tested[1]["commit"]);
    let kept = kept_commits(&h.server.repositories.values()[0]).await;
    assert_eq!(json!(kept), json!([tested[0]["commit"]]));
    let pull = h.json(&format!("{PULLS}/{number}"), &alice).await;
    let checks = pull["merge_requirements"]["checks"].as_array().unwrap();
    assert_eq!(checks.len(), 2);

    // The pull request cannot replace the definition that tests it. The other
    // workflow still runs.
    let changed = SKIPPED.replace("exit", "exit 0");
    let head = checkout.commit(LINT, &changed).await;
    checkout.push("topic").await;
    let newest = &runs(5).await[0];
    assert_eq!(newest["path"], CI);
    assert_eq!(newest["pull"]["head_oid"], head);
    let skipped = "/api/repos/team/private/actions/skipped";
    let skipped = h.json(skipped, &alice).await["events"].take();
    assert_eq!(skipped.as_array().unwrap().len(), 1);
    assert_eq!(skipped[0]["path"], LINT);
    assert_eq!(skipped[0]["code"], "definition");
    close_with_worker(h, worker).await;
}

// The run that tests a pull request again without a change of its own.
async fn refreshed(h: &Harness, alice: &str) -> Value {
    let wait = async {
        loop {
            let runs = h.json(RUNS, alice).await["runs"].take();
            for run in runs.as_array().unwrap() {
                let detail = format!("{RUNS}/{}", run["id"].as_str().unwrap());
                let run = h.json(&detail, alice).await["run"].take();
                if run["pull"]["activity"] == "base_refresh" {
                    return run;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(60), wait)
        .await
        .unwrap()
}

// No approval covers the new version of a workflow that the base branch gets.
// Once an operator approves it, neither that push nor the open pull request
// needs another one.
#[tokio::test(flavor = "multi_thread")]
async fn an_operator_approves_a_new_workflow_version_without_a_restart() {
    use ed25519_dalek::SigningKey;

    let keys = tempfile::tempdir().unwrap();
    let mut h = skipping_host(memory(), keys.path()).await;
    let worker = start_output_worker(&mut h);
    let alice = h.login().await;
    let checkout = Checkout::new(&h, enable_pushes(&h, &alice).await).await;
    checkout.commit(CI, SKIPPED).await;
    checkout.push("main").await;
    checkout.git(&["switch", "-c", "topic"]).await;
    checkout.commit("topic", "first").await;
    checkout.push("topic").await;
    propose(&h, &alice, "topic").await;
    let opened = ended(&h, &alice, 2).await["run"].take();
    checkout.git(&["switch", "main"]).await;
    let changed = SKIPPED.replace("exit", "exit 0");
    let moved = checkout.commit(CI, &changed).await;
    checkout.push("main").await;
    let skipped = async {
        loop {
            let events = h
                .json("/api/repos/team/private/actions/skipped", &alice)
                .await;
            let events = events["events"].as_array().unwrap().clone();
            if events.len() == 2 {
                return events;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    };
    let skipped = tokio::time::timeout(std::time::Duration::from_secs(60), skipped).await;
    for event in skipped.unwrap() {
        assert_eq!(event["code"], "unapproved", "{event}");
    }

    let approvals = keys.path().join("approvals");
    let current = std::fs::read(approvals.join("policy-0.json")).unwrap();
    let mut next: Value = serde_json::from_slice(&current).unwrap();
    let (push, pull) = planned_at(CI, &changed);
    next["plan_digest"] = pull.into();
    next["trusted_branch"]["push_plan_digest"] = push.into();
    let issuer = SigningKey::from_bytes(&ISSUER);
    crate::tests::actions::approve(&approvals, "next", &issuer, &next);
    let host = h.executor.clone().unwrap();
    host.approvals.reload().await;
    let run = refreshed(&h, &alice).await;
    assert_eq!(run["pull"]["base_oid"], moved);
    assert_ne!(run["enrollment"], opened["enrollment"]);
    ended(&h, &alice, 4).await;
    let runs = h.json(RUNS, &alice).await["runs"].take();
    let pushes = runs.as_array().unwrap().iter();
    let mut pushes = pushes.filter(|run| run["trigger"] == "push");
    assert!(pushes.any(|run| run["commit"] == moved), "{runs}");
    let skipped = "/api/repos/team/private/actions/skipped";
    let left = h.json(skipped, &alice).await["events"].take();
    let left: Vec<_> = left.as_array().unwrap().iter().collect();
    assert!(left.iter().all(|event| event["trigger"] == "pull_request"));
    close_with_worker(h, worker).await;
}

// Jobs of a repository can use a private action once an approval names its
// repository, whoever starts them.
#[tokio::test(flavor = "multi_thread")]
async fn an_operator_lets_a_repository_use_private_actions_and_runner_labels() {
    use ed25519_dalek::SigningKey;

    let keys = tempfile::tempdir().unwrap();
    let every = || "any".to_owned();
    let plans = vec![(CI, every(), Some(every()))];
    let mut h = approving_host(memory(), keys.path(), plans).await;
    let worker = start_output_worker(&mut h);
    let alice = h.login().await;
    Checkout::tools(&h, &alice).await;
    let id = h.server.repositories.named("team", "tools").unwrap().id;
    let checkout = Checkout::new(&h, enable_pushes(&h, &alice).await).await;
    let source = SKIPPED
        .replace("{run: exit}", "{uses: team/tools/lint@v1}")
        .replace("ubuntu-latest", "ubuntu-22.04")
        .replace("push,", "push, workflow_dispatch,");
    let commit = checkout.commit(CI, &source).await;
    checkout.push("main").await;
    let skipped = "/api/repos/team/private/actions/skipped";
    let refused = async |code: &str| {
        let event = async {
            loop {
                let skips = h.json(skipped, &alice).await;
                let event = &skips["events"][0];
                if event["code"] == code {
                    return event["reason"].clone();
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        };
        let event = tokio::time::timeout(std::time::Duration::from_secs(60), event);
        event.await.unwrap()
    };
    let reason = refused("unsupported").await;
    assert_eq!(reason, "unavailable action repository");

    let approvals = keys.path().join("approvals");
    let current = std::fs::read(approvals.join("policy-0.json")).unwrap();
    let mut next: Value = serde_json::from_slice(&current).unwrap();
    let issuer = SigningKey::from_bytes(&ISSUER);
    next["actions"] = json!([id]);
    crate::tests::actions::approve(&approvals, "policy-0", &issuer, &next);
    h.executor.clone().unwrap().approvals.reload().await;
    refused("unapproved").await;
    let route = format!("{ROUTE}/ci.yml/plan");
    let event = json!({"event":"push","branch":"main"});
    let plan = h.write(Method::POST, &route, &alice, event).await;
    let plan = plan.json::<Value>().await.unwrap();
    assert_eq!(plan["runner_labels"], json!(["ubuntu-22.04"]));
    next["runner_labels"] = plan["runner_labels"].clone();
    crate::tests::actions::approve(&approvals, "policy-0", &issuer, &next);
    h.executor.clone().unwrap().approvals.reload().await;
    let pushed = ended(&h, &alice, 1).await;
    assert_eq!(pushed["run"]["commit"], commit);
    assert_eq!(h.json(skipped, &alice).await["events"], json!([]));

    let request = json!({"submission_id":uuid::Uuid::now_v7(),"expected_commit":commit});
    let route = format!("{ROUTE}/ci.yml/dispatch");
    let requested = h.write(Method::POST, &route, &alice, request).await;
    assert_eq!(requested.status(), StatusCode::ACCEPTED);
    ended(&h, &alice, 2).await;
    checkout.git(&["switch", "-c", "topic"]).await;
    checkout.commit("topic", "first").await;
    checkout.push("topic").await;
    propose(&h, &alice, "topic").await;
    let tested = ended(&h, &alice, 3).await;
    assert_eq!(tested["run"]["pull"]["activity"], "opened");
    close_with_worker(h, worker).await;
}

// A result counts only under the approval of its run. The next update of the
// pull request can be far away, so the server asks for a new one.
#[tokio::test(flavor = "multi_thread")]
async fn open_pull_requests_are_tested_again_once_their_approval_returns() {
    let keys = tempfile::tempdir().unwrap();
    let mut h = skipping_host(memory(), keys.path()).await;
    let alice = h.login().await;
    let checkout = Checkout::new(&h, enable_pushes(&h, &alice).await).await;
    checkout.commit(CI, SKIPPED).await;
    checkout.push("main").await;
    checkout.git(&["switch", "-c", "topic"]).await;
    checkout.commit("topic", "first").await;
    checkout.push("topic").await;
    propose(&h, &alice, "topic").await;
    let host = h.executor.clone().unwrap();
    let [approval, away] =
        ["approvals/policy-0.json", "policy-0.json"].map(|p| keys.path().join(p));
    std::fs::rename(&approval, &away).unwrap();
    host.approvals.reload().await;
    // As the server reports it, which no reply shows.
    let cells = h.server.cells().unwrap();
    let repo = h.server.repositories.values()[0].id;
    let request = crate::app::mutation_identity().unwrap();
    let ended = cells.command::<Approved>(repo, request, Names::default());
    let ended = ended.await;
    assert!(ended.unwrap().output);
    std::fs::rename(&away, &approval).unwrap();
    host.approvals.reload().await;

    let worker = start_output_worker(&mut h);
    refreshed(&h, &alice).await;
    close_with_worker(h, worker).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn runs_start_while_maintenance_holds_every_permit() {
    let keys = tempfile::tempdir().unwrap();
    let mut h = skipping_host(memory(), keys.path()).await;
    let worker = start_output_worker(&mut h);
    let alice = h.login().await;
    let checkout = Checkout::new(&h, enable_pushes(&h, &alice).await).await;
    let permits = h.server.maintenance_admission.clone();
    let count = u32::try_from(permits.available_permits()).unwrap();
    let _maintenance = permits.acquire_many_owned(count).await.unwrap();

    checkout.commit(CI, SKIPPED).await;
    checkout.push("main").await;
    ended(&h, &alice, 1).await;
    checkout.git(&["switch", "-c", "topic"]).await;
    checkout.commit("topic", "first").await;
    checkout.push("topic").await;
    propose(&h, &alice, "topic").await;
    ended(&h, &alice, 2).await;
    // The base branch moves: its own run and a new test merge.
    checkout.git(&["switch", "main"]).await;
    checkout.commit("base", "moved").await;
    checkout.push("main").await;
    ended(&h, &alice, 4).await;
    close_with_worker(h, worker).await;
}

// The check limit ends a run before its plan reaches an attempt.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_over_the_check_limit_cannot_be_rerun() {
    let keys = tempfile::tempdir().unwrap();
    let store =
        crab_storage::Store::new(std::sync::Arc::new(object_store::memory::InMemory::new()));
    let mut h = skipping_host(store, keys.path()).await;
    let worker = start_output_worker(&mut h);
    let alice = h.login().await;
    let checkout = Checkout::new(&h, enable_pushes(&h, &alice).await).await;
    checkout.commit(CI, SKIPPED).await;
    checkout.push("main").await;
    ended(&h, &alice, 1).await;

    let commit = checkout.commit("full", "full").await;
    checkout.git(&["branch", "staging"]).await;
    checkout.push("staging").await;
    for _ in 0..100 {
        let report = json!({
            "request_id":uuid::Uuid::now_v7(),"head_sha":commit,"name":"ci",
            "status":"completed","conclusion":"success",
            "output":{"title":"Manual","summary":"Reported by a user"}
        });
        let checks = "/api/repos/team/private/check-runs";
        let reported = h.write(Method::POST, checks, &alice, report).await;
        reported.error_for_status().unwrap();
    }
    checkout.push("main").await;
    let limited = async {
        loop {
            let page = h.json(RUNS, &alice).await;
            let run = &page["runs"][0];
            if run["status"] == "check_limit" {
                return format!("{RUNS}/{}", run["id"].as_str().unwrap());
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    };
    let detail = tokio::time::timeout(std::time::Duration::from_secs(60), limited)
        .await
        .unwrap();
    let request = json!({"submission_id":uuid::Uuid::now_v7(),"expected_attempt":1});
    let refused = h
        .write(Method::POST, &format!("{detail}/rerun"), &alice, request)
        .await;
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    close_with_worker(h, worker).await;
}

// The commits that the private refs of events and runs keep, in order.
async fn kept_commits(repo: &crate::repository::Repository) -> Vec<String> {
    let view = repo.open_ref_view().await.unwrap();
    let refs = view.refs().iter();
    let refs = refs.filter(|(name, _)| name.starts_with(crate::git::ACTIONS_EVENTS));
    let mut commits = refs.map(|(_, oid)| oid.clone()).collect::<Vec<_>>();
    commits.sort();
    commits
}

// The former owner leaves three unplanned events and an ended run. None of them
// can start, but only the new owner can remove their private refs: the previous
// tip of the branch and the source of the run.
#[tokio::test(flavor = "multi_thread")]
async fn a_transfer_removes_the_private_refs_of_the_former_owner() {
    use std::{sync::Arc, time::Duration};

    let keys = tempfile::tempdir().unwrap();
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let mut h = remote_host(store, keys.path(), "b".repeat(64), "a".repeat(64)).await;
    let id = h.server.repositories.values()[0].id;
    let alice = h.login().await;
    let checkout = Checkout::new(&h, enable_pushes(&h, &alice).await).await;
    let workflow = "on: [push, pull_request, workflow_dispatch]\npermissions: {}\njobs:\n  ci:\n    if: false\n    runs-on: ubuntu-latest\n    steps: [{run: exit}]\n";
    checkout.commit(CI, workflow).await;
    checkout.push("main").await;
    allow_rewrites(&h, &alice).await;
    checkout.git(&["commit", "--amend", "-m", "again"]).await;
    let commit = checkout.git(&["rev-parse", "HEAD"]).await;
    checkout.push("+main").await;
    checkout.git(&["switch", "-c", "topic"]).await;
    checkout.commit("topic", "first").await;
    checkout.push("topic").await;
    propose(&h, &alice, "topic").await;
    let body = json!({"submission_id":uuid::Uuid::now_v7(),"expected_commit":commit,
        "inputs":{},"short_source":true});
    let path = format!("{ROUTE}/ci.yml/dispatch");
    let sent = h.write(Method::POST, &path, &alice, body).await;
    assert_eq!(sent.status(), StatusCode::ACCEPTED);
    let run = ended(&h, &alice, 1).await["run"].take();
    let run: crate::cells::actions::Run = serde_json::from_value(run).unwrap();
    let host = h.executor.clone().unwrap();
    assert!(host.installed(&run));
    let policy = host.approvals.current().policy(id).unwrap();
    let approved = crate::cells::actions::Run {
        push: Some(crate::cells::repository::actions::push::Origin {
            plan: "e".repeat(64),
            previous: None,
            comparison: None,
        }),
        plan_digest: "b".repeat(64),
        enrollment: Some(policy.workflows[0].enrollment.clone()),
        ..run.clone()
    };
    let now = crate::cells::unix_now_ms().unwrap();
    assert!(!host.revoked(&approved, now));
    h.server.finish_maintenance().await.unwrap();

    let held = async |h: &Harness| {
        let repo = h.server.repositories.by_id(id).unwrap();
        kept_commits(&repo).await.len()
    };
    assert_eq!(held(&h).await, 2);
    let epoch = h.server.repositories.by_id(id).unwrap().ownership_epoch;
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    let profile = json!({"request_id":uuid::Uuid::now_v7(),"handle":"bob","name":"Bob"});
    let offer = json!({"request_id":uuid::Uuid::now_v7(),"version":0,"name":"private",
        "recipient":{"kind":"account","handle":"bob"}});
    let send = async |path: &str, cookie: &str, body| {
        let response = h.write(Method::POST, path, cookie, body).await;
        response.error_for_status().unwrap()
    };
    send("/api/profile", &bob, profile).await;
    let path = format!("/api/repositories/{id}/transfer");
    let offer: Value = send(&path, &alice, offer).await.json().await.unwrap();
    let path = format!(
        "/api/repository-transfers/{}",
        offer["id"].as_str().unwrap()
    );
    let accept = json!({"decision":"accept"});
    let accepted = h.write(Method::PUT, &path, &bob, accept).await;
    accepted.error_for_status().unwrap();
    assert_ne!(
        h.server.repositories.by_id(id).unwrap().ownership_epoch,
        epoch
    );
    // No host drives a job of the former owner, whatever the Cell knows yet.
    assert!(!host.installed(&run));
    assert!(host.revoked(&approved, now));
    let worker = start_output_worker(&mut h);
    tokio::time::timeout(Duration::from_secs(90), async {
        while held(&h).await > 0 {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .unwrap();
    close_with_worker(h, worker).await;
}

// A deleted repository refuses the publication that removes the refs of an
// ended run. Its Cell must not ask for it again until somebody restores it.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_repository_removes_its_private_refs_once_it_is_restored() {
    use crate::{server::management::action_sources, tests::http::organizations};
    use std::time::Duration;
    use tokio::time::timeout;

    let store =
        crab_storage::Store::new(std::sync::Arc::new(object_store::memory::InMemory::new()));
    let mut h = Harness::new_with_store_and_prefix(false, false, store, "deleted").await;
    let mut requests = h.source_work.take().unwrap();
    let (organization, ..) = organizations::bootstrap(&h).await;
    let alice = h.login().await;
    let repo = organizations::repository(&h, organization, &alice, "library").await;
    let owner = &repo.config.owner;
    let grant = json!({"owner":owner,"repository":"library","access":"write"});
    let token = h.write(Method::POST, "/api/git-token", &alice, grant).await;
    let token: Value = token.error_for_status().unwrap().json().await.unwrap();
    let mut checkout = Checkout::new(&h, token["token"].as_str().unwrap().into()).await;
    checkout.remote = format!("{}/git/{owner}/library.git", h.origin);
    let workflow = "on: workflow_dispatch\npermissions: {}\njobs:\n  ci:\n    if: false\n    runs-on: ubuntu-latest\n    steps: [{run: exit}]\n";
    let commit = checkout.commit(CI, workflow).await;
    checkout.push("main").await;
    let session = h.json("/api/session", &alice).await;
    let path = format!("/api/repos/{owner}/library/actions/workflows/ci.yml/dispatch");
    let sent = h
        .http
        .post(format!("{}{path}", h.origin))
        .header(header::COOKIE, &alice)
        .header(header::ORIGIN, &h.origin)
        .header("x-csrf-token", session["csrf"].as_str().unwrap())
        .header("x-crab-repository-id", repo.id.to_string())
        .json(
            &json!({"submission_id":uuid::Uuid::now_v7(),"expected_commit":commit,
            "inputs":{},"short_source":true}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(sent.status(), StatusCode::ACCEPTED);
    let wait = Duration::from_secs(90);
    let first = timeout(wait, requests.recv()).await.unwrap().unwrap();
    assert!(!kept_commits(&repo).await.is_empty());

    let deletion = organizations::delete(&h, &alice, &repo).await;
    let (forward, items) = tokio::sync::mpsc::channel(1);
    let worker = tokio::spawn(action_sources::run(h.server.clone(), items));
    forward.send(first).await.unwrap();
    // A test source asks again after five seconds.
    let quiet = async {
        while let Ok(item) = timeout(Duration::from_secs(12), requests.recv()).await {
            forward.send(item.unwrap()).await.unwrap();
        }
    };
    timeout(wait, quiet).await.unwrap();
    assert!(!kept_commits(&repo).await.is_empty());

    let path = format!(
        "/api/organizations/{organization}/deleted-repositories/{}",
        repo.id
    );
    let restore = json!({"deletion_id":deletion});
    let restored = h.write(Method::PUT, &path, &alice, restore).await;
    restored.error_for_status().unwrap();
    timeout(wait, async {
        while !kept_commits(&repo).await.is_empty() {
            if let Ok(item) = timeout(Duration::from_millis(200), requests.recv()).await {
                forward.send(item.unwrap()).await.unwrap();
            }
        }
    })
    .await
    .unwrap();
    close_with_worker(h, worker).await;
}

// The directory of every object that is stored like this one.
fn collection(path: &object_store::path::Path) -> object_store::path::Path {
    let parts: Vec<_> = path.parts().collect();
    parts[..parts.len() - 2].iter().cloned().collect()
}

struct Dispatcher {
    h: Harness,
    origin: std::sync::Arc<crate::tests::auth_state::DelayedAuth>,
    alice: String,
    commit: String,
}

impl Dispatcher {
    // Its approval matches no plan, but it enables real publication decisions.
    async fn new(keys: &std::path::Path) -> Self {
        let origin = std::sync::Arc::new(crate::tests::auth_state::DelayedAuth::default());
        let store = crab_storage::Store::new(origin.clone());
        let h = remote_host(store, keys, "b".repeat(64), "a".repeat(64)).await;
        let alice = h.login().await;
        let checkout = Checkout::new(&h, enable_pushes(&h, &alice).await).await;
        let workflow = "on: {workflow_dispatch: {inputs: {lane: {type: string}}}}\npermissions: {}\njobs:\n  ci:\n    runs-on: ubuntu-latest\n    steps: [{run: exit}]\n";
        let commit = checkout.commit(CI, workflow).await;
        checkout.push("main").await;
        h.server.finish_maintenance().await.unwrap();
        Self {
            h,
            origin,
            alice,
            commit,
        }
    }

    async fn dispatch(&self, id: uuid::Uuid, lane: &str) -> StatusCode {
        let body = json!({"submission_id":id,"expected_commit":self.commit,
            "inputs":{"lane":lane},"short_source":true});
        let path = format!("{ROUTE}/ci.yml/dispatch");
        let response = self.h.write(Method::POST, &path, &self.alice, body).await;
        response.status()
    }

    // The publisher unwinds at its first write to this collection.
    async fn interrupt(&self, example: object_store::path::Path) -> uuid::Uuid {
        let id = uuid::Uuid::now_v7();
        let (entered, _) = tokio::sync::oneshot::channel();
        let (_, release) = tokio::sync::oneshot::channel();
        *self.origin.next_create_prefix.lock().unwrap() =
            Some(crate::tests::auth_state::PausedPut {
                path: collection(&example),
                entered,
                release,
            });
        // An earlier publisher that unwound can still hold its branch lease.
        let wait = async {
            while self.origin.next_create_prefix.lock().unwrap().is_some() {
                let status = self.dispatch(id, "first").await;
                assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(90), wait)
            .await
            .unwrap();
        id
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_interrupted_dispatch_is_settled_without_its_requester() {
    use std::time::Duration;

    let keys = tempfile::tempdir().unwrap();
    let mut site = Dispatcher::new(keys.path()).await;
    let layout = site.h.server.repositories.values()[0].layout.clone();
    let hash = "0".repeat(64);
    // Git accepts a capture after its capsule is stored and before its plan is.
    let unpublished = site.interrupt(layout.capsule_path(&hash)).await;
    let published = site.interrupt(layout.capsule_plan_intent_path(&hash)).await;
    let interrupted_ms = crate::cells::unix_now_ms().unwrap();
    let worker = start_output_worker(&mut site.h);
    let run = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let runs = site.h.json(RUNS, &site.alice).await["runs"].take();
            if let Some(run) = runs[0]["id"].as_str() {
                return site.h.json(&format!("{RUNS}/{run}"), &site.alice).await["run"].take();
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(run["event"], json!(published));
    assert!(run["queued_ms"].as_i64().unwrap() < interrupted_ms);
    // Another request can use the ID only after its reservation is gone.
    tokio::time::timeout(Duration::from_secs(60), async {
        while site.dispatch(unpublished, "second").await != StatusCode::ACCEPTED {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    let page = site.h.json(RUNS, &site.alice).await;
    assert_eq!(page["runs"].as_array().unwrap().len(), 2);
    close_with_worker(site.h, worker).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_recovered_dispatch_needs_the_current_access_of_its_requester() {
    use crate::cells::repository::actions::push::Work;

    let keys = tempfile::tempdir().unwrap();
    let mut site = Dispatcher::new(keys.path()).await;
    let mut work = site.h.source_work.take().unwrap();
    let repo = site.h.server.repositories.values()[0].clone();
    let example = repo.layout.capsule_plan_intent_path(&"0".repeat(64));
    site.interrupt(example).await;
    let pending = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            if let Work::Capture(pending) = work.recv().await.unwrap() {
                return pending;
            }
        }
    })
    .await
    .unwrap();
    let members = repo.config.members.clone();
    let mut revoked = members.clone();
    revoked[0].access = crate::RepositoryAccess::Read;
    revoked[1].access = crate::RepositoryAccess::Admin;
    let catalog = site.h.server.catalog().unwrap();
    catalog
        .set_members("team", "private", revoked, true)
        .await
        .unwrap();
    let repo = site.h.server.repositories.values()[0].clone();
    let settled = super::settle_capture(&site.h.server, &repo, *pending).await;
    assert!(matches!(settled, Err(crate::app::Error::Forbidden)));
    assert_eq!(site.h.json(RUNS, &site.alice).await["runs"], json!([]));
    site.h.close().await;
}

// The head push reads the base branch and then waits. The base moves before
// the head lands, so neither push alone knows the comparison to test.
#[tokio::test(flavor = "multi_thread")]
async fn overlapping_pushes_test_the_comparison_that_both_leave() {
    let keys = tempfile::tempdir().unwrap();
    let origin = std::sync::Arc::new(crate::tests::auth_state::DelayedAuth::default());
    let mut h = skipping_host(crab_storage::Store::new(origin.clone()), keys.path()).await;
    let worker = start_output_worker(&mut h);
    let alice = h.login().await;
    let checkout = Checkout::new(&h, enable_pushes(&h, &alice).await).await;
    checkout.commit(CI, SKIPPED).await;
    checkout.push("main").await;
    checkout.git(&["switch", "-c", "topic"]).await;
    checkout.commit("topic", "first").await;
    checkout.push("topic").await;
    propose(&h, &alice, "topic").await;
    ended(&h, &alice, 2).await;
    h.server.finish_maintenance().await.unwrap();

    // This ordering requires a provider ref lease. A logged push can
    // publish a valid intermediate comparison while the head is paused.
    let repo = h.server.repositories.values()[0].clone();
    let direct = crate::git::receive::fence::hold_refs(&h.server, &repo)
        .await
        .unwrap()
        .unwrap();
    let (head, resume, pushing) = checkout.hold_push(&h, &origin, "topic").await;
    // The paused push leases its branch, so the moved base is not tested yet.
    checkout.git(&["switch", "main"]).await;
    let base = checkout.commit("base", "moved").await;
    checkout.push("main").await;
    ended(&h, &alice, 3).await;
    resume.send(()).unwrap();
    assert!(pushing.await.status.success());
    drop(direct);

    let tested = async {
        loop {
            let id = h.json(RUNS, &alice).await["runs"][0]["id"].take();
            let detail = format!("{RUNS}/{}", id.as_str().unwrap());
            let pull = h.json(&detail, &alice).await["run"]["pull"].take();
            if [&pull["base_oid"], &pull["head_oid"]] == [&base, &head] {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(90), tested)
        .await
        .unwrap();
    close_with_worker(h, worker).await;
}

// Both pushes wait for their turn, so they share one decision. The push of the
// base starts its own run, and the pull request needs a test of both commits.
#[tokio::test(flavor = "multi_thread")]
async fn pushes_that_share_a_decision_run_the_workflows_of_both() {
    let site = Merging::new(memory()).await;
    site.propose("topic", &site.first).await;
    ended(&site.h, &site.alice, 2).await;
    let head = site.checkout.commit("head", "head").await;
    site.checkout.git(&["switch", "main"]).await;
    let base = site.checkout.commit("base", "base").await;
    site.share_decision(async {}).await;

    let tested = async {
        loop {
            let runs = site.h.json(RUNS, &site.alice).await["runs"].take();
            let (mut pushed, mut merged) = (false, false);
            for run in runs.as_array().unwrap() {
                let detail = format!("{RUNS}/{}", run["id"].as_str().unwrap());
                let run = site.h.json(&detail, &site.alice).await["run"].take();
                pushed |= run["push"].is_object() && run["commit"] == base;
                let pull = [&run["pull"]["base_oid"], &run["pull"]["head_oid"]];
                merged |= pull == [&base, &head];
            }
            if pushed && merged {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(90), tested)
        .await
        .unwrap();
    site.close().await;
}

// The queue fills after both pushes have passed the first check. A refused event
// would reject the push of the other writer as well.
#[tokio::test(flavor = "multi_thread")]
async fn a_full_queue_only_skips_the_run_of_a_push_in_a_shared_decision() {
    let site = Merging::new(memory()).await;
    site.checkout.git(&["branch", "topic"]).await;
    site.checkout.push("topic").await;
    let base = site.checkout.commit("base", "base").await;
    site.checkout.git(&["switch", "topic"]).await;
    site.checkout.commit("head", "head").await;
    site.share_decision(site.command::<SetQueue>(Some(100)))
        .await;
    let event = site.skipped().await;
    assert_eq!(event["code"], "queue_full");
    assert_eq!(event["commit"], base);
    site.close().await;
}

// Validation has already compared the workflow files of both commits. Only a
// changed one makes the completion of a push read its branch again.
#[tokio::test(flavor = "multi_thread")]
async fn a_push_that_keeps_the_workflows_costs_no_more_than_any_other() {
    let keys = tempfile::tempdir().unwrap();
    let origin = std::sync::Arc::new(crate::tests::auth_state::DelayedAuth::default());
    let h = skipping_host(crab_storage::Store::new(origin.clone()), keys.path()).await;
    let alice = h.login().await;
    let checkout = Checkout::new(&h, enable_pushes(&h, &alice).await).await;
    checkout.commit(CI, SKIPPED).await;
    checkout.push("main").await;
    checkout.git(&["branch", "side"]).await;
    checkout.push("side").await;
    h.server.finish_maintenance().await.unwrap();
    // Later work on the pushed commits must not count as part of a push.
    let permits = h.server.maintenance_admission.clone();
    let count = u32::try_from(permits.available_permits()).unwrap();
    let _maintenance = permits.acquire_many_owned(count).await.unwrap();

    let requests = || {
        let requests = origin.requests.lock().unwrap();
        requests.gets + requests.ranges + requests.heads + requests.puts + requests.lists
    };
    let changed = SKIPPED.replace("exit", "exit 1");
    let mut costs = Vec::new();
    for (branch, name, text) in [
        ("side", "side", "side"),
        ("main", "main", "main"),
        ("main", CI, &changed),
    ] {
        checkout.git(&["switch", branch]).await;
        checkout.commit(name, text).await;
        let before = requests();
        checkout.push(branch).await;
        costs.push(requests() - before);
    }
    // Measured: 73 for `side`, 81 for `main` and 141 for the changed workflow.
    assert!(costs[1] <= costs[0] + 15, "{costs:?}");
    assert!(costs[1] + 30 < costs[2], "{costs:?}");
    h.close().await;
}

// The trusted branch has run its first commit. In these tests Crab itself moves
// the branch, so no push from Git announces the commit that has to run next.
struct Merging {
    h: Harness,
    worker: tokio::task::JoinHandle<crate::Result<()>>,
    alice: String,
    checkout: Checkout,
    first: String,
    _keys: tempfile::TempDir,
}

const PULLS: &str = "/api/repos/team/private/pulls";

impl Merging {
    async fn new(store: crab_storage::Store) -> Self {
        let keys = tempfile::tempdir().unwrap();
        let mut h = skipping_host(store, keys.path()).await;
        let worker = start_output_worker(&mut h);
        let alice = h.login().await;
        let checkout = Checkout::new(&h, enable_pushes(&h, &alice).await).await;
        let first = checkout.commit(CI, SKIPPED).await;
        checkout.push("main").await;
        ended(&h, &alice, 1).await;
        Self {
            h,
            worker,
            alice,
            checkout,
            first,
            _keys: keys,
        }
    }

    // Adds a commit to a new branch. Returns the pull request that offers it.
    async fn propose(&self, branch: &str, start: &str) -> Value {
        self.checkout.git(&["switch", "-c", branch, start]).await;
        self.checkout.commit(branch, branch).await;
        self.checkout.push(branch).await;
        propose(&self.h, &self.alice, branch).await
    }

    // A request to merge the two commits that the pull request compares now.
    async fn request(&self, pull: &Value, method: &str) -> Value {
        let detail = self.h.json(&format!("{PULLS}/{pull}"), &self.alice).await;
        json!({"request_id":uuid::Uuid::now_v7(),"version":detail["version"],"method":method,
            "base_oid":detail["base_oid"],"head_oid":detail["head_oid"]})
    }

    async fn write(&self, method: Method, path: &str, body: &Value) -> Value {
        let sent = self.h.write(method, path, &self.alice, body.clone()).await;
        let status = sent.status();
        let text = sent.text().await.unwrap();
        assert!(status.is_success(), "{path}: {status} {text}");
        serde_json::from_str(&text).unwrap_or_default()
    }

    // Returns the commit that the merge leaves on the trusted branch.
    async fn merge(&self, pull: &Value, request: &Value) -> Value {
        let path = format!("{PULLS}/{pull}/merge");
        self.write(Method::POST, &path, request).await["merge"]["commit_oid"].take()
    }

    // The newest of exactly this many runs tests this commit as a push.
    async fn pushed(&self, count: usize, commit: &Value) {
        let run = ended(&self.h, &self.alice, count).await["run"].take();
        assert_eq!(run["commit"], *commit);
        assert_eq!(run["reference"], "refs/heads/main");
        assert!(run["push"].is_object());
    }

    // Pushes `main` and `topic` at the same time, so that one decision covers
    // both. `prepare` runs right before it.
    async fn share_decision(&self, prepare: impl Future<Output = ()>) {
        use crate::cells::repository::git_publication::Admit;

        self.h.server.finish_maintenance().await.unwrap();
        let repo = self.h.server.repositories.values()[0].clone();
        let decisions = async || {
            let cells = self.h.server.cells().unwrap();
            let admission = cells.query::<Admit>(repo.id, None, ()).await.unwrap();
            admission.output.recent.len()
        };
        // This exercises the direct publisher's grouping and GC fences.
        // Hold direct admission before either push starts its log session.
        let _direct = crate::git::receive::fence::hold_refs(&self.h.server, &repo)
            .await
            .unwrap();
        let earlier = decisions().await;
        let turn = repo.git_publication.lock().await;
        tokio::join!(
            self.checkout.push("main"),
            self.checkout.push("topic"),
            async {
                while repo.git_batches.waiting().await < 2 {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                prepare.await;
                drop(turn);
            }
        );
        assert_eq!(decisions().await, earlier + 1);
    }

    // Waits for an event that starts no run.
    async fn skipped(&self) -> Value {
        let settled = async {
            loop {
                let path = "/api/repos/team/private/actions/skipped";
                let event = self.h.json(path, &self.alice).await["events"][0].take();
                if event.is_object() {
                    return event;
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(60), settled)
            .await
            .unwrap()
    }

    async fn command<M: crate::cells::application::Mutation>(&self, input: M::Input) -> M::Output {
        let repo = &self.h.server.repositories.values()[0];
        let cell = self.h.server.cells().unwrap().repository(repo.id).unwrap();
        let request = crate::app::mutation_identity().unwrap();
        let sent = cell.client.command::<M>(&cell.target, request, input);
        sent.await.unwrap().output
    }

    async fn close(self) {
        close_with_worker(self.h, self.worker).await;
    }
}

fn memory() -> crab_storage::Store {
    crab_storage::Store::new(std::sync::Arc::new(object_store::memory::InMemory::new()))
}

#[tokio::test(flavor = "multi_thread")]
async fn every_merge_method_runs_the_push_workflow_of_the_base_branch() {
    let origin = std::sync::Arc::new(crate::tests::auth_state::DelayedAuth::default());
    let calls = || std::mem::take(&mut *origin.requests.lock().unwrap());
    let site = Merging::new(crab_storage::Store::new(origin.clone())).await;
    let mut runs = 1;
    for method in ["merge_commit", "squash", "rebase", "fast_forward"] {
        let mut start = site.first.clone();
        if method == "fast_forward" {
            let checkout = &site.checkout;
            let fetch = ["fetch", &checkout.remote, "main"];
            assert!(git::with_http_token(checkout.dir.path(), &checkout.token, &fetch).await);
            start = "FETCH_HEAD".into();
        }
        let pull = site.propose(method, &start).await;
        ended(&site.h, &site.alice, runs + 1).await;
        let request = site.request(&pull, method).await;
        let _ = calls();
        let commit = site.merge(&pull, &request).await;
        runs += 2;
        site.pushed(runs, &commit).await;
        let cost = calls();
        assert!(
            cost.gets + cost.heads <= 2048 && cost.puts <= 160,
            "{cost:?}"
        );
        assert!(cost.lists <= 64 && cost.deletes <= 16, "{cost:?}");
    }
    site.close().await;
}

// The queue moves the branch to a commit that Crab prepared and tested before.
#[tokio::test(flavor = "multi_thread")]
async fn a_queued_merge_runs_the_push_workflow_of_the_base_branch() {
    let site = Merging::new(memory()).await;
    let settings = "/api/repos/team/private/settings";
    let methods = json!({"expected_version":0,"enabled":["merge_commit"],
        "merge_queue_branches":[{"branch":"main","builds":1}]});
    let path = format!("{settings}/merge-methods");
    site.write(Method::PUT, &path, &methods).await;
    let rules = json!({"expected_version":1,"rules":[{"branch":"main","required_approvals":0,
        "required_checks":["gate"],"require_merge_queue":true}]});
    let path = format!("{settings}/branch-protections");
    site.write(Method::PUT, &path, &rules).await;
    let pull = site.propose("topic", &site.first).await;
    ended(&site.h, &site.alice, 2).await;
    let mut request = site.request(&pull, "merge_commit").await;
    request["queue"] = json!(true);
    let succeed = async |commit: &Value| {
        let path = format!(
            "/api/repos/team/private/statuses/{}",
            commit.as_str().unwrap()
        );
        let status = json!({"request_id":uuid::Uuid::now_v7(),"context":"gate","state":"success"});
        site.write(Method::POST, &path, &status).await;
    };
    succeed(&request["head_oid"]).await;
    let path = format!("{PULLS}/{pull}/auto-merge");
    site.write(Method::PUT, &path, &request).await;
    let queue = tokio::spawn(crate::api::auto_merge::run(site.h.server.clone()));
    let path = format!("{PULLS}/{pull}/merge-candidate");
    let prepared = async {
        loop {
            let candidate = site.h.json(&path, &site.alice).await["candidate"].take();
            if candidate["current"] == true {
                return candidate["commit"].clone();
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    };
    let commit = tokio::time::timeout(std::time::Duration::from_secs(60), prepared)
        .await
        .unwrap();
    succeed(&commit).await;
    site.pushed(3, &commit).await;
    site.h.server.cancellation.cancel();
    queue.await.unwrap().unwrap();
    site.close().await;
}

// Until the merge copies them, these commits exist only in the fork.
#[tokio::test(flavor = "multi_thread")]
async fn a_merged_fork_runs_the_push_workflow_of_its_upstream() {
    let site = Merging::new(memory()).await;
    let Merging { h, checkout, .. } = &site;
    h.initialize_directory().await;
    let id = h.server.repositories.values()[0].id;
    h.server
        .catalog()
        .unwrap()
        .mark_cell_ready(id)
        .await
        .unwrap();
    let public = h.publish(id).await;
    h.server.install_catalog(public).await.unwrap();

    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    h.choose_username(&bob, "bob").await;
    let send = async |path: &str, body: Value| {
        let sent = h.write(Method::POST, path, &bob, body).await;
        let status = sent.status();
        let text = sent.text().await.unwrap();
        assert!(status.is_success(), "{path}: {status} {text}");
        serde_json::from_str::<Value>(&text).unwrap()
    };
    let job = uuid::Uuid::now_v7();
    let input = json!({"request_id":job,"name":"fork","destination":"personal"});
    send("/api/repos/team/private/forks", input).await;
    let path = format!("/api/imports/git/{job}");
    let ready = async {
        while h.json(&path, &bob).await["state"] != "succeeded" {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(60), ready)
        .await
        .unwrap();
    let input = json!({"owner":"bob","repository":"fork","access":"write"});
    let token = send("/api/git-token", input).await["token"].take();
    let remote = format!("{}/git/bob/fork.git", h.origin);
    let fork = h.server.repositories.get(&("bob".into(), "fork".into()));
    let fork = fork.unwrap().id;

    let mut runs = 1;
    for method in ["fast_forward", "merge_commit"] {
        checkout.git(&["switch", "-c", method, &site.first]).await;
        let head = checkout.commit(method, method).await;
        let push = ["push", &remote, method];
        assert!(git::with_http_token(checkout.dir.path(), token.as_str().unwrap(), &push).await);
        let main = h.server.repositories.by_id(id).unwrap();
        let base = main.ref_oid("refs/heads/main").await.unwrap();
        let input = json!({"request_id":uuid::Uuid::now_v7(),"title":method,"body":"",
            "base_ref":"refs/heads/main","head_ref":format!("refs/heads/{method}"),
            "head_repository":fork,"expected":{"base_oid":base,"head_oid":head}});
        let pull = send(PULLS, input).await["number"].take();
        let request = site.request(&pull, method).await;
        let commit = site.merge(&pull, &request).await;
        runs += 1;
        site.pushed(runs, &commit).await;
    }
    site.close().await;
}

// Storage fails once the merge is decided. A retry or the next push publishes
// it, and its event has to follow exactly once.
#[tokio::test(flavor = "multi_thread")]
async fn an_interrupted_merge_completes_and_runs_its_push_workflow_once() {
    let (store, fail) = crate::git::receive::fault_plan_intent();
    let site = Merging::new(store).await;
    let mut runs = 1;
    for recovery in ["retry", "push"] {
        let pull = site.propose(recovery, &site.first).await;
        ended(&site.h, &site.alice, runs + 1).await;
        let request = site.request(&pull, "merge_commit").await;
        let path = format!("{PULLS}/{pull}/merge");
        fail(true);
        let failed = site
            .h
            .write(Method::POST, &path, &site.alice, request.clone())
            .await;
        fail(false);
        assert!(failed.status().is_server_error());
        if recovery == "push" {
            site.checkout.git(&["branch", "other"]).await;
            site.checkout.push("other").await;
        }
        let commit = site.merge(&pull, &request).await;
        runs += 2;
        site.pushed(runs, &commit).await;
    }
    site.close().await;
}

// Every private ref stores the object list of its whole history and slows down
// later requests. The branch keeps the commits of its events until a rewrite or
// a deletion takes some away. This rewrite removes `app/file`, which the new
// history does not show.
#[tokio::test(flavor = "multi_thread")]
async fn push_events_need_a_private_ref_only_when_their_branch_loses_commits() {
    let keys = tempfile::tempdir().unwrap();
    // No plan has these digests, so this policy observes events and runs none.
    let mut h = remote_host(memory(), keys.path(), "b".repeat(64), "a".repeat(64)).await;
    let alice = h.login().await;
    let repo = Checkout::new(&h, enable_pushes(&h, &alice).await).await;
    let workflow = "on: {push: {paths: [app/**]}}\npermissions: {}\njobs:\n  ci:\n    runs-on: ubuntu-latest\n    steps: [{run: exit}]\n";
    let id = h.server.repositories.values()[0].id;
    let kept = async |h: &Harness| kept_commits(&h.server.repositories.by_id(id).unwrap()).await;
    let first = repo.commit(CI, workflow).await;
    repo.push("main").await;
    std::fs::create_dir(repo.dir.path().join("app")).unwrap();
    let second = repo.commit("app/file", "app").await;
    repo.push("main").await;
    assert!(kept(&h).await.is_empty());
    allow_rewrites(&h, &alice).await;
    repo.git(&["reset", "--hard", &first]).await;
    let third = repo.commit("notes", "notes").await;
    repo.push("+main").await;
    assert_eq!(kept(&h).await, std::slice::from_ref(&second));
    repo.git(&["branch", "trunk", &first]).await;
    repo.push("trunk").await;
    let path = "/api/repos/team/private/settings/default-branch";
    let trunk = json!({"name":"trunk","expected_head":"refs/heads/main","expected_oid":first});
    let changed = h.write(Method::PATCH, path, &alice, trunk).await;
    changed.error_for_status().unwrap();
    repo.push(":main").await;
    let mut lost = [second.clone(), third.clone()];
    lost.sort();
    assert_eq!(kept(&h).await, lost);

    let worker = start_output_worker(&mut h);
    let settled = async {
        while !kept(&h).await.is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(60), settled)
        .await
        .unwrap();
    let path = "/api/repos/team/private/actions/skipped";
    let events = h.json(path, &alice).await["events"].take();
    let code = |commit: &String| {
        let mut events = events.as_array().unwrap().iter();
        &events.find(|e| e["commit"] == *commit).unwrap()["code"]
    };
    assert_eq!(code(&first), "filtered");
    assert_eq!(code(&second), "unapproved");
    assert_eq!(code(&third), "unapproved");
    close_with_worker(h, worker).await;
}

// Events of a branch can outlast the approval that named it. A push can also
// rewrite such branches together with others, which need no private ref.
#[tokio::test(flavor = "multi_thread")]
async fn one_push_keeps_the_previous_tip_of_every_branch_that_has_events() {
    let site = Merging::new(memory()).await;
    allow_rewrites(&site.h, &site.alice).await;
    let checkout = &site.checkout;
    let mut lost = vec![site.first.clone()];
    let mut lines = Vec::new();
    let branches = ["main", "other", "release", "staging"];
    for branch in branches {
        if branch != "main" {
            checkout.git(&["switch", "-c", branch, &site.first]).await;
            let commit = checkout.commit(branch, branch).await;
            checkout.push(branch).await;
            if branch != "other" {
                let reference = format!("refs/heads/{branch}");
                lines.push(site.command::<Rely>(reference).await);
                lost.push(commit);
            }
        }
        checkout.git(&["commit", "--amend", "-m", "again"]).await;
    }
    lost.sort();
    let push = ["push", "--force", &checkout.remote].into_iter();
    let push = push.chain(branches).collect::<Vec<_>>();
    assert!(git::with_http_token(checkout.dir.path(), &checkout.token, &push).await);
    let repo = site.h.server.repositories.values()[0].clone();
    assert_eq!(kept_commits(&repo).await, lost);

    // The ended runs of the trusted branch still retain its previous tip.
    ended(&site.h, &site.alice, 2).await;
    for line in lines {
        site.command::<Settle>(line).await;
    }
    let settled = async {
        while kept_commits(&repo).await != [site.first.clone()] {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(60), settled)
        .await
        .unwrap();
    site.close().await;
}

// Without pull request events, pushes of other branches share a publication
// decision. It could not hand over a private ref, so this one has to stay out.
#[tokio::test(flavor = "multi_thread")]
async fn a_rewrite_that_could_share_its_decision_keeps_the_previous_tip() {
    let keys = tempfile::tempdir().unwrap();
    let h = remote_host(memory(), keys.path(), "b".repeat(64), None).await;
    let alice = h.login().await;
    let checkout = Checkout::new(&h, enable_pushes(&h, &alice).await).await;
    allow_rewrites(&h, &alice).await;
    checkout.commit("main", "main").await;
    checkout.push("main").await;
    checkout.git(&["switch", "-c", "release"]).await;
    let first = checkout.commit("release", "release").await;
    checkout.push("release").await;
    let repo = h.server.repositories.values()[0].clone();
    let cell = h.server.cells().unwrap().repository(repo.id).unwrap();
    let request = crate::app::mutation_identity().unwrap();
    let release = "refs/heads/release".to_owned();
    let relied = cell.client.command::<Rely>(&cell.target, request, release);
    relied.await.unwrap();
    checkout.git(&["commit", "--amend", "-m", "again"]).await;
    checkout.push("+release").await;
    assert_eq!(kept_commits(&repo).await, [first]);
    h.close().await;
}

// A pull request can offer the trusted branch to a release. Updating its head
// changes the trusted branch. A rebase also creates a private ref for the
// previous tip, so its receipt names more refs than the request. A retry after
// a failure and a replay have to find the same commit nevertheless.
#[tokio::test(flavor = "multi_thread")]
async fn a_branch_update_runs_the_push_workflow_and_replays_its_commit() {
    let (store, fail) = crate::git::receive::fault_plan_intent();
    let site = Merging::new(store).await;
    allow_rewrites(&site.h, &site.alice).await;
    let checkout = &site.checkout;
    checkout.git(&["branch", "release"]).await;
    checkout.push("release").await;
    let next = checkout.commit("next", "next").await;
    checkout.push("main").await;
    ended(&site.h, &site.alice, 2).await;
    checkout.git(&["switch", "release"]).await;
    let input = json!({"request_id":uuid::Uuid::now_v7(),"title":"Release","body":"",
        "base_ref":"refs/heads/release","head_ref":"refs/heads/main"});
    let pull = site.write(Method::POST, PULLS, &input).await["number"].take();
    let path = format!("{PULLS}/{pull}/update-branch");
    for (runs, method) in [(3, "rebase"), (4, "merge_commit")] {
        checkout.commit(method, method).await;
        checkout.push("release").await;
        let mut input = site.h.json(&path, &site.alice).await["update"].take();
        input["method"] = json!(method);
        fail(true);
        let sent = site
            .h
            .write(Method::POST, &path, &site.alice, input.clone());
        let failed = sent.await.status();
        fail(false);
        assert!(failed.is_server_error());
        let updated = site.write(Method::POST, &path, &input).await;
        site.pushed(runs, &updated["commit"]).await;
        assert_eq!(site.write(Method::POST, &path, &input).await, updated);
    }
    let kept = kept_commits(&site.h.server.repositories.values()[0]).await;
    assert_eq!(kept, [next]);
    site.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_queue_names_itself_and_accepts_the_same_request_later() {
    let reason =
        "The Actions queue is full; retry after some workflow runs finish or are cancelled";
    let site = Merging::new(memory()).await;
    site.command::<SetQueue>(Some(100)).await;
    site.checkout.commit("refused", "refused").await;
    let push = site.checkout.try_push("main").await;
    let text = String::from_utf8_lossy(&push.stderr);
    assert!(!push.status.success() && text.contains(reason), "{text}");

    // Both kinds of request have an ID. If Crab stored the refusal as their
    // result, sending them again could never succeed.
    let refuse = async |path: &str, change: &Value| {
        site.command::<SetQueue>(Some(100)).await;
        let sent = site
            .h
            .write(Method::POST, path, &site.alice, change.clone());
        let refused = sent.await;
        let status = refused.status();
        let answer: Value = refused.json().await.unwrap();
        assert_eq!(answer["error"]["message"], reason, "{answer}");
        site.command::<SetQueue>(Some(0)).await;
        status
    };
    let files = "/api/repos/team/private/contents";
    let edit = json!({"request_id":uuid::Uuid::now_v7(),"branch":"refs/heads/main",
        "expected_head":site.first,"path_hex":"65646974","content":"edit","message":"Edit"});
    assert_eq!(refuse(files, &edit).await, StatusCode::TOO_MANY_REQUESTS);
    let commit = site.write(Method::POST, files, &edit).await["commit"].take();
    site.pushed(2, &commit).await;

    let tables = "/api/repos/team/private/tables";
    let create = json!({"request_id":uuid::Uuid::now_v7(),"reference":"refs/heads/main",
        "expected_head":commit,"change":{"kind":"create_namespace","namespace":"sales"}});
    assert_eq!(
        refuse(tables, &create).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    site.write(Method::POST, tables, &create).await;
    let head = "/api/repos/team/private/tables?rev=main";
    let commit = site.h.json(head, &site.alice).await["commit"].take();
    site.pushed(3, &commit).await;
    site.close().await;
}

// The queue fills after the push has passed the first check, so the decision
// refuses it. A pin that stays then blocks collection until another server owns
// the repository.
#[tokio::test(flavor = "multi_thread")]
async fn a_push_refused_at_its_decision_does_not_block_garbage_collection() {
    use crab_coordination::GcFenceLease;

    let origin = std::sync::Arc::new(crate::tests::auth_state::DelayedAuth::default());
    let site = Merging::new(crab_storage::Store::new(origin.clone())).await;
    let (head, resume, pushing) = site.checkout.hold_push(&site.h, &origin, "main").await;
    site.command::<SetQueue>(Some(100)).await;
    resume.send(()).unwrap();
    assert!(!pushing.await.status.success());
    let repo = site.h.server.repositories.values()[0].clone();
    // Indexing after the first push holds writer fences of its own.
    repo.finish_maintenance().await.unwrap();
    for domain in [repo.layout.repo_prefix(), repo.layout.global_prefix()] {
        let ttl = std::time::Duration::from_secs(30);
        let sweep = GcFenceLease::acquire_sweep(repo.store.inner(), domain, ttl).await;
        sweep.unwrap().release().await.unwrap();
    }
    site.command::<SetQueue>(Some(0)).await;
    site.checkout.push("main").await;
    site.pushed(2, &json!(head)).await;
    site.close().await;
}

// Nobody could finish a merge that its own run refuses, so the merge completes
// and only loses that run.
#[tokio::test(flavor = "multi_thread")]
async fn a_full_queue_only_skips_the_run_of_a_merge() {
    let site = Merging::new(memory()).await;
    let pull = site.propose("topic", &site.first).await;
    ended(&site.h, &site.alice, 2).await;
    site.command::<SetQueue>(Some(100)).await;
    let request = site.request(&pull, "merge_commit").await;
    let commit = site.merge(&pull, &request).await;
    let event = site.skipped().await;
    assert_eq!(event["code"], "queue_full");
    assert_eq!(event["trigger"], "push");
    assert_eq!(event["commit"], commit);
    ended(&site.h, &site.alice, 2).await;
    site.close().await;
}

// An operator can approve an existing repository and forget to prepare it. Its
// writers could not repair that, so they must still be able to merge and push.
#[tokio::test(flavor = "multi_thread")]
async fn an_unprepared_repository_accepts_merges_and_pushes_without_a_run() {
    use crate::cells::repository::{actions::Prepare, collaboration::lifecycle};

    let site = Merging::new(memory()).await;
    let pull = site.propose("topic", &site.first).await;
    ended(&site.h, &site.alice, 2).await;
    site.command::<SetQueue>(None).await;
    let request = site.request(&pull, "fast_forward").await;
    site.merge(&pull, &request).await;
    site.checkout.git(&["switch", "-C", "main"]).await;
    site.checkout.commit("unprepared", "unprepared").await;
    site.checkout.push("main").await;

    let input = lifecycle::PrepareLifecycleInput { version: 0 };
    site.command::<Prepare>(input).await;
    let commit = site.checkout.commit("prepared", "prepared").await;
    site.checkout.push("main").await;
    site.pushed(3, &json!(commit)).await;
    site.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn events_without_a_run_report_their_reason() {
    use std::time::Duration;

    let workflow = |runner: &str, step: &str| {
        format!(
            "on: {{push: {{paths: [app/**]}}, pull_request: {{}}}}\npermissions: {{}}\njobs:\n  ci:\n    runs-on: {runner}\n    steps: [{{{step}}}]\n"
        )
    };
    let runnable = workflow("ubuntu-latest", "run: exit");
    let keys = tempfile::tempdir().unwrap();
    let store =
        crab_storage::Store::new(std::sync::Arc::new(object_store::memory::InMemory::new()));
    // No plan has these digests, so this policy observes events and runs none.
    let mut h = remote_host(store, keys.path(), "b".repeat(64), "a".repeat(64)).await;
    let worker = start_output_worker(&mut h);
    let alice = h.login().await;
    let repo = Checkout::new(&h, enable_pushes(&h, &alice).await).await;
    let path = repo.dir.path();
    std::fs::create_dir_all(path.join("app")).unwrap();
    let publish = async |branch: &str, name: &str, text: &str| {
        let commit = repo.commit(name, text).await;
        repo.push(branch).await;
        commit
    };
    // Each event leaves the newest entry. Wait for it before the next one.
    let skipped = async |count: usize| {
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let list = h
                    .json("/api/repos/team/private/actions/skipped", &alice)
                    .await;
                let events = list["events"].as_array().unwrap();
                if events.len() == count {
                    let event = &events[0];
                    return json!([
                        event["code"],
                        event["trigger"],
                        event["commit"],
                        event["pull"],
                        event["source"]
                    ]);
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap()
    };

    let first = publish("main", CI, &runnable).await;
    assert_eq!(
        skipped(1).await,
        json!(["filtered", "push", first, null, null])
    );
    let second = publish("main", "app/file", "base").await;
    assert_eq!(
        skipped(2).await,
        json!(["unapproved", "push", second, null, null])
    );
    std::fs::write(path.join("app/other"), "macos").unwrap();
    let third = publish("main", CI, &workflow("macos-latest", "run: exit")).await;
    let source = json!({"path":CI,"line":5});
    assert_eq!(
        skipped(3).await,
        json!(["unsupported", "push", third, null, source])
    );
    // This workflow may not read the repository, so its checkout cannot run.
    std::fs::write(path.join("app/other"), "checkout").unwrap();
    let checkout = workflow("ubuntu-latest", "uses: actions/checkout@v4");
    let fourth = publish("main", CI, &checkout).await;
    assert_eq!(
        skipped(4).await,
        json!(["executor", "push", fourth, null, null])
    );
    std::fs::rename(path.join(CI), path.join("app/ci.yml")).unwrap();
    let fifth = publish("main", "app/file", "changed").await;
    assert_eq!(
        skipped(5).await,
        json!(["missing", "push", fifth, null, null])
    );
    let base = publish("main", CI, &runnable).await;
    assert_eq!(
        skipped(6).await,
        json!(["filtered", "push", base, null, null])
    );
    let listing = h.json(ROUTE, &alice).await;
    let required = [&listing["pull_request_workflows"][0]["id"]];
    h.write(
        Method::PUT,
        "/api/repos/team/private/settings/branch-protections",
        &alice,
        json!({"expected_version":1,"rules":[{"branch":"main","required_workflows":required}]}),
    )
    .await
    .error_for_status()
    .unwrap();

    repo.git(&["switch", "-c", "conflicting", &second]).await;
    let head = publish("conflicting", "app/file", "proposed").await;
    let number = propose(&h, &alice, "conflicting").await;
    assert_eq!(
        skipped(7).await,
        json!(["conflict", "pull_request", head, number, null])
    );
    repo.git(&["switch", "-c", "editing", &base]).await;
    let head = publish("editing", CI, &workflow("ubuntu-latest", "run: exit 0")).await;
    let number = propose(&h, &alice, "editing").await;
    assert_eq!(
        skipped(8).await,
        json!(["definition", "pull_request", head, number, null])
    );
    let pull = format!("/api/repos/team/private/pulls/{number}");
    let checks = h.json(&pull, &alice).await["merge_requirements"].take();
    assert_eq!(checks["checks_satisfied"], false);
    assert_eq!(
        checks["checks"][0]["description"],
        "No workflow run: the pull request changes the workflow, or a workflow or local action it uses. Merge the workflow change first. Pull requests run the base branch definition."
    );
    assert_eq!(h.json(RUNS, &alice).await["runs"], json!([]));
    close_with_worker(h, worker).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn run_reads_reject_a_grant_revoked_after_the_request_was_admitted() {
    use axum::{
        Extension,
        extract::{Path, Query, State},
    };
    let h = Harness::new(false).await;
    let alice = h.login().await;
    let token = enable_pushes(&h, &alice).await;
    let source = tempfile::tempdir().unwrap();
    let path = source.path();
    git::success(
        path,
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    std::fs::create_dir_all(path.join(".github/workflows")).unwrap();
    std::fs::write(
        path.join(".github/workflows/ci.yml"),
        "on: workflow_dispatch\njobs: {build: {runs-on: ubuntu-latest, steps: [{run: echo hello}]}}\n",
    )
    .unwrap();
    git::success(path, &["add", "."]).await;
    git::success(path, &["commit", "-m", "ci"]).await;
    let remote = format!("{}/git/team/private.git", h.origin);
    assert!(git::with_http_token(path, &token, &["push", &remote, "main"]).await);
    let commit = git::success(path, &["rev-parse", "HEAD"]).await;
    let accepted: Value = h
        .write(
            Method::POST,
            &format!("{ROUTE}/ci.yml/dispatch"),
            &alice,
            json!({"submission_id":uuid::Uuid::now_v7(),"expected_commit":commit}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let id: uuid::Uuid = serde_json::from_value(accepted["run"]["key"]["run"].clone()).unwrap();

    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    let headers = [(header::COOKIE, bob.parse().unwrap())]
        .into_iter()
        .collect();
    let repo = h.server.repositories.values()[0].clone();
    let session = h.server.auth.as_ref().unwrap().principal(&headers).await;
    // A request in flight keeps the principal that the HTTP boundary admitted.
    let admitted = crate::app::membership(&h.server, &session, &repo)
        .await
        .unwrap()
        .principal
        .scoped_to_repository(Some(repo.id));
    let read = async || {
        let state = || State(h.server.clone());
        let reader = || Extension(admitted.clone());
        let all = json!({});
        let list = super::history(
            state(),
            reader(),
            Path(("team".into(), "private".into())),
            Query(serde_json::from_value(all.clone()).unwrap()),
        )
        .await
        .map(drop);
        let detail = super::run(
            state(),
            reader(),
            Path(("team".into(), "private".into(), id)),
            Query(serde_json::from_value(all).unwrap()),
        )
        .await
        .map(drop);
        let skipped = super::skipped(state(), reader(), Path(("team".into(), "private".into())))
            .await
            .map(drop);
        [list, detail, skipped]
    };
    assert!(read().await.iter().all(Result::is_ok));
    let members = repo
        .config
        .members
        .iter()
        .filter(|member| member.subject != "bob-id")
        .cloned()
        .collect();
    h.server
        .catalog()
        .unwrap()
        .set_members("team", "private", members, true)
        .await
        .unwrap();
    for outcome in read().await {
        assert!(matches!(outcome, Err(crate::app::Error::NotFound)));
    }
    h.close().await;
}

async fn check_submission_receipts(
    h: &Harness,
    alice: &str,
    attempts: [(&Value, &Value); 2],
    calls: impl Fn() -> crate::tests::auth_state::Requests,
) {
    let receipt = |id: &str| format!("/api/repos/team/private/actions/submissions/{id}");
    let _ = calls();
    for (request, accepted) in attempts {
        let id = request["submission_id"].as_str().unwrap();
        assert_eq!(
            h.json(&receipt(id), alice).await,
            json!({"submission_id":id, "key":accepted["run"]["key"]})
        );
    }
    let cost = calls();
    eprintln!("Actions dispatch and rerun receipt reads {cost:?}");
    assert!(cost.gets + cost.heads <= 32 && cost.ranges == 0 && cost.lists <= 2);
    assert!(cost.puts <= 8 && cost.deletes <= 4);
    assert!(cost.read_bytes <= 512 * 1024 && cost.written_bytes <= 128 * 1024);
    let fetch = async |id: &str, cookie: &str| {
        h.http
            .get(format!("{}{}", h.origin, receipt(id)))
            .header(header::COOKIE, cookie)
            .send()
            .await
            .unwrap()
            .status()
    };
    assert_eq!(
        fetch(&uuid::Uuid::now_v7().to_string(), alice).await,
        StatusCode::NOT_FOUND
    );
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    let id = attempts[0].0["submission_id"].as_str().unwrap();
    assert_eq!(fetch(id, &bob).await, StatusCode::FORBIDDEN);

    let repo = h.server.repositories.values()[0].clone();
    let cell = h.server.cells().unwrap().repository(repo.id).unwrap();
    for (subject, epoch, visible) in [
        ("alice-id", repo.ownership_epoch, true),
        ("bob-id", repo.ownership_epoch, false),
        ("alice-id", repo.ownership_epoch + 1, false),
    ] {
        let query = super::queue::Receipt {
            actor: super::IdentityKey {
                issuer: h.provider.issuer.clone(),
                subject: subject.into(),
            },
            repository: repo.id,
            owner_epoch: epoch,
            submission: id.parse().unwrap(),
        };
        let key = cell
            .client
            .query::<super::queue::Receipt>(repo.id, None, query)
            .await
            .unwrap()
            .output;
        assert_eq!(key.is_some(), visible, "{subject} at {epoch}");
    }
}
