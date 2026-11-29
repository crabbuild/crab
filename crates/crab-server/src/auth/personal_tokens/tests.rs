use super::*;

#[tokio::test]
async fn tokens_keep_account_ownership_through_reload_listing_and_revocation() {
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let auth = super::super::tests::shared_auth(store.clone());
    let replica = super::super::tests::shared_auth(store);
    let account = Uuid::now_v7();
    let other = Uuid::now_v7();
    let identity = Identity {
        issuer: auth.issuer().into(),
        subject: "alice".into(),
        name: "Alice".into(),
    };
    let created = auth
        .create_personal_token(
            account,
            &identity,
            CreateRequest {
                name: "CLI".into(),
                scopes: vec!["repo".into()],
                expires_in_days: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        replica
            .verify_personal_token(&created.token)
            .await
            .unwrap()
            .account_id(),
        Some(account)
    );
    assert_eq!(
        replica
            .state
            .list_credentials::<StoredToken>(account)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        replica
            .state
            .list_credentials::<StoredToken>(other)
            .await
            .unwrap()
            .is_empty()
    );
    replica
        .state
        .revoke_credential::<StoredToken>(other, created.summary.id)
        .await
        .unwrap();
    assert!(auth.verify_personal_token(&created.token).await.is_some());
    replica
        .state
        .revoke_credential::<StoredToken>(account, created.summary.id)
        .await
        .unwrap();
    assert!(auth.verify_personal_token(&created.token).await.is_none());
}

#[tokio::test]
async fn uuid_suspension_retires_tokens_from_every_login_identity_and_provisioning_stays_scoped() {
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let auth = super::super::tests::shared_auth(store.clone());
    let mut other = super::super::tests::shared_auth(store.clone());
    other.config.issuer = openidconnect::IssuerUrl::new("https://other.example".into()).unwrap();
    let operator = super::super::tests::shared_auth(store);
    let account = Uuid::now_v7();
    let managed = super::super::accounts::Managed {
        id: Uuid::now_v7(),
        version: 1,
        active: true,
    };
    auth.apply_managed("first", managed).await.unwrap();
    let mut tokens = Vec::new();
    for (issuer, subject) in [(&auth, "first"), (&other, "second")] {
        let created = issuer
            .create_personal_token(
                account,
                &Identity {
                    issuer: issuer.issuer().into(),
                    subject: subject.into(),
                    name: "Alice".into(),
                },
                CreateRequest {
                    name: "client".into(),
                    scopes: vec!["repo".into()],
                    expires_in_days: None,
                },
            )
            .await
            .unwrap();
        tokens.push(created.token);
    }
    auth.apply_managed(
        "first",
        super::super::accounts::Managed {
            version: 2,
            active: false,
            ..managed
        },
    )
    .await
    .unwrap();
    assert!(auth.verify_personal_token(&tokens[0]).await.is_none());
    assert!(other.verify_personal_token(&tokens[1]).await.is_some());
    let suspended = operator
        .set_account_suspended(account, 0, true)
        .await
        .unwrap();
    assert!(other.verify_personal_token(&tokens[1]).await.is_none());
    operator
        .set_account_suspended(account, suspended.revision, false)
        .await
        .unwrap();
    auth.apply_managed(
        "first",
        super::super::accounts::Managed {
            version: 3,
            active: true,
            ..managed
        },
    )
    .await
    .unwrap();
    assert!(auth.verify_personal_token(&tokens[0]).await.is_none());
    assert!(other.verify_personal_token(&tokens[1]).await.is_none());
}
