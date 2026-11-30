use super::*;

#[test]
fn maximum_utf8_label_catalog_fits_its_registered_output_bound() {
    let label = LabelRecord {
        number: 1,
        name: "🦀".repeat(50),
        color: "123abc".into(),
        description: Some("🦀".repeat(100)),
        version: 1,
        created_at_ms: 1,
        updated_at_ms: 1,
    };
    let catalog = LabelCatalog {
        labels: vec![label; 500],
    };
    assert!(serde_json::to_vec(&catalog).unwrap().len() <= 384 * 1024);
}

#[test]
fn default_labels_satisfy_validation_and_have_unique_names() {
    let mut seen = std::collections::HashSet::new();
    for label in DEFAULT_LABELS {
        validate_label_fields(label.name, label.color, Some(label.description)).unwrap();
        assert!(seen.insert(label.name.to_lowercase()), "{}", label.name);
    }
    assert_eq!(DEFAULT_LABELS.len(), 9);
}

#[tokio::test(flavor = "multi_thread")]
async fn native_label_retry_follows_account_authority_and_rejects_another_account() {
    use crate::cells::{Address, runtime};
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let target = Address::Repository(uuid::Uuid::now_v7());
    runtime.client.initialize(target).await.unwrap();
    let actor = RepositoryActor {
        authority: crate::auth::ActorAuthority::Account {
            account: uuid::Uuid::now_v7(),
        },
        attribution: RepositoryAuthor {
            issuer: "https://first.test".into(),
            subject: "original".into(),
            name: "Original".into(),
        },
    };
    let input = CreateLabelInput {
        submission_id: *uuid::Uuid::now_v7().as_bytes(),
        author: actor.clone(),
        name: "release-only".into(),
        color: "112233".into(),
        description: None,
    };
    let first = runtime
        .client
        .command::<CreateLabel>(
            target,
            crate::app::mutation_identity().unwrap(),
            input.clone(),
        )
        .await
        .unwrap()
        .output;
    let CreateLabelOutcome::Created(original) = first else {
        panic!("label was not created");
    };
    let mut alias = input.clone();
    alias.author.attribution = RepositoryAuthor {
        issuer: "https://second.test".into(),
        subject: "alias".into(),
        name: "Current name".into(),
    };
    let replay = runtime
        .client
        .command::<CreateLabel>(target, crate::app::mutation_identity().unwrap(), alias)
        .await
        .unwrap()
        .output;
    assert!(matches!(replay,CreateLabelOutcome::Created(record) if record==original));
    let mut other = input;
    other.author.authority = crate::auth::ActorAuthority::Account {
        account: uuid::Uuid::now_v7(),
    };
    let rejected = runtime
        .client
        .command::<CreateLabel>(target, crate::app::mutation_identity().unwrap(), other)
        .await
        .unwrap()
        .output;
    assert!(matches!(rejected, CreateLabelOutcome::RequestConflict));
    let catalog = runtime
        .client
        .query::<ListLabels>(target, None, ())
        .await
        .unwrap()
        .output;
    assert_eq!(
        catalog
            .labels
            .into_iter()
            .filter(|record| record.name == "release-only")
            .collect::<Vec<_>>(),
        vec![original]
    );
    runtime.shutdown().await.unwrap();
}
