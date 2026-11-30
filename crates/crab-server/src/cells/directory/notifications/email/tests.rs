use super::*;
use crate::{
    app::mutation_identity,
    cells::{
        Address,
        directory::{LookupAccounts, RegisterAccounts},
        runtime,
    },
};

#[tokio::test(flavor = "multi_thread")]
async fn a_new_verified_source_for_the_same_address_requires_new_opt_in_and_never_enrolls_identity()
{
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let target = Address::Directory;
    runtime.client.initialize(target).await.unwrap();
    let identity = IdentityKey {
        issuer: "https://first.example".into(),
        subject: "first-subject".into(),
    };
    let account = runtime
        .client
        .command::<RegisterAccounts>(target, mutation_identity().unwrap(), vec![identity.clone()])
        .await
        .unwrap()
        .output[0];
    let first = Consent {
        client: "1".repeat(64),
        identity: identity.clone(),
    };
    runtime
        .client
        .command::<BindEmail>(
            target,
            mutation_identity().unwrap(),
            Binding {
                account,
                consent: first,
                address: Some("private@example.test".into()),
            },
        )
        .await
        .unwrap();
    let enabled = runtime
        .client
        .command::<SetEmail>(
            target,
            mutation_identity().unwrap(),
            PreferenceChange {
                account,
                enabled: true,
                version: 1,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    let second = Consent {
        client: "2".repeat(64),
        identity,
    };
    runtime
        .client
        .command::<BindEmail>(
            target,
            mutation_identity().unwrap(),
            Binding {
                account,
                consent: second.clone(),
                address: Some("private@example.test".into()),
            },
        )
        .await
        .unwrap();
    let current = runtime
        .client
        .query::<ReadEmail>(target, None, account)
        .await
        .unwrap()
        .output;
    assert_eq!(
        (current.address.as_deref(), current.enabled, current.version),
        (Some("private@example.test"), false, enabled.version + 1)
    );
    assert_eq!(
        runtime
            .client
            .query::<GetConsent>(target, None, account)
            .await
            .unwrap()
            .output,
        Some(second)
    );
    let unknown = IdentityKey {
        issuer: "https://first.example".into(),
        subject: "not-enrolled".into(),
    };
    assert!(
        runtime
            .client
            .command::<BindEmail>(
                target,
                mutation_identity().unwrap(),
                Binding {
                    account,
                    consent: Consent {
                        client: "3".repeat(64),
                        identity: unknown.clone()
                    },
                    address: Some("private@example.test".into())
                }
            )
            .await
            .is_err()
    );
    assert_eq!(
        runtime
            .client
            .query::<LookupAccounts>(target, None, vec![unknown])
            .await
            .unwrap()
            .output,
        vec![None]
    );
    runtime.shutdown().await.unwrap();
}
