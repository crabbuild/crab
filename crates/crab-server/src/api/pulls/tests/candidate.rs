use axum::http::StatusCode;
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::tests::{git, http::Harness};

#[tokio::test(flavor = "multi_thread")]
async fn candidate_refs_bind_the_comparison_and_recover_without_recreating_removed_refs() {
    let h = Harness::new(false).await;
    let writer = h.login().await;
    let route = "/api/repos/team/private/pulls/1/merge-candidate";
    let token: Value = h
        .write(
            Method::POST,
            "/api/git-token",
            &writer,
            json!({"owner":"team","repository":"private","access":"write"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut remote = url::Url::parse(&format!("{}/git/team/private.git", h.origin)).unwrap();
    remote.set_username("crab").unwrap();
    remote.set_password(token["token"].as_str()).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let head = git::push_review_branches(path, remote.as_str()).await;
    let git = async |args: &[&str]| git::success(path, args).await;
    git(&["checkout", "-b", "integration", "main"]).await;
    std::fs::write(path.join("BASE.txt"), "from the base\n").unwrap();
    git(&["add", "BASE.txt"]).await;
    git(&["commit", "-m", "Advance the base independently"]).await;
    git(&["push", remote.as_str(), "integration"]).await;
    let base = git(&["rev-parse", "HEAD"]).await;
    h.write(Method::POST, "/api/repos/team/private/pulls", &writer,
        json!({"request_id":Uuid::now_v7(),"title":"Verify a candidate","body":"","base_ref":"refs/heads/integration","head_ref":"refs/heads/feature"})).await.error_for_status().unwrap();

    let input = h.json(route, &writer).await["preview"].clone();
    let prepared: Value = h
        .write(Method::POST, route, &writer, input.clone())
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let commit = prepared["commit"].as_str().unwrap();
    let row = h.json(route, &writer).await["candidate"].clone();
    assert_eq!(row["current"], true);
    let target = row["ref_name"].as_str().unwrap();
    git(&["fetch", remote.as_str(), target]).await;
    assert_eq!(
        git(&["rev-list", "--parents", "-1", "FETCH_HEAD"]).await,
        format!("{commit} {base} {head}")
    );
    assert_eq!(
        git(&["rev-parse", "FETCH_HEAD^{tree}"]).await,
        git(&["merge-tree", "--write-tree", &base, &head]).await
    );
    for spec in [
        format!(":{target}"),
        "HEAD:refs/crab/merge-queue/2".to_owned(),
    ] {
        assert!(
            !git::git(path, &["push", remote.as_str(), &spec])
                .await
                .status
                .success()
        );
    }
    git(&[
        "commit",
        "--allow-empty",
        "-m",
        "Advance the candidate base",
    ])
    .await;
    git(&["push", remote.as_str(), "integration"]).await;
    let new_base = git(&["rev-parse", "HEAD"]).await;
    let stale = h.json(route, &writer).await;
    assert_eq!(stale["candidate"]["current"], false);
    let obsolete = h
        .write(
            Method::POST,
            "/api/repos/team/private/pulls/1/merge",
            &writer,
            json!({"request_id":Uuid::now_v7(),"method":"merge_commit",
            "version":stale["preview"]["version"],"base_oid":new_base,"head_oid":head,
            "tested_candidate_oid":commit}),
        )
        .await;
    assert_eq!(obsolete.status(), StatusCode::CONFLICT);
    assert_eq!(
        obsolete.json::<Value>().await.unwrap()["error"]["code"],
        "merge_conflict"
    );
    let next: Value = h
        .write(Method::POST, route, &writer, stale["preview"].clone())
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_ne!(next["commit"], commit);
    assert_eq!(
        h.write(Method::DELETE, route, &writer, json!({"commit":commit}))
            .await
            .status(),
        StatusCode::CONFLICT
    );
    h.write(
        Method::DELETE,
        route,
        &writer,
        json!({"commit":next["commit"]}),
    )
    .await
    .error_for_status()
    .unwrap();
    let replay: Value = h
        .write(Method::POST, route, &writer, input)
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay, prepared);
    assert!(h.json(route, &writer).await["candidate"].is_null());
    assert!(
        git(&["ls-remote", remote.as_str(), target])
            .await
            .is_empty()
    );
    git(&["fetch", remote.as_str(), "integration"]).await;
    assert_eq!(git(&["rev-parse", "FETCH_HEAD"]).await, new_base);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn retained_unsigned_candidate_receipt_cannot_recreate_a_removed_ref_after_account_cutover() {
    use crate::{
        api::pulls::{git::PullGit, merge, storage},
        app,
        auth::Principal,
        git::receive::{self, CandidatePublication, PullPublication},
    };
    use axum::http::{HeaderMap, header};
    use serde::{Deserialize, Serialize};
    #[derive(Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    struct RetainedPreview {
        request_id: Uuid,
        version: u64,
        base_oid: String,
        head_oid: String,
        previous_oid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        method: Option<crate::cells::repository::MergeMethod>,
    }
    #[derive(Serialize)]
    struct RetainedSource {
        repository: Uuid,
        pull: u64,
        base_ref: String,
        head_ref: String,
        head_repository: Option<Uuid>,
        comparison_revision: Option<u64>,
    }
    let h = Harness::new(false).await;
    let cookie = h.login().await;
    let token: Value = h
        .write(
            Method::POST,
            "/api/git-token",
            &cookie,
            json!({"owner":"team","repository":"private","access":"write"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut remote = url::Url::parse(&format!("{}/git/team/private.git", h.origin)).unwrap();
    remote.set_username("crab").unwrap();
    remote.set_password(token["token"].as_str()).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let head = git::push_review_branches(path, remote.as_str()).await;
    git::success(path, &["checkout", "-b", "integration", "main"]).await;
    std::fs::write(path.join("BASE.txt"), "Independent base\n").unwrap();
    git::success(path, &["add", "BASE.txt"]).await;
    git::success(path, &["commit", "-m", "Independent base"]).await;
    git::success(path, &["push", remote.as_str(), "integration"]).await;
    h.write(Method::POST,"/api/repos/team/private/pulls",&cookie,json!({"request_id":Uuid::now_v7(),"title":"Retained publication","body":"","base_ref":"refs/heads/integration","head_ref":"refs/heads/feature"})).await.error_for_status().unwrap();
    let route = "/api/repos/team/private/pulls/1/merge-candidate";
    let mut retained = h.json(route, &cookie).await["preview"].clone();
    retained.as_object_mut().unwrap().remove("witness");
    let input: RetainedPreview = serde_json::from_value(retained.clone()).unwrap();
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, cookie.parse().unwrap());
    let principal: Principal = h
        .server
        .auth
        .as_ref()
        .unwrap()
        .principal(&headers)
        .await
        .unwrap();
    let principal = app::membership(&h.server, &principal, &repo)
        .await
        .unwrap()
        .principal;
    let actor = principal.identity().unwrap();
    // Frozen original snapshot and issuer/subject plan domain. The native
    // publisher creates real immutable old-format capsule evidence for this ID.
    let source = RetainedSource {
        repository: repo.id,
        pull: 1,
        base_ref: "refs/heads/integration".into(),
        head_ref: "refs/heads/feature".into(),
        head_repository: None,
        comparison_revision: None,
    };
    let message = format!(
        "Merge candidate for pull request #1\n\nRequest: {}\n\nCrab-Merge-Candidate-v1: {}",
        input.request_id,
        serde_json::to_string(&source).unwrap()
    );
    let digest = crab_metadata::receipts::publication_request_digest(&(
        "merge_candidate",
        repo.id,
        repo.identity.placement_generation(),
        1_u64,
        &actor.issuer,
        &actor.subject,
        &input,
    ))
    .unwrap();
    let plan_id = crate::api::encode_hex(&crab_metadata::receipts::publication_plan_id(
        &digest,
        input.request_id.as_bytes(),
    ));
    let git_view = PullGit::open(&h.server, &repo, None).await.unwrap();
    let base = gix_hash::ObjectId::from_hex(input.base_oid.as_bytes()).unwrap();
    let head = gix_hash::ObjectId::from_hex(head.as_bytes()).unwrap();
    let plan = merge::build_merge_plan(
        &git_view,
        &h.server.cancellation,
        base,
        head,
        merge::tree::Strategy {
            method: storage::MergeMethod::MergeCommit,
            actor: &actor,
            message: &message,
            seconds: input.request_id.get_timestamp().unwrap().to_unix().0,
            allow_empty_rebase: false,
        },
        None,
    )
    .await
    .unwrap();
    let commit = plan.oid;
    let target = receive::merge_candidate_ref(1);
    receive::publish_pull_request_objects(
        h.server.clone(),
        principal,
        ("team".into(), "private".into()),
        crab_git::receive_plan::RefUpdate {
            name: target.clone(),
            old: None,
            new: Some(commit),
        },
        plan.objects,
        PullPublication {
            number: 1,
            head_ref: "refs/heads/feature".into(),
            head_repository: None,
            head_oid: head,
            plan_id: Some(plan_id.clone()),
            cancel: h.server.cancellation.clone(),
            tested_candidate: false,
            candidate: Some(CandidatePublication::Prepare {
                build_ref: "refs/heads/integration".into(),
                base_ref: "refs/heads/integration".into(),
                base_oid: base,
                target_oid: base,
                version: input.version,
                queue: None,
                method: storage::MergeMethod::MergeCommit,
            }),
        },
    )
    .await
    .unwrap();
    let receipt_path = repo.layout.capsule_plan_receipt_path(&plan_id);
    let original = repo.store.get_with_etag(&receipt_path).await.unwrap().0;
    assert!(
        crab_metadata::capsule_protocol::read_capsule_plan_receipt(
            &repo.store,
            &repo.layout,
            &plan_id
        )
        .await
        .unwrap()
        .is_some()
    );
    h.write(
        Method::DELETE,
        route,
        &cookie,
        json!({"commit":commit.to_string()}),
    )
    .await
    .error_for_status()
    .unwrap();
    assert!(h.json(route, &cookie).await["candidate"].is_null());
    let response = h.write(Method::POST, route, &cookie, retained).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(h.json(route, &cookie).await["candidate"].is_null());
    assert_eq!(
        repo.store.get_with_etag(&receipt_path).await.unwrap().0,
        original
    );
    assert!(
        git::success(path, &["ls-remote", remote.as_str(), &target])
            .await
            .is_empty()
    );
    h.close().await;
}
