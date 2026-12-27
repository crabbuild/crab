//! The Hugging Face Dataset Viewer API on the Hub listener.
//!
//! Viewer clients that call `datasets-server.huggingface.co` use the Hub
//! listener as their base URL. Responses use the Reference_Viewer shapes in
//! `wire`, checked against the OpenAPI document recorded under
//! `tests/fixtures/huggingface-viewer/`.
//!
//! Every endpoint takes one path: the Hub's Bearer `Caller`, query parsing,
//! `datasets::hub::open` (current grants and one revision resolution), the
//! response cache, then the endpoint body. Every reply after resolution
//! carries the pinned commit in `X-Crab-Commit`.
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Mutex, PoisonError},
};

use axum::{
    Router,
    extract::{RawQuery, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use bytes::Bytes;
use crab_remote_git::{Error as ReadError, RevisionError};
use gix_hash::ObjectId;
use tracing::Instrument as _;
use uuid::Uuid;

use self::error::ViewerError;
use super::{Caller, Hub, HubError};
use crate::{
    api::{
        ApiError,
        datasets::{Problem, hub as datasets},
        revalidation::shared_cause,
    },
    app,
    auth::Principal,
};
mod croissant;

mod encode;
mod error;
mod filter;
mod parquet;
mod rows;
mod search;
mod size;
mod splits;
mod statistics;
mod truncate;
mod wire;

#[cfg(test)]
mod tests;
/// The recorded-OpenAPI schema check, for router tests outside `viewer`.
#[cfg(test)]
pub(super) use wire::tests::{against as conforms, document};

const X_CRAB_COMMIT: HeaderName = HeaderName::from_static("x-crab-commit");
/// Per-node bound on cached response bodies.
const CACHE_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Endpoint {
    IsValid,
    Splits,
    Info,
    Size,
    Parquet,
    FirstRows,
    Rows,
    Search,
    Filter,
    Statistics,
    Croissant,
}

impl Endpoint {
    const ALL: [Self; 11] = [
        Self::IsValid,
        Self::Splits,
        Self::Info,
        Self::Size,
        Self::Parquet,
        Self::FirstRows,
        Self::Rows,
        Self::Search,
        Self::Filter,
        Self::Statistics,
        Self::Croissant,
    ];

    fn path(self) -> &'static str {
        match self {
            Self::IsValid => "/is-valid",
            Self::Splits => "/splits",
            Self::Info => "/info",
            Self::Size => "/size",
            Self::Parquet => "/parquet",
            Self::FirstRows => "/first-rows",
            Self::Rows => "/rows",
            Self::Search => "/search",
            Self::Filter => "/filter",
            Self::Statistics => "/statistics",
            Self::Croissant => "/croissant",
        }
    }

    /// The parameters this endpoint reads besides `dataset` and `revision`,
    /// from the recorded OpenAPI document. Others are ignored, as the
    /// Reference_Viewer ignores them, and stay out of the cache key.
    fn parameters(self) -> &'static [&'static str] {
        match self {
            Self::Croissant => &[],
            Self::Splits | Self::Info | Self::Size | Self::Parquet => &["config"],
            Self::IsValid | Self::FirstRows | Self::Statistics => &["config", "split"],
            Self::Rows => &["config", "split", "offset", "length"],
            Self::Search => &["config", "split", "query", "offset", "length"],
            Self::Filter => &["config", "split", "where", "orderby", "offset", "length"],
        }
    }
}

/// What an endpoint answers once `serve` has authorized the request and
/// missed the cache. The explicit `Send` bound lets the generic request path
/// prove its future is `Send` for the router.
trait Body: Sync {
    fn answer<'a>(
        &'a self,
        hub: &'a Hub,
        request: &'a Request,
    ) -> impl Future<Output = Result<Answer, ViewerError>> + Send + 'a;
}

impl Body for Endpoint {
    async fn answer(&self, hub: &Hub, request: &Request) -> Result<Answer, ViewerError> {
        match self {
            Self::IsValid => splits::is_valid(hub, request).await,
            Self::Splits => splits::splits(hub, request).await,
            Self::Parquet => parquet::parquet(hub, request).await,
            Self::Info => size::info(hub, request).await,
            Self::Size => size::size(hub, request).await,
            Self::Croissant => croissant::croissant(hub, request).await,
            Self::Statistics => statistics::statistics(hub, request).await,
            Self::Search => search::search(hub, request).await,
            Self::Filter => search::filter(hub, request).await,
            Self::FirstRows => rows::first_rows(hub, request).await,
            Self::Rows => rows::rows(hub, request).await,
        }
    }
}

/// Whether `segment` is a Viewer endpoint, so owner dispatch can route it.
pub(super) fn serves(segment: &str) -> bool {
    Endpoint::ALL
        .iter()
        .any(|endpoint| &endpoint.path()[1..] == segment)
}

