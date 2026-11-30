use crate::{
    app::{self, Error},
    auth::ActorAuthority,
    catalog::CatalogRecord,
    cells::{
        Address,
        directory::{AccountsExist, IdentityKey, LookupAccounts},
    },
    server::{Server, identity_preparation::resources, identity_source},
};
use axum::{
    Json, Router,
    extract::State,
    routing::{get, post},
};
use std::sync::Arc;
use uuid::Uuid;

mod actors;
mod audit;
mod email;
mod locks;
mod previews;
mod search;
mod watches;

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/internal/identities/resources", post(inspect))
        .route(
            "/internal/identities/resources/certificate",
            get(status).put(certify),
        )
        .merge(actors::routes())
        .merge(audit::routes())
        .merge(watches::routes())
        .merge(email::routes())
        .merge(locks::routes())
        .merge(previews::routes())
        .merge(search::routes())
        .layer(axum::extract::DefaultBodyLimit::max(1024 * 1024))
}

async fn inspect(
    State(server): State<Arc<Server>>,
    Json(query): Json<resources::Query>,
) -> app::Result<Json<resources::Page>> {
    let _permit = super::admit(&server)?;
    Ok(Json(resources::scan(&server, query).await?))
}

async fn status(
    State(server): State<Arc<Server>>,
) -> app::Result<Json<Option<resources::Certificate>>> {
    Ok(Json(resources::status(&server).await?))
}

async fn certify(
    State(server): State<Arc<Server>>,
    Json(input): Json<resources::Advance>,
) -> app::Result<Json<resources::Certificate>> {
    let _permit = super::admit(&server)?;
    Ok(Json(
        server.preparation.certify_resources(&server, input).await?,
    ))
}

async fn repository(server: &Server, id: Uuid) -> app::Result<CatalogRecord> {
    if id.is_nil() {
        return Err(Error::NotFound);
    }
    let catalog = server.catalog().ok_or(Error::NotFound)?;
    let (catalog, _) = catalog.load().await.map_err(app::repository_access_error)?;
    let mut records = catalog
        .repositories
        .into_iter()
        .chain(
            catalog
                .deleted_repositories
                .into_iter()
                .map(|entry| entry.repository),
        )
        .filter(|record| record.id == id);
    let record = records.next().ok_or(Error::NotFound)?;
    if records.next().is_some() {
        return Err(Error::CellContract("Duplicate retained repository UUID"));
    }
    Ok(record)
}

async fn operator(server: &Server, account: Uuid) -> app::Result<()> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let present = app::query_output(
        cells
            .query::<AccountsExist>(Address::Directory, None, vec![account])
            .await,
    )?;
    if present.as_slice() != [true] || account.is_nil() {
        return Err(Error::NotFound);
    }
    Ok(())
}

async fn authority(
    server: &Server,
    record: &CatalogRecord,
    identity: &IdentityKey,
    authority: ActorAuthority,
    bound: bool,
) -> app::Result<()> {
    authority.validate().map_err(Error::Invalid)?;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    if let ActorAuthority::Account { account } = authority {
        operator(server, account).await?;
        if bound {
            return Ok(());
        }
        let source = identity_source::configured(server, "crab resource identity client v1")?;
        if source.issuer() != Some(identity.issuer.as_str()) {
            return Err(Error::Invalid(
                "A retained human witness must belong to the exact original client",
            ));
        }
        let found = app::query_output(
            cells
                .query::<LookupAccounts>(Address::Directory, None, vec![identity.clone()])
                .await,
        )?;
        if found.as_slice() != [Some(account)] {
            return Err(Error::Invalid(
                "Register and review the original identity before preparing its existing account",
            ));
        }
        return Ok(());
    }
    if bound {
        return Ok(());
    }
    match authority {
        ActorAuthority::Local => {
            let local = app::account(&crate::auth::Principal::local())?;
            if server.auth.is_some() || *identity != local {
                return Err(Error::Invalid(
                    "Retained local attribution requires the original local deployment",
                ));
            }
        }
        ActorAuthority::Automation {
            organization,
            identity: automation,
        } => {
            // Current ownership cannot prove a service's historical scope after
            // transfer or restoration. Those originals require explicit recovery.
            if record.ownership_epoch != 0
                || record.organization_id() != Some(organization)
                || identity.issuer != "urn:crab:automation"
                || identity.subject != format!("automation:{automation}")
            {
                return Err(Error::Invalid(
                    "Retained automation needs unambiguous original organization ownership",
                ));
            }
            let exists = app::query_output(
                cells
                    .query::<crate::cells::organization::automation::IdentityExists>(
                        Address::Organization(organization),
                        None,
                        automation,
                    )
                    .await,
            )?;
            if !exists {
                return Err(Error::NotFound);
            }
        }
        ActorAuthority::Integration {
            repository,
            integration,
        } => {
            if repository != record.id
                || identity.issuer != "urn:crab:integration:github-actions"
                || identity.subject != integration.to_string()
            {
                return Err(Error::Invalid(
                    "Retained integration scope does not match its exact provenance",
                ));
            }
            // The repository preparation transaction checks the actual native
            // connection alongside this witness before committing its companion.
        }
        ActorAuthority::Account { .. } => {
            return Err(Error::CellContract("Human authority was not validated"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
