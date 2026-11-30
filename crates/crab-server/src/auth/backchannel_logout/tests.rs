use crate::tests::http::Harness;
use crate::tests::http::KEY_ONE;
use crate::tests::http::KEY_TWO;
use axum::http::StatusCode;
use axum::http::header;
use openidconnect::PrivateSigningKey;
use serde_json::Value;
use serde_json::json;
use std::sync::atomic::Ordering;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use jsonwebtoken::{Algorithm, EncodingKey, Header};

fn claims(h: &Harness) -> Value {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    json!({"iss":h.provider.issuer,"sub":"alice-id","aud":"crab-browser","iat":now,"exp":now+300,"jti":uuid::Uuid::now_v7().to_string(),"events":{"http://schemas.openid.net/event/backchannel-logout":{}}})
}

fn signed(h: &Harness, claims: &Value) -> String {
    let rotated = h.provider.rotated.load(Ordering::SeqCst);
    let mut header = Header::new(Algorithm::EdDSA);
    header.kid = Some(if rotated { "two" } else { "one" }.into());
    header.typ = Some("logout+jwt".into());
    jsonwebtoken::encode(
        &header,
        claims,
        &EncodingKey::from_ed_pem(if rotated { KEY_TWO } else { KEY_ONE }.as_bytes()).unwrap(),
    )
    .unwrap()
}

async fn post(h: &Harness, token: &str) -> reqwest::Response {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("logout_token", token)
        .append_pair("provider_extension", "ignored")
        .finish();
    h.http
        .post(format!(
            "{}/auth/connections/{}/backchannel-logout",
            h.origin,
            h.initial_connection().await.connection
        ))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .unwrap()
}

