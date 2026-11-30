use crate::{
    auth::IdentityContext,
    cells::{
        Address,
        directory::{connections::platform::lifecycle::GetRuntime, identities::GetBinding},
    },
    server::Server,
};
use axum::http::StatusCode;
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone, Copy, Debug)]
pub(crate) enum Change {
    Connection,
    Binding,
}

pub(crate) async fn retire(
    server: &Arc<Server>,
    actor: Uuid,
    context: &IdentityContext,
    change: Change,
) {
    let cells = server.cells().unwrap();
    match change {
        Change::Connection => {
            let connection = context.connection.connection;
            let runtime = cells
                .query::<GetRuntime>(Address::Directory, None, connection)
                .await
                .unwrap()
                .output
                .unwrap();
            let base = format!("/internal/directory/platform-connections/{connection}");
            let (status, state) = super::management::request(
                server,
                "GET",
                &format!("{base}/lifecycle"),
                json!(null),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            let (status,stopped)=super::management::request(server,"POST",&format!("{base}/disable"),json!({"actor":actor,"expected_version":state["version"],"reason":"Disable captured credential source"})).await;
            assert_eq!(status, StatusCode::OK);
            assert!(
                cells
                    .query::<GetRuntime>(Address::Directory, None, connection)
                    .await
                    .unwrap()
                    .output
                    .is_none()
            );
            let (status,resumed)=super::management::request(server,"POST",&format!("{base}/activate"),json!({"actor":actor,"expected_version":stopped["version"],"test":runtime.test,"reason":"Reactivate the previously earned protocol test"})).await;
            assert_eq!(status, StatusCode::OK);
            assert!(resumed["generation"].as_u64().unwrap() > runtime.generation);
        }
        Change::Binding => {
            let mut current = cells
                .query::<GetBinding>(Address::Directory, None, context.binding.id)
                .await
                .unwrap()
                .output
                .unwrap();
            let original = current.incarnation;
            for active in [false, true] {
                let (status,changed)=super::management::request(server,"POST","/internal/directory/identity-bindings",json!({
                    "actor":actor,"connection_version":context.connection.draft_version,"account":current.account,"identity":current.identity,
                    "expected_version":current.version,"active":active,"reason":"Revoke then reapprove the fixed external identity"
                })).await;
                assert_eq!(status, StatusCode::OK);
                current = serde_json::from_value(changed).unwrap();
            }
            assert!(current.incarnation > original);
        }
    }
}

pub(crate) async fn independent_connection(
    h: &super::Harness,
    account: Uuid,
    identity: &crate::auth::Identity,
) -> Uuid {
    let initial = h.initial_connection().await;
    let snapshot = h
        .configure_connection(super::distinct_application(initial.evidence.client))
        .await;
    assert_eq!(snapshot.evidence.client.issuer(), identity.issuer);
    // This is an explicit private-operator binding. Protocol evidence was earned
    // above through the public browser callback; no public linking is claimed.
    let (status,binding)=super::management::request(&h.server,"POST","/internal/directory/identity-bindings",json!({
        "actor":account,"connection_version":snapshot.draft_version,"account":account,
        "identity":{"connection":snapshot.connection,"identity":{"issuer":identity.issuer,"subject":identity.subject}},
        "expected_version":0,"active":true,"reason":"Bind an independently tested connection to the existing fixture account"
    })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(binding["account"], json!(account));
    snapshot.connection
}
