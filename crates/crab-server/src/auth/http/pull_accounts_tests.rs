use super::super::{Identity, Session, key, now_epoch};
use crate::{
    RepositoryAccess,
    tests::{git, http::Harness},
};
use axum::http::{HeaderMap, StatusCode, header};
use reqwest::Method;
use serde_json::{Value, json};
use std::sync::{Arc, atomic::AtomicBool};
use uuid::Uuid;

async fn stored_session(h: &Harness, token: &str, account: Uuid, identity: Identity) -> String {
    let auth = h.server.auth.as_ref().unwrap();
    auth.store_session(Arc::new(Session {
        account,
        identity,
        groups: vec![],
        csrf: format!("{token}-csrf"),
        expires_at: now_epoch().unwrap() + 60,
        session_key: key(token),
        revoked: AtomicBool::new(false),
    }))
    .await
    .unwrap();
    format!("{}={token}", auth.cookie_name(false))
}

async fn write(h: &Harness, cookie: &str, method: Method, path: &str, input: Value) -> Value {
    h.write(method, path, cookie, input)
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

struct Fixture {
    h: Harness,
    original: String,
    alias: String,
    other: String,
    pull: Value,
}
impl Fixture {
    async fn new() -> Self {
        let h = Harness::new(false).await;
        let original = h.login().await;
        let auth = h.server.auth.as_ref().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, original.parse().unwrap());
        let principal = auth.principal(&headers).await;
        let account = principal.account_id().unwrap();
        let identity = principal.identity().unwrap();
        let token = write(
            &h,
            &original,
            Method::POST,
            "/api/git-token",
            json!({"owner":"team","repository":"private","access":"write"}),
        )
        .await;
        let source = tempfile::tempdir().unwrap();
        let mut remote = url::Url::parse(&format!("{}/git/team/private.git", h.origin)).unwrap();
        remote.set_username("crab").unwrap();
        remote.set_password(token["token"].as_str()).unwrap();
        git::push_review_branches(source.path(), remote.as_str()).await;
        let other_account = h.account_id("bob-id").await;
        assert_ne!(account, other_account);
        let repository = h
            .server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
        let mut members = repository.config.members.clone();
        for member in &mut members {
            member.access = RepositoryAccess::Read;
        }
        h.server
            .catalog()
            .unwrap()
            .set_members("team", "private", members, true)
            .await
            .unwrap();
        // Controlled durable aliases test authority, not live provider linking.
        let alias = stored_session(
            &h,
            "pull-same-account-alias",
            account,
            Identity {
                issuer: identity.issuer.clone(),
                subject: "another-approved-pull-login".into(),
                name: "Alias display".into(),
            },
        )
        .await;
        let other = stored_session(
            &h,
            "pull-other-account-colliding-provenance",
            other_account,
            identity,
        )
        .await;
        let pull = write(&h,&original,Method::POST,"/api/repos/team/private/pulls",json!({"request_id":Uuid::now_v7(),"title":"Account-owned pull","body":"Original pull","base_ref":"refs/heads/main","head_ref":"refs/heads/feature"})).await;
        Self {
            h,
            original,
            alias,
            other,
            pull,
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pull_contribution_permissions_and_receipts_keep_native_account_authority_through_api_views()
 {
    let f = Fixture::new().await;
    let path = "/api/repos/team/private/pulls/1";
    assert_eq!(f.h.json(path, &f.alias).await["can_edit"], true);
    assert_eq!(f.h.json(path, &f.other).await["can_edit"], false);
    assert_eq!(f.h.json(path, &f.alias).await["can_decide"], false);
    assert_eq!(f.h.json(path, &f.other).await["can_decide"], true);
    assert_eq!(f.h.write(Method::POST,&format!("{path}/reviews"),&f.alias,json!({"request_id":Uuid::now_v7(),"body":"","state":"approved","commit_oid":f.pull["head_oid"]})).await.status(),StatusCode::FORBIDDEN);
    let updated = write(
        &f.h,
        &f.alias,
        Method::PATCH,
        path,
        json!({"version":f.pull["version"],"body":"Alias visible pull effect"}),
    )
    .await;
    assert_eq!(updated["body"], "Alias visible pull effect");
    assert_eq!(updated["author"], f.pull["author"]);
    let comment_path = format!("{path}/comments");
    let review_path = format!("{path}/reviews");
    let thread_path = format!("{path}/threads");
    let inputs = [
        (
            comment_path.clone(),
            json!({"request_id":Uuid::now_v7(),"body":"Original contribution"}),
        ),
        (
            review_path,
            json!({"request_id":Uuid::now_v7(),"body":"Original contribution","state":"commented","commit_oid":f.pull["head_oid"]}),
        ),
        (
            thread_path.clone(),
            json!({"request_id":Uuid::now_v7(),"body":"Original contribution","base_oid":f.pull["base_oid"],"head_oid":f.pull["head_oid"],"path_hex":"524541444d452e6d64","side":"new","start_line":2,"end_line":2}),
        ),
        (
            format!("{thread_path}/1/replies"),
            json!({"request_id":Uuid::now_v7(),"body":"Original contribution"}),
        ),
    ];
    let mut visible = Vec::new();
    for (route, input) in inputs {
        let created = write(&f.h, &f.original, Method::POST, &route, input.clone()).await;
        let replay = write(&f.h, &f.alias, Method::POST, &route, input.clone()).await;
        assert_eq!(replay, created, "alias replay changed {route}");
        assert_eq!(
            f.h.write(Method::POST, &route, &f.other, input)
                .await
                .status(),
            StatusCode::CONFLICT
        );
        let detail = format!("{route}/{}", created["number"]);
        assert_eq!(f.h.json(&detail, &f.alias).await["can_edit"], true);
        assert_eq!(f.h.json(&detail, &f.other).await["can_edit"], false);
        let changed = write(
            &f.h,
            &f.alias,
            Method::PATCH,
            &detail,
            json!({"version":created["version"],"body":"Alias visible contribution effect"}),
        )
        .await;
        assert_eq!(changed["body"], "Alias visible contribution effect");
        assert_eq!(changed["author"], created["author"]);
        visible.push((detail, changed));
    }
    let activity = format!("{path}/activity");
    let before = f.h.json(&activity, &f.original).await;
    let pull_before = f.h.json(path, &f.original).await;
    assert_eq!(
        f.h.write(
            Method::PATCH,
            path,
            &f.other,
            json!({"version":updated["version"],"body":"Must not replace pull"})
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    for (detail, changed) in visible {
        assert_eq!(
            f.h.write(
                Method::PATCH,
                &detail,
                &f.other,
                json!({"version":changed["version"],"body":"Must not replace contribution"})
            )
            .await
            .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(f.h.json(&detail, &f.original).await, changed);
    }
    assert_eq!(f.h.json(path, &f.original).await, pull_before);
    assert_eq!(f.h.json(&activity, &f.original).await, before);
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pending_review_alias_recovery_is_account_scoped_and_published_once() {
    let f = Fixture::new().await;
    let path = "/api/repos/team/private/pulls/1/pending-review";
    let request = Uuid::now_v7();
    let input = json!({"expected":null,"request_id":request,"edit":{"action":"save","replace":null,"comment":{"request_id":request,"body":"Private pending comment","base_oid":f.pull["base_oid"],"head_oid":f.pull["head_oid"],"path_hex":"524541444d452e6d64","side":"new","start_line":2,"end_line":2}}});
    let first = write(&f.h, &f.original, Method::PUT, path, input.clone()).await;
    assert_eq!(f.h.json(path, &f.alias).await, first);
    assert_eq!(write(&f.h, &f.alias, Method::PUT, path, input).await, first);
    assert_eq!(
        f.h.json(path, &f.other).await,
        json!({"version":null,"comments":[]})
    );
    assert_eq!(f.h.write(Method::PUT,path,&f.other,json!({"expected":first["version"],"request_id":Uuid::now_v7(),"edit":{"action":"remove","id":request}})).await.status(),StatusCode::CONFLICT);
    assert_eq!(f.h.json(path, &f.original).await, first);
    let submit = format!("{path}/submit");
    let input = json!({"expected":first["version"],"request_id":Uuid::now_v7(),"body":"Published account-owned review","state":"commented"});
    let published_revision = input["request_id"].clone();
    let published = write(&f.h, &f.alias, Method::POST, &submit, input.clone()).await;
    assert_eq!(published, json!({"review":1,"threads":[1]}));
    assert_eq!(
        write(&f.h, &f.original, Method::POST, &submit, input.clone()).await,
        published
    );
    assert_eq!(
        f.h.write(Method::POST, &submit, &f.other, input)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let reviews =
        f.h.json("/api/repos/team/private/pulls/1/reviews", &f.original)
            .await;
    let threads =
        f.h.json("/api/repos/team/private/pulls/1/threads", &f.original)
            .await;
    assert_eq!(reviews["items"].as_array().unwrap().len(), 1);
    assert_eq!(threads["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        f.h.json(path, &f.alias).await,
        json!({"version":published_revision,"comments":[]})
    );
    f.h.close().await;
}

async fn publication_fixture() -> Fixture {
    let f = Fixture::new().await;
    let repo =
        f.h.server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
    let mut members = repo.config.members.clone();
    for member in &mut members {
        member.access = RepositoryAccess::Write;
    }
    f.h.server
        .catalog()
        .unwrap()
        .set_members("team", "private", members, true)
        .await
        .unwrap();
    let token = write(
        &f.h,
        &f.original,
        Method::POST,
        "/api/git-token",
        json!({"owner":"team","repository":"private","access":"write"}),
    )
    .await;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let mut remote = url::Url::parse(&format!("{}/git/team/private.git", f.h.origin)).unwrap();
    remote.set_username("crab").unwrap();
    remote.set_password(token["token"].as_str()).unwrap();
    git::success(path, &["clone", remote.as_str(), "."]).await;
    git::success(path, &["checkout", "-b", "publication-base", "origin/main"]).await;
    std::fs::write(path.join("PUBLICATION_BASE.txt"), "Independent base\n").unwrap();
    git::success(path, &["add", "PUBLICATION_BASE.txt"]).await;
    git::success(path, &["commit", "-m", "Advance publication base"]).await;
    git::success(path, &["push", remote.as_str(), "publication-base"]).await;
    let pull = write(
        &f.h,
        &f.original,
        Method::POST,
        "/api/repos/team/private/pulls",
        json!({"request_id":Uuid::now_v7(),"title":"Signed publication",
            "body":"","base_ref":"refs/heads/publication-base","head_ref":"refs/heads/feature"}),
    )
    .await;
    Fixture { pull, ..f }
}

fn changed_snapshot(input: &Value, fields: &[&str]) -> Vec<(&'static str, Value)> {
    let values = [
        ("request_id", json!(Uuid::now_v7())),
        ("version", json!(input["version"].as_u64().unwrap() + 1)),
        ("base_oid", json!("e".repeat(40))),
        ("head_oid", json!("f".repeat(40))),
        ("previous_oid", json!("a".repeat(40))),
        ("method", json!("squash")),
    ];
    values
        .into_iter()
        .filter(|(field, _)| fields.contains(field))
        .map(|(field, value)| {
            let mut altered = input.clone();
            altered[field] = value;
            (field, altered)
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn signed_candidate_previews_keep_account_alias_replay_and_refuse_account_or_snapshot_changes()
 {
    let f = publication_fixture().await;
    let number = f.pull["number"].as_u64().unwrap();
    let route = format!("/api/repos/team/private/pulls/{number}/merge-candidate");
    let input = f.h.json(&route, &f.original).await["preview"].clone();
    assert_eq!(input["witness"]["proof"].as_str().unwrap().len(), 43);
    let repo =
        f.h.server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
    let reference = crate::git::receive::merge_candidate_ref(number);
    assert!(repo.ref_oid(&reference).await.unwrap().is_none());
    for (field, altered) in changed_snapshot(
        &input,
        &[
            "request_id",
            "version",
            "base_oid",
            "head_oid",
            "previous_oid",
            "method",
        ],
    ) {
        assert_eq!(
            f.h.write(Method::POST, &route, &f.original, altered)
                .await
                .status(),
            StatusCode::CONFLICT,
            "changed captured {field} was accepted"
        );
    }
    // Both accounts hold Write; the proof must distinguish their UUIDs even
    // when their stored issuer/subject attribution is identical.
    assert_eq!(
        f.h.write(Method::POST, &route, &f.other, input.clone())
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert!(repo.ref_oid(&reference).await.unwrap().is_none());
    let applied = write(&f.h, &f.alias, Method::POST, &route, input.clone()).await;
    assert_eq!(
        repo.ref_oid(&reference).await.unwrap().as_deref(),
        applied["commit"].as_str()
    );
    assert_eq!(
        write(&f.h, &f.original, Method::POST, &route, input.clone()).await,
        applied
    );
    write(
        &f.h,
        &f.alias,
        Method::DELETE,
        &route,
        json!({"commit":applied["commit"]}),
    )
    .await;
    assert!(repo.ref_oid(&reference).await.unwrap().is_none());
    assert_eq!(
        write(&f.h, &f.alias, Method::POST, &route, input.clone()).await,
        applied
    );
    assert!(repo.ref_oid(&reference).await.unwrap().is_none());
    assert_eq!(
        f.h.write(Method::POST, &route, &f.other, input.clone())
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let mut altered = input.clone();
    altered["version"] = json!(input["version"].as_u64().unwrap() + 1);
    assert_eq!(
        f.h.write(Method::POST, &route, &f.alias, altered)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let mut unsigned = input;
    unsigned.as_object_mut().unwrap().remove("witness");
    assert_eq!(
        f.h.write(Method::POST, &route, &f.original, unsigned)
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert!(repo.ref_oid(&reference).await.unwrap().is_none());
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn signed_branch_updates_allow_post_preview_choices_and_replay_only_for_the_same_account() {
    let f = publication_fixture().await;
    let number = f.pull["number"].as_u64().unwrap();
    let route = format!("/api/repos/team/private/pulls/{number}/update-branch");
    let mut input = f.h.json(&route, &f.original).await["update"].clone();
    assert_eq!(input["witness"]["proof"].as_str().unwrap().len(), 43);
    let repo =
        f.h.server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
    let original_head = repo.ref_oid("refs/heads/feature").await.unwrap();
    for (field, altered) in
        changed_snapshot(&input, &["request_id", "version", "base_oid", "head_oid"])
    {
        assert_eq!(
            f.h.write(Method::POST, &route, &f.original, altered)
                .await
                .status(),
            StatusCode::CONFLICT,
            "changed captured {field} was accepted"
        );
    }
    assert_eq!(
        f.h.write(Method::POST, &route, &f.other, input.clone())
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        repo.ref_oid("refs/heads/feature").await.unwrap(),
        original_head
    );
    // Rebase is an authenticated POST choice, not part of server issuance.
    // Its first submission still enters the full canonical publication digest.
    input["method"] = json!("rebase");
    let applied = write(&f.h, &f.alias, Method::POST, &route, input.clone()).await;
    let published = repo.ref_oid("refs/heads/feature").await.unwrap();
    assert_ne!(published, original_head);
    assert_eq!(published.as_deref(), applied["commit"].as_str());
    assert_eq!(
        write(&f.h, &f.original, Method::POST, &route, input.clone()).await,
        applied
    );
    assert_eq!(
        f.h.write(Method::POST, &route, &f.other, input.clone())
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let mut changed_choice = input.clone();
    changed_choice["method"] = json!("merge_commit");
    assert_eq!(
        f.h.write(Method::POST, &route, &f.alias, changed_choice)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let mut changed_snapshot = input.clone();
    changed_snapshot["head_oid"] = json!("f".repeat(40));
    assert_eq!(
        f.h.write(Method::POST, &route, &f.alias, changed_snapshot)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let mut unsigned = input;
    unsigned.as_object_mut().unwrap().remove("witness");
    assert_eq!(
        f.h.write(Method::POST, &route, &f.original, unsigned)
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(repo.ref_oid("refs/heads/feature").await.unwrap(), published);
    f.h.close().await;
}

mod merge_recovery;
