use super::choices::{AuthChoice, AuthChoices};
use crate::{
    AuthProvider,
    auth::{AuthError, connections::ClientConfig},
    cells::{
        Address,
        directory::connections::platform::lifecycle::{ListRuntime, RuntimeQuery},
    },
    server::Server,
};
use axum::{
    Json,
    extract::{Query, State},
};
use std::sync::Arc;

pub(crate) async fn choices(
    State(server): State<Arc<Server>>,
    Query(query): Query<RuntimeQuery>,
) -> Result<Json<AuthChoices>, AuthError> {
    let auth = server.auth.as_ref().ok_or(AuthError::Disabled)?;
    let _permit = auth.admission.try_acquire().map_err(|_| AuthError::Busy)?;
    if query.after.is_some_and(|id| id.is_nil()) {
        return Err(AuthError::Invalid);
    }
    let cells = server.cells().ok_or(crate::cells::Error::Unavailable)?;
    let page = cells
        .query::<ListRuntime>(Address::Directory, None, query)
        .await?
        .output;
    let items = page
        .items
        .into_iter()
        .map(|item| {
            let snapshot = item.snapshot;
            let protocol = match snapshot.evidence.client {
                ClientConfig::Oidc { .. } => AuthProvider::Oidc,
                ClientConfig::GitHub { .. } => AuthProvider::GitHub,
            };
            let can_sign_up = snapshot.evidence.capabilities.can_sign_up();
            AuthChoice {
                id: snapshot.connection,
                name: item.name,
                protocol,
                can_sign_up,
            }
        })
        .collect();
    // Choices are display data. The login/callback paths must revalidate the
    // active snapshot before provider effects; this page never grants a session.
    Ok(Json(AuthChoices {
        items,
        next: page.next,
    }))
}
