use super::fixture::Fixture;
use crate::{
    auth::tenant_credentials::{self, storage},
    cells::{
        Address,
        tenant::{self, credentials::personal},
    },
};
use axum::http::StatusCode;
use reqwest::Method;
use serde_json::{Value, json};
use std::{sync::atomic::Ordering, time::Duration};
use uuid::Uuid;

async fn pending(f: &Fixture, request: Uuid) -> storage::Pending {
    storage::read(f.auth(), f.tenant.alice, f.tenant.tenant, request)
        .await
        .unwrap()
        .unwrap()
        .0
}
async fn revision(f: &Fixture) -> u64 {
    f.h.server
        .cells()
        .unwrap()
        .query::<tenant::Get>(
            Address::Tenant(f.tenant.tenant),
            None,
            tenant::Caller {
                actor: f.tenant.alice,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap()
        .revision
}

#[tokio::test(flavor = "multi_thread")]
async fn lost_replies_keep_one_exact_intent_and_recover_only_through_its_original_parent() {
    for fault in [1, 2] {
        let f = Fixture::new().await;
        let (credential, _) = f.pat(&f.parent).await;
        f.sso(&f.parent, f.tenant.binding, "alice-id").await;
        let input = f.input(credential);
        let request: Uuid = serde_json::from_value(input["request_id"].clone()).unwrap();
        let before = revision(&f).await;
        let exchanges = f.exchanges();
        f.auth()
            .tenant_credential_commit_fault
            .store(fault, Ordering::SeqCst);
        assert_eq!(
            f.h.write(
                Method::POST,
                &format!("{}/requests", f.root()),
                &f.parent,
                input.clone()
            )
            .await
            .status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        let saved = pending(&f, request).await;
        assert_eq!(
            saved.request(),
            serde_json::from_value(input.clone()).unwrap()
        );
        let other = f.h.login().await;
        let path = format!("{}/requests/{request}", f.root());
        assert_eq!(
            f.h.write(Method::POST, &path, &other, Value::Null)
                .await
                .status(),
            StatusCode::CONFLICT
        );
        let mut changed = input.clone();
        changed["reason"] = json!("Do not reinterpret a reserved approval");
        assert_eq!(
            f.h.write(
                Method::POST,
                &format!("{}/requests", f.root()),
                &f.parent,
                changed
            )
            .await
            .status(),
            StatusCode::CONFLICT
        );
        assert!(pending(&f, request).await == saved);
        let facts = f.facts(&other, request).await;
        assert_eq!(
            facts["state"],
            if fault == 1 { "committing" } else { "recorded" }
        );
        let response = f.h.write(Method::POST, &path, &f.parent, Value::Null).await;
        assert_eq!(response.status(), StatusCode::OK);
        let complete: Value = response.json().await.unwrap();
        assert_eq!(complete["state"], "recorded");
        let native = f.native_result(request).await.unwrap();
        assert_eq!(native.id, saved.input.candidate.authorization);
        assert_eq!(revision(&f).await, before + 1);
        assert_eq!(
            f.h.write(Method::POST, &path, &f.parent, Value::Null)
                .await
                .status(),
            StatusCode::OK
        );
        assert_eq!(revision(&f).await, before + 1);
        assert!(pending(&f, request).await.input == saved.input);
        assert_eq!(f.exchanges(), exchanges + 1); // only the independent Platform login
        f.h.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn retired_record_or_superseded_sso_cannot_be_rebased_into_a_pending_approval() {
    for retire_record in [false, true] {
        let f = Fixture::new().await;
        let (credential, _) = f.pat(&f.parent).await;
        f.sso(&f.parent, f.tenant.binding, "alice-id").await;
        let input = f.input(credential);
        let request: Uuid = serde_json::from_value(input["request_id"].clone()).unwrap();
        f.auth()
            .tenant_credential_commit_fault
            .store(1, Ordering::SeqCst);
        assert_eq!(
            f.h.write(
                Method::POST,
                &format!("{}/requests", f.root()),
                &f.parent,
                input
            )
            .await
            .status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        let saved = pending(&f, request).await;
        if retire_record {
            let crate::auth::PersonalCredential::PersonalToken { id } = credential else {
                unreachable!()
            };
            assert_eq!(
                f.h.write(
                    Method::DELETE,
                    &format!("/api/personal-access-tokens/{id}"),
                    &f.parent,
                    Value::Null
                )
                .await
                .status(),
                StatusCode::NO_CONTENT
            );
        } else {
            let replacement = f.sso(&f.parent, f.tenant.binding, "alice-id").await;
            assert_ne!(replacement, saved.input.candidate.sso.authorization);
        }
        let before = revision(&f).await;
        let exchanges = f.exchanges();
        let response =
            f.h.write(
                Method::POST,
                &format!("{}/requests/{request}", f.root()),
                &f.parent,
                Value::Null,
            )
            .await;
        assert!(matches!(
            response.status(),
            StatusCode::BAD_REQUEST | StatusCode::CONFLICT
        ));
        assert!(f.native_result(request).await.is_none());
        assert!(pending(&f, request).await == saved);
        assert_eq!(revision(&f).await, before);
        assert_eq!(f.exchanges(), exchanges);
        f.h.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn actual_transport_expiry_renews_only_the_envelope_for_unapplied_and_uncertain_committed_approvals()
 {
    let f = Fixture::new().await;
    let other = f.h.login().await;
    let mut captured = Vec::new();
    for (parent, fault) in [(&f.parent, 1), (&other, 2)] {
        let (credential, _) = f.pat(parent).await;
        f.sso(parent, f.tenant.binding, "alice-id").await;
        let input = f.input(credential);
        let request: Uuid = serde_json::from_value(input["request_id"].clone()).unwrap();
        f.auth()
            .tenant_credential_commit_fault
            .store(fault, Ordering::SeqCst);
        assert_eq!(
            f.h.write(
                Method::POST,
                &format!("{}/requests", f.root()),
                parent,
                input
            )
            .await
            .status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        captured.push((parent, request, pending(&f, request).await));
    }
    let before = revision(&f).await;
    let exchanges = f.exchanges();
    let deadline = captured
        .iter()
        .map(|(_, _, r)| r.mutation.expires_at_ms)
        .max()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(90), async {
        loop {
            let now = crate::cells::unix_now_ms().unwrap();
            if now > deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(
                u64::try_from(deadline - now).unwrap().min(1000) + 1,
            ))
            .await;
        }
    })
    .await
    .unwrap();
    let reopened = f
        .auth()
        .replica(
            f.h.server.catalog.as_ref().unwrap().root(),
            f.h.server.cells().unwrap(),
        )
        .await
        .unwrap();
    for (parent, request, saved) in &captured {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(axum::http::header::COOKIE, parent.parse().unwrap());
        let principal = reopened.principal(&headers).await.unwrap();
        let parent = crate::auth::tenant_sso::capture(&f.h.server, &principal, f.tenant.tenant)
            .await
            .unwrap();
        reopened
            .tenant_credential_commit_fault
            .store(1, Ordering::SeqCst);
        assert!(
            tenant_credentials::resume(&reopened, f.tenant.tenant, &parent, *request)
                .await
                .is_err()
        );
        let renewed = storage::read(&reopened, f.tenant.alice, f.tenant.tenant, *request)
            .await
            .unwrap()
            .unwrap()
            .0;
        assert!(saved.input == renewed.input);
        assert_ne!(saved.mutation.request_id, renewed.mutation.request_id);
        assert!(renewed.mutation.issued_at_ms >= saved.mutation.expires_at_ms);
    }
    assert_eq!(revision(&f).await, before);
    for (parent, request, saved) in captured {
        let response =
            f.h.write(
                Method::POST,
                &format!("{}/requests/{request}", f.root()),
                parent,
                Value::Null,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            f.native_result(request).await.unwrap().id,
            saved.input.candidate.authorization
        );
        assert!(pending(&f, request).await.input == saved.input);
    }
    assert_eq!(revision(&f).await, before + 1);
    assert_eq!(f.exchanges(), exchanges);
    let page =
        f.h.server
            .cells()
            .unwrap()
            .query::<personal::ListCredentialAuthorizations>(
                Address::Tenant(f.tenant.tenant),
                None,
                personal::ListQuery {
                    actor: f.tenant.alice,
                    account: f.tenant.alice,
                    after: None,
                },
            )
            .await
            .unwrap()
            .output;
    assert_eq!(page.items.len(), 2);
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_short_requested_approval_deadline_expires_pending_status_without_renewing_or_issuing() {
    let f = Fixture::new().await;
    let (credential, _) = f.pat(&f.parent).await;
    f.sso(&f.parent, f.tenant.binding, "alice-id").await;
    let mut input = f.input(credential);
    let expires_at = Fixture::now() + 5;
    input["expires_at"] = json!(expires_at);
    let request: Uuid = serde_json::from_value(input["request_id"].clone()).unwrap();
    f.auth()
        .tenant_credential_commit_fault
        .store(1, Ordering::SeqCst);
    assert_eq!(
        f.h.write(
            Method::POST,
            &format!("{}/requests", f.root()),
            &f.parent,
            input
        )
        .await
        .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    let saved = pending(&f, request).await;
    assert_eq!(saved.expires_at(), expires_at);
    assert_eq!(
        f.facts(&f.parent, request).await,
        json!({"state":"committing","expires_at":expires_at})
    );
    tokio::time::sleep(Duration::from_secs(
        expires_at.saturating_sub(Fixture::now()) + 1,
    ))
    .await;
    assert_eq!(
        f.facts(&f.parent, request).await,
        json!({"state":"expired"})
    );
    let before = revision(&f).await;
    let exchanges = f.exchanges();
    f.auth()
        .tenant_credential_commit_fault
        .store(1, Ordering::SeqCst);
    assert_eq!(
        f.h.write(
            Method::POST,
            &format!("{}/requests/{request}", f.root()),
            &f.parent,
            Value::Null
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        f.auth()
            .tenant_credential_commit_fault
            .load(Ordering::SeqCst),
        1
    );
    f.auth()
        .tenant_credential_commit_fault
        .store(0, Ordering::SeqCst);
    assert!(pending(&f, request).await == saved);
    assert!(f.native_result(request).await.is_none());
    assert_eq!(revision(&f).await, before);
    assert_eq!(f.exchanges(), exchanges);
    f.h.close().await;
}
