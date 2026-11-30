use crate::{
    app,
    auth::{ActorAuthority, Principal},
    cells::{
        Address,
        directory::{GetDirectoryRevision, IdentityKey, LookupAccounts},
        repository::{
            CreateIssue, CreateIssueInput, CreatePull, CreatePullInput, CreatePullReview,
            CreatePullReviewInput, CreatePullReviewOutcome, GetIssue, GetPull, RepositoryActor,
            RepositoryAuthor, ReviewState,
        },
    },
    tests::http::Harness,
};
use reqwest::Method;
use serde_json::{Value, json};

async fn matches(h: &Harness, kind: &str, query: &str) -> Value {
    h.http
        .get(format!("{}/api/repos/team/private/{kind}", h.origin))
        .query(&[("q", query)])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["matching"]
        .clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn registered_local_handles_find_authors_commenters_and_reviewers_after_public_profile_rename_without_rewriting_source()
 {
    let h = Harness::local().await;
    let cells = h.server.cells().unwrap();
    let repo = h.server.repositories.values()[0].id;
    let mut local = app::repository_actor(&Principal::local()).unwrap();
    local.attribution.name = "Historical local operator".into();
    cells
        .command::<CreateIssue>(
            repo,
            app::mutation_identity().unwrap(),
            CreateIssueInput {
                metadata: Default::default(),
                submission_id: *uuid::Uuid::now_v7().as_bytes(),
                author: local.clone(),
                title: "Local authored work".into(),
                body: String::new(),
            },
        )
        .await
        .unwrap();
    h.write(
        Method::POST,
        "/api/repos/team/private/issues/1/comments",
        "",
        json!({"request_id":uuid::Uuid::now_v7(),"body":"Local contribution"}),
    )
    .await
    .error_for_status()
    .unwrap();
    // Local has no provider connection. Read the separately seeded human UUID;
    // its pull must stay distinct from the Local authority that reviews it.
    let accounts = cells
        .query::<LookupAccounts>(
            Address::Directory,
            None,
            vec![IdentityKey {
                issuer: h.provider.issuer.clone(),
                subject: "alice-id".into(),
            }],
        )
        .await
        .unwrap()
        .output;
    let alice = RepositoryActor {
        authority: ActorAuthority::Account {
            account: accounts[0].unwrap(),
        },
        attribution: RepositoryAuthor {
            issuer: h.provider.issuer.clone(),
            subject: "alice-id".into(),
            name: "Alice".into(),
        },
    };
    cells
        .command::<CreatePull>(
            repo,
            app::mutation_identity().unwrap(),
            CreatePullInput {
                code_owner_requests: Default::default(),
                metadata: Default::default(),
                submission_id: *uuid::Uuid::now_v7().as_bytes(),
                author: alice,
                draft: false,
                title: "Request local review".into(),
                body: String::new(),
                base_ref: "refs/heads/main".into(),
                head_ref: "refs/heads/local-review".into(),
                head_repository: None,
                base_oid: "a".repeat(40),
                head_oid: "b".repeat(40),
            },
        )
        .await
        .unwrap();
    let profile:Value = h.write(Method::POST, "/api/profile", "", json!({
        "request_id":uuid::Uuid::now_v7(),"handle":"public-local-operator","name":"Current local name"
    })).await.error_for_status().unwrap().json().await.unwrap();
    for (kind, predicate) in [("issues", "author"), ("issues", "commenter")] {
        assert_eq!(
            matches(&h, kind, &format!("{predicate}:@me")).await,
            1,
            "{predicate}"
        );
        assert_eq!(
            matches(&h, kind, &format!("{predicate}:public-local-operator")).await,
            1,
            "{predicate}"
        );
    }
    for state in [ReviewState::Commented, ReviewState::Approved] {
        let outcome = cells
            .command::<CreatePullReview>(
                repo,
                app::mutation_identity().unwrap(),
                CreatePullReviewInput {
                    can_post_locked: false,
                    base_revision: None,
                    review_teams: Vec::new(),
                    submission_id: *uuid::Uuid::now_v7().as_bytes(),
                    pull: 1,
                    author: local.clone(),
                    body: "Local review".into(),
                    state,
                    commit_oid: "b".repeat(40),
                    comparison: None,
                },
            )
            .await
            .unwrap()
            .output;
        assert!(matches!(outcome, CreatePullReviewOutcome::Created(_)));
    }
    assert_eq!(
        matches(&h, "pulls", "reviewed-by:public-local-operator").await,
        1
    );
    let source_issue = cells.query::<GetIssue>(repo, None, 1).await.unwrap().output;
    let source_pull = cells.query::<GetPull>(repo, None, 1).await.unwrap().output;
    h.write(Method::PATCH, "/api/profile", "", json!({
        "version":profile["version"],"handle":"renamed-local-operator","name":"Renamed local profile"
    })).await.error_for_status().unwrap();
    let revision = cells
        .query::<GetDirectoryRevision>(Address::Directory, None, ())
        .await
        .unwrap()
        .output;
    for (kind, predicate, expected) in [
        ("issues", "author", 1),
        ("issues", "commenter", 2),
        ("pulls", "reviewed-by", 1),
    ] {
        assert_eq!(
            matches(&h, kind, &format!("{predicate}:public-local-operator")).await,
            0,
            "{predicate}"
        );
        assert_eq!(
            matches(&h, kind, &format!("{predicate}:RENAMED-LOCAL-OPERATOR")).await,
            expected,
            "{predicate}"
        );
        assert_eq!(
            matches(&h, kind, &format!("{predicate}:@me")).await,
            expected,
            "{predicate}"
        );
    }
    let author = h.json("/api/repos/team/private/issues/1", "").await["author"].clone();
    assert_eq!(
        author,
        json!({"name":"Historical local operator","profile":{
            "id":profile["id"],"handle":"renamed-local-operator","name":"Renamed local profile"
        }})
    );
    assert_eq!(
        cells
            .query::<GetDirectoryRevision>(Address::Directory, None, ())
            .await
            .unwrap()
            .output,
        revision
    );
    assert_eq!(
        cells.query::<GetIssue>(repo, None, 1).await.unwrap().output,
        source_issue
    );
    assert_eq!(
        cells.query::<GetPull>(repo, None, 1).await.unwrap().output,
        source_pull
    );
    h.close().await;
}
