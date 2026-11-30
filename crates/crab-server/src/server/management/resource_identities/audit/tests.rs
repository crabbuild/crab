use super::*;
use crate::{
    auth::AccountAuthority,
    catalog::{AccessUpdate, AccountActor, MembershipActor},
    tests::http::{Harness, management::request},
};
use axum::http::StatusCode;
use bytes::Bytes;
use crab_storage::ETag;
use object_store::path::Path;
use serde_json::{Value, json};

const AUDIT: &str = "/internal/identities/catalog-audit";
const CERTIFICATE: &str = "/internal/identities/catalog-audit/certificate";
const RESOURCES: &str = "/internal/identities/resources/certificate";

async fn call(h: &Harness, method: &str, path: &str, input: Value) -> Value {
    let (status, body) = request(&h.server, method, path, input).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}
fn binding(h: &Harness) -> String {
    identity_source::configured(&h.server, "crab catalog audit original client v1")
        .unwrap()
        .fingerprint()
        .into()
}
async fn lookup(h: &Harness, identity: &MembershipActor) -> Option<Uuid> {
    h.server
        .cells()
        .unwrap()
        .query::<LookupAccounts>(
            Address::Directory,
            None,
            vec![IdentityKey {
                issuer: identity.issuer.clone(),
                subject: identity.subject.clone(),
            }],
        )
        .await
        .unwrap()
        .output[0]
}
struct Captured {
    entry: native::Entry,
    path: Path,
    bytes: (Bytes, ETag),
    companion: Path,
    companion_bytes: (Bytes, ETag),
}
async fn capture(h: &Harness, actor: AccountActor) -> Captured {
    let catalog = h.server.catalog().unwrap();
    let (document, _) = catalog.load().await.unwrap();
    let mut members = document.repositories[0].members.clone();
    let bob = h.account_id("bob-id").await;
    let member = members
        .iter_mut()
        .find(|member| member.account == bob)
        .unwrap();
    member.access = if member.access == crate::RepositoryAccess::Write {
        crate::RepositoryAccess::Read
    } else {
        crate::RepositoryAccess::Write
    };
    catalog
        .replace_access(
            "team",
            "private",
            AccessUpdate {
                expected_revision: document.version,
                members,
                groups: document.repositories[0].groups.clone(),
            },
            actor.clone(),
            true,
        )
        .await
        .unwrap();
    catalog.flush_membership_audit().await.unwrap();
    let (document, _) = catalog.load().await.unwrap();
    let path = catalog
        .root()
        .path(document.membership_audit_head.as_ref().unwrap());
    let bytes = catalog
        .root()
        .store
        .get_with_etag_bounded(&path, 1024 * 1024)
        .await
        .unwrap();
    let page = catalog
        .inspect_audit_preparation(native::Query::default(), &h.server.cancellation)
        .await
        .unwrap();
    let entry = page
        .entries
        .into_iter()
        .find(|entry| entry.event_digest == blake3::hash(&bytes.0).to_hex().as_str())
        .unwrap();
    assert_eq!(entry.identity, actor.identity);
    assert_eq!(entry.authority, Some(actor.authority));
    let companion = catalog
        .root()
        .path(&catalog.audit_authority_path(&catalog.audit_source().unwrap(), entry.position));
    let companion_bytes = catalog
        .root()
        .store
        .get_with_etag_bounded(&companion, 8 * 1024)
        .await
        .unwrap();
    Captured {
        entry,
        path,
        bytes,
        companion,
        companion_bytes,
    }
}
async fn restart(h: &Harness, operator: Uuid) -> native::State {
    let old = call(h, "GET", RESOURCES, Value::Null).await;
    call(h, "PUT", RESOURCES, json!({"expected_source":resources::source(&h.server).unwrap(),"expected_revision":old["revision"],"actor":operator,"reason":"Review retained catalog audit authority","writers_drained":true,"action":"restart"})).await;
    let old = call(h, "GET", AUDIT, Value::Null).await;
    let catalog = h.server.catalog().unwrap();
    serde_json::from_value(call(h,"POST",CERTIFICATE,json!({"source":catalog.audit_source().unwrap(),"client_binding":binding(h),"expected_revision":old["revision"],"actor":operator,"reason":"Review retained catalog audit authority","writers_drained":true,"action":"restart"})).await).unwrap()
}
async fn prepare_input(
    h: &Harness,
    operator: Uuid,
    state: &native::State,
    position: crate::catalog::audit::Position,
    authority: AccountAuthority,
) -> native::Input {
    let inspection = call(
        h,
        "POST",
        AUDIT,
        serde_json::to_value(state.query().unwrap()).unwrap(),
    )
    .await;
    assert_eq!(inspection["client_binding"], binding(h));
    let frame: native::Frame = serde_json::from_value(inspection["frame"].clone()).unwrap();
    let entry = frame
        .entries
        .iter()
        .find(|entry| entry.position == position)
        .unwrap();
    native::Input {
        source: frame.source,
        client_binding: binding(h),
        expected_revision: state.revision,
        query: frame.query,
        expected_digest: frame.digest,
        actor: operator,
        reason: "Preserve exact recorded audit authority".into(),
        writers_drained: true,
        mappings: vec![native::Mapping {
            position,
            event_digest: entry.event_digest.clone(),
            authority,
        }],
    }
}
async fn original_unchanged(h: &Harness, captured: &Captured) {
    let catalog = h.server.catalog().unwrap();
    assert_eq!(
        catalog
            .root()
            .store
            .get_with_etag_bounded(&captured.path, 1024 * 1024)
            .await
            .unwrap(),
        captured.bytes
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn verified_canonical_audit_authority_does_not_retarget_through_recorded_origin() {
    let h = Harness::new(false).await;
    let alice = h.account_id("alice-id").await;
    let bob = h.account_id("bob-id").await;
    let actor = AccountActor {
        authority: AccountAuthority::Account { account: bob },
        identity: MembershipActor {
            issuer: h.provider.issuer.clone(),
            subject: "alice-id".into(),
        },
    };
    let captured = capture(&h, actor.clone()).await;
    assert_eq!(lookup(&h, &actor.identity).await, Some(alice));
    let state = restart(&h, alice).await;
    let input = prepare_input(&h, alice, &state, captured.entry.position, actor.authority).await;
    let next: native::State =
        serde_json::from_value(call(&h, "PUT", AUDIT, serde_json::to_value(&input).unwrap()).await)
            .unwrap();
    assert_eq!(
        call(&h, "PUT", AUDIT, serde_json::to_value(&input).unwrap()).await,
        serde_json::to_value(&next).unwrap()
    );
    let mut changed = prepare_input(
        &h,
        alice,
        &next,
        captured.entry.position,
        AccountAuthority::Account { account: alice },
    )
    .await;
    changed.expected_revision = next.revision;
    assert_eq!(
        request(
            &h.server,
            "PUT",
            AUDIT,
            serde_json::to_value(changed).unwrap()
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(&h, "GET", AUDIT, Value::Null).await,
        serde_json::to_value(next).unwrap()
    );
    let catalog = h.server.catalog().unwrap();
    assert_eq!(
        catalog
            .root()
            .store
            .get_with_etag_bounded(&captured.companion, 8 * 1024)
            .await
            .unwrap(),
        captured.companion_bytes
    );
    original_unchanged(&h, &captured).await;
    assert_eq!(lookup(&h, &actor.identity).await, Some(alice));
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unbound_foreign_audit_provenance_is_refused_without_enrollment_or_source_changes() {
    let h = Harness::new(false).await;
    let alice = h.account_id("alice-id").await;
    let bob = h.account_id("bob-id").await;
    let actor = AccountActor {
        authority: AccountAuthority::Account { account: bob },
        identity: MembershipActor {
            issuer: "https://other.example".into(),
            subject: "retained-other-provider".into(),
        },
    };
    let captured = capture(&h, actor.clone()).await;
    let state = restart(&h, alice).await;
    let catalog = h.server.catalog().unwrap();
    catalog
        .root()
        .store
        .delete(&captured.companion)
        .await
        .unwrap();
    assert_eq!(lookup(&h, &actor.identity).await, None);
    let input = prepare_input(&h, alice, &state, captured.entry.position, actor.authority).await;
    assert_eq!(
        request(
            &h.server,
            "PUT",
            AUDIT,
            serde_json::to_value(input).unwrap()
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(&h, "GET", AUDIT, Value::Null).await,
        serde_json::to_value(state).unwrap()
    );
    assert!(matches!(
        catalog
            .root()
            .store
            .get_with_etag_bounded(&captured.companion, 8 * 1024)
            .await,
        Err(crab_storage::StorageError::NotFound { .. })
    ));
    original_unchanged(&h, &captured).await;
    assert_eq!(lookup(&h, &actor.identity).await, None);
    assert!(!h.server.preparation.ready());
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn tagged_local_cli_audits_prepare_under_oidc_without_enrolling_a_local_account() {
    let h = Harness::new(false).await;
    let alice = h.account_id("alice-id").await;
    assert!(h.server.auth.is_some());
    let actor = AccountActor::local();
    let captured = capture(&h, actor.clone()).await;
    let state = restart(&h, alice).await;
    let catalog = h.server.catalog().unwrap();
    catalog
        .root()
        .store
        .delete(&captured.companion)
        .await
        .unwrap();
    assert_eq!(lookup(&h, &actor.identity).await, None);
    let input = prepare_input(
        &h,
        alice,
        &state,
        captured.entry.position,
        AccountAuthority::Local,
    )
    .await;
    let mut state: native::State =
        serde_json::from_value(call(&h, "PUT", AUDIT, serde_json::to_value(input).unwrap()).await)
            .unwrap();
    for _ in 0..24 {
        if state.ready() {
            break;
        }
        let input = json!({"source":state.source,"client_binding":binding(&h),"expected_revision":state.revision,"actor":alice,"reason":"Verify every retained catalog audit frame","writers_drained":true,"action":"advance"});
        let next = call(&h, "POST", CERTIFICATE, input.clone()).await;
        assert_eq!(call(&h, "POST", CERTIFICATE, input).await, next);
        state = serde_json::from_value(next).unwrap();
    }
    assert!(state.ready());
    original_unchanged(&h, &captured).await;
    assert_eq!(
        catalog
            .root()
            .store
            .get_with_etag_bounded(&captured.companion, 8 * 1024)
            .await
            .unwrap()
            .0,
        captured.companion_bytes.0
    );
    assert_eq!(lookup(&h, &actor.identity).await, None);
    let mut resources = call(&h, "GET", RESOURCES, Value::Null).await;
    for _ in 0..4 {
        if resources["phase"]["state"] == "complete" {
            break;
        }
        resources = call(&h,"PUT",RESOURCES,json!({"expected_source":resources::source(&h.server).unwrap(),"expected_revision":resources["revision"],"actor":alice,"reason":"Qualify every current identity domain","writers_drained":true,"action":"advance"})).await;
    }
    assert_eq!(resources["phase"]["state"], "complete");
    assert!(h.server.preparation.ready());
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn resource_verification_refuses_a_changed_audit_certificate_without_replacing_its_checkpoint()
 {
    let h = Harness::new(false).await;
    let operator = h.account_id("alice-id").await;
    let source = resources::source(&h.server).unwrap();
    let reason = "Pin the independently verified audit preparation";
    let old = call(&h, "GET", RESOURCES, Value::Null).await;
    let mut checkpoint = call(&h,"PUT",RESOURCES,json!({"expected_source":source,"expected_revision":old["revision"],"actor":operator,"reason":reason,"writers_drained":true,"action":"restart"})).await;
    checkpoint = call(&h,"PUT",RESOURCES,json!({"expected_source":source,"expected_revision":checkpoint["revision"],"actor":operator,"reason":reason,"writers_drained":true,"action":"advance"})).await;
    assert_eq!(checkpoint["phase"]["state"], "verifying");
    let old_audit = call(&h, "GET", AUDIT, Value::Null).await;
    let physical_source = h.server.catalog().unwrap().audit_source().unwrap();
    let mut audit: native::State = serde_json::from_value(call(&h,"POST",CERTIFICATE,json!({"source":physical_source,"client_binding":binding(&h),"expected_revision":old_audit["revision"],"actor":operator,"reason":reason,"writers_drained":true,"action":"restart"})).await).unwrap();
    for _ in 0..24 {
        if audit.ready() {
            break;
        }
        audit = serde_json::from_value(call(&h,"POST",CERTIFICATE,json!({"source":physical_source,"client_binding":binding(&h),"expected_revision":audit.revision,"actor":operator,"reason":reason,"writers_drained":true,"action":"advance"})).await).unwrap();
    }
    assert!(audit.ready());
    assert_ne!(json!(audit.digest().unwrap()), checkpoint["audit"]);
    assert_eq!(request(&h.server,"PUT",RESOURCES,json!({"expected_source":source,"expected_revision":checkpoint["revision"],"actor":operator,"reason":reason,"writers_drained":true,"action":"advance"})).await.0,StatusCode::CONFLICT);
    assert_eq!(call(&h, "GET", RESOURCES, Value::Null).await, checkpoint);
    assert!(!h.server.preparation.ready());
    h.close().await;
}
