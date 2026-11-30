use super::*;
use crate::auth::{
    Authentication,
    state::flows::{FLOW_BYTES, FLOW_KIND},
};
use object_store::path::Path;
use std::collections::BTreeMap;

fn provider_calls(h: &Harness) -> (usize, usize, usize) {
    (
        h.provider.metadata_requests.load(Ordering::SeqCst),
        h.provider.jwks_requests.load(Ordering::SeqCst),
        h.provider.exchanges.load(Ordering::SeqCst),
    )
}

async fn durable_intents(
    auth: &Authentication,
) -> BTreeMap<String, ([u8; 32], Option<String>, Option<String>)> {
    let root = auth.state.prefix.strip_suffix("/auth").unwrap();
    let prefixes = [
        Path::from(format!("{}/{FLOW_KIND}/", auth.state.prefix)),
        Path::from(format!("{root}/identity-link-proof-fences/")),
    ];
    let mut records = BTreeMap::new();
    for prefix in prefixes {
        for meta in auth
            .state
            .store
            .list_prefix_bounded(&prefix, 32)
            .await
            .unwrap()
            .unwrap()
        {
            let (body, version) = auth
                .state
                .store
                .get_with_etag_bounded(&meta.location, FLOW_BYTES)
                .await
                .unwrap();
            records.insert(
                meta.location.to_string(),
                (
                    *blake3::hash(&body).as_bytes(),
                    version.e_tag,
                    version.version,
                ),
            );
        }
    }
    records
}

#[tokio::test(flavor = "multi_thread")]
async fn new_and_existing_link_requests_share_provider_admission_before_io_or_intent_writes() {
    let h = Harness::new(false).await;
    let parent = h.login().await;
    let account = h.account_id("alice-id").await;
    let target = target(&h).await;
    let existing = request(
        &h,
        &parent,
        own_source(&h, &parent).await,
        target.connection,
    )
    .await;
    let source = h.initial_connection().await;
    // Model another already-approved account method without creating its proof
    // fence. Exhaustion must refuse before either discovery or first fence write.
    let outcome = h
        .server
        .cells()
        .unwrap()
        .command::<identities::OperatorSetBinding>(
            Address::Directory,
            crate::app::mutation_identity().unwrap(),
            identities::OperatorChange {
                actor: account,
                connection_version: source.draft_version,
                account,
                identity: identities::Identity {
                    connection: source.connection,
                    identity: IdentityKey {
                        issuer: h.provider.issuer.clone(),
                        subject: "existing-account-method-without-action-proof".into(),
                    },
                },
                expected_version: 0,
                active: true,
                reason: "Model an existing approved source to verify bounded provider admission"
                    .into(),
            },
        )
        .await
        .unwrap()
        .output;
    let identities::Outcome::Applied(binding) = outcome else {
        panic!("fixture binding failed")
    };
    let fresh = dto::LinkRequest {
        request_id: Uuid::now_v7(),
        source_binding: binding.id,
        target_connection: target.connection,
    };
    let auth = h.server.auth.as_ref().unwrap();
    let before = durable_intents(auth).await;
    let calls = provider_calls(&h);
    let permits = auth.admission.try_acquire_many(8).unwrap();
    for input in [&fresh, &existing.request] {
        let response = post(&h, &parent, "/api/account/identities", json!(input)).await;
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(!response.headers().contains_key(header::SET_COOKIE));
        assert_eq!(
            response.json::<Value>().await.unwrap()["error"]["code"],
            "sign_in_busy"
        );
        assert_eq!(provider_calls(&h), calls);
        assert_eq!(durable_intents(auth).await, before);
    }
    let fresh_state =
        OAuthState::for_locator(storage::locator(auth, account, fresh.request_id).unwrap());
    assert!(
        storage::read(auth, fresh_state.key())
            .await
            .unwrap()
            .is_none()
    );
    drop(permits);
    for input in [&fresh, &existing.request] {
        let response = post(&h, &parent, "/api/account/identities", json!(input)).await;
        assert_eq!(response.status(), StatusCode::OK);
    }
    let after = provider_calls(&h);
    assert!(after.0 > calls.0);
    assert!(after.1 > calls.1);
    assert_eq!(after.2, calls.2);
    assert_ne!(durable_intents(auth).await, before);
    h.close().await;
}
