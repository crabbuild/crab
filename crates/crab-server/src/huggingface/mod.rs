//! The Hugging Face Hub protocol surface for catalog repositories.
//!
//! Hub clients (`huggingface_hub`, the `hf` CLI, and `hf_xet`) use this
//! listener as their endpoint. The Hub repository `{owner}/{name}` is the
//! catalog repository at that address, whether a client calls it a model, a
//! dataset, or a Space. Requests authenticate with an account's personal
//! access token as a Bearer credential and pass the browser API's repository
//! admission. Reads serve Git, Git LFS, and Crab files; Crab files also travel
//! over the Xet CAS protocol, served per repository under `/xet/{id}`. Writes
//! publish native commits. `crab/docs/architecture/crab-server-huggingface.md`
//! records the design.

use std::{convert::Infallible, sync::Arc, time::Instant};

use axum::{
    Json, Router,
    extract::{FromRequestParts, Request},
    http::{HeaderMap, HeaderValue, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
    routing::{get, post},
    serve::ListenerExt as _,
};
use serde_json::json;
use tower::ServiceExt;
use tracing::Instrument as _;
use uuid::Uuid;

use crate::{
    app,
    auth::Principal,
    github,
    repository::Repository,
    server::{
        Server,
        http::owner::{self, Dispatch, Surface},
    },
};

mod admission;
pub(crate) mod card;
mod commit;
mod convert;
mod copies;
mod dedup;
mod hub;
mod lfs;
mod management;
mod pulls;
mod refs;
mod repos;
mod staging;
mod viewer;
mod xet;

#[cfg(test)]
mod tests;

pub(crate) use admission::{WriteAdmission, WriteRefusal};
pub(crate) use hub::default_branch_alias;
pub(crate) use staging::sweep;
#[cfg(all(test, unix))]
pub(crate) use staging::{has_staged_xorb, staged_xorb_bytes};

/// The repository kinds a Hub repository id can name. Every catalog
/// repository answers to each of them.
// Model and dataset clients preupload tracked artifacts before committing them.
pub(crate) const INITIAL_ATTRIBUTES: &str = concat!(
    "*.bin filter=crab diff=crab merge=crab -text\n",
    "*.parquet filter=crab diff=crab merge=crab -text\n",
    "*.safetensors filter=crab diff=crab merge=crab -text\n",
);

const KINDS: [&str; 3] = ["models", "datasets", "spaces"];

/// The state Hub handlers share.
#[derive(Clone)]
struct Hub {
    server: Arc<Server>,
    /// The public routes behind the security boundary, for operations the
    /// native API owns, such as creating repositories and branches.
    native: github::Dispatch,
    /// Verified Xet reads shared across CAS requests.
    cas: Arc<xet::Cas>,
    staging: Arc<staging::Queues>,
    dedup: Arc<dedup::Dedup>,
    viewer: Arc<viewer::Cache>,
}

/// Builds the Hub router. `public` is the server's public router, which
/// handles repository and branch creation in process.
pub(crate) fn router(server: Arc<Server>, public: Router) -> Router {
    let hub = Hub {
        server: Arc::clone(&server),
        native: github::Dispatch(public),
        cas: Arc::default(),
        staging: Arc::default(),
        dedup: Arc::default(),
        viewer: Arc::default(),
    };
    let routes = Router::new()
        .route("/livez", get(crate::server::http::livez))
        .route("/api/whoami-v2", get(hub::whoami))
        .route("/api/repos/create", post(repos::create_repository))
        .route(
            "/api/repos/delete",
            axum::routing::delete(management::delete_repository),
        )
        .route("/api/repos/move", post(management::move_repository))
        .route(
            "/{owner}/{name}/discussions/{number}",
            get(pulls::model_url),
        )
        .route(
            "/{kind}/{owner}/{name}/discussions/{number}",
            get(pulls::typed_url),
        )
        .route("/api/validate-yaml", post(repos::validate_yaml))
        .route("/api/datasets", get(hub::list_datasets))
        .route("/api/{kind}/{owner}/{name}", get(hub::repository))
        .route("/api/{kind}/{owner}/{name}/refs", get(refs::list))
        .route("/api/{kind}/{owner}/{name}/parquet", get(convert::parquet))
        .route(
            "/api/{kind}/{owner}/{name}/parquet/{config}",
            get(convert::parquet_config),
        )
        .route(
            "/api/{kind}/{owner}/{name}/parquet/{config}/{split}",
            get(convert::parquet_split),
        )
        .route(
            "/api/{kind}/{owner}/{name}/commits/{*revision}",
            get(refs::commits),
        )
        .route(
            "/api/{kind}/{owner}/{name}/tag/{*revision}",
            post(refs::create_tag).delete(refs::delete_tag),
        )
        .route(
            "/api/{kind}/{owner}/{name}/revision/{*revision}",
            get(hub::repository_at),
        )
        .route("/api/{kind}/{owner}/{name}/tree/{revision}", get(hub::tree))
        .route(
            "/api/{kind}/{owner}/{name}/tree/{revision}/{*path}",
            get(hub::tree_at),
        )
        .route(
            "/api/{kind}/{owner}/{name}/paths-info/{revision}",
            post(hub::paths_info),
        )
        .route(
            "/api/{kind}/{owner}/{name}/xet-read-token/{*revision}",
            get(xet::read_token),
        )
        .route(
            "/api/{kind}/{owner}/{name}/xet-write-token/{*revision}",
            get(xet::write_token),
        )
        .route(
            "/api/{kind}/{owner}/{name}/preupload/{revision}",
            post(repos::preupload),
        )
        .route(
            "/api/{kind}/{owner}/{name}/commit/{revision}",
            post(commit::commit),
        )
        .route(
            "/api/{kind}/{owner}/{name}/lfs-files/duplicate",
            post(copies::duplicate),
        )
        .route(
            "/api/{kind}/{owner}/{name}/branch/{*branch}",
            post(repos::create_branch).delete(management::delete_branch),
        )
        .route(
            "/api/{kind}/{owner}/{name}/settings",
            axum::routing::put(management::update_settings),
        )
        .route(
            "/{owner}/{name}/info/lfs/objects/batch",
            post(lfs::model_batch),
        )
        .route(
            "/{kind}/{owner}/{name}/info/lfs/objects/batch",
            post(lfs::typed_batch),
        )
        .route(
            "/{owner}/{name}/info/lfs/objects/{oid}",
            get(lfs::model_object).put(lfs::model_object),
        )
        .route(
            "/{kind}/{owner}/{name}/info/lfs/objects/{oid}",
            get(lfs::typed_object).put(lfs::typed_object),
        )
        .merge(xet::routes())
        .merge(staging::routes())
        .merge(viewer::routes())
        .fallback(hub::resolve)
        .with_state(hub);
    Router::new().fallback_service(tower::service_fn(move |mut request: Request| {
        let server = Arc::clone(&server);
        let routes = routes.clone();
        async move {
            let peer = owner::is_forwarded(&request);
            let request_id = if peer {
                request
                    .headers()
                    .get("x-request-id")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| Uuid::try_parse(value).ok())
                    .unwrap_or_else(Uuid::now_v7)
            } else {
                Uuid::now_v7()
            };
            let request_id_header = HeaderValue::from_str(&request_id.to_string()).ok();
            if let Some(value) = &request_id_header {
                request.headers_mut().insert("x-request-id", value.clone());
            }
            let operation = match request
                .uri()
                .path()
                .split('/')
                .collect::<Vec<_>>()
                .as_slice()
            {
                ["", "xet", _, "v1", "xorbs", ..] => "xorb_upload",
                ["", "xet", _, "v1", "shards"] => "shard_upload",
                ["", "xet", _, "v1", "chunks", ..] => "dedup_lookup",
                ["", "xet", _, "v1", "reconstructions", ..] => "reconstruction",
                ["", "xet", _, "v2", "reconstructions", ..] => "reconstruction_v2",
                ["", "xet", _, "chunks", ..] | ["", "xet", _, "v2", "chunks", ..] => {
                    "chunk_download"
                }
                ["", "api", _, _, _, "commit", ..] => "commit",
                ["", "api", _, _, _, "lfs-files", "duplicate"] => "duplicate",
                _ => "hub_api",
            };
            let span = tracing::debug_span!("huggingface_request", %request_id, operation, peer);
            let observed = (!peer).then(|| server.metrics.start_request(request.method()));
            let started = Instant::now();
            let response = async {
                let uri = request.uri();
                let repository = match repository_of(&server, uri.path(), uri.query()).await {
                    Ok(repository) => repository,
                    Err(error) => return error.into_response(),
                };
                match owner::dispatch(&server, request, repository, Surface::HuggingFace).await {
                    Dispatch::Response(response) => response,
                    Dispatch::Local(request) => routes
                        .oneshot(request)
                        .await
                        .unwrap_or_else(|never| match never {}),
                }
            }
            .instrument(span)
            .await;
            let status = response.status();
            tracing::debug!(%request_id, operation, peer, status = status.as_u16(),
                elapsed_ms = started.elapsed().as_millis(), "Hugging Face response ready");
            let (mut parts, body) = response.into_parts();
            if let Some(value) = request_id_header {
                parts.headers.insert("x-request-id", value);
            }
            let body = if let Some(observation) = observed {
                axum::body::Body::new(crate::metrics::ObservedBody::new(
                    body,
                    observation.response(status),
                ))
            } else {
                body
            };
            Ok::<_, Infallible>(Response::from_parts(parts, body))
        }
    }))
}

