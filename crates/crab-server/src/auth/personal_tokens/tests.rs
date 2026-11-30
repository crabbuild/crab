use super::*;
use crate::tests::http::Harness;
use axum::http::{HeaderMap, header};

#[tokio::test]
async fn browser_issued_credentials_keep_their_own_lifetime_ownership_and_revocation() {
    let h = Harness::new(false).await;
    let auth = h.server.auth.as_ref().unwrap();
    let cookie = h.login().await;
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, cookie.parse().unwrap());
    let principal = auth.principal(&headers).await;
    let account = principal.account_id().unwrap();
    let (_, issuer) = manager(&h.server, &principal).await.unwrap();
    let created = auth
        .create_personal_token(
            &issuer,
            CreateRequest {
                name: "client".into(),
                scopes: vec!["repo".into()],
                expires_in_days: Some(90),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        created.summary.expires_at - created.summary.created_at,
        90 * 86400
    );
    assert_eq!(
        auth.verify_personal_token(&created.token)
            .await
            .unwrap()
            .account_id(),
        Some(account)
    );
    let id = created.summary.id;
    assert_eq!(
        auth.state
            .list_credentials::<StoredToken>(account)
            .await
            .unwrap()
            .len(),
        1
    );
    let other = Uuid::now_v7();
    assert!(
        auth.state
            .list_credentials::<StoredToken>(other)
            .await
            .unwrap()
            .is_empty()
    );
    auth.state
        .revoke_credential::<StoredToken>(other, id)
        .await
        .unwrap();
    assert!(auth.verify_personal_token(&created.token).await.is_some());
    // A long-lived credential survives browser logout, but that browser can
    // no longer issue another credential from its captured request authority.
    auth.remove_session(principal.user_session().unwrap().session_key)
        .await
        .unwrap();
    assert!(manager(&h.server, &principal).await.is_err());
    assert!(matches!(
        auth.create_personal_token(
            &issuer,
            CreateRequest {
                name: "client".into(),
                scopes: vec!["repo".into()],
                expires_in_days: Some(90)
            }
        )
        .await,
        Err(AuthError::AccountChanged)
    ));
    assert!(auth.verify_personal_token(&created.token).await.is_some());
    auth.state
        .revoke_credential::<StoredToken>(account, id)
        .await
        .unwrap();
    assert!(auth.verify_personal_token(&created.token).await.is_none());
    h.close().await;
}

#[tokio::test]
async fn captured_browser_authority_cannot_mint_after_account_or_provisioning_reactivation() {
    let h = Harness::new(false).await;
    let auth = h.server.auth.as_ref().unwrap();
    let managed_id = Uuid::now_v7();
    let mut managed_version = 0;
    for provisioning in [false, true] {
        for after_manager in [false, true] {
            let cookie = h.login().await;
            let mut headers = HeaderMap::new();
            headers.insert(header::COOKIE, cookie.parse().unwrap());
            let principal = auth.principal(&headers).await;
            let account = principal.account_id().unwrap();
            let issuer = if after_manager {
                Some(manager(&h.server, &principal).await.unwrap().1)
            } else {
                None
            };
            if provisioning {
                for active in [false, true] {
                    managed_version += 1;
                    auth.apply_managed(
                        &principal.identity().unwrap().subject,
                        super::super::accounts::Managed {
                            id: managed_id,
                            version: managed_version,
                            active,
                        },
                    )
                    .await
                    .unwrap();
                }
            } else {
                let current = auth.account_state(account).await.unwrap();
                let held = auth
                    .set_account_suspended(account, current.revision, true)
                    .await
                    .unwrap();
                auth.set_account_suspended(account, held.revision, false)
                    .await
                    .unwrap();
            }
            if let Some(issuer) = issuer {
                assert!(
                    matches!(
                        auth.create_personal_token(
                            &issuer,
                            CreateRequest {
                                name: "client".into(),
                                scopes: vec!["repo".into()],
                                expires_in_days: Some(90)
                            }
                        )
                        .await,
                        Err(AuthError::AccountChanged)
                    ),
                    "provisioning={provisioning}"
                );
            } else {
                assert!(
                    matches!(
                        manager(&h.server, &principal).await,
                        Err(AuthError::Invalid)
                    ),
                    "provisioning={provisioning}"
                );
            }
            assert!(
                auth.state
                    .list_credentials::<StoredToken>(account)
                    .await
                    .unwrap()
                    .is_empty()
            );
        }
    }
    // A newly authenticated browser pins the resumed revisions and can issue.
    let cookie = h.login().await;
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, cookie.parse().unwrap());
    let principal = auth.principal(&headers).await;
    let (_, issuer) = manager(&h.server, &principal).await.unwrap();
    let created = auth
        .create_personal_token(
            &issuer,
            CreateRequest {
                name: "client".into(),
                scopes: vec!["repo".into()],
                expires_in_days: Some(90),
            },
        )
        .await
        .unwrap();
    assert!(auth.verify_personal_token(&created.token).await.is_some());
    let account = principal.account_id().unwrap();
    assert_eq!(
        auth.state
            .list_credentials::<StoredToken>(account)
            .await
            .unwrap()
            .len(),
        1
    );
    h.close().await;
}

