#![expect(
    clippy::result_large_err,
    reason = "handlers and their helpers return rejections as ready axum responses"
)]

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, State},
    response::{IntoResponse, Response},
    routing::post,
};
use serde::Deserialize;

use crate::{
    app::{self, Error},
    auth::AccountState,
    cells::{
        Address,
        directory::{IdentityKey, LookupAccounts, LookupIdentities, RegisterAccounts},
    },
    server::Server,
};
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    subject: Option<String>,
    account: Option<uuid::Uuid>,
}

impl Target {
    async fn resolve(self, server: &Server) -> app::Result<String> {
        match (self.subject, self.account) {
            (Some(subject), None) => Ok(subject),
            (None, Some(id)) => server
                .account_subjects(&[id])
                .await?
                .pop()
                .ok_or(Error::NotFound),
            _ => Err(Error::Invalid("Supply exactly one subject or account UUID")),
        }
    }
}

impl Server {
    pub(crate) async fn account_subjects(&self, ids: &[uuid::Uuid]) -> app::Result<Vec<String>> {
        let issuer = self
            .auth
            .as_ref()
            .ok_or(Error::Invalid("Sign-in is not configured"))?
            .issuer();
        let cells = self.cells().ok_or(Error::CellUnavailable)?;
        let mut subjects = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(100) {
            let identities = app::query_output(
                cells
                    .query::<LookupIdentities>(Address::Directory, None, chunk.to_vec())
                    .await,
            )?;
            if identities.len() != chunk.len() {
                return Err(Error::CellContract("Directory identity count mismatch"));
            }
            for identity in identities {
                let identity = identity
                    .filter(|key| key.issuer == issuer)
                    .ok_or(Error::NotFound)?;
                subjects.push(identity.subject);
            }
        }
        Ok(subjects)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    subject: Option<String>,
    account: Option<uuid::Uuid>,
    expected_revision: u64,
    suspended: bool,
}

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/internal/accounts/status", post(status))
        .route("/internal/accounts/state", post(change))
        .route("/internal/accounts/members", post(members))
        .layer(DefaultBodyLimit::max(8192))
}

async fn status(
    State(server): State<Arc<Server>>,
    Json(input): Json<Target>,
) -> Result<Json<AccountState>, Response> {
    let _permit = super::admit(&server).map_err(IntoResponse::into_response)?;
    let auth = server
        .auth
        .as_ref()
        .ok_or_else(|| Error::Invalid("Sign-in is not configured").into_response())?;
    let subject = input
        .resolve(&server)
        .await
        .map_err(IntoResponse::into_response)?;
    auth.account_state(&subject)
        .await
        .map(Json)
        .map_err(IntoResponse::into_response)
}

async fn change(
    State(server): State<Arc<Server>>,
    ConnectInfo(peer): ConnectInfo<crate::peer::tls::PeerTlsIdentity>,
    Json(input): Json<Change>,
) -> Result<Json<Value>, Response> {
    let _permit = super::admit(&server).map_err(IntoResponse::into_response)?;
    let auth = server
        .auth
        .as_ref()
        .ok_or_else(|| Error::Invalid("Sign-in is not configured").into_response())?;
    let subject = Target {
        subject: input.subject,
        account: input.account,
    }
    .resolve(&server)
    .await
    .map_err(IntoResponse::into_response)?;
    let state = auth
        .set_account_suspended(
            peer.certificate(),
            &subject,
            input.expected_revision,
            input.suspended,
        )
        .await
        .map_err(IntoResponse::into_response)?;
    // Delivery failure cannot undo an acknowledged account fence. The source
    // retains its event until the independent background append is acknowledged.
    let pending = auth.account_audit_pending(&subject).await.ok();
    Ok(Json(
        json!({"state":state,"audit_delivery":{"pending":pending}}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    #[serde(default)]
    offset: usize,
    expected_revision: Option<u64>,
    prepare_for_issuer: Option<String>,
}

async fn members(
    State(server): State<Arc<Server>>,
    Json(page): Json<Page>,
) -> app::Result<Json<Value>> {
    let _permit = super::admit(&server)?;
    let issuer = server
        .auth
        .as_ref()
        .ok_or(Error::Invalid("Sign-in is not configured"))?
        .issuer();
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let (catalog, _) = server
        .catalog()
        .ok_or(Error::NotFound)?
        .load()
        .await
        .map_err(app::repository_access_error)?;
    // Pin every write and continuation to the reviewed catalog. Retrying a page
    // is safe because Directory never reallocates a qualified identity.
    if (page.offset != 0 || page.prepare_for_issuer.is_some()) && page.expected_revision.is_none() {
        return Err(Error::Invalid("Provide the inventory revision"));
    }
    if page.expected_revision.is_some_and(|v| v != catalog.version)
        || page
            .prepare_for_issuer
            .as_deref()
            .is_some_and(|v| v != issuer)
    {
        return Err(Error::Conflict);
    }
    let subjects: std::collections::BTreeSet<_> = catalog
        .repositories
        .iter()
        .flat_map(|r| r.members.iter().map(|m| m.subject.as_str()))
        .collect();
    if page.offset > subjects.len() {
        return Err(Error::Invalid("Invalid inventory offset"));
    }
    let keys: Vec<_> = subjects
        .iter()
        .skip(page.offset)
        .take(100)
        .map(|subject| IdentityKey {
            issuer: issuer.to_owned(),
            subject: (*subject).to_owned(),
        })
        .collect();
    let next = page.offset + keys.len();
    let ids = if page.prepare_for_issuer.is_some() && !keys.is_empty() {
        app::command_output(
            cells
                .command::<RegisterAccounts>(
                    Address::Directory,
                    app::mutation_identity()?,
                    keys.clone(),
                )
                .await,
        )?
        .into_iter()
        .map(Some)
        .collect()
    } else {
        app::query_output(
            cells
                .query::<LookupAccounts>(Address::Directory, None, keys.clone())
                .await,
        )?
    };
    if ids.len() != keys.len() {
        return Err(Error::CellContract("Directory account count mismatch"));
    }
    let assigned: Vec<_> = ids.iter().flatten().copied().collect();
    let mut verified = server.account_subjects(&assigned).await?.into_iter();
    let mut rows = Vec::with_capacity(keys.len());
    for (key, id) in keys.into_iter().zip(ids) {
        if id.is_some() && verified.next().as_deref() != Some(&key.subject) {
            return Err(Error::CellContract("Directory account mapping mismatch"));
        }
        rows.push(json!({"subject":key.subject,"account":id}));
    }
    Ok(Json(
        json!({"issuer":issuer,"revision":catalog.version,"members":rows,"next_offset":(next < subjects.len()).then_some(next)}),
    ))
}
