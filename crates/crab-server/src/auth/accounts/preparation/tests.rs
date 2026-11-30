use super::*;
use crate::{
    auth::key,
    tests::http::{Harness, management::request},
};
use axum::http::StatusCode;
use serde_json::json;
use std::sync::Arc;

async fn seed(
    h: &Harness,
    subject: &str,
    held: bool,
    managed: Option<Managed>,
) -> (Uuid, Path, Bytes) {
    let auth = h.server.auth.as_ref().unwrap();
    let identity = IdentityKey {
        issuer: auth.original_client().issuer().into(),
        subject: subject.into(),
    };
    let account = h.retained_account_id(subject).await;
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
    (account, path, bytes)
}

async fn prepare(h: &Harness, subject: &str, account: Uuid, bytes: &Bytes) -> serde_json::Value {
    let auth = h.server.auth.as_ref().unwrap();
    json!({"expected_source":auth.account_source().unwrap(),"actor":account,"reason":"Preserve retained account authority","writers_drained":true,
        "mappings":[{"identity":{"issuer":auth.original_client().issuer(),"subject":subject},"account":account,"expected_digest":blake3::hash(bytes).to_hex().to_string()}]})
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
    let identity = auth.original_identity("alice-id").await.unwrap();
    assert_eq!(
        auth.provisioning_state(&identity).await.unwrap(),
        ProvisioningState {
            revision: 7,
            managed: Some(managed)
        }
    );
    // SCIM reactivation must not release an independent global operator hold.
    auth.apply_managed(
        &identity,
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
        issuer: auth.original_client().issuer().into(),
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

#[tokio::test(flavor = "multi_thread")]
async fn global_uuid_hold_crosses_issuers_without_expanding_provider_logout() {
    let f = crate::tests::auth::Fixture::new(crab_storage::Store::new(Arc::new(
        object_store::memory::InMemory::new(),
    )))
    .await;
    let auth = &f.auth;
    let replica = f.replica().await;
    let first = f.session("alice", key("first-client"));
    let (snapshot, source, binding) = f.independent("https://second.example", "second-sub").await;
    let second = crate::tests::auth::session_for(&snapshot, source, &binding, key("second-client"));
    for session in [&first, &second] {
        auth.store_session(session.clone()).await.unwrap();
        assert!(
            replica
                .load_session(session.session_key)
                .await
                .unwrap()
                .is_some()
        );
    }
    auth.revoke_identity(&f.alice.identity).await.unwrap();
    assert!(
        replica
            .load_session(first.session_key)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        replica
            .load_session(second.session_key)
            .await
            .unwrap()
            .is_some()
    );
    let suspended = auth
        .set_account_suspended(f.alice.account, 0, true)
        .await
        .unwrap();
    assert!(
        replica
            .load_session(second.session_key)
            .await
            .unwrap()
            .is_none()
    );
    auth.set_account_suspended(f.alice.account, suspended.revision, false)
        .await
        .unwrap();
    assert!(
        replica
            .load_session(second.session_key)
            .await
            .unwrap()
            .is_none()
    );
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn inventory_pages_and_two_pass_certification_cover_every_retained_account() {
    let subjects: Vec<_> = (0..10).map(|n| format!("retained-{n}")).collect();
    let retained: Vec<_> = subjects.iter().map(String::as_str).collect();
    let h = Harness::with_retained_accounts(false, &retained).await;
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
