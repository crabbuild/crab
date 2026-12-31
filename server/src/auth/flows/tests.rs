use super::*;
use crate::{
    auth::tests::{shared_auth, unprepared_auth},
    tests::{
        auth_state::{DelayedAuth, PausedPut},
        http::Harness,
    },
};
use axum::http::header;
use serde_json::json;
use tokio::sync::oneshot;

fn flow() -> Flow {
    Flow {
        provider: AuthProvider::Oidc,
        nonce: Nonce::new("private-nonce".into()),
        verifier: PkceCodeVerifier::new("private-verifier".into()),
        return_to: Destination::Login("/private-return".into()),
        expires_at: now_epoch().unwrap() + 60,
    }
}

fn flow_state(callback: &str) -> Key {
    let url = url::Url::parse(callback).unwrap();
    key(&url.query_pairs().find(|(k, _)| k == "state").unwrap().1)
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_original_claim_can_cross_the_callback_admission_boundary() {
    let store = Arc::new(DelayedAuth::default());
    let auth = Arc::new(shared_auth(Store::new(store.clone())).await);
    let key = key("claim-race");
    auth.store_flow(key, flow()).await.unwrap();
    let (entered, observed) = oneshot::channel();
    let (release, wait) = oneshot::channel();
    *store.next.lock().unwrap() = Some(PausedPut {
        path: auth.state.path("flows", &key),
        entered,
        release: wait,
    });
    let first = auth.clone();
    let old = tokio::spawn(async move { first.take_flow(key).await });
    tokio::time::timeout(Duration::from_secs(10), observed)
        .await
        .unwrap()
        .unwrap();
    let current = auth.take_flow(key).await.unwrap();
    release.send(()).unwrap();
    assert!(matches!(old.await.unwrap(), Err(AuthError::Invalid)));
    let (body, _) = auth
        .state
        .store
        .get_with_etag_bounded(&auth.state.path("flows", &key), MAX_FLOW)
        .await
        .unwrap();
    for secret in ["private-nonce", "private-verifier", "private-return"] {
        assert!(!String::from_utf8_lossy(&body).contains(secret));
    }
    current.admit(&auth).await.unwrap();
    assert!(matches!(auth.take_flow(key).await, Err(AuthError::Invalid)));
    assert!(matches!(
        auth.state.flow_record(key).await.unwrap().0.phase,
        Phase::Admitting
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_expiry_cas_fences_a_delayed_claim_without_inventing_rejection() {
    let auth = shared_auth(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
    let key = key("expired-original");
    auth.store_flow(key, flow()).await.unwrap();
    let claim = auth.take_flow(key).await.unwrap();
    let (mut expired, checkpoint) = auth.state.flow_record(key).await.unwrap();
    expired.expires_at = now_epoch().unwrap() - 1;
    auth.state
        .store
        .update(
            &auth.state.path("flows", &key),
            expired.bytes().unwrap(),
            checkpoint,
        )
        .await
        .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let node =
        crate::cells::runtime::test_node(temp.path(), "127.0.0.1:8788".parse().unwrap()).await;
    auth.reconcile_flows(&node.client, &mut Scan::default(), 3, &Default::default())
        .await
        .unwrap();
    assert!(claim.admit(&auth).await.is_err());
    assert!(matches!(
        auth.state.flow_record(key).await.unwrap().0.phase,
        Phase::Retired
    ));
    crate::cells::runtime::finish_shutdown(
        node.node
            .shutdown(cellule::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn legacy_preparation_retires_attempts_without_historical_events_and_requires_fresh_sign_in()
{
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let auth = unprepared_auth(store.clone());
    assert!(matches!(
        auth.store_flow(key("unprepared"), flow()).await,
        Err(AuthError::AuditPending)
    ));
    for (name, consumed, expired) in [
        ("ready", false, false),
        ("used", true, false),
        ("expired", false, true),
    ] {
        auth.state.store.create_strict(&auth.state.path("flows",&key(name)),bytes::Bytes::from(serde_json::to_vec(&json!({"provider":"oidc","nonce":"old-nonce","verifier":"old-verifier","return_to":"/original","expires_at":if expired {1}else{now_epoch().unwrap()+60},"consumed":consumed})).unwrap())).await.unwrap();
    }
    assert!(auth.take_flow(key("ready")).await.is_err());
    for _ in 0..10 {
        if auth.prepare_flows().await.unwrap() == accounts::audit::Preparation::Ready {
            break;
        }
    }
    assert_eq!(
        auth.flow_preparation().await.unwrap(),
        accounts::audit::Preparation::Ready
    );
    for name in ["ready", "used", "expired"] {
        let record = auth.state.flow_record(key(name)).await.unwrap().0;
        assert!(matches!(record.phase, Phase::Retired));
        assert!(auth.take_flow(key(name)).await.is_err());
        assert!(!String::from_utf8_lossy(&record.bytes().unwrap()).contains("old-nonce"));
    }
    auth.store_flow(key("fresh"), flow()).await.unwrap();
    assert_eq!(
        auth.take_flow(key("fresh")).await.unwrap().flow.return_to,
        Destination::Login("/private-return".into())
    );

    let reopened = unprepared_auth(store);
    assert!(reopened.take_flow(key("ready")).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn rejection_survives_sink_outage_restart_and_lost_ack_without_an_identity() {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let auth = shared_auth(store.clone()).await;
    let key = key("known-rejection");
    auth.store_flow(key, flow()).await.unwrap();
    auth.take_flow(key)
        .await
        .unwrap()
        .reject(&auth, audit::SignInStage::Verification, &AuthError::Invalid)
        .await
        .unwrap();
    let (mut record, checkpoint) = auth.state.flow_record(key).await.unwrap();
    record.expires_at = 1;
    auth.state
        .store
        .update(
            &auth.state.path("flows", &key),
            record.bytes().unwrap(),
            checkpoint,
        )
        .await
        .unwrap();
    assert!(auth.take_flow(key).await.is_err());
    assert_eq!(
        auth.state
            .flow_record(key)
            .await
            .unwrap()
            .0
            .bytes()
            .unwrap(),
        record.bytes().unwrap()
    );
    let Phase::Rejected {
        pending: Some(pending),
    } = &record.phase
    else {
        panic!("missing rejection");
    };
    let event = record.event(pending.delta.clone());
    assert!(event.target.is_none());
    let temp = tempfile::tempdir().unwrap();
    let node =
        crate::cells::runtime::test_node(temp.path(), "127.0.0.1:8788".parse().unwrap()).await;
    node.client.initialize(Address::Directory).await.unwrap();
    let failed = auth
        .reconcile_flows(&node.client, &mut Scan::default(), 3, &Default::default())
        .await
        .unwrap();
    assert_eq!((failed.acknowledged, failed.failed), (0, 1));
    assert_eq!(
        auth.state
            .flow_record(key)
            .await
            .unwrap()
            .0
            .bytes()
            .unwrap(),
        record.bytes().unwrap()
    );
    node.client
        .command::<audit::Prepare>(Address::Directory, app::mutation_identity().unwrap(), ())
        .await
        .unwrap();
    // Commit the sink append but drop its ACK. Reopening must recover that exact
    // recorded sequence, not allocate another event or infer a claimed identity.
    let ack = app::command_output(
        node.client
            .command::<audit::Append>(
                Address::Directory,
                app::mutation_identity().unwrap(),
                audit::AppendInput {
                    event: event.clone(),
                    digest: pending.digest,
                },
            )
            .await,
    )
    .unwrap();
    let reopened = unprepared_auth(store);
    assert_eq!(
        reopened
            .reconcile_flows(&node.client, &mut Scan::default(), 3, &Default::default())
            .await
            .unwrap()
            .acknowledged,
        1
    );
    assert!(matches!(
        reopened.state.flow_record(key).await.unwrap().0.phase,
        Phase::Rejected { pending: None }
    ));
    let status = node
        .client
        .query::<audit::GetStatus>(Address::Directory, None, ())
        .await
        .unwrap()
        .output;
    assert_eq!(
        status,
        audit::Status::Ready {
            format: 1,
            through: ack.sequence
        }
    );
    assert_eq!(ack.sequence, 1);
    crate::cells::runtime::finish_shutdown(
        node.node
            .shutdown(cellule::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn browser_bound_known_failures_are_audited_but_unbound_and_uncertain_callbacks_are_not() {
    for github in [false, true] {
        let h = if github {
            Harness::new_github().await
        } else {
            Harness::new(false).await
        };
        let (callback, cookie) = h.start_login().await;
        let key = flow_state(&callback);
        let auth = h.server.auth.as_ref().unwrap();
        h.http.get(&callback).send().await.unwrap();
        assert!(matches!(
            auth.state.flow_record(key).await.unwrap().0.phase,
            Phase::Ready { .. }
        ));
        assert!(
            h.server
                .metrics
                .render(crate::metrics::RuntimeSnapshot::default())
                .contains("crab_auth_unclaimed_callback_failures_total 1")
        );
        let mut missing_code = url::Url::parse(&callback).unwrap();
        let state = missing_code
            .query_pairs()
            .find(|(k, _)| k == "state")
            .unwrap()
            .1
            .into_owned();
        missing_code.set_query(None);
        missing_code.query_pairs_mut().append_pair("state", &state);
        let response = h
            .http
            .get(missing_code)
            .header(header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.headers()[header::LOCATION],
            "/?auth_error=sign_in_failed"
        );
        assert!(!response.headers().contains_key(header::SET_COOKIE));
        let terminal = auth.state.flow_record(key).await.unwrap().0;
        assert!(matches!(
            terminal.phase,
            Phase::Rejected { pending: Some(_) }
        ));
        h.http
            .get(&callback)
            .header(header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(
            terminal.bytes().unwrap(),
            auth.state
                .flow_record(key)
                .await
                .unwrap()
                .0
                .bytes()
                .unwrap()
        );
        h.close().await;
    }
    // The immutable parent PUT actually commits but its reply is lost. Flow
    // admission has already begun; this is not proof of rejected credentials.
    let store = Arc::new(DelayedAuth::default());
    let h = Harness::with_ci_key_store("flow-uncertain", Store::new(store.clone())).await;
    let (callback, cookie) = h.start_login().await;
    let auth = h.server.auth.as_ref().unwrap();
    let key = flow_state(&callback);
    *store.fail_create_reply_prefix.lock().unwrap() =
        Some(ObjectPath::from(format!("{}/sessions", auth.state.prefix)));
    let response = h
        .http
        .get(callback)
        .header(header::COOKIE, cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.headers()[header::LOCATION],
        "/?auth_error=sign_in_failed"
    );
    assert!(!response.headers().contains_key(header::SET_COOKIE));
    assert!(auth.take_flow(key).await.is_err());
    assert!(matches!(
        auth.state.flow_record(key).await.unwrap().0.phase,
        Phase::Admitting
    ));
    let parents = auth
        .state
        .store
        .list_prefix(&ObjectPath::from(format!("{}/sessions", auth.state.prefix)))
        .await
        .unwrap();
    assert_eq!(parents.len(), 1);
    assert!(
        auth.load_session(
            *blake3::Hash::from_hex(parents[0].location.filename().unwrap())
                .unwrap()
                .as_bytes()
        )
        .await
        .is_none()
    );
    h.close().await;
}

#[test]
fn canonical_event_errors_retain_their_source_and_redacted_boundary_display() {
    use std::error::Error as _;
    let mut record = Record {
        format: 2,
        key: key("event-error"),
        issuer: "https://private-issuer.example".into(),
        attempt_id: Uuid::new_v4(),
        provider: AuthProvider::Oidc,
        expires_at: 100,
        phase: Phase::Claimed,
    };
    let creation_error = record
        .rejection(
            audit::SignInStage::Verification,
            audit::SignInOutcome::Rejected,
            u64::MAX,
        )
        .err()
        .unwrap();
    let mut pending = record
        .rejection(
            audit::SignInStage::Verification,
            audit::SignInOutcome::Rejected,
            1000,
        )
        .unwrap();
    pending.delta.occurred_at_ms = u64::MAX;
    record.phase = Phase::Rejected {
        pending: Some(pending),
    };
    let validation_error = record.bytes().err().unwrap();
    for error in [creation_error, validation_error] {
        assert_eq!(error.to_string(), "repository authorization unavailable");
        let application = error.source().unwrap();
        assert_eq!(
            application.to_string(),
            "Collaboration Cell operation failed"
        );
        assert!(matches!(
            application
                .source()
                .unwrap()
                .downcast_ref::<crate::cells::Error>(),
            Some(crate::cells::Error::Invalid(
                "account security event is invalid"
            ))
        ));
    }
    let mut mismatched = record
        .rejection(
            audit::SignInStage::Verification,
            audit::SignInOutcome::Rejected,
            1000,
        )
        .unwrap();
    mismatched.digest = [0; 32];
    record.phase = Phase::Rejected {
        pending: Some(mismatched),
    };
    assert!(matches!(record.bytes(), Err(AuthError::Invalid)));
}