/// The `owner/name` the `dataset` parameter names, if it names one.
pub(super) fn dataset(query: Option<&str>) -> Option<(String, String)> {
    let value = pairs(query).filter(|(key, _)| key == "dataset").last()?.1;
    address(&value)
}

fn address(dataset: &str) -> Option<(String, String)> {
    let (owner, name) = dataset.split_once('/')?;
    if owner.is_empty() || name.is_empty() || name.contains('/') {
        return None;
    }
    Some((owner.to_owned(), name.to_owned()))
}

fn pairs(query: Option<&str>) -> url::form_urlencoded::Parse<'_> {
    url::form_urlencoded::parse(query.unwrap_or_default().as_bytes())
}

/// A parsed Viewer query. Repeated parameters keep their last value and
/// empty values count as absent, as in the Reference_Viewer.
#[derive(Debug, Eq, PartialEq)]
struct Query {
    owner: String,
    name: String,
    revision: Option<String>,
    parameters: BTreeMap<&'static str, String>,
}

impl Query {
    fn parse(endpoint: Endpoint, query: Option<&str>) -> Result<Self, ViewerError> {
        let mut dataset = None;
        let mut revision = None;
        let mut parameters = BTreeMap::new();
        for (key, value) in pairs(query) {
            let value = (!value.is_empty()).then(|| value.into_owned());
            match key.as_ref() {
                "dataset" => dataset = value,
                "revision" => revision = value,
                key => {
                    let Some(name) = endpoint.parameters().iter().find(|name| **name == key) else {
                        continue;
                    };
                    match value {
                        Some(value) => parameters.insert(*name, value),
                        None => parameters.remove(name),
                    };
                }
            }
        }
        let dataset = dataset.ok_or(ViewerError::Missing("dataset"))?;
        let (owner, name) = address(&dataset).ok_or(ViewerError::Dataset)?;
        Ok(Self {
            owner,
            name,
            revision,
            parameters,
        })
    }
}

/// An authorized request pinned to one commit, handed to an endpoint body.
struct Request {
    snapshot: datasets::Snapshot,
    query: Query,
    /// The listener's root URL. Without a configured `url` it comes from the
    /// Host header, which the cache key omits, so bodies that embed it then
    /// must not be cached.
    base: String,
    /// The caller's grant identity, which asset URLs in row bodies bind.
    credential: encode::Credential,
}

/// An endpoint body ready to send as JSON.
struct Answer {
    body: Bytes,
    /// False when the body can change without a new commit, such as pending
    /// Splits or credential-bound asset URLs. Those answers are never cached.
    stable: bool,
}

/// Recently served answers, keyed by what makes them identical. Commits are
/// immutable, so a stable answer never goes stale. Lookup happens only after
/// `open` authorizes the caller, so revoked access never reads an entry.
#[derive(Default)]
pub(super) struct Cache {
    // A hit reorders the queue, so reads also need exclusive access. The
    // guard is held only for in-memory queue edits, never across `.await`.
    entries: Mutex<Entries>,
}

#[derive(Default)]
struct Entries {
    queue: VecDeque<(Key, Bytes)>,
    bytes: usize,
}

#[derive(Debug, Eq, PartialEq)]
struct Key {
    repository: Uuid,
    commit: ObjectId,
    endpoint: Endpoint,
    // Bodies name the dataset, so the address is part of the key too.
    owner: String,
    name: String,
    parameters: BTreeMap<&'static str, String>,
}

impl Cache {
    fn get(&self, key: &Key) -> Option<Bytes> {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let index = entries.queue.iter().position(|(entry, _)| entry == key)?;
        let entry = entries.queue.remove(index)?;
        let body = entry.1.clone();
        entries.queue.push_front(entry);
        Some(body)
    }

    fn put(&self, key: Key, body: Bytes) {
        if body.len() > CACHE_BYTES {
            return;
        }
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        if entries.queue.iter().any(|(entry, _)| *entry == key) {
            return;
        }
        entries.bytes += body.len();
        entries.queue.push_front((key, body));
        while entries.bytes > CACHE_BYTES {
            let Some((_, evicted)) = entries.queue.pop_back() else {
                break;
            };
            entries.bytes -= evicted.len();
        }
    }
}

/// The Viewer routes, at root paths that never collide with the Hub's
/// `/{owner}/{name}/...` routes.
pub(super) fn routes() -> Router<Hub> {
    Endpoint::ALL
        .into_iter()
        .fold(Router::new(), |router, endpoint| {
            router.route(
                endpoint.path(),
                get(
                    async move |State(hub): State<Hub>,
                                caller: Result<Caller, HubError>,
                                headers: HeaderMap,
                                RawQuery(query): RawQuery| {
                        serve(
                            &hub,
                            endpoint,
                            &endpoint,
                            caller,
                            &headers,
                            query.as_deref(),
                        )
                        .await
                    },
                ),
            )
        })
        .route(encode::ROUTE, get(encode::asset))
}

