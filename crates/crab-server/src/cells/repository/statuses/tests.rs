use super::*;

#[test]
fn maximum_utf8_status_catalog_fits_its_registered_output_bound() {
    let target_prefix = "https://example.test/";
    let status = CommitStatusRecord {
        number: 1,
        submission_id: [1; 16],
        author: RepositoryActor {
            authority: crate::auth::ActorAuthority::Account {
                account: uuid::Uuid::from_u128(1),
            },
            attribution: RepositoryAuthor {
                issuer: "🦀".repeat(512),
                subject: "🦀".repeat(512),
                name: "🦀".repeat(160),
            },
        },
        oid: "0123456789abcdef0123456789abcdef01234567".into(),
        context: "🦀".repeat(100),
        state: 3,
        description: Some("🦀".repeat(140)),
        target_url: Some(format!(
            "{target_prefix}{}",
            "a".repeat(2_048 - target_prefix.len())
        )),
        created_at_ms: 1,
    };
    let catalog = CommitStatusCatalog {
        statuses: vec![status; 128],
    };
    assert!(serde_json::to_vec(&catalog).unwrap().len() <= 1024 * 1024);
}

#[tokio::test(flavor = "multi_thread")]
async fn native_status_retry_follows_account_authority_and_preserves_recorded_attribution() {
    use crate::cells::{Address, runtime};
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let target = Address::Repository(uuid::Uuid::now_v7());
    runtime.client.initialize(target).await.unwrap();
    let account = uuid::Uuid::now_v7();
    let author = RepositoryActor {
        authority: crate::auth::ActorAuthority::Account { account },
        attribution: RepositoryAuthor {
            issuer: "https://first.test".into(),
            subject: "original".into(),
            name: "First author".into(),
        },
    };
    let input = CreateCommitStatusInput {
        submission_id: *uuid::Uuid::now_v7().as_bytes(),
        author: author.clone(),
        oid: "0123456789abcdef0123456789abcdef01234567".into(),
        context: "build".into(),
        state: 3,
        description: Some("Verified build".into()),
        target_url: None,
    };
    let first = runtime
        .client
        .command::<CreateCommitStatus>(
            target,
            crate::app::mutation_identity().unwrap(),
            input.clone(),
        )
        .await
        .unwrap()
        .output;
    assert!(matches!(first, CreateCommitStatusOutcome::Created(_)));
    let mut alias = input.clone();
    alias.author.attribution = RepositoryAuthor {
        issuer: "https://second.test".into(),
        subject: "different-login".into(),
        name: "Current alias".into(),
    };
    let replay = runtime
        .client
        .command::<CreateCommitStatus>(target, crate::app::mutation_identity().unwrap(), alias)
        .await
        .unwrap()
        .output;
    let CreateCommitStatusOutcome::Created(replay) = replay else {
        panic!("same account retry should return its original status")
    };
    assert_eq!(replay.author, author);
    let mut collision = input;
    collision.author.authority = crate::auth::ActorAuthority::Account {
        account: uuid::Uuid::now_v7(),
    };
    let rejected = runtime
        .client
        .command::<CreateCommitStatus>(target, crate::app::mutation_identity().unwrap(), collision)
        .await
        .unwrap()
        .output;
    assert!(matches!(
        rejected,
        CreateCommitStatusOutcome::RequestConflict
    ));
    let stored = runtime
        .client
        .query::<ListCommitStatuses>(target, None, replay.oid.clone())
        .await
        .unwrap()
        .output;
    assert_eq!(stored.statuses, vec![*replay]);
    runtime.shutdown().await.unwrap();
}
