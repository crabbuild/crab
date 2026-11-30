use super::*;
use crate::{
    app::mutation_identity,
    cells::{
        Address,
        directory::{
            IdentityKey, LookupAccounts,
            identities::{self, LookupIdentity},
        },
    },
    tests::http::Harness,
};
use serde_json::json;

async fn account(h: &Harness, cookie: &str) -> Uuid {
    serde_json::from_value(h.json("/api/session", cookie).await["account"].clone()).unwrap()
}

async fn captured(h: &Harness, account: Uuid) -> Consent {
    h.server
        .cells()
        .unwrap()
        .query::<GetConsent>(Address::Directory, None, account)
        .await
        .unwrap()
        .output
        .unwrap()
}

async fn member_claims(h: &Harness, address: &str) {
    *h.provider.mode.lock().await = "member".into();
    *h.provider.claims.lock().await = json!({"email":address,"email_verified":true})
        .as_object()
        .unwrap()
        .clone();
}

#[tokio::test(flavor = "multi_thread")]
async fn zero_origin_consent_is_bound_to_its_actual_account_and_connection() {
    let h = Harness::with_notification_email(
        false,
        url::Url::parse("http://127.0.0.1:1/emails").unwrap(),
    )
    .await;
    let retained = h.account_id("bob-id").await;
    member_claims(&h, "same@example.test").await;
    let client = h.server.auth.as_ref().unwrap().original_client().clone();
    let connection = h
        .configure_connection(crate::tests::http::distinct_application(client))
        .await
        .connection;
    let qualified = identities::Identity {
        connection,
        identity: IdentityKey {
            issuer: h.provider.issuer.clone(),
            subject: "bob-id".into(),
        },
    };
    assert!(
        h.server
            .cells()
            .unwrap()
            .query::<LookupIdentity>(Address::Directory, None, qualified.clone())
            .await
            .unwrap()
            .output
            .is_none()
    );
    let cookie = h.login_connection(connection).await;
    let account = account(&h, &cookie).await;
    assert_ne!(account, retained);
    let consent = captured(&h, account).await;
    assert_eq!(consent.binding.identity, qualified);
    assert_eq!(consent.binding.account, account);
    assert!(matches!(&consent.source, ConsentSource::Connection { .. }));
    assert_eq!(
        h.server
            .cells()
            .unwrap()
            .query::<LookupAccounts>(
                Address::Directory,
                None,
                vec![consent.binding.identity.identity.clone()]
            )
            .await
            .unwrap()
            .output,
        [Some(retained)]
    );
    // Equal raw claims exist, but this account has no origin and cannot bind
    // its consent to the original claim owner's UUID.
    let origins = h
        .server
        .cells()
        .unwrap()
        .query::<crate::cells::directory::LookupIdentities>(Address::Directory, None, vec![account])
        .await
        .unwrap()
        .output;
    assert_eq!(origins, [None]);
    assert!(
        h.server
            .cells()
            .unwrap()
            .command::<BindEmail>(
                Address::Directory,
                mutation_identity().unwrap(),
                Binding {
                    account: retained,
                    consent: consent.clone(),
                    address: Some("same@example.test".into())
                }
            )
            .await
            .is_err()
    );
    assert_eq!(captured(&h, account).await, consent);
    let settings = h.json("/api/notifications/email", &cookie).await;
    assert_eq!(settings["enabled"], false);
    assert_eq!(settings["address"], "same@example.test");
    h.close().await;
}
