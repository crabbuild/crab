use crate::{
    app,
    auth::{AccountAuthority, Principal},
    cells::{
        Address,
        directory::{IdentityKey, RegisterAccounts},
    },
    repository::access,
    tests::{
        http::Harness,
        server::{close, fixture},
    },
};
use uuid::Uuid;

#[tokio::test(flavor = "multi_thread")]
async fn personal_namespace_lookup_distinguishes_failed_authority_from_an_absent_profile() {
    let server = fixture().await;
    assert!(access::username(&server, Uuid::now_v7()).await.is_err());
    let cells = server.cells().unwrap();
    cells.initialize(Address::Directory).await.unwrap();
    let account = cells
        .command::<RegisterAccounts>(
            Address::Directory,
            app::mutation_identity().unwrap(),
            vec![IdentityKey {
                issuer: "https://source.test".into(),
                subject: "member".into(),
            }],
        )
        .await
        .unwrap()
        .output[0];
    assert_eq!(access::username(&server, account).await.unwrap(), None);
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_original_local_account_cannot_supply_local_mode_authority_on_an_authenticated_server() {
    let h = Harness::new(false).await;
    let local = app::account(&Principal::local()).unwrap();
    let account = h
        .server
        .cells()
        .unwrap()
        .command::<RegisterAccounts>(
            Address::Directory,
            app::mutation_identity().unwrap(),
            vec![local],
        )
        .await
        .unwrap()
        .output[0];
    assert_eq!(
        access::authority_account(&h.server, AccountAuthority::Local)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        access::authority_account(&h.server, AccountAuthority::Account { account })
            .await
            .unwrap(),
        Some(account)
    );
    h.close().await;
}
