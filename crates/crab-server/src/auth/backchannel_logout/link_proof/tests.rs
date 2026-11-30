use super::*;
use crate::{
    auth::now_epoch,
    tests::http::{Harness, KEY_ONE},
};
use axum::http::{StatusCode, header};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde_json::json;

async fn binding(h: &Harness) -> Binding {
    h.server
        .cells()
        .unwrap()
        .query::<LookupIdentity>(
            Address::Directory,
            None,
            Identity {
                connection: h.initial_connection().await.connection,
                identity: crate::cells::directory::IdentityKey {
                    issuer: h.provider.issuer.clone(),
                    subject: "alice-id".into(),
                },
            },
        )
        .await
        .unwrap()
        .output
        .unwrap()
}
fn token(h: &Harness) -> String {
    let now = now_epoch().unwrap();
    let mut header = Header::new(Algorithm::EdDSA);
    header.kid = Some("one".into());
    header.typ = Some("logout+jwt".into());
    jsonwebtoken::encode(&header,&json!({"iss":h.provider.issuer,"sub":"alice-id","aud":"crab-browser","iat":now,"exp":now+300,"jti":Uuid::now_v7(),"events":{"http://schemas.openid.net/event/backchannel-logout":{}}}),&EncodingKey::from_ed_pem(KEY_ONE.as_bytes()).unwrap()).unwrap()
}
async fn logout(h: &Harness, token: &str) -> reqwest::Response {
    h.http
        .post(format!(
            "{}/auth/connections/{}/backchannel-logout",
            h.origin,
            h.initial_connection().await.connection
        ))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(
            url::form_urlencoded::Serializer::new(String::new())
                .append_pair("logout_token", token)
                .finish(),
        )
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn explicit_fence_creation_never_adopts_missing_or_corrupt_proof_state() {
    let h = Harness::new(false).await;
    let binding = binding(&h).await;
    let state = &h.server.auth.as_ref().unwrap().state;
    let first = state.begin_link_proof(&binding).await.unwrap();
    assert_eq!(state.begin_link_proof(&binding).await.unwrap(), first);
    let path = state
        .link_proof_path(first.account, first.connection, first.binding)
        .unwrap();
    state.store.delete(&path).await.unwrap();
    assert!(state.validate_link_proof(&first).await.is_err());
    let replacement = state.begin_link_proof(&binding).await.unwrap();
    assert_ne!(replacement.generation, first.generation);
    assert!(state.validate_link_proof(&first).await.is_err());
    let (_, etag) = state
        .store
        .get_with_etag_bounded(&path, MAX_BYTES)
        .await
        .unwrap();
    state
        .store
        .update(&path, Bytes::from_static(b"not json"), etag)
        .await
        .unwrap();
    assert!(matches!(
        state.begin_link_proof(&binding).await,
        Err(AuthError::Json(_))
    ));
    assert!(matches!(
        state.validate_link_proof(&replacement).await,
        Err(AuthError::Json(_))
    ));
    h.close().await;
}

#[tokio::test]
async fn pending_logout_retry_retires_proof_before_cleanup_and_completed_replay_does_not() {
    let h = Harness::new(false).await;
    let cookie = h.login().await;
    let binding = binding(&h).await;
    let auth = h.server.auth.as_ref().unwrap();
    let state = &auth.state;
    let first = state.begin_link_proof(&binding).await.unwrap();
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(header::COOKIE, cookie.parse().unwrap());
    let principal = auth.principal(&headers).await.unwrap();
    let session = principal.user_session().unwrap();
    let path = state.account_session_path(
        binding.account,
        binding.identity.connection,
        &session.session_key,
    );
    let (body, etag) = state
        .store
        .get_with_etag_bounded(&path, 32 * 1024)
        .await
        .unwrap();
    // Corrupt only the cleanup input after a real durable browser login. The
    // verified logout must persist retirement before this storage failure.
    state
        .store
        .update(&path, Bytes::from_static(b"invalid marker"), etag)
        .await
        .unwrap();
    let token = token(&h);
    assert_eq!(logout(&h, &token).await.status(), StatusCode::BAD_GATEWAY);
    assert!(state.validate_link_proof(&first).await.is_err());
    let after_failure = state.begin_link_proof(&binding).await.unwrap();
    assert_eq!(after_failure.revision, first.revision + 1);
    let (_, etag) = state
        .store
        .get_with_etag_bounded(&path, 32 * 1024)
        .await
        .unwrap();
    state.store.update(&path, body, etag).await.unwrap();
    assert_eq!(logout(&h, &token).await.status(), StatusCode::OK);
    let after_retry = state.begin_link_proof(&binding).await.unwrap();
    assert_eq!(after_retry.revision, after_failure.revision + 1);
    assert_eq!(
        h.json("/api/session", &cookie).await["authenticated"],
        false
    );
    assert_eq!(logout(&h, &token).await.status(), StatusCode::OK);
    assert_eq!(state.begin_link_proof(&binding).await.unwrap(), after_retry);
    h.close().await;
}

#[tokio::test]
async fn source_logout_does_not_retire_equal_claims_in_another_connection() {
    use crate::auth::connections::RuntimeSnapshot;
    use crate::cells::directory::identities::{self, OperatorSetBinding};
    let h = Harness::new(false).await;
    let source = binding(&h).await;
    let original: RuntimeSnapshot = h.initial_connection().await;
    let other = h
        .configure_connection(crate::tests::http::distinct_application(
            original.evidence.client.clone(),
        ))
        .await;
    let identity = Identity {
        connection: other.connection,
        identity: source.identity.identity.clone(),
    };
    let outcome = h
        .server
        .cells()
        .unwrap()
        .command::<OperatorSetBinding>(
            Address::Directory,
            crate::app::mutation_identity().unwrap(),
            identities::OperatorChange {
                actor: source.account,
                connection_version: other.draft_version,
                account: source.account,
                identity,
                expected_version: 0,
                active: true,
                reason: "Bind explicit fixture same-account method in a distinct connection".into(),
            },
        )
        .await
        .unwrap()
        .output;
    let identities::Outcome::Applied(other_binding) = outcome else {
        panic!("fixture binding failed")
    };
    let cookie = h.login_connection(other.connection).await;
    let state = &h.server.auth.as_ref().unwrap().state;
    let first = state.begin_link_proof(&source).await.unwrap();
    let independent = state.begin_link_proof(&other_binding).await.unwrap();
    assert_eq!(logout(&h, &token(&h)).await.status(), StatusCode::OK);
    assert!(state.validate_link_proof(&first).await.is_err());
    state.validate_link_proof(&independent).await.unwrap();
    assert_eq!(h.json("/api/session", &cookie).await["authenticated"], true);
    h.close().await;
}
