mod contexts;

use super::*;
use crate::{auth::PersonalCredential, tests::http::Harness};
use axum::http::{HeaderMap, header};

#[tokio::test]
async fn browser_issued_credentials_keep_their_own_lifetime_ownership_and_revocation() {
    let h = Harness::new(false).await;
    let auth = h.server.auth.as_ref().unwrap();
    let cookie = h.login().await;
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, cookie.parse().unwrap());
    let principal = auth.principal(&headers).await.unwrap();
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
    let verified = auth
        .verify_personal_token(&created.token)
        .await
        .unwrap()
        .unwrap();
    let id = created.summary.id;
    let credential = Some(PersonalCredential::PersonalToken { id });
    assert_eq!(verified.account_id(), Some(account));
    assert_eq!(verified.personal_credential(), credential);
    assert!(verified.is_user());
    assert_eq!(principal.personal_credential(), None);
    let origin = Uuid::now_v7();
    let worker = Principal::auto_merge(origin, account, verified.identity().unwrap());
    assert_eq!(worker.personal_credential(), None);
    assert!(!worker.is_user());
    let mut reader = verified.clone();
    reader.allow_public_reads();
    let reader = reader.with_public_visibility(origin, true);
    assert_eq!(reader.clone().personal_credential(), credential);
    assert_eq!(
        reader
            .related_catalog(origin)
            .unwrap()
            .personal_credential(),
        credential
    );
    assert_eq!(reader.public_only().personal_credential(), None);
    assert_eq!(
        auth.state
            .list_credentials::<StoredToken>(account)
            .await
            .unwrap()
            .len(),
        1
    );
    let second = auth
        .create_personal_token(
            &issuer,
            CreateRequest {
                name: "independent credential".into(),
                scopes: vec!["repo".into()],
                expires_in_days: Some(90),
            },
        )
        .await
        .unwrap();
    assert_ne!(second.summary.id, id);
    let second_verified = auth
        .verify_personal_token(&second.token)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second_verified.account_id(), Some(account));
    assert_eq!(
        second_verified.personal_credential(),
        Some(PersonalCredential::PersonalToken {
            id: second.summary.id
        })
    );
    auth.state
        .revoke_credential::<StoredToken>(account, second.summary.id)
        .await
        .unwrap();
    assert!(
        auth.verify_personal_token(&second.token)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        auth.verify_personal_token(&created.token)
            .await
            .unwrap()
            .unwrap()
            .personal_credential(),
        credential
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
    assert!(
        auth.verify_personal_token(&created.token)
            .await
            .unwrap()
            .is_some()
    );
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
    assert!(
        auth.verify_personal_token(&created.token)
            .await
            .unwrap()
            .is_some()
    );
    auth.state
        .revoke_credential::<StoredToken>(account, id)
        .await
        .unwrap();
    assert!(
        auth.verify_personal_token(&created.token)
            .await
            .unwrap()
            .is_none()
    );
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
            let principal = auth.principal(&headers).await.unwrap();
            let account = principal.account_id().unwrap();
            let issuer = if after_manager {
                Some(manager(&h.server, &principal).await.unwrap().1)
            } else {
                None
            };
            if provisioning {
                let identity = principal.identity().unwrap();
                let source = crate::cells::directory::identities::Identity {
                    connection: h.initial_connection().await.connection,
                    identity: crate::cells::directory::IdentityKey {
                        issuer: identity.issuer,
                        subject: identity.subject,
                    },
                };
                for active in [false, true] {
                    managed_version += 1;
                    auth.apply_managed(
                        &source,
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
    let principal = auth.principal(&headers).await.unwrap();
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
    assert!(
        auth.verify_personal_token(&created.token)
            .await
            .unwrap()
            .is_some()
    );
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
    let principal = auth.principal(&headers).await.unwrap();
    let parent = principal.user_session().unwrap();
    assert!(auth.state.session_issuance(parent).await.unwrap().is_some());
    for changed in ["expired", "csrf", "identity", "account", "revoked"] {
        let mut captured = super::super::Session {
            context: parent.context.clone(),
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
async fn maximum_character_credential_record_round_trips_and_oversized_writes_leave_no_index() {
    use crate::auth::account_credentials::CREDENTIAL_RECORD_BYTES;
    let store =
        crab_storage::Store::new(std::sync::Arc::new(object_store::memory::InMemory::new()));
    let fixture = crate::tests::auth::Fixture::new(store).await;
    let session = fixture.session("alice", [81; 32]);
    let mut context = session.context.identity.clone();
    // This is the actual record codec/storage boundary, not a provider or native
    // authority claim. Issuer/subject honor the native character limits; context
    // strings exercise conservative UTF-8 bounds independently of live resolution.
    let callback_prefix = "https://callback.example/";
    context.connection.callback = format!(
        "{callback_prefix}{}",
        "𐐀".repeat(4096 - callback_prefix.chars().count())
    );
    context.validate_shape().unwrap();
    let prefix = "https://issuer.example/";
    let issuer = format!("{prefix}{}", "𐐀".repeat(4096 - prefix.chars().count()));
    let subject = "𐐀".repeat(1024);
    crate::cells::directory::IdentityKey {
        issuer: issuer.clone(),
        subject: subject.clone(),
    }
    .validate()
    .unwrap();
    let record = StoredToken {
        format: RECORD_FORMAT,
        id: Uuid::now_v7(),
        account: fixture.alice.account,
        digest: "f".repeat(64),
        scopes: [
            Scope::Repo,
            Scope::ReadOrg,
            Scope::DeleteRepo,
            Scope::Workflow,
            Scope::Gist,
        ]
        .into_iter()
        .collect(),
        issuer,
        subject,
        account_name: "𐐀".repeat(160),
        context,
        name: "𐐀".repeat(100),
        created_at: 1,
        expires_at: u64::MAX,
        account_revision: u64::MAX,
        provisioning_revision: u64::MAX,
    };
    let encoded = serde_json::to_vec(&record).unwrap();
    assert!(
        encoded.len() > 32 * 1024 && encoded.len() < CREDENTIAL_RECORD_BYTES,
        "{}",
        encoded.len()
    );
    fixture.auth.state.store_credential(&record).await.unwrap();
    let records = fixture
        .auth
        .state
        .list_credentials::<StoredToken>(record.account)
        .await
        .unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(serde_json::to_vec(&records[0]).unwrap(), encoded);
    let mut oversized = record;
    oversized.id = Uuid::now_v7();
    oversized.name = "x".repeat(CREDENTIAL_RECORD_BYTES);
    assert!(matches!(
        fixture.auth.state.store_credential(&oversized).await,
        Err(AuthError::Invalid)
    ));
    let records = fixture
        .auth
        .state
        .list_credentials::<StoredToken>(oversized.account)
        .await
        .unwrap();
    assert_eq!(records.len(), 1);
    assert_ne!(records[0].id, oversized.id);
    let index = object_store::path::Path::from(format!(
        "{}/{}/{}",
        fixture.auth.state.prefix,
        <StoredToken as Credential>::INDEX,
        oversized.account.simple(),
    ));
    assert_eq!(
        fixture
            .auth
            .state
            .store
            .list_prefix(&index)
            .await
            .unwrap()
            .len(),
        1
    );
    fixture.close().await;
}
