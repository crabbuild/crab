use super::*;
use crate::{
    auth::{Identity, Session, key, now_epoch},
    tests::http::{Harness, management::request},
};
use axum::http::StatusCode;
use serde_json::json;
use std::{
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

async fn seed(
    h: &Harness,
    subject: &str,
    held: bool,
    managed: Option<Managed>,
) -> (Uuid, Path, Bytes) {
    let auth = h.server.auth.as_ref().unwrap();
    let identity = IdentityKey {
        issuer: auth.issuer().into(),
        subject: subject.into(),
    };
    let accounts = app::command_output(
        h.server
            .cells()
            .unwrap()
            .command::<crate::cells::directory::RegisterAccounts>(
                Address::Directory,
                app::mutation_identity().unwrap(),
                vec![identity.clone()],
            )
            .await,
    )
    .unwrap();
    let path = auth.original_path(&identity_hash(&identity.issuer, &identity.subject));
    let bytes = Bytes::from(
        serde_json::to_vec(&Original {
            revision: 7,
            suspended: held,
            managed,
        })
        .unwrap(),
    );
    auth.state
        .store
        .create_strict(&path, bytes.clone())
        .await
        .unwrap();
    (accounts[0], path, bytes)
}

async fn prepare(h: &Harness, subject: &str, account: Uuid, bytes: &Bytes) -> serde_json::Value {
    let auth = h.server.auth.as_ref().unwrap();
    json!({"expected_source":auth.account_source().unwrap(),"actor":account,"reason":"Preserve retained account authority","writers_drained":true,
        "mappings":[{"identity":{"issuer":auth.issuer(),"subject":subject},"account":account,"expected_digest":blake3::hash(bytes).to_hex().to_string()}]})
}

async fn certify(h: &Harness, actor: Uuid, revision: u64) -> (StatusCode, serde_json::Value) {
    let auth = h.server.auth.as_ref().unwrap();
    request(&h.server, "POST", "/internal/accounts/preparation/certify", json!({"expected_source":auth.account_source().unwrap(),"actor":actor,"reason":"Certify complete retained account authority","writers_drained":true,"expected_revision":revision})).await
}

#[tokio::test(flavor = "multi_thread")]
async fn retained_operator_and_provisioning_holds_survive_certified_cutover_and_originals_remain_unchanged()
 {
    let h = Harness::new(false).await;
    let auth = h.server.auth.as_ref().unwrap();
    let managed = Managed {
        id: Uuid::now_v7(),
        version: 4,
        active: false,
    };
    let (account, path, original) = seed(&h, "alice-id", true, Some(managed)).await;
    assert!(!auth.refresh_accounts_prepared().await);
    assert!(matches!(
        auth.account_state(account).await,
        Err(AuthError::PreparationRequired)
    ));
    let input = prepare(&h, "alice-id", account, &original).await;
    let first = request(
        &h.server,
        "POST",
        "/internal/accounts/preparation/prepare",
        input.clone(),
    )
    .await;
    assert_eq!(first.0, StatusCode::OK);
    assert_eq!(
        request(
            &h.server,
            "POST",
            "/internal/accounts/preparation/prepare",
            input
        )
        .await,
        first
    );
    assert!(!h.server.preparation.ready());
    let captured = certify(&h, account, 0).await;
    assert_eq!(
        (captured.0, captured.1["complete"].as_bool()),
        (StatusCode::OK, Some(false))
    );
    assert_eq!(certify(&h, account, 0).await, captured);
    let complete = certify(&h, account, 1).await;
    assert_eq!(
        (
            complete.0,
            complete.1["complete"].as_bool(),
            h.server.preparation.ready()
        ),
        (StatusCode::OK, Some(true), true)
    );
    assert_eq!(
        auth.account_state(account).await.unwrap(),
        AccountState {
            revision: 7,
            suspended: true
        }
    );
    assert_eq!(
        auth.provisioning_state("alice-id").await.unwrap(),
        ProvisioningState {
            revision: 7,
            managed: Some(managed)
        }
    );
    // SCIM reactivation must not release an independent global operator hold.
    auth.apply_managed(
        "alice-id",
        Managed {
            version: 5,
            active: true,
            ..managed
        },
    )
    .await
    .unwrap();
    assert!(auth.account_state(account).await.unwrap().suspended);
    auth.set_account_suspended(account, 7, false).await.unwrap();
    let cookie = h.login().await;
    assert_eq!(
        h.json("/api/session", &cookie).await["account"],
        json!(account)
    );
    assert_eq!(
        auth.state
            .store
            .get_with_etag_bounded(&path, 1024)
            .await
            .unwrap()
            .0,
        original
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unmapped_retained_state_cannot_be_skipped_or_enroll_an_account() {
    let h = Harness::new(false).await;
    let auth = h.server.auth.as_ref().unwrap();
    let (account, _, bytes) = seed(&h, "alice-id", true, None).await;
    let unknown = IdentityKey {
        issuer: auth.issuer().into(),
        subject: "not-enrolled".into(),
    };
    let mut input = prepare(&h, "alice-id", account, &bytes).await;
    input["mappings"][0]["identity"] = serde_json::to_value(&unknown).unwrap();
    assert_eq!(
        request(
            &h.server,
            "POST",
            "/internal/accounts/preparation/prepare",
            input
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app::query_output(
            h.server
                .cells()
                .unwrap()
                .query::<LookupAccounts>(Address::Directory, None, vec![unknown])
                .await
        )
        .unwrap(),
        vec![None]
    );
    assert_eq!(
        certify(&h, account, 0).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert!(!h.server.preparation.ready());
    assert!(auth.load_certificate().await.unwrap().is_none());
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn changed_original_or_conflicting_target_never_certifies() {
    for change_source in [true, false] {
        let h = Harness::new(false).await;
        let auth = h.server.auth.as_ref().unwrap();
        let (account, path, bytes) = seed(&h, "alice-id", true, None).await;
        let input = prepare(&h, "alice-id", account, &bytes).await;
        assert_eq!(
            request(
                &h.server,
                "POST",
                "/internal/accounts/preparation/prepare",
                input
            )
            .await
            .0,
            StatusCode::OK
        );
        let (target, value) = if change_source {
            (path, json!({"revision":8,"suspended":false}))
        } else {
            (
                auth.state.account_path(account),
                json!({"revision":8,"suspended":false}),
            )
        };
        auth.state
            .store
            .put_overwrite(&target, Bytes::from(serde_json::to_vec(&value).unwrap()))
            .await
            .unwrap();
        assert_eq!(
            certify(&h, account, 0).await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert!(!auth.refresh_accounts_prepared().await);
        h.close().await;
    }
}

#[tokio::test]
async fn global_uuid_hold_crosses_issuers_without_expanding_provider_logout() {
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let auth = crate::auth::tests::shared_auth(store.clone());
    let replica = crate::auth::tests::shared_auth(store);
    let account = Uuid::now_v7();
    let mut sessions = Vec::new();
    for (issuer, subject) in [
        ("https://first.example", "first-sub"),
        ("https://second.example", "second-sub"),
    ] {
        let session = Arc::new(Session {
            account,
            identity: Identity {
                issuer: issuer.into(),
                subject: subject.into(),
                name: "Alice".into(),
            },
            groups: vec!["engineering".into()],
            csrf: "csrf".into(),
            expires_at: now_epoch().unwrap() + Duration::from_secs(600).as_secs(),
            session_key: key(issuer),
            revoked: AtomicBool::new(false),
        });
        auth.store_session(session.clone()).await.unwrap();
        assert!(replica.load_session(session.session_key).await.is_some());
        sessions.push(session);
    }
    auth.revoke_identity("https://first.example", "first-sub")
        .await
        .unwrap();
    assert!(
        replica
            .load_session(sessions[0].session_key)
            .await
            .is_none()
    );
    assert!(
        replica
            .load_session(sessions[1].session_key)
            .await
            .is_some()
    );
    let suspended = auth.set_account_suspended(account, 0, true).await.unwrap();
    assert!(
        replica
            .load_session(sessions[1].session_key)
            .await
            .is_none()
    );
    auth.set_account_suspended(account, suspended.revision, false)
        .await
        .unwrap();
    assert!(
        replica
            .load_session(sessions[1].session_key)
            .await
            .is_none()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn inventory_pages_and_two_pass_certification_cover_every_retained_account() {
    let h = Harness::new(false).await;
    let auth = h.server.auth.as_ref().unwrap();
    let mut actor = None;
    for n in 0..10 {
        let subject = format!("retained-{n}");
        let (account, _, bytes) = seed(&h, &subject, n % 2 == 0, None).await;
        actor.get_or_insert(account);
        assert_eq!(
            request(
                &h.server,
                "POST",
                "/internal/accounts/preparation/prepare",
                prepare(&h, &subject, account, &bytes).await
            )
            .await
            .0,
            StatusCode::OK
        );
    }
    let first = auth
        .inventory(&auth.account_source().unwrap(), Query::default(), true)
        .await
        .unwrap();
    assert_eq!((first.scanned, first.entries.len()), (10, 8));
    let next = auth
        .inventory(
            &auth.account_source().unwrap(),
            Query { after: first.next },
            true,
        )
        .await
        .unwrap();
    assert_eq!((next.scanned, next.entries.len(), next.next), (10, 2, None));
    for revision in 0..4 {
        let (status, checkpoint) = certify(&h, actor.unwrap(), revision).await;
        assert_eq!(
            (
                status,
                checkpoint["revision"].as_u64(),
                checkpoint["complete"].as_bool()
            ),
            (StatusCode::OK, Some(revision + 1), Some(revision == 3))
        );
        assert_eq!(h.server.preparation.ready(), revision == 3);
    }
    h.close().await;
}
