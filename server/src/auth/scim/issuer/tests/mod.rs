use super::*;
mod deletion;
mod deletion_capacity;
mod group_sync;
mod provider;
mod status;

use crate::auth::scim::{ROOT, USER};
use crate::tests::http::{Harness, TEST_SCIM_TOKEN};
use axum::http::header;
use reqwest::Method;
use serde_json::{Value, json};

#[tokio::test(flavor = "multi_thread")]
async fn only_a_disabled_endpoint_with_no_directory_or_legacy_state_polls_slowly() {
    use crate::auth::scim::reconcile_pending;
    use std::time::Duration;

    let h = Harness::new(false).await;
    let auth = h.server.auth.as_ref().unwrap();
    let retry = Duration::from_secs(1);
    assert_eq!(reconcile_pending(&h.server).await, Duration::from_secs(10));
    let (mut state, token) = auth.scim_snapshot().await.unwrap();
    let legacy = auth.scim_path("groups");
    auth.state
        .store
        .create_strict(&legacy, Bytes::from_static(b"{}"))
        .await
        .unwrap();
    assert_eq!(reconcile_pending(&h.server).await, retry);
    assert!(auth.save_scim_snapshot(&mut state, token).await.unwrap());
    assert_eq!(reconcile_pending(&h.server).await, retry);
    h.close().await;

    let h = Harness::scim().await;
    assert_eq!(reconcile_pending(&h.server).await, retry);
    h.close().await;
}

async fn scim(h: &Harness, method: Method, path: &str, value: Value) -> reqwest::Response {
    h.http
        .request(method, format!("{}{ROOT}{path}", h.origin))
        .bearer_auth(TEST_SCIM_TOKEN)
        .header(header::CONTENT_TYPE, "application/scim+json")
        .json(&value)
        .send()
        .await
        .unwrap()
}

async fn user(h: &Harness, subject: &str) -> Uuid {
    let response: Value = scim(
        h,
        Method::POST,
        "/Users",
        json!({
            "schemas":[USER],"externalId":subject,"userName":format!("{subject}@example.test"),
        }),
    )
    .await
    .error_for_status()
    .unwrap()
    .json()
    .await
    .unwrap();
    Uuid::parse_str(response["id"].as_str().unwrap()).unwrap()
}

mod transitions;

#[test]
fn linked_rosters_reserve_their_future_negative_work_before_admission() {
    let issuer = "https://identity.example";
    let users: BTreeMap<_, _> = (0..1000)
        .map(|n| {
            let id = Uuid::from_u128(n + 1);
            (
                id,
                UserState {
                    resource: User {
                        id,
                        external_id: format!("{n:04}{}", "s".repeat(1020)),
                        profile: crate::auth::scim::Profile::new(format!("user-{n}@example.test")),
                        version: 1,
                        created: "2026-12-02T00:00:00Z".into(),
                        updated: "2026-12-02T00:00:00Z".into(),
                        deleted: false,
                    },
                    actor: Some(id),
                    fence: Some(ManagedProof::Exact {
                        id,
                        version: 1,
                        active: true,
                        account_revision: 1,
                    }),
                    work: None,
                    negative: None,
                    deletion: None,
                },
            )
        })
        .collect();
    let groups = (0..8)
        .map(|_| {
            let id = Uuid::now_v7();
            let binding = Binding {
                group: id,
                generation: Uuid::now_v7(),
                revision: 1,
                name: "Managed".into(),
                enrollment: crate::cells::organization::membership::Enrollment::EnrollMembers,
            };
            (
                id,
                GroupState {
                    resource: Group {
                        id,
                        external_id: None,
                        name: "Managed".into(),
                        members: users.keys().copied().collect(),
                        revision: 1,
                        created: "2026-12-02T00:00:00Z".into(),
                        updated: "2026-12-02T00:00:00Z".into(),
                        deleted: false,
                    },
                    revision: 1,
                    applied: 1,
                    links: vec![LinkState {
                        organization: Uuid::now_v7(),
                        team: Uuid::now_v7(),
                        current: Some(binding),
                        intent: None,
                    }],
                    work: None,
                    demand: None,
                },
            )
        })
        .collect();
    let snapshot = Snapshot {
        format: 2,
        issuer: issuer.into(),
        revision: 1,
        phase: Phase::Ready,
        users,
        groups,
        scheduler: Scheduler::default(),
        evidence: None,
    };
    assert!(snapshot.validate(issuer).is_ok());
    assert!(serde_json::to_vec(&snapshot.users).unwrap().len() < SECTION_BYTES);
    assert!(serde_json::to_vec(&snapshot.groups).unwrap().len() < SECTION_BYTES);
    assert!(
        matches!(snapshot.reserve(), Err(Error(status, _, _, _)) if status == axum::http::StatusCode::INSUFFICIENT_STORAGE)
    );
}
