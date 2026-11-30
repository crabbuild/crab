use super::*;
use crate::{
    RepositoryAccess,
    auth::{PersonalCredential, key, personal_tokens::StoredToken, s3_keys::StoredKey},
    tests::http::Harness,
};
use axum::http::{HeaderMap, StatusCode, header};
use serde_json::json;

#[tokio::test]
async fn captures_preserve_own_lifetime_but_cannot_adopt_recreated_secret_material_under_the_same_id()
 {
    let h = Harness::with_ci_key("credential-capture").await;
    let auth = h.server.auth.as_ref().unwrap();
    let cookie = h.login().await;
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, cookie.parse().unwrap());
    let browser = auth.principal(&headers).await.unwrap();
    let account = browser.account_id().unwrap();
    let mut verified = Vec::new();
    for (path, body) in [
        (
            "/api/personal-access-tokens",
            json!({"name":"Durable repository client","scopes":["repo"],"expires_in_days":90}),
        ),
        (
            "/api/s3-access-keys",
            json!({"name":"Durable S3 client","scope":"write","expires_in_days":90}),
        ),
    ] {
        let response = h.write(reqwest::Method::POST, path, &cookie, body).await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let created: serde_json::Value = response.json().await.unwrap();
        let principal = if let Some(token) = created["token"].as_str() {
            auth.verify_personal_token(token).await.unwrap().unwrap()
        } else {
            auth.s3_credential(created["access_key_id"].as_str().unwrap())
                .await
                .unwrap()
                .unwrap()
                .1
        };
        let captured = auth.verified_credential_capture(&principal).await.unwrap();
        assert_eq!(captured.account, account);
        assert_eq!(captured.expires_at - captured.created_at, 90 * DAY);
        assert_eq!(captured.repository_ceiling, Some(RepositoryAccess::Admin));
        assert!(
            auth.credential_capture(Uuid::now_v7(), captured.credential)
                .await
                .unwrap()
                .is_none()
        );
        let serialized = serde_json::to_value(&captured).unwrap();
        assert!(serialized.get("salt").is_none());
        assert!(serialized.get("digest").is_none());
        assert!(serialized.get("account_name").is_none());
        verified.push(principal);
    }
    auth.remove_session(browser.user_session().unwrap().session_key)
        .await
        .unwrap();
    for principal in verified {
        let captured = auth.verified_credential_capture(&principal).await.unwrap();
        let path = match captured.credential {
            PersonalCredential::PersonalToken { id } => {
                auth.state.credential_path::<StoredToken>(id)
            }
            PersonalCredential::S3Key { id } => auth.state.credential_path::<StoredKey>(id),
        };
        let (bytes, etag) = auth
            .state
            .store
            .get_with_etag_bounded(&path, CREDENTIAL_RECORD_BYTES as u64)
            .await
            .unwrap();
        let mut recreated: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        // Hold every visible authority field fixed. Only the real issuance's
        // secret discriminator changes, exactly the same-ID recreation edge.
        match captured.credential {
            PersonalCredential::PersonalToken { id } => {
                let token = format!(
                    "crab_pat_{}.{}",
                    id.simple(),
                    blake3::Hash::from_bytes([71; 32])
                );
                recreated["digest"] =
                    json!(blake3::Hash::from_bytes(key(&token)).to_hex().to_string());
            }
            PersonalCredential::S3Key { .. } => {
                recreated["salt"] = json!(blake3::Hash::from_bytes([72; 32]).to_hex().to_string());
            }
        }
        auth.state
            .store
            .update(
                &path,
                Bytes::from(serde_json::to_vec(&recreated).unwrap()),
                etag,
            )
            .await
            .unwrap();
        let current = auth
            .credential_capture(account, captured.credential)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(current.credential, captured.credential);
        assert_eq!(current.identity, captured.identity);
        assert_eq!(current.created_at, captured.created_at);
        assert_eq!(current.expires_at, captured.expires_at);
        assert_ne!(current.authority, captured.authority);
        assert!(matches!(
            auth.verified_credential_capture(&principal).await,
            Err(AuthError::AccountChanged)
        ));
        match captured.credential {
            PersonalCredential::PersonalToken { id } => auth
                .state
                .revoke_credential::<StoredToken>(account, id)
                .await
                .unwrap(),
            PersonalCredential::S3Key { id } => auth
                .state
                .revoke_credential::<StoredKey>(account, id)
                .await
                .unwrap(),
        }
        assert!(
            auth.credential_capture(account, captured.credential)
                .await
                .unwrap()
                .is_none()
        );
    }
    h.close().await;
}

