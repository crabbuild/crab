use super::fixture::Fixture;
use crate::cells::{
    Address,
    tenant::{Action, AuditQuery, ListAudit},
};
use axum::http::{StatusCode, header};
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

#[tokio::test(flavor = "multi_thread")]
async fn maximum_unicode_revocation_reason_accepts_utf8_and_escaped_retry_without_duplicate_effects()
 {
    let f = Fixture::new().await;
    let flow = f.start(&f.parent, f.binding, Uuid::now_v7()).await;
    assert_eq!(
        f.finish(&f.parent, &flow, "alice-id").await.status(),
        StatusCode::SEE_OTHER
    );
    let reference = f.current(&f.parent).await.unwrap();
    let cells = f.h.server.cells().unwrap();
    let before = cells
        .query::<ListAudit>(
            Address::Tenant(f.tenant),
            None,
            AuditQuery {
                actor: f.alice,
                after: None,
            },
        )
        .await
        .unwrap()
        .output;
    assert!(before.next.is_none());
    let reason = "🦀".repeat(512);
    assert_eq!(reason.chars().count(), 512);
    let input = json!({"request_id":flow.request,"revocation_revision":1,"reason":reason});
    let raw = serde_json::to_string(&input).unwrap();
    let escaped = raw.replace('🦀', "\\ud83e\\udd80");
    assert!(raw.len() > 2 * 1024);
    assert!(escaped.len() > 6 * 1024 && escaped.len() < 8 * 1024);
    assert_eq!(serde_json::from_str::<Value>(&escaped).unwrap(), input);
    let session = f.h.json("/api/session", &f.parent).await;
    let path = format!(
        "{}{}/authorizations/{}/revoke",
        f.h.origin,
        f.root(),
        reference.authorization
    );
    let requests = f.provider_requests();
    let expected =
        json!({"authorization":reference.authorization,"revocation_revision":2,"revoked":true});
    let mut recorded = None;
    for body in [raw, escaped] {
        let response =
            f.h.http
                .post(&path)
                .header(header::COOKIE, &f.parent)
                .header(header::ORIGIN, &f.h.origin)
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-csrf-token", session["csrf"].as_str().unwrap())
                .body(body)
                .send()
                .await
                .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.json::<Value>().await.unwrap(), expected);
        let audit = cells
            .query::<ListAudit>(
                Address::Tenant(f.tenant),
                None,
                AuditQuery {
                    actor: f.alice,
                    after: None,
                },
            )
            .await
            .unwrap()
            .output;
        assert!(audit.next.is_none());
        assert_eq!(audit.items.len(), before.items.len() + 1);
        let event = audit.items.last().unwrap();
        assert_eq!(event.actor, f.alice);
        assert_eq!(
            event.action,
            Action::SsoAuthorizationRevoked {
                authorization: reference.authorization,
                reason: reason.clone(),
            }
        );
        if let Some(previous) = &recorded {
            assert_eq!(&audit.items, previous);
        } else {
            recorded = Some(audit.items);
        }
        let native = f.native_result(f.alice, flow.request).await.unwrap();
        assert_eq!(
            (native.id, native.revocation_revision, native.revoked),
            (reference.authorization, 2, true)
        );
        assert!(f.current(&f.parent).await.is_none());
    }
    let too_long =
        f.h.write(
            Method::POST,
            &format!(
                "{}/authorizations/{}/revoke",
                f.root(),
                reference.authorization
            ),
            &f.parent,
            json!({"request_id":flow.request,"revocation_revision":1,"reason":"🦀".repeat(513)}),
        )
        .await;
    assert_eq!(too_long.status(), StatusCode::BAD_REQUEST);
    let audit = cells
        .query::<ListAudit>(
            Address::Tenant(f.tenant),
            None,
            AuditQuery {
                actor: f.alice,
                after: None,
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(Some(audit.items), recorded);
    assert_eq!(f.provider_requests(), requests);
    assert_eq!(f.h.json("/api/session", &f.parent).await, session);
    f.h.close().await;
}
