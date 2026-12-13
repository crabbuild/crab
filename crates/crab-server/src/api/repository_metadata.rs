use std::{future::Future, sync::Arc};

use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    middleware,
    routing::{get, put},
};
use uuid::Uuid;

use crate::{
    app::{self, Error, Result},
    auth::Principal,
    catalog::{
        CatalogDocument, CatalogError, CatalogRecord, CatalogStore, MAX_CAS_ATTEMPTS,
        attributes::Attributes, description::Description, forking::Forking, topics::Topics,
    },
    repository::{Repository, settings},
    server::Server,
};

pub(super) fn routes(server: Arc<Server>) -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/api/repositories/{repository}/description",
            get(read).put(write),
        )
        .route(
            "/api/repositories/{repository}/topics",
            get(read_topics).put(write_topics),
        )
        .route(
            "/api/repositories/{repository}/attributes",
            get(read_attributes).put(write_attributes),
        )
        .route("/api/repositories/{repository}/forking", put(write_forking))
        .layer(DefaultBodyLimit::max(4096))
        .route_layer(middleware::from_fn_with_state(server, app::admit))
}

async fn authorized(
    server: &Server,
    principal: &Principal,
    repository: Uuid,
    allowed: fn(&Principal, Uuid) -> bool,
) -> Result<(CatalogStore, Arc<CatalogDocument>, Arc<Repository>)> {
    app::account(principal)?;
    let catalog = server.catalog().ok_or(Error::NotFound)?;
    let (document, _) = catalog
        .load_snapshot()
        .await
        .map_err(app::repository_access_error)?;
    let record = document
        .repository_by_id(repository)
        .ok_or(Error::NotFound)?;
    let active = server
        .repositories
        .by_id(repository)
        .ok_or(Error::NotFound)?;
    let snapshot = document
        .membership_snapshot(record)
        .map_err(app::repository_access_error)?;
    let grant = app::membership_snapshot(server, principal, &active, snapshot).await?;
    if !allowed(&grant.principal, repository) {
        return Err(Error::NotFound);
    }
    Ok((catalog, document, active))
}

async fn read(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(repository): Path<Uuid>,
) -> Result<Json<Description>> {
    let (_, document, _) =
        authorized(&server, &principal, repository, Principal::can_maintain).await?;
    let record = document
        .repository_by_id(repository)
        .ok_or(Error::NotFound)?;
    Ok(Json(record.description()))
}

async fn write(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(repository): Path<Uuid>,
    Json(input): Json<Description>,
) -> Result<Json<Description>> {
    save(&server, &principal, repository, input).await.map(Json)
}

async fn read_topics(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(repository): Path<Uuid>,
) -> Result<Json<Topics>> {
    let (_, document, _) = authorized(&server, &principal, repository, Principal::can_read).await?;
    let record = document
        .repository_by_id(repository)
        .ok_or(Error::NotFound)?;
    Ok(Json(record.topics.clone()))
}

async fn write_topics(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(repository): Path<Uuid>,
    Json(input): Json<Topics>,
) -> Result<Json<Topics>> {
    save(&server, &principal, repository, input).await.map(Json)
}

async fn read_attributes(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(repository): Path<Uuid>,
) -> Result<Json<Attributes>> {
    let (_, document, _) = authorized(&server, &principal, repository, Principal::can_read).await?;
    let record = document
        .repository_by_id(repository)
        .ok_or(Error::NotFound)?;
    Ok(Json(record.attributes.clone()))
}

async fn write_attributes(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(repository): Path<Uuid>,
    Json(input): Json<Attributes>,
) -> Result<Json<Attributes>> {
    save(&server, &principal, repository, input).await.map(Json)
}

trait MetadataEdit: Clone + Send + Sync {
    fn normalize(&mut self) -> std::result::Result<(), CatalogError> {
        Ok(())
    }

    fn differs(&self, record: &CatalogRecord) -> bool;

    fn current(record: &CatalogRecord) -> Self;

    fn conflict() -> Error;

    fn apply(
        self,
        catalog: &CatalogStore,
        authorized: &CatalogDocument,
        repository: Uuid,
    ) -> impl Future<Output = std::result::Result<Option<CatalogDocument>, CatalogError>> + Send;
}

impl MetadataEdit for Description {
    fn differs(&self, record: &CatalogRecord) -> bool {
        self.description != record.description().description
    }

    fn current(record: &CatalogRecord) -> Self {
        record.description()
    }

    fn conflict() -> Error {
        Error::RepositoryDescriptionChanged
    }

    async fn apply(
        self,
        catalog: &CatalogStore,
        authorized: &CatalogDocument,
        repository: Uuid,
    ) -> std::result::Result<Option<CatalogDocument>, CatalogError> {
        catalog
            .change_description(authorized, repository, self)
            .await
    }
}

