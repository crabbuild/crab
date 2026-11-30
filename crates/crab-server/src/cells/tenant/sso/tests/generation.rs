use super::{
    super::*,
    fixture::{self, Fixture},
};
use crate::{
    app::mutation_identity,
    cells::{
        Address,
        directory::connections::{ClaimConnection, ClaimOutcome, ConnectionClaim},
    },
};

#[tokio::test(flavor = "multi_thread")]
async fn unapproved_client_edits_fence_tests_without_allocating_runtime_history() {
    let mut f = Fixture::new().await;
    let connection = Uuid::now_v7();
    let target = Address::Tenant(f.tenant);
    assert_eq!(
        f.client
            .command::<ClaimConnection>(
                Address::Directory,
                mutation_identity().unwrap(),
                ConnectionClaim {
                    connection,
                    owner: Owner::Tenant { tenant: f.tenant }
                }
            )
            .await
            .unwrap()
            .output,
        ClaimOutcome::Created
    );
    let client = crate::auth::connections::ClientConfig::Oidc {
        issuer: "https://unapproved.test".into(),
        client_id: "first".into(),
        client_secret_file: None,
    };
    f.write::<connections::SetDraft>(connections::ChangeDraft {
        actor: f.alice,
        connection,
        expected_version: 0,
        name: "Unapproved connection".into(),
        client: client.clone(),
    })
    .await;
    let captured = f
        .client
        .query::<connections::qualification::GetTestCandidate>(
            target,
            None,
            connections::DraftKey {
                actor: f.alice,
                connection,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    let before = f
        .client
        .query::<connections::runtime::GetConnectionLifecycle>(
            target,
            None,
            connections::DraftKey {
                actor: f.alice,
                connection,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(before.generation, 0);
    let replacement = crate::auth::connections::ClientConfig::Oidc {
        issuer: "https://unapproved.test".into(),
        client_id: "second".into(),
        client_secret_file: None,
    };
    f.write::<connections::SetDraft>(connections::ChangeDraft {
        actor: f.alice,
        connection,
        expected_version: 1,
        name: "Unapproved connection".into(),
        client: replacement.clone(),
    })
    .await;
    let edited = f
        .client
        .query::<connections::runtime::GetConnectionLifecycle>(
            target,
            None,
            connections::DraftKey {
                actor: f.alice,
                connection,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(edited.version, before.version + 1);
    assert_eq!(edited.generation, 0);
    assert_eq!(edited.active, None);
    assert_eq!(
        f.write::<connections::qualification::RecordTest>(
            connections::qualification::RecordTestInput {
                actor: f.alice,
                connection,
                expected_version: captured.qualification_version,
                expected_draft_version: captured.draft.version,
                expected_operator_version: captured.operator_version,
                expected_operator_incarnation: captured.operator_incarnation,
                test: Uuid::now_v7(),
                evidence: fixture::evidence(client, connection),
                reason: "Reject the captured pre-edit proof".into(),
            }
        )
        .await,
        connections::qualification::Outcome::Conflict
    );
    let connections::runtime::Outcome::Applied(stopped) = f
        .write::<connections::runtime::DisableConnection>(connections::runtime::DisableInput {
            actor: f.alice,
            connection,
            expected_version: edited.version,
            expected_operator_version: 1,
            expected_operator_incarnation: 1,
            reason: "Explicitly stop the unapproved connection".into(),
        })
        .await
    else {
        panic!("Connection was not stopped")
    };
    assert_eq!(stopped.generation, 1);
    f.write::<connections::SetDraft>(connections::ChangeDraft {
        actor: f.alice,
        connection,
        expected_version: 2,
        name: "New client after stop".into(),
        client: crate::auth::connections::ClientConfig::Oidc {
            issuer: "https://unapproved.test".into(),
            client_id: "third".into(),
            client_secret_file: None,
        },
    })
    .await;
    let established = f
        .client
        .query::<connections::runtime::GetConnectionLifecycle>(
            target,
            None,
            connections::DraftKey {
                actor: f.alice,
                connection,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(established.generation, 2);
    assert_eq!(established.active, None);
    f.close().await;
}
