use crate::{
    app::mutation_identity,
    cells::repository::{CreatePull, CreatePullInput, RepositoryActor, RepositoryAuthor},
    tests::http::Harness,
};
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

#[tokio::test(flavor = "multi_thread")]
async fn viewed_marks_survive_reauthentication_without_becoming_another_accounts_marks() {
    let h = Harness::new(false).await;
    let alice = h.login().await;
    let account: Uuid =
        serde_json::from_value(h.json("/api/session", &alice).await["account"].clone()).unwrap();
    let repository = h.server.repositories.values()[0].clone();
    let cell = crate::app::repository_cell(&h.server, &repository).unwrap();
    cell.client
        .command::<CreatePull>(
            &cell.target,
            mutation_identity().unwrap(),
            CreatePullInput {
                code_owner_requests: Default::default(),
                metadata: Default::default(),
                draft: false,
                submission_id: *Uuid::now_v7().as_bytes(),
                author: RepositoryActor {
                    authority: crate::auth::ActorAuthority::Account { account },
                    attribution: RepositoryAuthor {
                        issuer: h.provider.issuer.clone(),
                        subject: "alice-id".into(),
                        name: "Alice".into(),
                    },
                },
                title: "Review".into(),
                body: String::new(),
                base_ref: "refs/heads/main".into(),
                head_ref: "refs/heads/feature".into(),
                head_repository: None,
                base_oid: "a".repeat(40),
                head_oid: "b".repeat(40),
            },
        )
        .await
        .unwrap();
    let path = "/api/repos/team/private/pulls/1/viewed";
    let file = format!("{}{}", "1".repeat(64), "2".repeat(64));
    h.write(
        Method::PUT,
        path,
        &alice,
        json!({"file":file,"version":0,"viewed":true}),
    )
    .await
    .error_for_status()
    .unwrap();
    h.provider
        .claims
        .lock()
        .await
        .insert("preferred_username".into(), json!("Alice renamed"));
    let alias = h.login().await;
    assert_eq!(
        h.json("/api/session", &alias).await["account"],
        json!(account)
    );
    let marks = h.json(path, &alias).await;
    assert_eq!(marks["files"][&"1".repeat(64)], "2".repeat(64));
    h.provider.claims.lock().await.remove("preferred_username");
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    assert_eq!(h.json(path, &bob).await["files"], json!({}));
    let removed: Value = h
        .write(
            Method::PUT,
            path,
            &alias,
            json!({"file":file,"version":marks["version"],"viewed":false}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(removed["version"], 2);
    assert_eq!(h.json(path, &alice).await["files"], json!({}));
    h.close().await;
}