impl MetadataEdit for Topics {
    fn normalize(&mut self) -> std::result::Result<(), CatalogError> {
        Topics::normalize(self)
    }

    fn differs(&self, record: &CatalogRecord) -> bool {
        self.names != record.topics.names
    }

    fn current(record: &CatalogRecord) -> Self {
        record.topics.clone()
    }

    fn conflict() -> Error {
        Error::RepositoryTopicsChanged
    }

    async fn apply(
        self,
        catalog: &CatalogStore,
        authorized: &CatalogDocument,
        repository: Uuid,
    ) -> std::result::Result<Option<CatalogDocument>, CatalogError> {
        catalog.change_topics(authorized, repository, self).await
    }
}

impl MetadataEdit for Attributes {
    fn normalize(&mut self) -> std::result::Result<(), CatalogError> {
        Attributes::normalize(self)
    }

    fn differs(&self, record: &CatalogRecord) -> bool {
        self.homepage != record.attributes.homepage
            || self.license != record.attributes.license
            || self.is_template != record.attributes.is_template
    }

    fn current(record: &CatalogRecord) -> Self {
        record.attributes.clone()
    }

    fn conflict() -> Error {
        Error::RepositoryAttributesChanged
    }

    async fn apply(
        self,
        catalog: &CatalogStore,
        authorized: &CatalogDocument,
        repository: Uuid,
    ) -> std::result::Result<Option<CatalogDocument>, CatalogError> {
        catalog
            .change_attributes(authorized, repository, self)
            .await
    }
}

async fn save<T: MetadataEdit>(
    server: &Server,
    principal: &Principal,
    repository: Uuid,
    mut input: T,
) -> Result<T> {
    for attempt in 0..MAX_CAS_ATTEMPTS {
        let (catalog, document, active) =
            authorized(server, principal, repository, Principal::can_maintain).await?;
        if attempt == 0 {
            input.normalize().map_err(app::repository_access_error)?;
        }
        let record = document
            .repository_by_id(repository)
            .ok_or(Error::NotFound)?;
        if input.differs(record) && settings::load_lifecycle(server, &active).await?.archived {
            return Err(Error::Archived);
        }
        let published = input
            .clone()
            .apply(&catalog, &document, repository)
            .await
            .map_err(|error| match error {
                CatalogError::Conflict => T::conflict(),
                error => app::repository_access_error(error),
            })?;
        // The catalog moved while this request was using it. Start with a new
        // grant and lifecycle check while preserving the client's field version.
        let Some(published) = published else {
            continue;
        };
        let result = T::current(
            published
                .repository_by_id(repository)
                .ok_or(Error::NotFound)?,
        );
        server
            .install_catalog(published)
            .await
            .map_err(|error| Error::RepositorySetup(Box::new(error)))?;
        return Ok(result);
    }
    Err(T::conflict())
}

async fn write_forking(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(repository): Path<Uuid>,
    Json(input): Json<Forking>,
) -> Result<Json<Forking>> {
    let (_, _, repo) = authorized(&server, &principal, repository, Principal::can_admin).await?;
    let organization = repo
        .organization
        .filter(|_| repo.forked_from.is_none())
        .ok_or(Error::NotFound)?;
    let actor = super::organizations::actor(&server, &principal).await?;
    let service = server.as_ref();
    let published = settings::with_ownership_lease(service, &repo, |cancel| async move {
        let (catalog, document, active) =
            authorized(service, &principal, repository, Principal::can_admin).await?;
        // The lease must cover the repository's current organization even
        // if a transfer committed after the first authorization.
        if active.organization != Some(organization) {
            return Err(Error::Conflict);
        }
        let cells = service.cells().ok_or(Error::CellUnavailable)?;
        let grant =
            crate::repository::access::organization_grant(&cells, organization, actor, false)
                .await?;
        if !grant.private_forks {
            return Err(Error::RepositoryForkingRestricted);
        }
        if settings::load_lifecycle(service, &active).await?.archived {
            return Err(Error::Archived);
        }
        if cancel.is_cancelled() {
            return Err(Error::MergeBusy);
        }
        app::account(&principal)?;
        catalog
            .change_forking(&document, repository, input)
            .await
            .map_err(|error| match error {
                CatalogError::Conflict => Error::Conflict,
                error => app::repository_access_error(error),
            })
    })
    .await?;
    let result = published
        .repository_by_id(repository)
        .ok_or(Error::NotFound)?
        .forking;
    server
        .install_catalog(published)
        .await
        .map_err(|error| Error::RepositorySetup(Box::new(error)))?;
    Ok(Json(result))
}

#[cfg(test)]
#[path = "repository_metadata_tests.rs"]
mod tests;
