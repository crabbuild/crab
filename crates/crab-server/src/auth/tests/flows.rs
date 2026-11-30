use super::*;
use crate::{
    auth::connections::provider::ProviderSnapshot,
    cells::{Address, directory::connections::platform::lifecycle},
    tests::auth::{Fixture, write},
};

fn selected(f: &Fixture) -> ProviderSnapshot {
    let s = &f.snapshot;
    ProviderSnapshot {
        connection: s.connection,
        owner: s.owner,
        client: s.evidence.client.clone(),
        callback: s.evidence.callback.clone(),
        secret_version: s.evidence.secret_version,
        endpoints: s.evidence.endpoints.clone(),
        capabilities: s.evidence.capabilities,
        metadata_witness: [3; 32],
    }
}
pub(super) async fn pending(auth: &Authentication, f: &Fixture, flow: &OAuthState) {
    let progress = f
        .runtime
        .client
        .query::<crate::cells::directory::identities::preparation::Status>(
            Address::Directory,
            None,
            (),
        )
        .await
        .unwrap()
        .output
        .unwrap();
    auth.store_flow(
        flow,
        Flow {
            provider: selected(f),
            purpose: FlowPurpose::SignIn(
                SignInContext::new(&f.snapshot, &progress, "/team/private".into()).unwrap(),
            ),
            nonce: Nonce::new("nonce".into()),
            verifier: PkceCodeVerifier::new("v".repeat(43)),
            expires_at: now_epoch().unwrap() + 60,
        },
    )
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn disable_and_reenable_cannot_revive_an_old_callback_or_session() {
    let f = Fixture::new(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
    let auth = &f.auth;
    let flow = OAuthState::new();
    pending(auth, &f, &flow).await;
    let session = f.session("alice", key("before-disable"));
    auth.store_session(session.clone()).await.unwrap();
    let lifecycle::Outcome::Applied(disabled) = write::<lifecycle::Disable>(
        &f.runtime.client,
        lifecycle::DisableInput {
            actor: f.alice.account,
            connection: f.snapshot.connection,
            expected_version: 2,
            reason: "Fence captured login authority".into(),
        },
    )
    .await
    else {
        panic!("Disable failed")
    };
    assert!(matches!(
        auth.take_flow(
            &flow,
            f.snapshot.connection,
            &f.snapshot.evidence.callback,
            None,
            None
        )
        .await,
        Err(AuthError::Invalid)
    ));
    assert!(
        auth.load_session(session.session_key)
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        write::<lifecycle::Activate>(
            &f.runtime.client,
            lifecycle::ActivateInput {
                actor: f.alice.account,
                connection: f.snapshot.connection,
                expected_version: disabled.version,
                test: f.snapshot.test,
                reason: "Reenable the same tested registration".into()
            }
        )
        .await,
        lifecycle::Outcome::Applied(_)
    ));
    assert!(matches!(
        auth.take_flow(
            &flow,
            f.snapshot.connection,
            &f.snapshot.evidence.callback,
            None,
            None
        )
        .await,
        Err(AuthError::Invalid)
    ));
    assert!(
        auth.load_session(session.session_key)
            .await
            .unwrap()
            .is_none()
    );
    let body = auth
        .state
        .store
        .get_with_etag_bounded(
            &auth.state.path("connection-flows", &flow.key()),
            256 * 1024,
        )
        .await
        .unwrap()
        .0;
    assert_eq!(
        serde_json::from_slice::<StoredFlow>(&body).unwrap().phase,
        FlowPhase::AwaitingProvider
    );
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_route_origin_or_response_issuer_cannot_consume_another_callback() {
    let f = Fixture::new(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
    let mut changed = f.replica().await;
    let flow = OAuthState::new();
    pending(&f.auth, &f, &flow).await;
    assert!(matches!(
        changed
            .take_flow(
                &flow,
                uuid::Uuid::now_v7(),
                &f.snapshot.evidence.callback,
                None,
                None
            )
            .await,
        Err(AuthError::Invalid)
    ));
    assert!(matches!(
        changed
            .take_flow(
                &flow,
                f.snapshot.connection,
                "https://other.example/callback",
                None,
                None
            )
            .await,
        Err(AuthError::Invalid)
    ));
    assert!(matches!(
        changed
            .take_flow(
                &flow,
                f.snapshot.connection,
                &f.snapshot.evidence.callback,
                Some("https://other.example"),
                None
            )
            .await,
        Err(AuthError::Invalid)
    ));
    changed.state.public_url = "https://other.example".parse().unwrap();
    assert!(matches!(
        changed
            .take_flow(
                &flow,
                f.snapshot.connection,
                &f.snapshot.evidence.callback,
                None,
                None
            )
            .await,
        Err(AuthError::Invalid)
    ));
    assert!(
        f.auth
            .take_flow(
                &flow,
                f.snapshot.connection,
                &f.snapshot.evidence.callback,
                None,
                None
            )
            .await
            .is_ok()
    );
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_candidate_test_cannot_release_a_nonce_or_record_a_test() {
    let f = Fixture::new(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
    let candidate = f
        .runtime
        .client
        .query::<lifecycle::GetTestCandidate>(Address::Directory, None, f.snapshot.connection)
        .await
        .unwrap()
        .output
        .unwrap();
    let flow = OAuthState::new();
    f.auth
        .store_flow(
            &flow,
            Flow {
                provider: selected(&f),
                purpose: FlowPurpose::TestConnection(TestFlowContext {
                    candidate: candidate.clone(),
                    test: uuid::Uuid::now_v7(),
                    operator: f.alice.account,
                    reason: "Qualify a provider before activation".into(),
                }),
                nonce: Nonce::new("nonce".into()),
                verifier: PkceCodeVerifier::new("v".repeat(43)),
                expires_at: now_epoch().unwrap() + 60,
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        write::<lifecycle::Disable>(
            &f.runtime.client,
            lifecycle::DisableInput {
                actor: f.alice.account,
                connection: f.snapshot.connection,
                expected_version: candidate.lifecycle_version,
                reason: "Cancel pending provider qualification".into()
            }
        )
        .await,
        lifecycle::Outcome::Applied(_)
    ));
    assert!(matches!(
        f.auth
            .begin_test_flow(&flow, f.snapshot.connection, &f.snapshot.evidence.callback)
            .await,
        Err(AuthError::Invalid)
    ));
    assert!(matches!(
        f.auth
            .take_flow(
                &flow,
                f.snapshot.connection,
                &f.snapshot.evidence.callback,
                None,
                None
            )
            .await,
        Err(AuthError::Invalid)
    ));
    let body = f
        .auth
        .state
        .store
        .get_with_etag_bounded(
            &f.auth.state.path("connection-flows", &flow.key()),
            256 * 1024,
        )
        .await
        .unwrap()
        .0;
    assert_eq!(
        serde_json::from_slice::<StoredFlow>(&body).unwrap().phase,
        FlowPhase::AwaitingBrowser
    );
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unbound_retained_flows_are_preserved_and_require_a_new_sign_in() {
    let f = Fixture::new(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
    let flow = OAuthState::new();
    let old = f.auth.state.path("flows", &flow.key());
    let bytes=Bytes::from_static(br#"{"nonce":"retained","verifier":"retained","return_to":"/","expires_at":9007199254740991}"#);
    f.auth
        .state
        .store
        .create_strict(&old, bytes.clone())
        .await
        .unwrap();
    assert!(matches!(
        f.auth
            .take_flow(
                &flow,
                f.snapshot.connection,
                &f.snapshot.evidence.callback,
                None,
                None
            )
            .await,
        Err(AuthError::Invalid)
    ));
    assert_eq!(
        f.auth
            .state
            .store
            .get_with_etag_bounded(&old, 8192)
            .await
            .unwrap()
            .0,
        bytes
    );
    pending(&f.auth, &f, &flow).await;
    assert!(
        f.auth
            .take_flow(
                &flow,
                f.snapshot.connection,
                &f.snapshot.evidence.callback,
                None,
                None
            )
            .await
            .is_ok()
    );
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn private_test_intent_requires_a_single_public_browser_binding_before_callback() {
    let f = Fixture::new(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
    let candidate = f
        .runtime
        .client
        .query::<lifecycle::GetTestCandidate>(Address::Directory, None, f.snapshot.connection)
        .await
        .unwrap()
        .output
        .unwrap();
    let flow = OAuthState::new();
    f.auth
        .store_flow(
            &flow,
            Flow {
                provider: selected(&f),
                purpose: FlowPurpose::TestConnection(TestFlowContext {
                    candidate,
                    test: uuid::Uuid::now_v7(),
                    operator: f.alice.account,
                    reason: "Begin public-browser qualification from private intent".into(),
                }),
                nonce: Nonce::new("bound-nonce".into()),
                verifier: PkceCodeVerifier::new("v".repeat(43)),
                expires_at: now_epoch().unwrap() + 60,
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        f.auth
            .take_flow(
                &flow,
                f.snapshot.connection,
                &f.snapshot.evidence.callback,
                None,
                None
            )
            .await,
        Err(AuthError::Invalid)
    ));
    let (first, second) = tokio::join!(
        f.auth
            .begin_test_flow(&flow, f.snapshot.connection, &f.snapshot.evidence.callback),
        f.auth
            .begin_test_flow(&flow, f.snapshot.connection, &f.snapshot.evidence.callback)
    );
    assert_eq!(usize::from(first.is_ok()) + usize::from(second.is_ok()), 1);
    let bound = first.or(second).unwrap();
    assert!(matches!(bound.purpose, FlowPurpose::TestConnection(_)));
    assert_eq!(bound.nonce.secret(), "bound-nonce");
    assert!(matches!(
        f.auth
            .begin_test_flow(&flow, f.snapshot.connection, &f.snapshot.evidence.callback)
            .await,
        Err(AuthError::Invalid)
    ));
    let callback = f
        .auth
        .take_flow(
            &flow,
            f.snapshot.connection,
            &f.snapshot.evidence.callback,
            None,
            None,
        )
        .await
        .unwrap();
    assert!(matches!(callback.purpose, FlowPurpose::TestConnection(_)));
    assert!(matches!(
        f.auth
            .take_flow(
                &flow,
                f.snapshot.connection,
                &f.snapshot.evidence.callback,
                None,
                None
            )
            .await,
        Err(AuthError::Invalid)
    ));
    let login = OAuthState::new();
    pending(&f.auth, &f, &login).await;
    assert!(matches!(
        f.auth
            .begin_test_flow(&login, f.snapshot.connection, &f.snapshot.evidence.callback)
            .await,
        Err(AuthError::Invalid)
    ));
    assert!(
        f.auth
            .take_flow(
                &login,
                f.snapshot.connection,
                &f.snapshot.evidence.callback,
                None,
                None
            )
            .await
            .is_ok()
    );
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_renewed_stage_rejects_the_old_state_on_the_same_connection_without_consuming_the_new_challenge()
 {
    let f = Fixture::new(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
    let first = OAuthState::new();
    pending(&f.auth, &f, &first).await;
    let second = first.renew();
    let path = f.auth.state.path("connection-flows", &first.key());
    let (bytes, etag) = f
        .auth
        .state
        .store
        .get_with_etag_bounded(&path, 256 * 1024)
        .await
        .unwrap();
    let mut record: StoredFlow = serde_json::from_slice(&bytes).unwrap();
    record.state = second.clone();
    f.auth
        .state
        .store
        .update(
            &path,
            Bytes::from(serde_json::to_vec(&record).unwrap()),
            etag,
        )
        .await
        .unwrap();
    for connection in [uuid::Uuid::now_v7(), f.snapshot.connection] {
        assert!(matches!(
            f.auth
                .take_flow(
                    &first,
                    connection,
                    &f.snapshot.evidence.callback,
                    None,
                    None
                )
                .await,
            Err(AuthError::Invalid)
        ));
    }
    let before = f
        .auth
        .state
        .store
        .get_with_etag_bounded(&path, 256 * 1024)
        .await
        .unwrap()
        .0;
    assert_eq!(
        serde_json::from_slice::<StoredFlow>(&before).unwrap().phase,
        FlowPhase::AwaitingProvider
    );
    assert!(
        f.auth
            .take_flow(
                &second,
                f.snapshot.connection,
                &f.snapshot.evidence.callback,
                None,
                None
            )
            .await
            .is_ok()
    );
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn retired_flow_envelopes_cannot_release_a_nonce_or_change_stored_bytes() {
    let f = Fixture::new(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
    for format in 1..crate::auth::state::flows::FLOW_FORMAT {
        let flow = OAuthState::new();
        pending(&f.auth, &f, &flow).await;
        let path = f.auth.state.path("connection-flows", &flow.key());
        let (body, etag) = f
            .auth
            .state
            .store
            .get_with_etag_bounded(&path, 256 * 1024)
            .await
            .unwrap();
        let mut value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        value["format"] = serde_json::json!(format);
        let retired = bytes::Bytes::from(serde_json::to_vec(&value).unwrap());
        f.auth
            .state
            .store
            .update(&path, retired.clone(), etag)
            .await
            .unwrap();
        assert!(
            matches!(
                f.auth
                    .take_flow(
                        &flow,
                        f.snapshot.connection,
                        &f.snapshot.evidence.callback,
                        None,
                        None,
                    )
                    .await,
                Err(AuthError::Invalid)
            ),
            "format {format}"
        );
        assert_eq!(
            f.auth
                .state
                .store
                .get_with_etag_bounded(&path, 256 * 1024)
                .await
                .unwrap()
                .0,
            retired
        );
    }
    f.close().await;
}