#[tokio::test]
async fn credential_issuance_requires_the_exact_active_browser_parent() {
    let h = Harness::new(false).await;
    let auth = h.server.auth.as_ref().unwrap();
    let cookie = h.login().await;
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, cookie.parse().unwrap());
    let principal = auth.principal(&headers).await;
    let parent = principal.user_session().unwrap();
    assert!(auth.state.session_issuance(parent).await.unwrap().is_some());
    for changed in ["expired", "csrf", "identity", "account", "revoked"] {
        let mut captured = super::super::Session {
            account: parent.account,
            identity: parent.identity.clone(),
            groups: parent.groups.clone(),
            csrf: parent.csrf.clone(),
            expires_at: parent.expires_at,
            session_key: parent.session_key,
            revoked: std::sync::atomic::AtomicBool::new(changed == "revoked"),
        };
        match changed {
            "expired" => captured.expires_at = now_epoch().unwrap() - 1,
            "csrf" => captured.csrf.push('x'),
            "identity" => captured.identity.subject.push('x'),
            "account" => captured.account = Uuid::now_v7(),
            _ => {}
        }
        assert!(
            auth.state
                .session_issuance(&captured)
                .await
                .unwrap()
                .is_none(),
            "{changed}"
        );
    }
    h.close().await;
}

#[tokio::test]
async fn credentials_with_maximum_accepted_identity_fields_remain_readable() {
    let h = Harness::new(false).await;
    let auth = h.server.auth.as_ref().unwrap();
    let prefix = "https://issuer.example/";
    let identity = crate::cells::directory::IdentityKey {
        issuer: format!("{prefix}{}", "🦀".repeat(4096 - prefix.chars().count())),
        subject: "🦀".repeat(1024),
    };
    identity.validate().unwrap();
    // This exercises the real credential codec/storage boundary. The record
    // makes no claim that its synthetic digest can authenticate a user.
    let record = StoredToken {
        format: RECORD_FORMAT,
        id: Uuid::now_v7(),
        account: h.account_id("alice-id").await,
        digest: "f".repeat(64),
        issuer: identity.issuer,
        subject: identity.subject,
        account_name: "🦀".repeat(160),
        name: "🦀".repeat(100),
        scopes: [Scope::Repo].into_iter().collect(),
        created_at: 1,
        expires_at: u64::MAX,
        account_revision: 0,
        provisioning_revision: 0,
    };
    let encoded = serde_json::to_vec(&record).unwrap();
    assert!(encoded.len() > 8 * 1024);
    auth.state.store_credential(&record).await.unwrap();
    let records = auth
        .state
        .list_credentials::<StoredToken>(record.account)
        .await
        .unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(serde_json::to_vec(&records[0]).unwrap(), encoded);
    h.close().await;
}