async fn serve(
    hub: &Hub,
    endpoint: Endpoint,
    body: &impl Body,
    caller: Result<Caller, HubError>,
    headers: &HeaderMap,
    query: Option<&str>,
) -> Response {
    let request_id = headers
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let span = tracing::debug_span!(
        "viewer",
        request_id,
        endpoint = endpoint.path(),
        commit = tracing::field::Empty
    );
    async {
        let request = match authorize(hub, endpoint, caller, headers, query).await {
            Ok(request) => request,
            Err(error) => return error.into_response(),
        };
        let commit = request.snapshot.commit();
        tracing::Span::current().record("commit", tracing::field::display(commit));
        let mut response = respond(hub, endpoint, body, &request)
            .await
            .unwrap_or_else(IntoResponse::into_response);
        if let Ok(value) = HeaderValue::from_str(&commit.to_string()) {
            response.headers_mut().insert(X_CRAB_COMMIT, value);
        }
        response
    }
    .instrument(span)
    .await
}

async fn authorize(
    hub: &Hub,
    endpoint: Endpoint,
    caller: Result<Caller, HubError>,
    headers: &HeaderMap,
    query: Option<&str>,
) -> Result<Request, ViewerError> {
    let principal = match caller {
        Ok(Caller(principal)) => principal,
        Err(error) if error.status == StatusCode::UNAUTHORIZED => {
            return Err(Problem::Access(app::Error::SessionRequired).into());
        }
        Err(_) => return Err(Problem::Busy.into()),
    };
    let query = Query::parse(endpoint, query)?;
    // A bad `offset` or `length` is 422 before revision resolution or any
    // Split read, so invalid windows cost no object-store request.
    if endpoint.parameters().contains(&"length") {
        rows::window(&query)?;
    }
    let snapshot = open(hub, &principal, &query).await?;
    Ok(Request {
        snapshot,
        query,
        base: hub.base(headers),
        credential: encode::Credential::of(&principal),
    })
}

/// Opens the dataset, applying the Hub's implicit `main` alias for
/// repositories whose default branch has another name. The alias is tried
/// only after `open` admitted the caller and found no `main`.
async fn open(
    hub: &Hub,
    principal: &Principal,
    query: &Query,
) -> Result<datasets::Snapshot, ViewerError> {
    let server = &hub.server;
    let (owner, name) = (query.owner.as_str(), query.name.as_str());
    let revision = query.revision.as_deref();
    let problem = match datasets::open(server, principal, owner, name, revision).await {
        Ok(snapshot) => return Ok(snapshot),
        Err(problem) => problem,
    };
    if revision != Some("main") || !missing_revision(&problem) {
        return Err(problem.into());
    }
    let Some(default) = server
        .repositories
        .get(&(query.owner.clone(), query.name.clone()))
        .map(|repository| repository.config.default_branch.clone())
        .filter(|branch| branch != "main")
    else {
        return Err(problem.into());
    };
    let branch = format!("refs/heads/{default}");
    Ok(datasets::open(server, principal, owner, name, Some(&branch)).await?)
}

fn missing_revision(problem: &Problem) -> bool {
    let Problem::Api(error) = problem else {
        return false;
    };
    let (ApiError::Remote(error) | ApiError::Service(crate::Error::Remote(error))) = error.as_ref()
    else {
        return false;
    };
    matches!(
        shared_cause(error),
        ReadError::Revision {
            reason: RevisionError::NotFound
        }
    )
}

async fn respond(
    hub: &Hub,
    endpoint: Endpoint,
    body: &impl Body,
    request: &Request,
) -> Result<Response, ViewerError> {
    let query = &request.query;
    // The snapshot does not expose its repository, so read the UUID by
    // address. A rename in between only costs a miss: hits also need the
    // same address and commit, which means the same content.
    let key = hub
        .server
        .repositories
        .get(&(query.owner.clone(), query.name.clone()))
        .map(|repository| Key {
            repository: repository.id,
            commit: request.snapshot.commit(),
            endpoint,
            owner: query.owner.clone(),
            name: query.name.clone(),
            parameters: query.parameters.clone(),
        });
    if let Some(body) = key.as_ref().and_then(|key| hub.viewer.get(key)) {
        return Ok(json(body));
    }
    let Answer { body, stable } = body.answer(hub, request).await?;
    if let Some(key) = key.filter(|_| stable) {
        hub.viewer.put(key, body.clone());
    }
    Ok(json(body))
}

fn json(body: Bytes) -> Response {
    (
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )],
        body,
    )
        .into_response()
}