/// Serves Hub clients on `listener` until `shutdown`, then drains open requests.
pub(crate) async fn serve(
    app: Router,
    listener: tokio::net::TcpListener,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    axum::serve(listener.tap_io(crate::peer::send_promptly), app)
        .with_graceful_shutdown(shutdown)
        .await
}

/// The repository a request addresses, so its owner node serves it.
/// Viewer endpoints name it in the `dataset` query parameter.
async fn repository_of(
    server: &Server,
    path: &str,
    query: Option<&str>,
) -> Result<Option<Uuid>, HubError> {
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let address = match segments.as_slice() {
        ["xet", id, ..] => {
            let Ok(id) = Uuid::try_parse(id) else {
                return Ok(None);
            };
            if server.repositories.by_id(id).is_some() {
                return Ok(Some(id));
            }
            let _permit = crate::api::read_admission::acquire_metadata(server)
                .map_err(|_| HubError::unavailable())?;
            return hydrate_route(server, id).await;
        }
        [kind, owner, name, "info", "lfs", ..] if KINDS[1..].contains(kind) => {
            (*owner, name.strip_suffix(".git"))
        }
        [owner, name, "info", "lfs", ..] => (*owner, name.strip_suffix(".git")),
        ["api", kind, owner, name, ..] if KINDS.contains(kind) => (*owner, Some(*name)),
        ["assets", owner, name, "--", ..] => (*owner, Some(*name)),
        [kind, owner, name, "resolve", ..] if KINDS[1..].contains(kind) => (*owner, Some(*name)),
        [owner, name, "resolve", ..] => (*owner, Some(*name)),
        [endpoint] if viewer::serves(endpoint) => {
            let Some(key) = viewer::dataset(query) else {
                return Ok(None);
            };
            return named(server, key).await;
        }
        _ => return Ok(None),
    };
    let Some(name) = address.1 else {
        return Ok(None);
    };
    let (Ok(owner), Ok(name)) = (urlencoding::decode(address.0), urlencoding::decode(name)) else {
        return Ok(None);
    };
    named(server, (owner.into_owned(), name.into_owned())).await
}

