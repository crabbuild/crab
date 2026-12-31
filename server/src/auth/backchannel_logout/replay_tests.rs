use super::replay::process_verified;
use super::*;
use crate::auth::{
    key,
    tests::{active_session, drain_account_audit, shared_auth, unprepared_auth},
};
use crate::tests::auth_state::{DelayedAuth, PausedPut};
use object_store::path::Path;
use uuid::Uuid;

fn verified_claims() -> Claims {
    Claims {
        iss: "https://id.example".into(),
        sub: "alice".into(),
        exp: now_epoch().unwrap() + 600,
        iat: now_epoch().unwrap(),
        jti: Uuid::new_v4().to_string(),
        events: BTreeMap::new(),
        extra: BTreeMap::new(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stale_replay_put_after_fence_clear_cannot_revoke_a_later_sign_in() {
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        let provider = Arc::new(DelayedAuth::default());
        let auth =
            crate::auth::tests::shared_auth(crab_storage::Store::new(provider.clone())).await;
        let old = active_session(key("before-provider"));
        auth.store_session(old.clone()).await.unwrap();
        drain_account_audit(&auth).await;
        let mut unrelated = Vec::new();
        for (name, issuer, subject) in [
            ("other-issuer", "https://other.example", "alice"),
            ("other-subject", "https://id.example", "bob"),
        ] {
            let mut session = active_session(key(name));
            let value = Arc::get_mut(&mut session).unwrap();
            value.identity.issuer = issuer.into();
            value.identity.subject = subject.into();
            auth.store_session(session.clone()).await.unwrap();
            unrelated.push(session);
        }
        drain_account_audit(&auth).await;
        let claims = verified_claims();
        let path = Path::from("root/.crab/http-server/v1/logout-replays/gated");
        let (entered, issued) = tokio::sync::oneshot::channel();
        let (release, blocked) = tokio::sync::oneshot::channel();
        *provider.next.lock().unwrap() = Some(PausedPut {
            path: path.clone(),
            entered,
            release: blocked,
        });
        let stale = process_verified(&auth, &path, "verified-token", &claims);
        let newer = async {
            issued.await.unwrap();
            // The old request already committed its account barrier and is
            // paused at the actual Replay Fenced CAS, not merely its reply.
            assert!(auth.load_session(old.session_key).await.is_none());
            process_verified(&auth, &path, "verified-token", &claims)
                .await
                .unwrap();
            drain_account_audit(&auth).await;
            let current = active_session(key("after-provider"));
            auth.store_session(current.clone()).await.unwrap();
            let before = auth
                .state
                .session_authority(&claims.iss, &claims.sub)
                .await
                .unwrap();
            release.send(()).unwrap();
            (current, before.generation)
        };
        let (old_result, (current, generation)) = tokio::join!(stale, newer);
        old_result.unwrap();
        assert!(auth.load_session(current.session_key).await.is_some());
        for session in unrelated {
            assert!(auth.load_session(session.session_key).await.is_some());
        }
        assert_eq!(
            auth.state
                .session_authority(&claims.iss, &claims.sub)
                .await
                .unwrap()
                .generation,
            generation
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn covered_delivery_is_terminal_and_does_not_grow_the_fence_outbox() {
    let auth = shared_auth(crab_storage::Store::new(Arc::new(
        object_store::memory::InMemory::new(),
    )))
    .await;
    let claims = verified_claims();
    process_verified(&auth, &Path::from("root/logout-a"), "a", &claims)
        .await
        .unwrap();
    let authority = auth
        .state
        .session_authority(&claims.iss, &claims.sub)
        .await
        .unwrap();
    assert!(authority.blocked);
    let first = authority.generation;
    process_verified(&auth, &Path::from("root/logout-b"), "b", &claims)
        .await
        .unwrap();
    assert_eq!(auth.account_audit_pending(&claims.sub).await.unwrap(), 1);
    drain_account_audit(&auth).await;
    let current = active_session(key("after-covered"));
    auth.store_session(current.clone()).await.unwrap();
    process_verified(&auth, &Path::from("root/logout-b"), "b", &claims)
        .await
        .unwrap();
    assert!(auth.load_session(current.session_key).await.is_some());
    assert_eq!(
        auth.state
            .session_authority(&claims.iss, &claims.sub)
            .await
            .unwrap()
            .generation,
        first
    );
}

#[tokio::test]
async fn prepared_legacy_pending_delivery_remains_uncertain_after_a_new_sign_in() {
    let auth = unprepared_auth(crab_storage::Store::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    let claims = verified_claims();
    let path = Path::from("root/.crab/http-server/v1/logout-replays/legacy");
    auth.state.store.create_strict(&path, axum::body::Bytes::from(serde_json::json!({"token_digest":blake3::hash(b"legacy-token").to_hex().to_string(),"expires_at":claims.exp,"completed":false}).to_string())).await.unwrap();
    for _ in 0..100 {
        if auth.prepare_account_audit().await.unwrap()
            == crate::auth::accounts::audit::Preparation::Ready
        {
            break;
        }
    }
    let current = active_session(key("legacy-later"));
    auth.store_session(current.clone()).await.unwrap();
    let before = auth
        .state
        .session_authority(&claims.iss, &claims.sub)
        .await
        .unwrap()
        .generation;
    assert!(matches!(
        process_verified(&auth, &path, "legacy-token", &claims).await,
        Err(AuthError::LegacyLogoutUncertain)
    ));
    assert!(auth.load_session(current.session_key).await.is_some());
    assert_eq!(
        auth.state
            .session_authority(&claims.iss, &claims.sub)
            .await
            .unwrap()
            .generation,
        before
    );
}
