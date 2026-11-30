mod callback;
pub(in crate::auth) mod context;
pub(crate) mod dto;
mod requests;
mod storage;
pub(in crate::auth) mod validation;
use super::{AuthError, IdentitySource, Principal, account_credentials::manager};
use crate::{
    AuthProvider,
    cells::{
        Address,
        directory::{
            connections::{
                Owner,
                platform::{self, lifecycle},
            },
            identities,
        },
    },
    server::Server,
};
use axum::{
    Extension, Json, Router,
    extract::{Query, State},
    routing::get,
};
pub(in crate::auth) use callback::finish_callback;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    after: Option<Uuid>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct IdentityConnection {
    pub id: Uuid,
    pub name: String,
    pub protocol: AuthProvider,
    pub active: bool,
}
#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct AccountIdentity {
    pub id: Uuid,
    pub connection: IdentityConnection,
    pub active: bool,
    pub current: bool,
    pub version: u64,
    pub incarnation: u64,
}
#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct AccountIdentities {
    pub items: Vec<AccountIdentity>,
    pub next: Option<Uuid>,
}

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/api/account/identities", get(list).post(requests::begin))
        .route(
            "/api/account/identities/requests/{request}",
            get(requests::status).post(requests::resume),
        )
        .layer(axum::extract::DefaultBodyLimit::max(2048))
}

async fn list(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Query(query): Query<ListQuery>,
) -> Result<Json<AccountIdentities>, AuthError> {
    if query.after.is_some_and(|id| id.is_nil()) {
        return Err(AuthError::Invalid);
    }
    let (auth, issuer) = manager(&server, &principal).await?;
    let session = principal.user_session().ok_or(AuthError::Invalid)?;
    let cells = server.cells().ok_or(crate::cells::Error::Unavailable)?;
    let progress = cells
        .query::<identities::preparation::Status>(Address::Directory, None, ())
        .await?
        .output
        .ok_or(AuthError::PreparationRequired)?;
    auth.state.original_namespace(&progress).await?;
    let page = cells
        .query::<identities::ListAccountBindings>(
            Address::Directory,
            None,
            identities::AccountQuery {
                account: issuer.account(),
                after: query.after,
            },
        )
        .await?
        .output;
    let mut items = Vec::new();
    for binding in page.items {
        // Tenant identities require their own visibility/enrollment policy.
        // Keep the cursor over scanned records, even when this page is empty.
        if binding.owner != Owner::Platform {
            continue;
        }
        let (draft, runtime) = tokio::try_join!(
            cells.query::<platform::GetDraft>(
                Address::Directory,
                None,
                binding.identity.connection
            ),
            cells.query::<lifecycle::GetRuntime>(
                Address::Directory,
                None,
                binding.identity.connection
            )
        )?;
        let draft = draft.output.ok_or(crate::cells::Error::Invalid(
            "Platform identity has no connection draft",
        ))?;
        // A fixed reservation needs both its current connection and qualified
        // provisioning policy; runtime activation alone cannot make it usable.
        let active = match runtime.output.as_ref() {
            Some(runtime)
                if binding.active
                    && runtime.owner == Owner::Platform
                    && runtime.evidence.client.issuer() == binding.identity.identity.issuer =>
            {
                let source = IdentitySource::for_connection(runtime, &progress)?;
                match context::provisioning(&auth.state, &source, &binding.identity).await {
                    Ok(_) => true,
                    Err(AuthError::Suspended) => false,
                    Err(error) => return Err(error),
                }
            }
            _ => false,
        };
        let client = runtime
            .output
            .as_ref()
            .map_or(&draft.client, |runtime| &runtime.evidence.client);
        let protocol = match client {
            super::connections::ClientConfig::Oidc { .. } => AuthProvider::Oidc,
            super::connections::ClientConfig::GitHub { .. } => AuthProvider::GitHub,
        };
        items.push(AccountIdentity {
            id: binding.id,
            connection: IdentityConnection {
                id: draft.id,
                name: draft.name,
                protocol,
                active,
            },
            active: binding.active,
            current: binding.id == session.context.identity.binding.id,
            version: binding.version,
            incarnation: binding.incarnation,
        });
    }
    Ok(Json(AccountIdentities {
        items,
        next: page.next,
    }))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod flow_tests;

#[cfg(test)]
mod browser_tests;