/// The repository at `key`, hydrating a route this node has not seen yet.
async fn named(server: &Server, key: (String, String)) -> Result<Option<Uuid>, HubError> {
    if let Some(repository) = server.repositories.get(&key) {
        return Ok(Some(repository.id));
    }
    let Some(catalog) = server.catalog() else {
        return Ok(None);
    };
    let _permit = crate::api::read_admission::acquire_metadata(server)
        .map_err(|_| HubError::unavailable())?;
    let Some((id, true)) = catalog
        .named_binding(&key.0, &key.1)
        .await
        .map_err(|error| {
            tracing::warn!(%error, "Hugging Face catalog name lookup failed");
            HubError::unavailable()
        })?
    else {
        return Ok(None);
    };
    // A load balancer may send the next Hub request to a replica that has
    // not seen a newly created repository in its periodic refresh yet.
    hydrate_route(server, id).await?;
    Ok(server
        .repositories
        .get(&key)
        .filter(|repository| repository.id == id)
        .map(|_| id))
}

async fn hydrate_route(server: &Server, id: Uuid) -> Result<Option<Uuid>, HubError> {
    let Some(catalog) = server.catalog() else {
        return Ok(None);
    };
    let (document, _) = catalog.load_snapshot().await.map_err(|error| {
        tracing::warn!(%error, "Hugging Face catalog snapshot failed");
        HubError::unavailable()
    })?;
    if document.repository_by_id(id).is_none() {
        return Ok(None);
    }
    server
        .install_catalog(document.as_ref().clone())
        .await
        .map_err(HubError::service)?;
    Ok(server.repositories.by_id(id).map(|_| id))
}

