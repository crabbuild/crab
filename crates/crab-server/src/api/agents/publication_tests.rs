use super::*;
use crate::cells::agents::Change;
use std::{collections::BTreeMap, sync::Mutex};

const REPO: &str = "/api/repos/team/private";
const PULL: &str = "/api/repos/team/private/pulls/1";

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Effect {
    Branch,
    Draft,
}

// Drop one acknowledgement after the real owner commits. Separate fixture
// repositories let Chromium use its own approval UUID and run concurrently.
static LOSE: Mutex<BTreeMap<Uuid, Effect>> = Mutex::new(BTreeMap::new());

pub(super) fn lose_next(repository: Uuid, effect: Effect) {
    assert!(LOSE.lock().unwrap().insert(repository, effect).is_none());
}

pub(in crate::api::agents) fn before_checkpoint(repository: Uuid, change: &Change) -> Result<()> {
    let effect = match change {
        Change::Committed { .. } => Effect::Branch,
        Change::Opened { .. } => Effect::Draft,
        _ => return Ok(()),
    };
    let mut next = LOSE.lock().unwrap();
    if next.get(&repository) == Some(&effect) {
        next.remove(&repository);
        return Err(Error::CellUnavailable);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24 and pinned Pi dependencies"]
async fn pi_recovers_each_publication_effect_without_rebinding_a_changed_base() {
    for (lost, inspect) in [
        (Effect::Branch, false),
        (Effect::Draft, false),
        (Effect::Branch, true),
        (Effect::Draft, true),
    ] {
        let (h, _file, task, cleanup, store) = develop_fixture(false).await;
        let alice = h.login().await;
        let mut input = request(&h).await;
        input["mode"] = json!("develop");
        let path = submit(&h, &alice, input.clone()).await;
        let events = stream(&h, &alice, &path, 0).await;
        assert!(events.contains("Ready for review."), "{events}");
        let changes = format!("{path}/changes");
        let review = h.json(&changes, &alice).await;
        let id = Uuid::now_v7();
        let approval =
            json!({"request_id":id,"revision":review["revision"],"digest":review["digest"]});
        let endpoint = format!("{path}/publish");
        let approve = async || {
            h.write(Method::POST, &endpoint, &alice, approval.clone())
                .await
        };
        let check = async |input: Value| {
            h.write(Method::POST, &format!("{endpoint}/check"), &alice, input)
                .await
        };
        assert_eq!(
            check(approval.clone())
                .await
                .error_for_status()
                .unwrap()
                .json::<Value>()
                .await
                .unwrap(),
            json!({"commit":null,"pull":null})
        );
        assert!(h.json(&changes, &alice).await["request_id"].is_null());
        let repo = h.server.repositories.values()[0].clone();
        lose_next(repo.id, lost);
        assert_eq!(approve().await.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(!LOSE.lock().unwrap().contains_key(&repo.id));
        let branch = format!("refs/heads/{}", review["branch"].as_str().unwrap());
        let commit = repo.ref_oid(&branch).await.unwrap().unwrap();
        let partial = h.json(&changes, &alice).await;
        assert_eq!(partial["request_id"], json!(id));
        assert_eq!(partial["commit"].is_null(), lost == Effect::Branch);
        assert!(partial["pull"].is_null());
        if lost == Effect::Draft {
            assert_eq!(h.json(PULL, &alice).await["head_oid"], commit);
        }

        let moved = publish(&repo, b"changed base\n").await;
        if inspect {
            let mut wrong = approval.clone();
            wrong["request_id"] = json!(Uuid::now_v7());
            assert_eq!(check(wrong).await.status(), StatusCode::CONFLICT);
            for _ in 0..2 {
                store.reset();
                let receipt = check(approval.clone())
                    .await
                    .error_for_status()
                    .unwrap()
                    .json::<Value>()
                    .await
                    .unwrap();
                assert_eq!(receipt["commit"], commit);
                assert_eq!(
                    receipt["pull"],
                    if lost == Effect::Draft {
                        json!(1)
                    } else {
                        Value::Null
                    }
                );
                eprintln!(
                    "Check publication: {:?}, {} bytes",
                    store.counts(),
                    store.response_bytes()
                );
                assert!(store.request_count() <= 256 && store.response_bytes() <= 4 << 20);
            }
            let saved = h.json(&changes, &alice).await;
            assert_eq!(saved["commit"], commit);
            assert_eq!(saved["pull"].is_null(), lost == Effect::Branch);
        }
        for _ in 0..2 {
            let retry = approve().await;
            if lost == Effect::Branch {
                assert_eq!(retry.status(), StatusCode::CONFLICT);
                assert_eq!(
                    retry.json::<Value>().await.unwrap()["error"]["code"],
                    "comparison_changed"
                );
            } else {
                assert_eq!(retry.status(), StatusCode::OK);
                assert_eq!(
                    retry.json::<Value>().await.unwrap(),
                    json!({"commit":commit,"pull":1})
                );
            }
        }
        let saved = h.json(&changes, &alice).await;
        assert_eq!(saved["commit"], commit);
        assert_eq!(saved["current_head"], moved);
        assert_eq!(saved["pull"].is_null(), lost == Effect::Branch);
        assert_eq!(repo.ref_oid(&branch).await.unwrap().as_ref(), Some(&commit));
        let pulls = h.json(&format!("{REPO}/pulls"), &alice).await;
        assert_eq!(
            pulls["items"].as_array().unwrap().len(),
            usize::from(lost == Effect::Draft)
        );
        if inspect && lost == Effect::Branch {
            let rejected = check(approval.clone()).await;
            assert_eq!(rejected.status(), StatusCode::CONFLICT);
            assert_eq!(
                rejected.json::<Value>().await.unwrap()["error"]["code"],
                "comparison_changed"
            );
        }
        // A durable draft rejection is final too. Retirement must not
        // require waiting out the session after a confirmed partial result.
        assert_eq!(
            h.write(Method::DELETE, &path, &alice, json!({}))
                .await
                .status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(repo.ref_oid(&branch).await.unwrap(), Some(commit));
        h.close().await;
        cleanup.await.unwrap().unwrap();
        task.abort();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24 and pinned Pi dependencies"]
async fn pi_draft_requires_an_independent_check_on_the_published_commit() {
    let (h, _file, task, cleanup, _) = develop_fixture(false).await;
    let alice = h.login().await;
    let mut input = request(&h).await;
    input["mode"] = json!("develop");
    let path = submit(&h, &alice, input.clone()).await;
    assert!(
        stream(&h, &alice, &path, 0)
            .await
            .contains("Ready for review.")
    );
    let review = h.json(&format!("{path}/changes"), &alice).await;
    let approval = json!({"request_id":Uuid::now_v7(),"revision":review["revision"],"digest":review["digest"]});
    let result = h
        .write(Method::POST, &format!("{path}/publish"), &alice, approval)
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(result["pull"], 1);
    h.write(Method::PUT, &format!("{REPO}/settings/branch-protections"), &alice,
        json!({"expected_version":0,"rules":[{"branch":"main","required_approvals":0,"required_checks":["ci"]}]}))
        .await.error_for_status().unwrap();
    let ready = h
        .write(
            Method::PUT,
            &format!("{PULL}/readiness"),
            &alice,
            json!({"version":1,"draft":false}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let base = input["expected_head"].as_str().unwrap();
    let head = result["commit"].as_str().unwrap();
    let report = async |oid: &str, state: &str| {
        h.write(
            Method::POST,
            &format!("{REPO}/statuses/{oid}"),
            &alice,
            json!({"request_id":Uuid::now_v7(),"context":"ci","state":state}),
        )
        .await
        .error_for_status()
        .unwrap();
    };
    report(base, "success").await;
    report(head, "failure").await;
    let blocked = h.json(PULL, &alice).await;
    assert_eq!(blocked["merge_requirements"]["checks_satisfied"], false);
    let request = json!({"request_id":Uuid::now_v7(),"version":ready["version"],"method":"fast_forward","base_oid":base,"head_oid":head});
    let merge = h
        .write(Method::POST, &format!("{PULL}/merge"), &alice, request)
        .await;
    assert_eq!(merge.status(), StatusCode::CONFLICT);
    assert_eq!(
        merge.json::<Value>().await.unwrap()["error"]["code"],
        "merge_blocked"
    );
    report(head, "success").await;
    let checked = h.json(PULL, &alice).await;
    assert_eq!(checked["merge_requirements"]["checks_satisfied"], true);
    assert_eq!(checked["can_merge"], true);
    h.close().await;
    cleanup.await.unwrap().unwrap();
    task.abort();
}
