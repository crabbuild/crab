use super::fixture::{Fixture, Handoff};
use crate::{
    auth::{
        AuthError, Authentication, FlowPhase, FlowPurpose, OAuthState, StoredFlow,
        state::flows::{FLOW_BYTES, FLOW_KIND},
        tenant_sso::flow::{self, Progress},
    },
    cells::{
        Address, Error as CellError, MutationIdentity,
        tenant::{self, sso::authorizations::AuthorizeSessionInput},
    },
};
use axum::http::StatusCode;
use reqwest::Method;
use serde_json::json;
use std::{sync::atomic::Ordering, time::Duration};
use uuid::Uuid;

async fn checkpoint(auth: &Authentication, handoff: &Handoff) -> StoredFlow {
    let destination = url::Url::parse(&handoff.authorization).unwrap();
    let state = destination
        .query_pairs()
        .find(|(name, _)| name == "state")
        .unwrap()
        .1
        .into_owned();
    let state = OAuthState::parse(&state).unwrap();
    let body = auth
        .state
        .store
        .get_with_etag_bounded(&auth.state.path(FLOW_KIND, &state.key()), FLOW_BYTES)
        .await
        .unwrap()
        .0;
    serde_json::from_slice(&body).unwrap()
}

fn committing(record: &StoredFlow) -> (MutationIdentity, &AuthorizeSessionInput) {
    assert!(record.phase == FlowPhase::SsoCommitting);
    let FlowPurpose::TenantSso(context) = &record.purpose else {
        panic!("The actual Tenant callback must persist its own flow purpose")
    };
    let Progress::Committing { mutation, input } = &context.progress else {
        panic!("The accepted provider result must precede every native attempt")
    };
    (*mutation, input.as_ref())
}

fn unchanged_intent(before: &StoredFlow, after: &StoredFlow) {
    let (original, input) = committing(before);
    let (renewed, resumed) = committing(after);
    assert!(input == resumed);
    assert!(before.provider == after.provider);
    assert!(before.state == after.state);
    assert!(before.nonce == after.nonce && before.verifier == after.verifier);
    assert_eq!(before.expires_at, after.expires_at);
    assert_ne!(original.request_id, renewed.request_id);
    assert!(renewed.issued_at_ms >= original.expires_at_ms);
    assert!(renewed.expires_at_ms > renewed.issued_at_ms);
}

async fn tenant_revision(f: &Fixture) -> u64 {
    f.h.server
        .cells()
        .unwrap()
        .query::<tenant::Get>(
            Address::Tenant(f.tenant),
            None,
            tenant::Caller { actor: f.alice },
        )
        .await
        .unwrap()
        .output
        .unwrap()
        .revision
}

#[tokio::test(flavor = "multi_thread")]
async fn expired_transport_leases_renew_only_the_envelope_for_both_unapplied_and_uncertain_committed_sso()
 {
    let f = Fixture::new().await;
    let auth = f.h.server.auth.as_ref().unwrap();
    // Separate real Platform sessions keep the two native parent pointers
    // independent while both accepted proofs wait through one actual expiry.
    let other_parent = f.h.login().await;
    let first = f.start(&f.parent, f.binding, Uuid::now_v7()).await;
    auth.tenant_sso_commit_fault.store(1, Ordering::SeqCst);
    assert_eq!(
        f.finish(&f.parent, &first, "alice-id").await.status(),
        StatusCode::SEE_OTHER
    );
    let first_saved = checkpoint(auth, &first).await;
    let (first_mutation, first_input) = committing(&first_saved);
    assert!(f.native_result(f.alice, first.request).await.is_none());

    let second = f.start(&other_parent, f.binding, Uuid::now_v7()).await;
    auth.tenant_sso_commit_fault.store(2, Ordering::SeqCst);
    assert_eq!(
        f.finish(&other_parent, &second, "alice-id").await.status(),
        StatusCode::SEE_OTHER
    );
    let second_saved = checkpoint(auth, &second).await;
    let (second_mutation, second_input) = committing(&second_saved);
    let original_result = f.native_result(f.alice, second.request).await.unwrap();
    assert_eq!(original_result.id, second_input.candidate.authorization);
    let revision = tenant_revision(&f).await;
    let requests = f.provider_requests();

    let deadline = first_mutation
        .expires_at_ms
        .max(second_mutation.expires_at_ms);
    tokio::time::timeout(Duration::from_secs(90), async {
        loop {
            let now = crate::cells::unix_now_ms().unwrap();
            if now > deadline {
                break;
            }
            let remaining = u64::try_from(deadline - now).unwrap();
            tokio::time::sleep(Duration::from_millis(remaining.min(1000) + 1)).await;
        }
    })
    .await
    .unwrap();

    // Stop the new native attempt after its renewed envelope is durably saved.
    // The old accepted facts may not be replaced by a new exchange or capture.
    auth.tenant_sso_commit_fault.store(1, Ordering::SeqCst);
    let response =
        f.h.write(
            Method::POST,
            &format!("{}/requests/{}", f.root(), first.request),
            &f.parent,
            json!(null),
        )
        .await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(auth.tenant_sso_commit_fault.load(Ordering::SeqCst), 0);
    unchanged_intent(&first_saved, &checkpoint(auth, &first).await);
    assert!(f.native_result(f.alice, first.request).await.is_none());

    // A fresh Authentication instance recovers the second persisted record,
    // including its uncertain-but-already-committed native domain receipt.
    let reopened = auth
        .replica(
            f.h.server.catalog.as_ref().unwrap().root(),
            f.h.server.cells().unwrap(),
        )
        .await
        .unwrap();
    let parent = f.parent(&other_parent).await;
    reopened.tenant_sso_commit_fault.store(1, Ordering::SeqCst);
    assert!(matches!(
        flow::resume(&reopened, &parent, f.tenant, second.request).await,
        Err(AuthError::NativeAuthority(CellError::Unavailable))
    ));
    unchanged_intent(&second_saved, &checkpoint(&reopened, &second).await);
    assert!(f.native_result(f.alice, second.request).await.as_ref() == Some(&original_result));
    assert_eq!(tenant_revision(&f).await, revision);
    assert_eq!(f.provider_requests(), requests);

    for (parent, handoff) in [(&f.parent, &first), (&other_parent, &second)] {
        let response =
            f.h.write(
                Method::POST,
                &format!("{}/requests/{}", f.root(), handoff.request),
                parent,
                json!(null),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value = response.json().await.unwrap();
        assert_eq!(body["state"], "recorded");
        assert!(checkpoint(auth, handoff).await.phase == FlowPhase::SsoCompleted);
    }
    let result = f.native_result(f.alice, first.request).await.unwrap();
    assert_eq!(result.id, first_input.candidate.authorization);
    assert!(f.native_result(f.alice, second.request).await.as_ref() == Some(&original_result));
    assert_eq!(tenant_revision(&f).await, revision + 1);
    assert_eq!(f.provider_requests(), requests);
    let first_reference = f.current(&f.parent).await.unwrap();
    let second_reference = f.current(&other_parent).await.unwrap();
    assert!(f.checked(&f.parent, &first_reference).await);
    assert!(f.checked(&other_parent, &second_reference).await);
    assert!(!f.checked(&f.parent, &second_reference).await);
    f.h.close().await;
}