fn shipped_path(h: &Harness, claims: &Value) -> object_store::path::Path {
    let mut hash = blake3::Hasher::new();
    hash.update(b"crab logout replay v1\0");
    hash.update(claims["iss"].as_str().unwrap().as_bytes());
    hash.update(b"\0");
    hash.update(claims["jti"].as_str().unwrap().as_bytes());
    h.server.catalog.as_ref().unwrap().root().path(&format!(
        ".crab/http-server/v1/logout-replays/{}",
        hash.finalize().to_hex()
    ))
}
fn qualified_path(h: &Harness, connection: uuid::Uuid, claims: &Value) -> object_store::path::Path {
    let mut hash = blake3::Hasher::new();
    hash.update(b"crab connection logout replay v1\0");
    hash.update(connection.as_bytes());
    hash.update(claims["iss"].as_str().unwrap().as_bytes());
    hash.update(b"\0");
    hash.update(claims["jti"].as_str().unwrap().as_bytes());
    h.server.catalog.as_ref().unwrap().root().path(&format!(
        ".crab/http-server/v2/connection-logout-replays/{connection}/{}",
        hash.finalize().to_hex()
    ))
}
async fn post_connection(h: &Harness, connection: uuid::Uuid, token: &str) -> reqwest::Response {
    h.http
        .post(format!(
            "{}/auth/connections/{connection}/backchannel-logout",
            h.origin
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
async fn source_binding(
    h: &Harness,
    connection: uuid::Uuid,
) -> crate::cells::directory::identities::Binding {
    h.server
        .cells()
        .unwrap()
        .query::<crate::cells::directory::identities::LookupIdentity>(
            crate::cells::Address::Directory,
            None,
            crate::cells::directory::identities::Identity {
                connection,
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

#[tokio::test]
async fn shipped_pending_delivery_finishes_qualified_cleanup_and_retains_its_replay() {
    let h = Harness::new(false).await;
    let cookie = h.login().await;
    let claims = claims(&h);
    let token = signed(&h, &claims);
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"crab logout replay v1\0");
    let connection = h.initial_connection().await.connection;
    hasher.update(h.provider.issuer.as_bytes());
    hasher.update(b"\0");
    hasher.update(claims["jti"].as_str().unwrap().as_bytes());
    let root = h.server.catalog.as_ref().unwrap().root();
    let path = root.path(&format!(
        ".crab/http-server/v1/logout-replays/{}",
        hasher.finalize().to_hex()
    ));
    root.store.create_strict(&path,bytes::Bytes::from(json!({"token_digest":blake3::hash(token.as_bytes()).to_hex().to_string(),"expires_at":claims["exp"],"completed":false}).to_string())).await.unwrap();
    let auth = h.server.auth.as_ref().unwrap();
    let binding = h
        .server
        .cells()
        .unwrap()
        .query::<crate::cells::directory::identities::LookupIdentity>(
            crate::cells::Address::Directory,
            None,
            crate::cells::directory::identities::Identity {
                connection,
                identity: crate::cells::directory::IdentityKey {
                    issuer: h.provider.issuer.clone(),
                    subject: "alice-id".into(),
                },
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    let proof = auth.state.begin_link_proof(&binding).await.unwrap();
    // Retained pending delivery must finish over durable state after reopening,
    // without borrowing the producer's session or provider cache.
    let restored = auth.replica(root, h.server.cells().unwrap()).await.unwrap();
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(header::COOKIE, cookie.parse().unwrap());
    assert!(restored.principal(&headers).await.unwrap().authenticated());
    super::process(&restored, connection, &token).await.unwrap();
    assert!(!restored.principal(&headers).await.unwrap().authenticated());
    assert!(restored.state.validate_link_proof(&proof).await.is_err());

    assert_eq!(
        h.json("/api/session", &cookie).await["authenticated"],
        false
    );
    let (body, _) = root.store.get_with_etag_bounded(&path, 1024).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["completed"],
        true
    );
    assert_eq!(
        post(&h, &signed(&h, &self::claims(&h))).await.status(),
        StatusCode::OK
    );
    h.close().await;
}

#[tokio::test]
async fn logout_revokes_all_sessions_and_completed_replay_preserves_new_login() {
    let h = Harness::new(false).await;
    let first = h.login().await;
    let second = h.login().await;
    let session = h.json("/api/session", &first).await;
    let issued = h
        .http
        .post(format!("{}/api/git-token", h.origin))
        .header(header::COOKIE, &first)
        .header(header::ORIGIN, &h.origin)
        .header("x-csrf-token", session["csrf"].as_str().unwrap())
        .header(header::CONTENT_TYPE, "application/json")
        .body(json!({"owner":"team","repository":"private","access":"read"}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(issued.status(), StatusCode::OK);
    let issued: Value = serde_json::from_slice(&issued.bytes().await.unwrap()).unwrap();
    let replica = h
        .server
        .auth
        .as_ref()
        .unwrap()
        .replica(
            h.server.catalog.as_ref().unwrap().root(),
            h.server.cells().unwrap(),
        )
        .await
        .unwrap();
    h.provider.rotated.store(true, Ordering::SeqCst);
    let token = signed(&h, &claims(&h));
    assert_eq!(post(&h, &token).await.status(), StatusCode::OK);
    for cookie in [&first, &second] {
        assert_eq!(h.json("/api/session", cookie).await["authenticated"], false);
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(header::COOKIE, cookie.parse().unwrap());
        assert!(!replica.principal(&headers).await.unwrap().authenticated());
    }
    assert_eq!(
        h.http
            .get(format!(
                "{}/git/team/private.git/info/refs?service=git-upload-pack",
                h.origin
            ))
            .basic_auth("crab", issued["token"].as_str())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let fresh = h.login().await;
    assert_eq!(post(&h, &token).await.status(), StatusCode::OK);
    assert_eq!(h.json("/api/session", &fresh).await["authenticated"], true);
    h.close().await;
}

#[tokio::test]
async fn invalid_claims_do_not_revoke_and_jti_cannot_be_reused() {
    let h = Harness::new(false).await;
    let cookie = h.login().await;
    for (field, value) in [
        ("iss", json!("https://other.invalid")),
        ("aud", json!("other-client")),
        ("exp", json!(1)),
        ("iat", json!(u64::MAX)),
        ("jti", json!("")),
        ("sub", json!("")),
        ("events", json!({})),
        (
            "events",
            json!({"http://schemas.openid.net/event/backchannel-logout":true}),
        ),
        ("nonce", Value::Null),
    ] {
        let mut invalid = claims(&h);
        invalid[field] = value;
        assert_eq!(
            post(&h, &signed(&h, &invalid)).await.status(),
            StatusCode::BAD_REQUEST,
            "{field}"
        );
        assert_eq!(h.json("/api/session", &cookie).await["authenticated"], true);
    }
    for field in ["jti", "sub", "iat", "exp", "aud"] {
        let mut invalid = claims(&h);
        invalid.as_object_mut().unwrap().remove(field);
        assert_eq!(
            post(&h, &signed(&h, &invalid)).await.status(),
            StatusCode::BAD_REQUEST,
            "missing {field}"
        );
    }
    let mut original = claims(&h);
    assert_eq!(
        post(&h, &signed(&h, &original)).await.status(),
        StatusCode::OK
    );
    let fresh = h.login().await;
    original["iat"] = json!(original["iat"].as_u64().unwrap() - 1);
    assert_eq!(
        post(&h, &signed(&h, &original)).await.status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(h.json("/api/session", &fresh).await["authenticated"], true);
    h.close().await;
}

#[tokio::test]
async fn invalid_headers_signatures_and_transport_have_no_side_effect() {
    let h = Harness::new(false).await;
    let cookie = h.login().await;
    for case in [
        "signature",
        "unknown-key",
        "missing-key",
        "typ",
        "embedded-key",
        "algorithm",
        "critical",
        "ambiguous-logout-key",
        "wrong-logout-key-operation",
    ] {
        let mut header = Header::new(Algorithm::EdDSA);
        header.kid = Some("one".into());
        header.typ = Some("logout+jwt".into());
        match case {
            "unknown-key" => header.kid = Some("missing".into()),
            "missing-key" => header.kid = None,
            "typ" => header.typ = Some("JWT".into()),
            "embedded-key" => {
                header.jwk = Some(
                    serde_json::from_value(
                        serde_json::to_value(h.provider.signing_key().as_verification_key())
                            .unwrap(),
                    )
                    .unwrap(),
                )
            }
            "algorithm" => header.alg = Algorithm::HS256,
            "critical" => header.crit = Some(vec!["unknown".into()]),
            "ambiguous-logout-key" | "wrong-logout-key-operation" => {
                *h.provider.mode.lock().await = case.into()
            }
            _ => {}
        }
        let key = if case == "algorithm" {
            EncodingKey::from_secret(b"not-a-provider-secret")
        } else {
            EncodingKey::from_ed_pem(
                if case == "signature" {
                    KEY_TWO
                } else {
                    KEY_ONE
                }
                .as_bytes(),
            )
            .unwrap()
        };
        let token = jsonwebtoken::encode(&header, &claims(&h), &key).unwrap();
        assert_eq!(
            post(&h, &token).await.status(),
            StatusCode::BAD_REQUEST,
            "{case}"
        );
        assert_eq!(h.json("/api/session", &cookie).await["authenticated"], true);
    }
    *h.provider.mode.lock().await = String::new();
    for body in [
        "".to_owned(),
        "logout_token=one&logout_token=two".into(),
        "logout_token=".into(),
        "x".repeat(65537),
    ] {
        assert_eq!(
            h.http
                .post(format!(
                    "{}/auth/connections/{}/backchannel-logout",
                    h.origin,
                    h.initial_connection().await.connection
                ))
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(body)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(h.json("/api/session", &cookie).await["authenticated"], true);
    h.close().await;
}

#[tokio::test]
async fn signed_logout_revokes_a_subject_at_the_accepted_identity_boundary() {
    let h = Harness::new(false).await;
    let subject = "s".repeat(1024);
    h.provider
        .claims
        .lock()
        .await
        .insert("sub".into(), json!(subject));
    let cookie = h.login().await;
    let mut logout = claims(&h);
    logout["sub"] = json!(subject);
    assert_eq!(
        post(&h, &signed(&h, &logout)).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        h.json("/api/session", &cookie).await["authenticated"],
        false
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn shipped_completed_replay_and_conflicting_pending_or_completed_records_preserve_authority()
{
    let h = Harness::new(false).await;
    let cookie = h.login().await;
    let connection = h.initial_connection().await.connection;
    let auth = h.server.auth.as_ref().unwrap();
    let binding = source_binding(&h, connection).await;
    let proof = auth.state.begin_link_proof(&binding).await.unwrap();
    let root = h.server.catalog.as_ref().unwrap().root();
    let store = &root.store;
    let proof_path = root.path(&format!(
        ".crab/http-server/v2/identity-link-proof-fences/{}/{}/{}.json",
        proof.account, proof.connection, proof.binding
    ));
    let proof_before = store
        .get_with_etag_bounded(&proof_path, 1024)
        .await
        .unwrap();
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(header::COOKIE, cookie.parse().unwrap());
    let principal = auth.principal(&headers).await.unwrap();
    let session = principal.user_session().unwrap();
    let session_path = auth.state.path("connection-sessions", &session.session_key);
    let session_before = store
        .get_with_etag_bounded(&session_path, 64 * 1024)
        .await
        .unwrap();
    for (completed, wrong_digest, wrong_expiry) in [
        (true, false, false),
        (false, true, false),
        (false, false, true),
        (true, true, false),
        (true, false, true),
    ] {
        let conflict = wrong_digest || wrong_expiry;
        let claims = claims(&h);
        let token = signed(&h, &claims);
        let path = shipped_path(&h, &claims);
        let digest = if wrong_digest {
            "00".repeat(32)
        } else {
            blake3::hash(token.as_bytes()).to_hex().to_string()
        };
        let expiry = claims["exp"].as_u64().unwrap() + u64::from(wrong_expiry);
        let record = json!({"token_digest":digest,"expires_at":expiry,"completed":completed});
        store
            .create_strict(&path, bytes::Bytes::from(record.to_string()))
            .await
            .unwrap();
        let before = store.get_with_etag_bounded(&path, 1024).await.unwrap();
        let response = post(&h, &token).await;
        assert_eq!(
            response.status(),
            if conflict {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::OK
            }
        );
        let after = store.get_with_etag_bounded(&path, 1024).await.unwrap();
        assert_eq!(after.0, before.0);
        assert_eq!(after.1.e_tag, before.1.e_tag);
        assert_eq!(after.1.version, before.1.version);
        assert!(matches!(
            store
                .get_with_etag_bounded(&qualified_path(&h, connection, &claims), 1024)
                .await,
            Err(crab_storage::StorageError::NotFound { .. })
        ));
        auth.state.validate_link_proof(&proof).await.unwrap();
        assert_eq!(h.json("/api/session", &cookie).await["authenticated"], true);
        for (path, before) in [
            (&proof_path, &proof_before),
            (&session_path, &session_before),
        ] {
            let after = store.get_with_etag_bounded(path, 64 * 1024).await.unwrap();
            assert_eq!(after.0, before.0);
            assert_eq!(after.1.e_tag, before.1.e_tag);
            assert_eq!(after.1.version, before.1.version);
        }
    }
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn equal_issuer_and_jti_connections_keep_distinct_original_and_new_replay_owners() {
    use crate::tests::http::credential_authority::independent_connection;
    let h = Harness::new(false).await;
    let original = h.login().await;
    let auth = h.server.auth.as_ref().unwrap();
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(header::COOKIE, original.parse().unwrap());
    let principal = auth.principal(&headers).await.unwrap();
    let account = principal.account_id().unwrap();
    let identity = principal.identity().unwrap();
    let original_connection = h.initial_connection().await.connection;
    let original_binding = source_binding(&h, original_connection).await;
    let original_proof = auth
        .state
        .begin_link_proof(&original_binding)
        .await
        .unwrap();
    let mut independently_owned = Vec::new();
    for _ in 0..2 {
        let connection = independent_connection(&h, account, &identity).await;
        let cookie = h.login_connection(connection).await;
        let binding = source_binding(&h, connection).await;
        let proof = auth.state.begin_link_proof(&binding).await.unwrap();
        independently_owned.push((connection, cookie, proof));
    }
    let claims = claims(&h);
    let token = signed(&h, &claims);
    let store = &h.server.catalog.as_ref().unwrap().root().store;
    let legacy = shipped_path(&h, &claims);
    store.create_strict(&legacy,bytes::Bytes::from(json!({"token_digest":blake3::hash(token.as_bytes()).to_hex().to_string(),"expires_at":claims["exp"],"completed":true}).to_string())).await.unwrap();
    let before = store.get_with_etag_bounded(&legacy, 1024).await.unwrap();
    assert_eq!(post(&h, &token).await.status(), StatusCode::OK);
    let mut fresh = Vec::new();
    for (connection, cookie, proof) in &independently_owned {
        assert_eq!(h.json("/api/session", cookie).await["authenticated"], true);
        auth.state.validate_link_proof(proof).await.unwrap();
        // Independent apps share the issuer/JTI, not the original app's audience.
        // A token for the original registration must not touch another owner.
        assert_eq!(
            post_connection(&h, *connection, &token).await.status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(h.json("/api/session", cookie).await["authenticated"], true);
        auth.state.validate_link_proof(proof).await.unwrap();
        let runtime = h
            .server
            .cells()
            .unwrap()
            .query::<crate::cells::directory::connections::platform::lifecycle::GetRuntime>(
                crate::cells::Address::Directory,
                None,
                *connection,
            )
            .await
            .unwrap()
            .output
            .unwrap();
        let crate::auth::connections::ClientConfig::Oidc { client_id, .. } =
            runtime.evidence.client
        else {
            panic!("independent OIDC app expected")
        };
        let mut scoped_claims = claims.clone();
        scoped_claims["aud"] = json!(client_id);
        let token = signed(&h, &scoped_claims);
        assert_eq!(
            post_connection(&h, *connection, &token).await.status(),
            StatusCode::OK
        );
        assert_eq!(h.json("/api/session", cookie).await["authenticated"], false);
        assert!(auth.state.validate_link_proof(proof).await.is_err());
        let current = h.login_connection(*connection).await;
        let binding = source_binding(&h, *connection).await;
        let current_proof = auth.state.begin_link_proof(&binding).await.unwrap();
        assert_eq!(
            post_connection(&h, *connection, &token).await.status(),
            StatusCode::OK
        );
        auth.state
            .validate_link_proof(&current_proof)
            .await
            .unwrap();
        fresh.push(current);
        for cookie in &fresh {
            assert_eq!(h.json("/api/session", cookie).await["authenticated"], true);
        }
        assert_eq!(
            h.json("/api/session", &original).await["authenticated"],
            true
        );
        auth.state
            .validate_link_proof(&original_proof)
            .await
            .unwrap();
        let (body, _) = store
            .get_with_etag_bounded(&qualified_path(&h, *connection, &claims), 1024)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["completed"],
            true
        );
    }
    let after = store.get_with_etag_bounded(&legacy, 1024).await.unwrap();
    assert_eq!(after.0, before.0);
    assert_eq!(after.1.e_tag, before.1.e_tag);
    assert_eq!(after.1.version, before.1.version);
    assert!(matches!(
        store
            .get_with_etag_bounded(&qualified_path(&h, original_connection, &claims), 1024)
            .await,
        Err(crab_storage::StorageError::NotFound { .. })
    ));
    h.close().await;
}