/// The principal a request's Bearer token names, bound to the repository
/// owner admission dispatch granted. A request without credentials is
/// anonymous and reads public repositories only.
struct Caller(Principal);

impl FromRequestParts<Hub> for Caller {
    type Rejection = HubError;

    async fn from_request_parts(parts: &mut Parts, hub: &Hub) -> Result<Self, HubError> {
        let auth = hub.server.auth.as_ref().ok_or_else(HubError::unavailable)?;
        let principal = auth.api_principal(&parts.headers).await.ok_or_else(|| {
            HubError::new(
                StatusCode::UNAUTHORIZED,
                "Invalid credentials in Authorization header",
            )
        })?;
        let admission = parts.extensions.get::<Arc<owner::Admission>>().cloned();
        Ok(Self(principal.with_repository_owner(admission)))
    }
}

impl Hub {
    /// Admits a reader to one repository with its current grant. A
    /// repository it cannot read is indistinguishable from a missing one.
    async fn admit(
        &self,
        principal: &Principal,
        kind: &str,
        owner: &str,
        name: &str,
    ) -> Result<(Arc<Repository>, Principal), HubError> {
        if !KINDS.contains(&kind) {
            return Err(HubError::not_found());
        }
        let repository = self
            .server
            .repositories
            .get(&(owner.to_owned(), name.to_owned()))
            .ok_or_else(HubError::repository_not_found)?;
        let reader = self.admit_repository(principal, &repository).await?;
        Ok((repository, reader))
    }

    async fn admit_repository(
        &self,
        principal: &Principal,
        repository: &Repository,
    ) -> Result<Principal, HubError> {
        let mut reader = principal.clone();
        reader.allow_public_reads();
        match app::membership(&self.server, &reader, repository).await {
            Ok(membership) => Ok(membership.principal),
            Err(app::Error::NotFound) => Err(HubError::repository_not_found()),
            Err(error) => Err(HubError::from_response(&error.into_response())),
        }
    }

    /// Admits a writer. A reader without write access is refused.
    async fn writer(
        &self,
        principal: &Principal,
        kind: &str,
        owner: &str,
        name: &str,
    ) -> Result<(Arc<Repository>, Principal), HubError> {
        let (repository, writer) = self.admit(principal, kind, owner, name).await?;
        if !writer.can_write(repository.id) {
            return Err(HubError::new(
                StatusCode::FORBIDDEN,
                "This token or account cannot write to this repository",
            ));
        }
        Ok((repository, writer))
    }

    /// The root URL clients reach this listener at.
    fn base(&self, headers: &HeaderMap) -> String {
        if let Some(url) = self
            .server
            .huggingface
            .as_ref()
            .and_then(|hub| hub.url.as_ref())
        {
            return url.as_str().trim_end_matches('/').to_owned();
        }
        let host = headers
            .get(header::HOST)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("localhost");
        format!("http://{host}")
    }

    /// The public origin's authority, which native dispatch presents as its
    /// host so the security boundary accepts it.
    fn native_host(&self) -> Option<HeaderValue> {
        let origin = self.server.auth.as_ref()?.origin();
        let (_, authority) = origin.split_once("://")?;
        HeaderValue::from_str(authority).ok()
    }

    fn native(&self, principal: Principal) -> github::Native {
        github::Native::new(&self.native, principal, self.native_host())
    }
}

/// A Hub API error. `X-Error-Code` selects the client's exception type and
/// `X-Error-Message` its message.
#[derive(Debug)]
struct HubError {
    status: StatusCode,
    code: Option<&'static str>,
    message: String,
}

