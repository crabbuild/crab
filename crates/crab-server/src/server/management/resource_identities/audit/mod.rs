use super::*;
use crate::{auth::AccountAuthority, catalog::audit::preparation as native};

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/internal/identities/catalog-audit",
            get(status).post(inspect).put(prepare),
        )
        .route(
            "/internal/identities/catalog-audit/certificate",
            post(certify),
        )
}

async fn status(State(server): State<Arc<Server>>) -> app::Result<Json<Option<native::State>>> {
    let catalog = server.catalog().ok_or(Error::NotFound)?;
    Ok(Json(
        catalog
            .audit_preparation_status()
            .await
            .map_err(app::repository_access_error)?,
    ))
}

#[derive(serde::Serialize)]
struct Inspection {
    client_binding: String,
    frame: native::Frame,
}

async fn inspect(
    State(server): State<Arc<Server>>,
    Json(query): Json<native::Query>,
) -> app::Result<Json<Inspection>> {
    let _permit = super::super::admit(&server)?;
    let catalog = server.catalog().ok_or(Error::NotFound)?;
    let client = identity_source::configured(&server, "crab catalog audit original client v1")?;
    Ok(Json(Inspection {
        client_binding: client.fingerprint().into(),
        frame: catalog
            .inspect_audit_preparation(query, &server.cancellation)
            .await
            .map_err(app::repository_access_error)?,
    }))
}

async fn qualify(
    server: &Server,
    entry: &native::Entry,
    authority: AccountAuthority,
) -> app::Result<()> {
    match authority {
        AccountAuthority::Local => {
            if entry.identity != crate::catalog::AccountActor::local().identity {
                return Err(Error::Invalid(
                    "Retained local audit authority needs its exact tagged operator provenance",
                ));
            }
        }
        AccountAuthority::Account { account } => {
            let source =
                identity_source::configured(server, "crab catalog audit original client v1")?;
            if source.issuer() != Some(entry.identity.issuer.as_str()) {
                return Err(Error::Invalid(
                    "Unbound audit actors must belong to the exact original client",
                ));
            }
            let cells = server.cells().ok_or(Error::CellUnavailable)?;
            let identity = IdentityKey {
                issuer: entry.identity.issuer.clone(),
                subject: entry.identity.subject.clone(),
            };
            let found = app::query_output(
                cells
                    .query::<LookupAccounts>(Address::Directory, None, vec![identity])
                    .await,
            )?;
            if account.is_nil() || found.as_slice() != [Some(account)] {
                return Err(Error::Invalid(
                    "Review the existing original account before binding retained audit authority",
                ));
            }
        }
    }
    Ok(())
}

async fn prepare(
    State(server): State<Arc<Server>>,
    Json(input): Json<native::Input>,
) -> app::Result<Json<native::State>> {
    let _permit = super::super::admit(&server)?;
    let _guard = server.preparation.resource_maintenance(&server).await?;
    operator(&server, input.actor).await?;
    let client = identity_source::configured(&server, "crab catalog audit original client v1")?;
    if input.client_binding != client.fingerprint() {
        return Err(Error::Conflict);
    }
    let catalog = server.catalog().ok_or(Error::NotFound)?;
    let frame = catalog
        .inspect_audit_preparation(input.query.clone(), &server.cancellation)
        .await
        .map_err(app::repository_access_error)?;
    if input.source != frame.source
        || input.expected_digest != frame.digest
        || input.mappings.len() > frame.entries.len()
    {
        return Err(Error::Conflict);
    }
    for (index, mapping) in input.mappings.iter().enumerate() {
        if input.mappings[..index]
            .iter()
            .any(|prior| prior.position == mapping.position)
        {
            return Err(Error::Conflict);
        }
        let entry = frame
            .entries
            .iter()
            .find(|entry| entry.position == mapping.position)
            .ok_or(Error::Conflict)?;
        if entry.event_digest != mapping.event_digest {
            return Err(Error::Conflict);
        }
        if let Some(authority) = entry.authority {
            // A verified immutable companion already owns this exact source.
            // Re-resolving recorded claims could retarget another account's audit.
            if authority != mapping.authority {
                return Err(Error::Conflict);
            }
        } else {
            qualify(&server, entry, mapping.authority).await?;
        }
    }
    Ok(Json(
        catalog
            .prepare_audit_actors(input, &server.cancellation)
            .await
            .map_err(app::repository_access_error)?,
    ))
}

async fn certify(
    State(server): State<Arc<Server>>,
    Json(input): Json<native::Advance>,
) -> app::Result<Json<native::State>> {
    let _permit = super::super::admit(&server)?;
    let _guard = server.preparation.resource_maintenance(&server).await?;
    operator(&server, input.actor).await?;
    let client = identity_source::configured(&server, "crab catalog audit original client v1")?;
    if input.client_binding != client.fingerprint() {
        return Err(Error::Conflict);
    }
    let catalog = server.catalog().ok_or(Error::NotFound)?;
    // Certification only consumes source-verified immutable companions; native
    // coverage refuses gaps instead of inferring authority from recorded claims.
    Ok(Json(
        catalog
            .advance_audit_preparation(input, &server.cancellation)
            .await
            .map_err(app::repository_access_error)?,
    ))
}

#[cfg(test)]
mod tests;