#[tokio::test]
async fn organization_read_scope_is_captured_without_inventing_a_repository_ceiling() {
    let h = Harness::new(false).await;
    let auth = h.server.auth.as_ref().unwrap();
    let cookie = h.login().await;
    let response = h
        .write(
            reqwest::Method::POST,
            "/api/personal-access-tokens",
            &cookie,
            json!({"name":"Organization reader","scopes":["read:org"],"expires_in_days":7}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let created: serde_json::Value = response.json().await.unwrap();
    let principal = auth
        .verify_personal_token(created["token"].as_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    let captured = auth.verified_credential_capture(&principal).await.unwrap();
    assert!(captured.organization_read);
    assert_eq!(captured.repository_ceiling, None);
    assert!(
        principal
            .personal_token()
            .unwrap()
            .has(crate::auth::personal_tokens::Scope::ReadOrg)
    );
    h.close().await;
}

#[tokio::test]
async fn changed_token_permissions_cannot_reuse_a_capture_even_when_repository_ceiling_is_unchanged()
 {
    let h = Harness::new(false).await;
    let auth = h.server.auth.as_ref().unwrap();
    let cookie = h.login().await;
    let response = h
        .write(
            reqwest::Method::POST,
            "/api/personal-access-tokens",
            &cookie,
            json!({"name":"Explicit token permissions","scopes":["repo"],"expires_in_days":30}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let created: serde_json::Value = response.json().await.unwrap();
    let secret = created["token"].as_str().unwrap();
    let before = auth.verify_personal_token(secret).await.unwrap().unwrap();
    let captured = auth.verified_credential_capture(&before).await.unwrap();
    let PersonalCredential::PersonalToken { id } = captured.credential else {
        panic!("Wrong native token family")
    };
    let path = auth.state.credential_path::<StoredToken>(id);
    let (bytes, etag) = auth
        .state
        .store
        .get_with_etag_bounded(&path, CREDENTIAL_RECORD_BYTES as u64)
        .await
        .unwrap();
    let mut replacement: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    replacement["scopes"] = json!(["repo", "delete_repo"]);
    auth.state
        .store
        .update(
            &path,
            Bytes::from(serde_json::to_vec(&replacement).unwrap()),
            etag,
        )
        .await
        .unwrap();
    let after = auth.verify_personal_token(secret).await.unwrap().unwrap();
    assert!(
        !before
            .personal_token()
            .unwrap()
            .has(crate::auth::personal_tokens::Scope::DeleteRepo)
    );
    assert!(
        after
            .personal_token()
            .unwrap()
            .has(crate::auth::personal_tokens::Scope::DeleteRepo)
    );
    let current = auth.verified_credential_capture(&after).await.unwrap();
    assert_eq!(current.repository_ceiling, captured.repository_ceiling);
    assert_eq!(current.organization_read, captured.organization_read);
    assert_ne!(current.authority, captured.authority);
    assert!(matches!(
        auth.verified_credential_capture(&before).await,
        Err(AuthError::AccountChanged)
    ));
    h.close().await;
}

#[tokio::test]
async fn unowned_capture_does_not_probe_foreign_authority_and_owned_outages_keep_their_source() {
    let h = Harness::new(false).await;
    let auth = h.server.auth.as_ref().unwrap();
    let cookie = h.login().await;
    let response = h
        .write(
            reqwest::Method::POST,
            "/api/personal-access-tokens",
            &cookie,
            json!({"name":"Owned source probe","scopes":["repo"],"expires_in_days":7}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let created: serde_json::Value = response.json().await.unwrap();
    let principal = auth
        .verify_personal_token(created["token"].as_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    let captured = auth.verified_credential_capture(&principal).await.unwrap();
    let _bob_cookie = h.login_identity("bob", "Bob").await;
    let bob = h.account_id("bob").await;
    auth.state.cells.close_admission();
    assert!(
        auth.credential_capture(bob, captured.credential)
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        auth.credential_capture(captured.account, captured.credential)
            .await,
        Err(AuthError::NativeAuthority(crate::cells::Error::Unavailable))
    ));
    h.close().await;
}
