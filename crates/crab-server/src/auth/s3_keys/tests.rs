mod contexts;

use super::*;
use crate::{auth::PersonalCredential, tests::http::Harness};
use axum::http::{HeaderMap, header};

#[tokio::test]
async fn browser_issued_credentials_keep_their_own_lifetime_ownership_and_revocation() {
    let h = Harness::with_ci_key("issuance-s3").await;
    let auth = h.server.auth.as_ref().unwrap();
    let cookie = h.login().await;
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, cookie.parse().unwrap());
    let principal = auth.principal(&headers).await.unwrap();
    let account = principal.account_id().unwrap();
    let (_, issuer) = manager(&h.server, &principal).await.unwrap();
    let created = auth
        .create_s3_key(
            &issuer,
            CreateRequest {
                name: "client".into(),
                scope: Scope::Write,
                expires_in_days: Some(90),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        created.summary.expires_at - created.summary.created_at,
        90 * 86400
    );
    let (secret, verified) = auth
        .s3_credential(&created.summary.access_key_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (secret, verified.account_id()),
        (created.secret_access_key.clone(), Some(account))
    );
    let id = parse_access_key_id(&created.summary.access_key_id).unwrap();
    let credential = Some(PersonalCredential::S3Key { id });
    assert_eq!(verified.personal_credential(), credential);
    assert!(verified.is_user());
    assert_eq!(principal.personal_credential(), None);
    let origin = Uuid::now_v7();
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
            .list_credentials::<StoredKey>(account)
            .await
            .unwrap()
            .len(),
        1
    );
    let second = auth
        .create_s3_key(
            &issuer,
            CreateRequest {
                name: "independent credential".into(),
                scope: Scope::Write,
                expires_in_days: Some(90),
            },
        )
        .await
        .unwrap();
    let second_id = parse_access_key_id(&second.summary.access_key_id).unwrap();
    assert_ne!(second_id, id);
    let (_, second_verified) = auth
        .s3_credential(&second.summary.access_key_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second_verified.account_id(), Some(account));
    assert_eq!(
        second_verified.personal_credential(),
        Some(PersonalCredential::S3Key { id: second_id })
    );
    auth.state
        .revoke_credential::<StoredKey>(account, second_id)
        .await
        .unwrap();
    assert!(
        auth.s3_credential(&second.summary.access_key_id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        auth.s3_credential(&created.summary.access_key_id)
            .await
            .unwrap()
            .unwrap()
            .1
            .personal_credential(),
        credential
    );
    let other = Uuid::now_v7();
    assert!(
        auth.state
            .list_credentials::<StoredKey>(other)
            .await
            .unwrap()
            .is_empty()
    );
    auth.state
        .revoke_credential::<StoredKey>(other, id)
        .await
        .unwrap();
    assert!(
        auth.s3_credential(&created.summary.access_key_id)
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
        auth.create_s3_key(
            &issuer,
            CreateRequest {
                name: "client".into(),
                scope: Scope::Write,
                expires_in_days: Some(90)
            }
        )
        .await,
        Err(AuthError::AccountChanged)
    ));
    assert!(
        auth.s3_credential(&created.summary.access_key_id)
            .await
            .unwrap()
            .is_some()
    );
    auth.state
        .revoke_credential::<StoredKey>(account, id)
        .await
        .unwrap();
    assert!(
        auth.s3_credential(&created.summary.access_key_id)
            .await
            .unwrap()
            .is_none()
    );
    h.close().await;
}

#[tokio::test]
async fn captured_browser_authority_cannot_mint_after_account_or_provisioning_reactivation() {
    let h = Harness::with_ci_key("issuance-s3").await;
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
                        auth.create_s3_key(
                            &issuer,
                            CreateRequest {
                                name: "client".into(),
                                scope: Scope::Write,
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
                    .list_credentials::<StoredKey>(account)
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
        .create_s3_key(
            &issuer,
            CreateRequest {
                name: "client".into(),
                scope: Scope::Write,
                expires_in_days: Some(90),
            },
        )
        .await
        .unwrap();
    assert!(
        auth.s3_credential(&created.summary.access_key_id)
            .await
            .unwrap()
            .is_some()
    );
    let account = principal.account_id().unwrap();
    assert_eq!(
        auth.state
            .list_credentials::<StoredKey>(account)
            .await
            .unwrap()
            .len(),
        1
    );
    h.close().await;
}
#[test]
fn access_key_ids_round_trip_only_in_canonical_form() {
    let id = Uuid::now_v7();
    let access_key_id = access_key_id(id);
    assert_eq!(access_key_id.len(), 36);
    assert_eq!(parse_access_key_id(&access_key_id), Some(id));
    for invalid in [
        String::new(),
        ACCESS_KEY_PREFIX.to_owned(),
        access_key_id.to_ascii_lowercase(),
        format!("AKIA{}", &access_key_id[4..]),
        format!("{ACCESS_KEY_PREFIX}{}", Uuid::nil().simple()),
        format!("{access_key_id}0"),
    ] {
        assert_eq!(parse_access_key_id(&invalid), None, "{invalid}");
    }
}

#[test]
fn secrets_depend_on_the_server_key_and_the_salt() {
    let mut key = StoredKey {
        format: RECORD_FORMAT,
        id: Uuid::now_v7(),
        account: Uuid::now_v7(),
        salt: "00".repeat(32),
        issuer: "issuer".into(),
        subject: "subject".into(),
        account_name: "Alice".into(),
        context: IdentityContext {
            connection: super::super::ConnectionContext {
                connection: Uuid::from_u128(1),
                owner: crate::cells::directory::connections::Owner::Platform,
                generation: 1,
                draft_version: 1,
                provider: crate::AuthProvider::Oidc,
                callback: "https://crab.example/auth/connections/00000000-0000-0000-0000-000000000001/callback".into(),
                snapshot_digest: [1; 32],
            },
            source: super::super::IdentitySource::PreparedOriginal {
                connection: Uuid::from_u128(1),
                preparation_digest: [2; 32],
            },
            binding: super::super::BindingContext {
                id: Uuid::from_u128(2), version: 1, incarnation: 1,
            },
        },
        name: "laptop".into(),
        scope: Scope::Read,
        created_at: 0,
        expires_at: 1,
        account_revision: 0,
        provisioning_revision: 0,
    };
    let original = secret(&[1; 32], &key);
    assert_eq!(original.len(), 40);
    assert_eq!(original, secret(&[1; 32], &key));
    assert_ne!(original, secret(&[2; 32], &key));
    key.salt = "01".repeat(32);
    assert_ne!(original, secret(&[1; 32], &key));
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
    let record = StoredKey {
        format: RECORD_FORMAT,
        id: Uuid::now_v7(),
        account: fixture.alice.account,
        salt: "f".repeat(64),
        scope: Scope::Write,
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
        .list_credentials::<StoredKey>(record.account)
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
        .list_credentials::<StoredKey>(oversized.account)
        .await
        .unwrap();
    assert_eq!(records.len(), 1);
    assert_ne!(records[0].id, oversized.id);
    let index = object_store::path::Path::from(format!(
        "{}/{}/{}",
        fixture.auth.state.prefix,
        <StoredKey as Credential>::INDEX,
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