impl HubError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            code: None,
            message: message.into(),
        }
    }

    fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "Not Found")
    }

    fn repository_not_found() -> Self {
        Self {
            code: Some("RepoNotFound"),
            ..Self::new(StatusCode::NOT_FOUND, "Repository not found")
        }
    }

    fn revision_not_found() -> Self {
        Self {
            code: Some("RevisionNotFound"),
            ..Self::new(StatusCode::NOT_FOUND, "Revision not found")
        }
    }

    fn entry_not_found() -> Self {
        Self {
            code: Some("EntryNotFound"),
            ..Self::new(StatusCode::NOT_FOUND, "Entry not found")
        }
    }

    fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    fn unavailable() -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "The server is busy; retry shortly",
        )
    }

    fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, message)
    }

    /// The Hub answer for a failed native response, keeping its status.
    fn from_response(response: &Response) -> Self {
        let status = response.status();
        match status {
            StatusCode::NOT_FOUND => Self::not_found(),
            StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE => Self::unavailable(),
            status => Self::new(
                status,
                status.canonical_reason().unwrap_or("The request failed"),
            ),
        }
    }

    /// The Hub answer for a failed repository service call.
    fn service(error: crate::Error) -> Self {
        Self::from_response(&crate::api::ApiError::from(error).into_response())
    }

    /// The Hub answer for a failed repository read; missing paths and
    /// revisions keep the codes clients map to their own exceptions.
    fn read(error: crab_remote_git::Error) -> Self {
        use crab_remote_git::Error as ReadError;
        match crate::api::revalidation::shared_cause(&error) {
            ReadError::PathNotFound
            | ReadError::EntryNotBlob { .. }
            | ReadError::PathComponentNotTree { .. }
            | ReadError::InvalidPath { .. } => Self::entry_not_found(),
            ReadError::EmptyRepository | ReadError::Revision { .. } => Self::revision_not_found(),
            _ => Self::from_response(&crate::api::ApiError::from(error).into_response()),
        }
    }

    fn native(failure: github::Failure) -> Self {
        match failure.status {
            StatusCode::NOT_FOUND => Self::not_found(),
            status => Self::new(status, failure.message),
        }
    }

    /// The Hub answer to a refused or failed publication, naming the policy.
    fn publication(error: crate::git::receive::ReceiveError) -> Self {
        use crate::{git::receive::ReceiveError, local_disk};
        use crab_git::receive_plan::ReceivePlanError;
        let forbidden = |message: &str| Self::new(StatusCode::FORBIDDEN, message);
        match &error {
            ReceiveError::Forbidden | ReceiveError::NotFound => {
                forbidden("Write access is required")
            }
            ReceiveError::Protected => {
                forbidden("This branch is protected; change it through a pull request")
            }
            ReceiveError::Archived => forbidden("This repository is archived and read-only"),
            ReceiveError::Locked => forbidden("A path in this commit is locked by another user"),
            ReceiveError::RefRule(message) => forbidden(message),
            ReceiveError::Graph(ReceivePlanError::Namespace(_))
            | ReceiveError::Write(crab_write::WriteError::Namespace(_)) => {
                Self::bad_request("The reference name conflicts with an existing reference")
            }
            ReceiveError::Busy
            | ReceiveError::Cancelled
            | ReceiveError::Coordination(crab_coordination::CoordinationError::PushLockHeld {
                ..
            })
            | ReceiveError::Staging(local_disk::Error::Busy(_)) => Self::unavailable(),
            ReceiveError::ActionsQueueFull => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                crate::git::receive::ACTIONS_QUEUE_FULL,
            ),
            ReceiveError::TooLarge => {
                Self::new(StatusCode::PAYLOAD_TOO_LARGE, "The commit is too large")
            }
            error if error.branch_moved() => Self::new(
                StatusCode::CONFLICT,
                "Concurrent commits kept moving the branch; retry",
            ),
            _ => {
                tracing::error!(error = ?error, "Hugging Face publication failed");
                Self::internal("The commit could not be published")
            }
        }
    }
}

impl IntoResponse for HubError {
    fn into_response(self) -> Response {
        // Header values carry visible ASCII only.
        let header_message: String = self
            .message
            .chars()
            .map(|character| {
                if character.is_ascii_graphic() || character == ' ' {
                    character
                } else {
                    '?'
                }
            })
            .collect();
        let mut response = (self.status, Json(json!({"error": self.message}))).into_response();
        let headers = response.headers_mut();
        if let Some(code) = self.code {
            headers.insert("x-error-code", HeaderValue::from_static(code));
        }
        if let Ok(value) = HeaderValue::from_str(&header_message) {
            headers.insert("x-error-message", value);
        }
        if self.status == StatusCode::SERVICE_UNAVAILABLE {
            headers.insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        }
        response
    }
}
