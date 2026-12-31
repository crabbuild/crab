use super::*;
use crate::{RepositoryAccess, tests::http::Harness};
use reqwest::{Method, StatusCode};

const ROOT: &str = "/api/repos/team/private";
const COMMANDS: &str = "/api/repos/team/private/projects/commands";
const TREE: &str = "/api/repos/team/private/issues/1/hierarchy";

fn submission(command: Value) -> Value {
    json!({"request_id":Uuid::now_v7(),"command":command})
}

async fn command(h: &Harness, account: &str, body: Value) -> Value {
    h.write(Method::POST, COMMANDS, account, body)
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn seed(h: &Harness, account: &str) {
    for title in ["Release", "Deploy", "Validate"] {
        h.write(
            Method::POST,
            &format!("{ROOT}/issues"),
            account,
            json!({"request_id":Uuid::now_v7(),"title":title,"body":""}),
        )
        .await
        .error_for_status()
        .unwrap();
    }
}

fn set_parent(child: u64, parent: Option<u64>, version: u64) -> Value {
    submission(json!({"kind":"parent","child":child,"parent":parent,"version":version}))
}

fn numbers(tree: &Value) -> Vec<u64> {
    tree["hierarchy"]["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["subject"]["number"].as_u64().unwrap())
        .collect()
}

#[tokio::test]
async fn issue_search_and_hierarchy_include_relationships_across_filters() {
    let h = Harness::new(false).await;
    let alice = h.login().await;
    seed(&h, &alice).await;
    for child in [2, 3] {
        assert_eq!(
            command(&h, &alice, set_parent(child, Some(child - 1), 0)).await["outcome"],
            "applied"
        );
    }
    h.write(
        Method::PATCH,
        &format!("{ROOT}/issues/3"),
        &alice,
        json!({"version":1,"state":"closed"}),
    )
    .await
    .error_for_status()
    .unwrap();

    let open = h.json(&format!("{ROOT}/issues?limit=1"), &alice).await;
    assert_eq!(open["items"][0]["number"], 2);
    assert_eq!(
        open["items"][0]["hierarchy"],
        json!({"parent":1,"version":1,"progress":{"total":1,"closed":1}})
    );
    for (filter, expected) in [
        ("parent-issue:1", vec![2]),
        ("descendant-of:1", vec![3, 2]),
        ("no:parent-issue", vec![1]),
        ("is:open%20descendant-of:1", vec![2]),
    ] {
        let results = h.json(&format!("{ROOT}/issues?q={filter}"), &alice).await;
        let numbers: Vec<_> = results["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|issue| issue["number"].as_u64().unwrap())
            .collect();
        assert_eq!(numbers, expected, "{filter}");
    }
    let root = h.json(TREE, &alice).await;
    assert_eq!(root["hierarchy"]["expandable"], json!([2]));
    let leaf = h.json(&format!("{ROOT}/issues/3/hierarchy"), &alice).await;
    assert_eq!(leaf["hierarchy"]["ancestors"][0]["subject"]["number"], 1);
    assert_eq!(leaf["hierarchy"]["parent"]["subject"]["number"], 2);
    h.close().await;
}

#[tokio::test]
async fn sub_issue_order_checks_current_siblings_and_replays_the_saved_move() {
    let h = Harness::new(false).await;
    let alice = h.login().await;
    seed(&h, &alice).await;
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    let link = set_parent(2, Some(1), 0);
    assert_eq!(h.json(TREE, &bob).await["can_manage"], false);
    assert_eq!(
        h.write(Method::POST, COMMANDS, &bob, link.clone())
            .await
            .status(),
        StatusCode::FORBIDDEN
    );

    let repo = h.server.repositories.values()[0].clone();
    let mut members = repo.config.members.clone();
    members
        .iter_mut()
        .find(|member| member.subject == "bob-id")
        .unwrap()
        .access = RepositoryAccess::Triage;
    h.server
        .catalog()
        .unwrap()
        .set_members("team", "private", members, true)
        .await
        .unwrap();
    assert_eq!(h.json(TREE, &bob).await["can_manage"], true);
    assert_eq!(command(&h, &bob, link).await["outcome"], "applied");
    assert_eq!(
        command(&h, &bob, set_parent(3, Some(1), 0)).await["outcome"],
        "applied"
    );
    assert_eq!(
        h.write(
            Method::POST,
            COMMANDS,
            &bob,
            submission(json!({
                "kind":"create","id":Uuid::now_v7(),"name":"Writer only","template":"kanban"
            }))
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );

    let first_page = format!("{TREE}?limit=1");
    let before = h.json(&first_page, &bob).await;
    assert_eq!(numbers(&before), [2]);
    assert_eq!(before["hierarchy"]["next"], 2);
    let request = submission(json!({
        "kind":"reorder_sub_issue","parent":1,"child":3,"sibling":2,"position":"before",
        "order_token":before["hierarchy"]["order_token"]
    }));
    let saved = command(&h, &bob, request.clone()).await;
    assert_eq!(saved["outcome"], "applied");
    let after = h.json(&first_page, &bob).await;
    assert_eq!(numbers(&after), [3]);
    assert_eq!(after["hierarchy"]["next"], 3);
    assert_eq!(
        numbers(&h.json(&format!("{first_page}&after=3"), &bob).await),
        [2]
    );
    assert_eq!(numbers(&h.json(TREE, &bob).await), [3, 2]);

    assert_eq!(
        command(&h, &bob, set_parent(3, None, 1)).await["outcome"],
        "applied"
    );
    let mut stale = request.clone();
    stale["request_id"] = json!(Uuid::now_v7());
    assert_eq!(command(&h, &bob, stale).await["outcome"], "rejected");
    assert_eq!(
        command(&h, &bob, set_parent(3, Some(1), 2)).await["outcome"],
        "applied"
    );
    assert_eq!(command(&h, &bob, request).await, saved);
    assert_eq!(numbers(&h.json(TREE, &bob).await), [2, 3]);
    let page = h.json(&format!("{ROOT}/issues"), &bob).await;
    assert_eq!(page["items"][0]["hierarchy"]["priority"], 1);
    assert_eq!(page["items"][0]["can_edit"], false);
    assert_eq!(
        command(&h, &bob, set_parent(2, None, 1)).await["outcome"],
        "applied"
    );
    let mut undo = set_parent(2, Some(1), 2);
    undo["command"]["restore_priority"] = json!(0);
    assert_eq!(command(&h, &bob, undo).await["outcome"], "applied");
    assert_eq!(numbers(&h.json(TREE, &bob).await), [2, 3]);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires agent-browser and built embedded assets"]
async fn browser_prioritizes_a_sub_issue_and_reloads_the_saved_order() {
    use crate::tests::http::browser::Browser;

    let h = Harness::new(false).await;
    let alice = h.login().await;
    seed(&h, &alice).await;
    for child in [2, 3] {
        assert_eq!(
            command(&h, &alice, set_parent(child, Some(1), 0)).await["outcome"],
            "applied"
        );
    }
    let browser = Browser::new("sub-issue-order");
    let issues = format!("{}/team/private/issues", h.origin);
    let issue = format!("{issues}/1");
    browser.run(&["open", &issues]).await;
    browser.sign_in().await;
    let root = r#"ul[aria-label="Issue hierarchy"] > li:first-child .issue-link"#;
    browser.run(&["wait", root]).await;
    browser
        .run(&[
            "find", "role", "radio", "click", "--name", "List", "--exact",
        ])
        .await;
    browser
        .run(&["wait", r#".issue-list:not([aria-label]) .issue-link"#])
        .await;
    browser
        .run(&[
            "find", "role", "radio", "click", "--name", "Tree", "--exact",
        ])
        .await;
    browser.run(&["wait", root]).await;
    browser
        .run(&["click", r#"button[aria-label="Preview issue #1"]"#])
        .await;
    browser
        .run(&[
            "wait",
            r#"[role="dialog"] a[aria-label="Open full issue"][href$="/issues/1"]"#,
        ])
        .await;
    // The drawer header appears before its body and can still be sliding
    // when the browser computes the click coordinates.
    browser.run(&["wait", "--text", "Browse hierarchy"]).await;
    browser
        .run(&[
            "wait",
            "--fn",
            "document.querySelector('[role=dialog]')?.getAnimations().every(a => a.playState === 'finished')",
        ])
        .await;
    browser
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Browse hierarchy",
            "--exact",
        ])
        .await;
    browser
        .run(&["wait", r#"[role="dialog"] [data-sub-issue="2"]"#])
        .await;
    browser.run(&["press", "j"]).await;
    browser
        .run(&[
            "wait",
            r#"[role="dialog"] a[aria-label="Open full issue"][href$="/issues/3"]"#,
        ])
        .await;
    browser.run(&["press", "Escape"]).await;
    browser
        .run(&["wait", r#"button[aria-label="Preview issue #1"]:focus"#])
        .await;
    browser.run(&["click", root]).await;
    browser
        .run(&[
            "wait",
            r#"nav[aria-label="Issue hierarchy"] a[aria-current="page"][href$="/issues/1"]"#,
        ])
        .await;
    let move_up = r#"button[aria-label="Move #3 up"]"#;
    browser.run(&["wait", move_up]).await;
    browser.run(&["focus", move_up]).await;
    browser.run(&["press", "Enter"]).await;
    let first = r#"ul[aria-label="Sub-issues"] > li[data-sub-issue="3"]:first-child"#;
    browser.run(&["wait", first]).await;
    assert_eq!(numbers(&h.json(TREE, &alice).await), [3, 2]);
    browser.run(&["open", &issue]).await;
    browser.run(&["wait", first]).await;

    browser.run(&["click", r#"[data-sub-issue="2"] a"#]).await;
    browser
        .run(&["wait", r#"nav a[aria-current="page"][href$="/issues/2"]"#])
        .await;
    browser
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Add sub-issue",
            "--exact",
        ])
        .await;
    browser
        .run(&["fill", "#sub-issue-title", "Verify deployment"])
        .await;
    browser
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Create sub-issue",
            "--exact",
        ])
        .await;
    browser.run(&["wait", r#"[data-sub-issue="4"]"#]).await;
    assert_eq!(
        numbers(&h.json(&format!("{ROOT}/issues/2/hierarchy"), &alice).await),
        [4]
    );

    browser.run(&["open", &issue]).await;
    let expand = r#"button[aria-label="Sub-issues of #2"]"#;
    browser.run(&["wait", expand]).await;
    browser.run(&["click", expand]).await;
    let leaf = r#"[data-sub-issue="2"] [data-sub-issue="4"] a"#;
    browser.run(&["wait", leaf]).await;
    browser.run(&["click", leaf]).await;
    browser
        .run(&[
            "wait",
            r#"nav[aria-label="Issue hierarchy"] a[aria-current="page"][href$="/issues/4"]"#,
        ])
        .await;
    browser
        .run(&["wait", "--fn", r#"Array.from(document.querySelectorAll('nav[aria-label="Issue hierarchy"] a'), a => a.textContent.trim()).join('/') === 'Release #1/Deploy #2/Verify deployment #4'"#])
        .await;
    h.close().await;
}
