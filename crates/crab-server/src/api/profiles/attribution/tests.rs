use crate::tests::http::Harness;
use axum::http::{StatusCode, header};
use reqwest::Method;
use serde_json::{Value, json};

#[tokio::test]
async fn authors_use_current_public_profiles_without_exposing_private_keys_or_changing_source() {
    let h = Harness::new(false).await;
    let alice = h.login().await;
    let alice_account = h.account_id("alice-id").await;
    let root = "/api/repos/team/private/issues";
    // Seed historical canonical data independently of the response enrichment.
    use crate::cells::repository::{
        CreateIssue, CreateIssueInput, GetIssue, RepositoryActor, RepositoryAuthor,
    };
    let repo = h.server.repositories.values()[0].id;
    let cells = h.server.cells().unwrap();
    cells
        .command::<CreateIssue>(
            repo,
            crate::app::mutation_identity().unwrap(),
            CreateIssueInput {
                metadata: Default::default(),
                submission_id: *uuid::Uuid::now_v7().as_bytes(),
                author: RepositoryActor {
                    authority: crate::auth::ActorAuthority::Account {
                        account: alice_account,
                    },
                    attribution: RepositoryAuthor {
                        issuer: h.provider.issuer.clone(),
                        subject: "alice-id".into(),
                        name: "Alice".into(),
                    },
                },
                title: "Attributed work".into(),
                body: "Original text".into(),
            },
        )
        .await
        .unwrap();
    let source =
        serde_json::to_value(cells.query::<GetIssue>(repo, None, 1).await.unwrap().output).unwrap();
    assert_eq!(
        h.json(&format!("{root}/1"), &alice).await["author"],
        json!({"name":"Alice","profile":null})
    );
    assert_eq!(
        h.json(root, &alice).await["items"][0]["author"],
        json!({"name":"Alice","profile":null})
    );
    let profile: Value = h
        .write(
            Method::POST,
            "/api/profile",
            &alice,
            json!({
                "request_id": uuid::Uuid::now_v7(),
                "handle": "public-alice",
                "name": "Public Alice",
            }),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let author = h.json(root, &alice).await["items"][0]["author"].clone();
    assert_eq!(
        author,
        json!({"name":"Alice","profile":{"id":profile["id"],"handle":"public-alice","name":"Public Alice"}})
    );
    for private in ["issuer", "subject", "alice-id"] {
        assert!(!author.to_string().contains(private));
    }
    h.write(
        Method::PATCH,
        "/api/profile",
        &alice,
        json!({"version":1,"handle":"renamed-alice","name":"Renamed Alice"}),
    )
    .await
    .error_for_status()
    .unwrap();
    let renamed = h.json(root, &alice).await["items"][0]["author"].clone();
    assert_eq!(
        renamed,
        json!({"name":"Alice","profile":{"id":profile["id"],"handle":"renamed-alice","name":"Renamed Alice"}})
    );
    assert_eq!(
        h.json(&format!("{root}/1"), &alice).await["author"],
        renamed
    );
    assert_eq!(
        serde_json::to_value(cells.query::<GetIssue>(repo, None, 1).await.unwrap().output).unwrap(),
        source
    );
    let comment_input = json!({"request_id":uuid::Uuid::now_v7(), "body":"Attributed reply"});
    let comment_path = format!("{root}/1/comments");
    for _ in 0..2 {
        let created: Value = h
            .write(Method::POST, &comment_path, &alice, comment_input.clone())
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(created["author"], renamed);
    }
    assert_eq!(
        h.json(&comment_path, &alice).await["items"][0]["author"],
        renamed
    );
    assert_eq!(
        h.json(&format!("{comment_path}/1"), &alice).await["author"],
        renamed
    );
    let edited: Value = h
        .write(
            Method::PATCH,
            &format!("{comment_path}/1"),
            &alice,
            json!({"version":1,"body":"Edited reply"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(edited["author"], renamed);
    use crate::cells::repository::{CreatePull, CreatePullInput};
    let repo = h.server.repositories.values()[0].id;
    for (account, head_ref) in [
        (alice_account, "refs/heads/feature"),
        (uuid::Uuid::now_v7(), "refs/heads/other-feature"),
    ] {
        h.server
            .cells()
            .unwrap()
            .command::<CreatePull>(
                repo,
                crate::app::mutation_identity().unwrap(),
                CreatePullInput {
                    code_owner_requests: Default::default(),
                    metadata: Default::default(),
                    submission_id: *uuid::Uuid::now_v7().as_bytes(),
                    author: RepositoryActor {
                        authority: crate::auth::ActorAuthority::Account { account },
                        attribution: RepositoryAuthor {
                            issuer: h.provider.issuer.clone(),
                            subject: "alice-id".into(),
                            name: "Alice".into(),
                        },
                    },
                    draft: false,
                    title: "Attributed pull".into(),
                    body: String::new(),
                    base_ref: "refs/heads/main".into(),
                    head_ref: head_ref.into(),
                    head_repository: None,
                    base_oid: "a".repeat(40),
                    head_oid: "b".repeat(40),
                },
            )
            .await
            .unwrap();
    }
    let pulls = h.json("/api/repos/team/private/pulls", &alice).await;
    assert_eq!(
        pulls["items"][0]["author"],
        json!({"name":"Alice","profile":null})
    );
    assert_eq!(pulls["items"][1]["author"], renamed);
    assert_eq!(
        h.json("/api/repos/team/private/pulls/1", &alice).await["author"],
        renamed
    );
    assert_eq!(
        h.json("/api/repos/team/private/pulls/2", &alice).await["author"],
        json!({"name":"Alice","profile":null})
    );
    let mixed = h
        .json(&format!("{root}?q=is%3Aissue%20OR%20is%3Apr"), &alice)
        .await;
    assert_eq!(mixed["matching"], 3);
    assert_eq!(mixed["items"][1]["author"], renamed);
    let token: Value = h
        .write(
            Method::POST,
            "/api/git-token",
            &alice,
            json!({"owner":"team","repository":"private","access":"read"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let scoped = h
        .http
        .get(format!("{}{root}", h.origin))
        .basic_auth("crab", token["token"].as_str())
        .send()
        .await
        .unwrap();
    assert_eq!(scoped.status(), StatusCode::UNAUTHORIZED);
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    let bob_account = h.account_id("bob-id").await;
    let members = h.server.repositories.values()[0]
        .config
        .members
        .iter()
        .filter(|member| member.account != bob_account)
        .cloned()
        .collect();
    h.server
        .catalog()
        .unwrap()
        .set_members("team", "private", members, true)
        .await
        .unwrap();
    assert_eq!(
        h.http
            .get(format!("{}{root}", h.origin))
            .header(header::COOKIE, &bob)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn registered_local_profiles_enrich_canonical_local_authors_without_changing_historical_names_or_enrolling_reads()
 {
    use crate::{
        app,
        auth::Principal,
        cells::{
            Address,
            directory::GetDirectoryRevision,
            repository::{CreateIssue, CreateIssueInput, CreateIssueOutcome, GetIssue},
        },
    };
    let h = Harness::local().await;
    assert!(h.server.auth.is_none());
    let cells = h.server.cells().unwrap();
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let mut author = app::repository_actor(&Principal::local()).unwrap();
    assert_eq!(author.authority, crate::auth::ActorAuthority::Local);
    author.attribution.name = "Original local operator".into();
    let created = cells
        .command::<CreateIssue>(
            repo.id,
            app::mutation_identity().unwrap(),
            CreateIssueInput {
                metadata: Default::default(),
                submission_id: *uuid::Uuid::now_v7().as_bytes(),
                author: author.clone(),
                title: "Local profile attribution".into(),
                body: "Original body".into(),
            },
        )
        .await
        .unwrap()
        .output;
    assert!(matches!(created, CreateIssueOutcome::Created(_)));
    let original = serde_json::to_value(
        cells
            .query::<GetIssue>(repo.id, None, 1)
            .await
            .unwrap()
            .output,
    )
    .unwrap();
    let revision = cells
        .query::<GetDirectoryRevision>(Address::Directory, None, ())
        .await
        .unwrap()
        .output;
    let path = "/api/repos/team/private/issues/1";
    assert_eq!(
        h.json(path, "").await["author"],
        json!({"name":"Original local operator","profile":null})
    );
    assert_eq!(
        cells
            .query::<GetDirectoryRevision>(Address::Directory, None, ())
            .await
            .unwrap()
            .output,
        revision
    );
    let profile:Value=h.write(Method::POST,"/api/profile","",json!({"request_id":uuid::Uuid::now_v7(),"handle":"local-operator-profile","name":"Current local profile"})).await.error_for_status().unwrap().json().await.unwrap();
    let expected = json!({"name":"Original local operator","profile":{"id":profile["id"],"handle":"local-operator-profile","name":"Current local profile"}});
    assert_eq!(h.json(path, "").await["author"], expected);
    assert_eq!(
        h.json("/api/repos/team/private/issues/1/activity", "")
            .await["items"][0]["actor"],
        expected
    );
    let revision = cells
        .query::<GetDirectoryRevision>(Address::Directory, None, ())
        .await
        .unwrap()
        .output;
    assert_eq!(h.json(path, "").await["author"], expected);
    assert_eq!(
        cells
            .query::<GetDirectoryRevision>(Address::Directory, None, ())
            .await
            .unwrap()
            .output,
        revision
    );
    let raw = author.attribution.clone();
    let unowned = super::Authors::load(&h.server, &Principal::local(), std::iter::once(&raw))
        .await
        .unwrap();
    assert!(unowned.view(&raw).profile.is_none());
    h.write(
        Method::PATCH,
        "/api/profile",
        "",
        json!({"version":1,"handle":"renamed-local-operator","name":"Renamed public operator"}),
    )
    .await
    .error_for_status()
    .unwrap();
    assert_eq!(
        h.json(path, "").await["author"],
        json!({"name":"Original local operator","profile":{"id":profile["id"],"handle":"renamed-local-operator","name":"Renamed public operator"}})
    );
    assert_eq!(
        serde_json::to_value(
            cells
                .query::<GetIssue>(repo.id, None, 1)
                .await
                .unwrap()
                .output
        )
        .unwrap(),
        original
    );
    h.close().await;
}
