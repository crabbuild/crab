//! Enforce request authentication, authority, mutation, and response policy.

use crate::{app, auth::Principal, server::Server};
use axum::{
    Json, RequestExt,
    extract::{Path, Request, State},
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::json;
use std::{fmt::Write as _, net::IpAddr, sync::Arc, time::Instant};
use tracing::Instrument;
use uuid::Uuid;

use super::moved;

const PAGE_POLICY: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; connect-src 'self' https://extensions.duckdb.org; style-src 'self' 'unsafe-inline'; worker-src 'self' blob:; img-src 'self' data: blob:; media-src 'self' blob:; frame-src 'self' blob:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'";

fn python_worker_policy(path: &str, origin: &str) -> Option<axum::http::HeaderValue> {
    let name = path
        .strip_prefix("/assets/python-worker-")?
        .strip_suffix(".js")?;
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return None;
    }
    // Installed Python packages execute in this worker. The asset prefix lets
    // it boot Pyodide without granting fetch access to authenticated Crab APIs.
    const PYODIDE_CDN: &str = "https://cdn.jsdelivr.net/pyodide/";
    let uri = origin.parse::<axum::http::Uri>().ok()?;
    let host = uri.host()?.trim_matches(['[', ']']);
    // CSP host sources can match DNS names and 127.0.0.1. Other IP hosts
    // boot the same pinned runtime from Pyodide's distribution instead.
    let assets = if host != "127.0.0.1" && host.parse::<IpAddr>().is_ok() {
        PYODIDE_CDN.to_owned()
    } else {
        format!("{origin}/assets/")
    };
    axum::http::HeaderValue::from_str(&format!(
        "default-src 'none'; script-src {assets} 'wasm-unsafe-eval'; connect-src {assets} https://pypi.org https://files.pythonhosted.org {PYODIDE_CDN}"
    )).ok()
}

#[cfg(test)]
#[test]
fn python_worker_can_fetch_runtime_assets_and_packages_only() {
    let origin = "https://crab.example";
    let policy = python_worker_policy("/assets/python-worker-2T_v3.js", origin).unwrap();
    assert_eq!(
        policy,
        "default-src 'none'; script-src https://crab.example/assets/ 'wasm-unsafe-eval'; connect-src https://crab.example/assets/ https://pypi.org https://files.pythonhosted.org https://cdn.jsdelivr.net/pyodide/"
    );
    assert!(python_worker_policy("/assets/python-worker-directory/nested.js", origin).is_none());
    assert!(python_worker_policy("/assets/duckdb-worker-2T_v3.js", origin).is_none());
    let ip_policy =
        python_worker_policy("/assets/python-worker-2T_v3.js", "http://[::1]:8788").unwrap();
    assert!(!ip_policy.to_str().unwrap().contains("[::1]"));
}

pub(super) async fn protect(
    State(server): State<Arc<Server>>,
    request: Request,
    next: Next,
) -> Response {
    // GitHub API dispatch runs inside its outer request's span and metrics.
    if request
        .extensions()
        .get::<crate::github::Delegated>()
        .is_some()
    {
        return boundary_request(server, request, next).await;
    }
    let request_id = Uuid::now_v7().to_string();
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let started = Instant::now();
    let observation = server.metrics.start_request(&method);
    let span = tracing::info_span!(
        "http_request",
        request_id = %request_id,
        method = %method,
        path = %path,
    );
    async move {
        let mut response = boundary_request(server, request, next).await;
        if let Ok(value) = axum::http::HeaderValue::from_str(&request_id) {
            response.headers_mut().insert("x-request-id", value);
        }
        tracing::info!(
            event = "http_response_ready",
            status = response.status().as_u16(),
            elapsed_us = started.elapsed().as_micros(),
            "request completed"
        );
        let status = response.status();
        let (parts, body) = response.into_parts();
        Response::from_parts(
            parts,
            axum::body::Body::new(crate::metrics::ObservedBody::new(
                body,
                observation.response(status),
            )),
        )
    }
    .instrument(span)
    .await
}

// Handlers opt in through a response extension. A forwarded response
// carries the owner's header but cannot carry this process-local marker.
#[derive(Clone, Copy)]
pub(crate) struct HandlerTiming {
    pub started: Instant,
    pub finished: Instant,
}

/// Wait for a check, and run `ahead` meanwhile unless the answer is known at once.
///
/// The answer never waits for `ahead`, because this or a later check can still refuse
/// the request.
async fn beside<T>(check: impl Future<Output = T>, ahead: impl Future<Output = ()>) -> T {
    let mut check = std::pin::pin!(check);
    tokio::select! {
        biased;
        output = check.as_mut() => output,
        () = ahead => check.await,
    }
}

async fn boundary_request(server: Arc<Server>, mut request: Request, next: Next) -> Response {
    let entered = Instant::now();
    let observe_payload = if server.billing.is_some()
        && !super::owner::is_forwarded(&request)
        && request
            .extensions()
            .get::<crate::github::Delegated>()
            .is_none()
    {
        crate::billing::delivery::payload(request.method(), request.uri().path())
    } else {
        None
    };
    let host = request
        .headers()
        .get("host")
        .and_then(|value| value.to_str().ok());
    let local_host = is_local_host(host);
    let internal_import = server
        .git_import
        .as_ref()
        .and_then(|context| context.authorizes_git(&request));
    let management_probe = matches!(request.uri().path(), "/healthz" | "/readyz");
    let load_balancer_probe = request.uri().path() == "/livez";
    let forwarded = super::owner::is_forwarded(&request);
    // The authenticated peer transport retains the Host already checked at
    // ingress. The owner still rechecks the caller and repository authority.
    let valid_host = load_balancer_probe
        || forwarded
        || (management_probe && local_host)
        || internal_import.is_some()
        || server
            .auth
            .as_ref()
            .map(|auth| auth.allows_host(host))
            .unwrap_or(local_host);
    if !valid_host {
        return StatusCode::FORBIDDEN.into_response();
    }
    let response_policy = if request.uri().path().starts_with("/assets/python-worker-") {
        server
            .public_origin(host)
            .and_then(|origin| python_worker_policy(request.uri().path(), &origin))
    } else {
        None
    }
    .unwrap_or_else(|| axum::http::HeaderValue::from_static(PAGE_POLICY));
    // A delegated request carries the principal its outer GitHub API request
    // authenticated. Extensions never cross the network, so none is forged.
    let delegated = request
        .extensions_mut()
        .remove::<crate::github::Delegated>();
    let github_request = delegated.is_none() && crate::github::is_api_path(request.uri().path());
    // The Iceberg catalog verifies its own SigV4 signatures and answers in
    // the Iceberg REST error format.
    let catalog_request = server.billing.is_none()
        && delegated.is_none()
        && crate::iceberg::is_catalog_path(request.uri().path());
    let git_tail = crate::git::transport_tail(request.uri().path());
    let git_request = git_tail.is_some();
    let git_read = matches!(git_tail, Some("git-upload-pack" | "info/lfs/objects/batch"));
    let git_service = (git_tail == Some("info/refs"))
        .then(|| request.uri().query())
        .flatten();
    let git_push =
        git_tail == Some("git-receive-pack") || git_service == Some("service=git-receive-pack");
    // Every node knows this answer, since it only names what the server can do.
    let git_capabilities = git_service == Some("service=git-upload-pack");
    let git_fetch = git_tail == Some("git-upload-pack") || git_capabilities;
    let machine_request =
        crate::api::pipelines::machine_path(request.method(), request.uri().path())
            || crate::auth::scim::machine_path(request.uri().path())
            || crate::auth::device::machine_path(request.method(), request.uri().path());
    // Catalog metadata and ranked retrieval accept repository read tokens.
    // Browser POSTs still pass the ordinary CSRF and repository ID checks.
    let release_query = request.method() == axum::http::Method::POST
        && repository_tail(request.uri().path()) == Some("datasets/lance/releases/query");
    let dataset_read = release_query
        || repository_tail(request.uri().path()).is_some_and(|tail| {
            crate::api::datasets::catalog_read(request.method(), tail)
                || (request.method() == axum::http::Method::GET
                    && tail == "datasets/lance/releases")
                || (request.method() == axum::http::Method::POST
                    && matches!(tail, "datasets/retrieve" | "datasets/lance/nearest"))
        });
    // Only the explicit coordinator and managed table edits accept write tokens.
    // It remains a mutation and takes the normal archive and publication checks.
    let lance_commit = matches!(
        (request.method(), repository_tail(request.uri().path())),
        (
            &axum::http::Method::GET | &axum::http::Method::POST,
            Some("datasets/lance/commit")
        )
    );
    let managed_write = repository_tail(request.uri().path())
        .is_some_and(|tail| crate::api::datasets::managed_write(request.method(), tail));
    let dataset_request = dataset_read
        || managed_write
        || lance_commit
        || matches!(
            *request.method(),
            axum::http::Method::GET | axum::http::Method::HEAD
        ) && repository_tail(request.uri().path()).is_some_and(dataset_integration);
    let integration_request = integration_api_path(request.uri().path()) || dataset_request;
    let token_request = integration_request && request.headers().contains_key("authorization");
    // Resolve decoded route parameters using Axum's extractor. Credentials alone
    // never authorize repository access; routing config supplies no grant.
    let params = request
        .extract_parts::<Path<std::collections::HashMap<String, String>>>()
        .await
        .ok()
        .map(|Path(params)| params);
    let address = params.as_ref().and_then(|params| {
        let owner = params.get("owner")?.as_str();
        let name = params
            .get(if github_request { "repo" } else { "name" })?
            .as_str();
        let name = if git_request {
            name.strip_suffix(".git")?
        } else {
            name
        };
        Some((owner, name))
    });
    let git_repository = address
        .filter(|_| (git_push || git_fetch) && delegated.is_none() && internal_import.is_none())
        .and_then(|(owner, name)| server.repositories.get(&(owner.into(), name.into())));
    // The owner checks each request itself. A client that this node admitted lately need
    // not wait until both have checked it.
    if let Some(repository) = &git_repository
        && !forwarded
        && !git_capabilities
        && server.billing.is_none()
    {
        match super::owner::relay(&server, repository.id, request).await {
            super::owner::Dispatch::Local(local) => request = local,
            super::owner::Dispatch::Response(response) => return response,
        }
    }
    // Read what else decides about the request while its credential is still being checked.
    // The checks below find these answers in memory.
    let needs_proof = git_repository.as_ref().is_some_and(|repository| {
        !git_capabilities && super::owner::needs_proof(&server, repository.id, &request)
    });
    let ahead = async {
        if let Some(repository) = &git_repository {
            let prove = async {
                if needs_proof {
                    super::owner::prove_ahead(&server, repository.id).await;
                }
            };
            tokio::join!(app::read_grants_ahead(&server, repository), prove);
        }
    };
    let mut ahead = std::pin::pin!(futures_util::future::maybe_done(ahead));
    let authentication_started = Instant::now();
    let mut bad_credentials = false;
    let mut authentication_refusal = None;
    let delegated_request = delegated.is_some();
    let mut principal = if let Some(crate::github::Delegated(principal)) = delegated {
        principal
    } else if machine_request {
        Principal::anonymous()
    } else if let Some(grant) = internal_import {
        grant.principal(&server).await
    } else if catalog_request {
        match crate::iceberg::authenticate(&server, &mut request).await {
            Ok(principal) => principal,
            Err(error) => {
                authentication_refusal = Some(error.into_response());
                Principal::anonymous()
            }
        }
    } else {
        match &server.auth {
            Some(auth) if git_request || token_request => {
                let principal = auth.git_principal(&server, request.headers(), git_request);
                match beside(principal, ahead.as_mut()).await {
                    Ok(principal) => principal,
                    Err(error) => {
                        authentication_refusal = Some(error.into_response());
                        Principal::anonymous()
                    }
                }
            }
            // Only the Authorization header authenticates GitHub API requests.
            Some(auth) if github_request => auth
                .api_principal(request.headers())
                .await
                .unwrap_or_else(|| {
                    bad_credentials = true;
                    Principal::anonymous()
                }),
            Some(auth) => auth.principal(request.headers()).await,
            None => Principal::local(),
        }
    };
    let authenticated = Instant::now();
    tracing::debug!(
        target: "crab_server::action",
        event = "http_authentication_completed",
        elapsed_us = authentication_started.elapsed().as_micros(),
    );
    // GitHub API handlers authorize every repository they dispatch to, and
    // anonymous callers may read public data there.
    let protected = request.uri().path().starts_with("/api/")
        && request.uri().path() != "/api/session"
        && !github_request
        && !catalog_request;
    let public_read = (public_read_route(request.method(), request.uri())
        || (github_request
            && (request.uri().path().starts_with("/api/v3/repos/")
                || request.uri().path().starts_with("/api/v3/crab/repos/"))
            && matches!(
                *request.method(),
                axum::http::Method::GET | axum::http::Method::HEAD
            )))
        && !machine_request
        && (!git_request || !request.headers().contains_key("authorization"));
    if public_read
        || (principal.is_user() && public_account_action(request.method(), request.uri()))
    {
        principal.allow_public_reads();
    }
    // Membership's handler hides absent and non-admin repositories uniformly.
    // Only anonymous callers bypass generic login/CSRF responses; signed-in
    // mutations retain the normal Origin and session-CSRF requirements.
    let anonymous_membership = principal.is_anonymous()
        && matches!(
            *request.method(),
            axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::PUT
        )
        && request
            .uri()
            .path()
            .strip_prefix("/api/repos/")
            .is_some_and(|path| {
                let mut segments = path.split('/');
                matches!(
                    (segments.next(), segments.next(), segments.next(), segments.next()),
                    (Some(owner), Some(name), Some("members"), None)
                        if !owner.is_empty() && !name.is_empty()
                )
            });
    let mut denied = (protected || git_request)
        && !principal.authenticated()
        && !anonymous_membership
        && (!public_read || (dataset_request && token_request));
    let unsafe_method = !matches!(
        *request.method(),
        axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS
    );
    let backchannel_logout = request.uri().path() == "/auth/backchannel-logout";
    // Header and delegated credentials are never ambient, so they need no
    // browser CSRF proof.
    let rejected_mutation = !backchannel_logout
        && !machine_request
        && !anonymous_membership
        && !git_request
        && !github_request
        && !catalog_request
        && !delegated_request
        && unsafe_method
        && !principal.is_git()
        && server
            .auth
            .as_ref()
            .is_some_and(|auth| !auth.accepts_mutation(&principal, request.headers(), forwarded));
    let browser_repository = protected
        && params
            .as_ref()
            .is_some_and(|params| params.contains_key("owner") && params.contains_key("name"))
        && !principal.is_git();
    let requested_repository = repository_identity(request.headers());
    let mut authorization_error = None;
    let mut redirect = None;
    let redirect_kind = if machine_request || principal.import_grant().is_some() {
        None
    } else if git_request {
        Some(if request.uri().path().starts_with("/git/") {
            moved::Kind::Git
        } else {
            moved::Kind::GitHubGit
        })
    } else if browser_repository
        && !unsafe_method
        && (requested_repository.is_some()
            || !request.headers().contains_key("x-crab-repository-id"))
    {
        Some(moved::Kind::Api)
    } else {
        None
    };
    let mut admitted_public_repository = false;
    let mut resolved_repository_id = None;
    let mut delivery = None;
    if authentication_refusal.is_none()
        && !denied
        && !rejected_mutation
        && (principal.authenticated() || public_read)
    {
        if let Some((owner, name)) = address {
            let key = (owner.to_owned(), name.to_owned());
            let mut repository = server.repositories.get(&key);
            let needs_lookup = repository.is_none() || principal.is_local();
            if needs_lookup && let Some(kind) = redirect_kind {
                match moved::response(
                    &server,
                    &principal,
                    request.uri(),
                    kind,
                    (owner, name),
                    requested_repository,
                )
                .await
                {
                    Ok(response) => redirect = response,
                    Err(error) => authorization_error = Some(error.into_response()),
                }
                repository = server.repositories.get(&key);
            }
            if repository.is_none()
                && browser_repository
                && unsafe_method
                && requested_repository.is_some()
            {
                // Another replica can have created it since this one refreshed.
                // A mutation names its repository, so it never follows a rename.
                let kind = moved::Kind::Api;
                if let Err(error) = moved::response(
                    &server,
                    &principal,
                    request.uri(),
                    kind,
                    (owner, name),
                    requested_repository,
                )
                .await
                {
                    authorization_error = Some(error.into_response());
                }
                repository = server.repositories.get(&key);
            }
            if redirect.is_none()
                && authorization_error.is_none()
                && let Some(repository) = repository
            {
                let current = if principal.is_local() && server.billing.is_none() {
                    true
                } else {
                    let current = if git_push {
                        let access = app::push_membership(&server, &principal, &repository);
                        let access = beside(access, ahead.as_mut()).await;
                        access.map(|(current, _)| current)
                    } else if git_fetch {
                        let access = app::fetch_membership(&server, &principal, &repository);
                        beside(access, ahead.as_mut()).await
                    } else {
                        app::membership(&server, &principal, &repository).await
                    };
                    match current {
                        Ok(current) => {
                            // Never wait for this earlier. The time would tell a client
                            // without access that the repository exists.
                            ahead.as_mut().await;
                            principal = current.principal;
                            true
                        }
                        Err(app::Error::NotFound) => false,
                        Err(error) => {
                            authorization_error = Some(error.into_response());
                            false
                        }
                    }
                };
                if current {
                    if git_repository.is_some() {
                        super::owner::admit(&server, repository.id, request.headers());
                    }
                    admitted_public_repository = principal.is_public_reader(repository.id);
                    resolved_repository_id = Some(repository.id);
                    principal = principal.scoped_to_repository(Some(repository.id));
                    if let Some(surface) = observe_payload
                        && principal.import_grant().is_none()
                    {
                        delivery = crate::billing::delivery::Delivery::for_repository(&repository)
                            .map(|target| (target, surface));
                    }
                } else if !needs_lookup
                    && authorization_error.is_none()
                    && let Some(kind) = redirect_kind
                {
                    // A denied read can follow a rename of the same repository.
                    // Switching identities at a reused address would admit a new request.
                    match moved::response(
                        &server,
                        &principal,
                        request.uri(),
                        kind,
                        (owner, name),
                        requested_repository.or(Some(repository.id)),
                    )
                    .await
                    {
                        Ok(response) => redirect = response,
                        Err(error) => authorization_error = Some(error.into_response()),
                    }
                }
                // A reused browser address must not retarget a scoped request.
                if current
                    && unsafe_method
                    && protected
                    && !principal.is_git()
                    && requested_repository != Some(repository.id)
                {
                    authorization_error = Some(app::Error::RepositoryChanged.into_response());
                }
                if browser_repository
                    && !unsafe_method
                    && request.headers().contains_key("x-crab-repository-id")
                    && requested_repository != Some(repository.id)
                {
                    authorization_error = Some(app::Error::NotFound.into_response());
                }
            }
        } else if catalog_request {
            // The catalog admits each request against its prefix's repository;
            // routing only sends the request to the replica that owns it.
            resolved_repository_id = crate::iceberg::routed_repository(&server, request.uri());
        } else if let Some(param) = uuid_repository_parameter(request.uri().path())
            && let Some(repository) = params
                .as_ref()
                .and_then(|params| params.get(param))
                .and_then(|id| Uuid::parse_str(id).ok())
                .and_then(|id| server.repositories.by_id(id))
        {
            match app::membership(&server, &principal, &repository).await {
                Ok(current) => {
                    resolved_repository_id = Some(repository.id);
                    principal = current.principal.scoped_to_repository(Some(repository.id));
                    if let Some(surface) = observe_payload {
                        delivery = crate::billing::delivery::Delivery::for_repository(&repository)
                            .map(|target| (target, surface));
                    }
                }
                Err(error) => authorization_error = Some(error.into_response()),
            }
        } else if !protected
            && !git_request
            && !unsafe_method
            && let Some((owner, name)) = moved::web_address(request.uri())
            && (principal.is_local()
                || server
                    .repositories
                    .get(&(owner.to_owned(), name.to_owned()))
                    .is_none())
        {
            match moved::response(
                &server,
                &principal,
                request.uri(),
                moved::Kind::Web,
                (owner, name),
                None,
            )
            .await
            {
                Ok(response) => redirect = response,
                Err(error) => authorization_error = Some(error.into_response()),
            }
        }
    }
    if public_read
        && !github_request
        && principal.is_anonymous()
        && !matches!(request.uri().path(), "/api/repos" | "/api/datasets")
        && !public_attachment(request.uri().path())
        && !admitted_public_repository
        && redirect.is_none()
        && authorization_error.is_none()
    {
        // Keep the private Git credential challenge and hide absent routes
        // the same way. Catalog listing has its own visibility filter.
        denied = true;
    }
    if browser_repository && unsafe_method {
        // Membership can resolve a case-insensitive catalog name independently
        // of the live routing key. Its refreshed grant must still match the
        // captured UUID; absent/invalid identity denies repository access.
        principal = principal.scoped_to_repository(requested_repository);
    }
    let writes_repository = unsafe_method
        && !dataset_read
        && !git_read
        && !public_account_action(request.method(), request.uri());
    if (writes_repository || principal.is_local())
        && !denied
        && !rejected_mutation
        && authorization_error.is_none()
        && let (Some(billing), Some(id)) = (&server.billing, resolved_repository_id)
        && let Some(organization) = server
            .repositories
            .by_id(id)
            .and_then(|repo| repo.owning_organization())
        && let Err(error) = billing
            .require_repository_access(organization, writes_repository)
            .await
    {
        return crate::billing::http::repository_rejection(error);
    }
    let routing = Instant::now();
    if !bad_credentials
        && authentication_refusal.is_none()
        && !denied
        && !rejected_mutation
        && authorization_error.is_none()
        && redirect.is_none()
        && !delegated_request
        // This read needs no local Git state. Keep owner checks on forwarded traffic.
        && (!release_query || forwarded)
        && !git_capabilities
        && principal.import_grant().is_none()
        // Its handler finds the repository in the request body and dispatches itself.
        && request.uri().path() != "/api/graphql"
    {
        match super::owner::dispatch(
            &server,
            request,
            resolved_repository_id,
            super::owner::Surface::Public,
        )
        .await
        {
            super::owner::Dispatch::Local(local) => {
                principal = principal.with_repository_owner(
                    local
                        .extensions()
                        .get::<Arc<super::owner::Admission>>()
                        .cloned(),
                );
                request = local;
            }
            super::owner::Dispatch::Response(response) => {
                return observe_delivery(&server, delivery, response, forwarded).await;
            }
        }
    }
    let check_archive = authentication_refusal.is_none()
        && !denied
        && !rejected_mutation
        && authorization_error.is_none()
        && unsafe_method
        && !dataset_read
        && !git_request;
    let deferred_archive = (check_archive && command_checks_archive(request.uri().path()))
        .then(|| request.uri().clone());
    let archive_check_started = Instant::now();
    let archived_response = if check_archive && deferred_archive.is_none() {
        archived_mutation_response(&server, &principal, request.uri().path()).await
    } else {
        None
    };
    tracing::debug!(
        target: "crab_server::action",
        event = "http_archive_check_completed",
        command_checks_archive = deferred_archive.is_some(),
        elapsed_us = archive_check_started.elapsed().as_micros(),
    );
    request.extensions_mut().insert(principal.clone());
    let dispatch = Instant::now();
    // Git negotiation, LFS batch and SQL use POST for reads. Waking the
    // sender for each round would write empty claims to the Repository Cell.
    // A push wakes it on commit, since its reply can start earlier.
    let wake_webhooks = unsafe_method
        && !dataset_read
        && !git_read
        && !git_push
        && !crate::iceberg::browser::is_query(&request);
    let mut response = if bad_credentials {
        crate::github::bad_credentials()
    } else if let Some(response) = authentication_refusal {
        response
    } else if denied && git_request {
        (
            StatusCode::UNAUTHORIZED,
            [(
                "www-authenticate",
                "Basic realm=\"Crab Git\", charset=\"UTF-8\"",
            )],
            "Use a Crab Git, deploy, or automation token",
        )
            .into_response()
    } else if denied {
        (StatusCode::UNAUTHORIZED, Json(json!({"error":{"code":"sign_in_required","message":"Sign in to access repositories"}}))).into_response()
    } else if rejected_mutation {
        (StatusCode::FORBIDDEN, Json(json!({"error":{"code":"csrf_rejected","message":"Reload the page before trying again"}}))).into_response()
    } else if let Some(response) = authorization_error {
        response
    } else if let Some(response) = redirect {
        response
    } else if let Some(response) = archived_response {
        response
    } else {
        next.run(request).await
    };
    if wake_webhooks
        && response.status().is_success()
        && let Some(repo_id) = resolved_repository_id
        && let Some(sender) = &server.webhook_sender
    {
        sender.notify_repo(repo_id);
    }
    // The shipped archive error takes precedence over invalid mutation input.
    // Guarded commands need the HTTP lookup only on client errors; never replace
    // a server error that may represent an ambiguous committed mutation.
    if let Some(uri) = deferred_archive
        && response.status().is_client_error()
        && let Some(mut archived) =
            archived_mutation_response(&server, &principal, uri.path()).await
    {
        // Changing the error presentation must retain a native proof of no
        // effects. Unmarked context or submission conflicts remain uncertain.
        if response
            .headers()
            .get("x-crab-write-outcome")
            .is_some_and(|value| value == "rejected")
        {
            archived.headers_mut().insert(
                "x-crab-write-outcome",
                axum::http::HeaderValue::from_static("rejected"),
            );
        }
        response = archived;
    }
    response
        .headers_mut()
        .entry("cache-control")
        .or_insert(axum::http::HeaderValue::from_static("no-store"));
    response
        .headers_mut()
        .insert("content-security-policy", response_policy);
    let mut response = (
        [
            ("x-content-type-options", "nosniff"),
            ("referrer-policy", "same-origin"),
        ],
        observe_delivery(&server, delivery, response, forwarded).await,
    )
        .into_response();
    if let Some(handler) = response.extensions_mut().remove::<HandlerTiming>()
        && let Some(header) = response.headers_mut().get_mut("server-timing")
        && let Ok(existing) = header.to_str()
    {
        let mut value = existing.to_owned();
        for (name, duration) in [
            ("http_auth", authenticated - authentication_started),
            (
                "http_policy",
                (authentication_started - entered) + (routing - authenticated),
            ),
            ("http_owner", archive_check_started - routing),
            ("http_archive", dispatch - archive_check_started),
            ("http_extract", handler.started - dispatch),
            ("http_response", handler.finished.elapsed()),
        ] {
            let ms = duration.as_secs_f64() * 1000.0;
            let _ = write!(value, ", {name};dur={ms:.3}");
        }
        if let Ok(value) = value.parse() {
            *header = value;
        }
    }
    response
}

async fn observe_delivery(
    server: &Server,
    delivery: Option<(
        crate::billing::delivery::Delivery,
        crate::billing::delivery::Surface,
    )>,
    mut response: Response,
    forwarded: bool,
) -> Response {
    if forwarded {
        return response;
    }
    // The verified peer response carries the same classification as local Git.
    // Strip the internal marker before passing the result to a customer.
    let pack = response
        .headers_mut()
        .remove(crate::billing::delivery::GIT_PACK_RESPONSE)
        .is_some();
    if !pack
        && response
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .is_some_and(|value| value == "application/x-git-upload-pack-result")
    {
        return response;
    }
    match (&server.billing, delivery) {
        (Some(billing), Some((target, surface))) => {
            billing.observe(target, surface, response).await
        }
        _ => response,
    }
}

fn public_account_action(method: &axum::http::Method, uri: &axum::http::Uri) -> bool {
    use axum::http::Method;
    if uri.path() == "/api/notifications" || uri.path().starts_with("/api/notifications/") {
        // Inbox reads, triage, and unsubscribe resolve each source's current
        // visibility; watching a public source must not require a member grant.
        return true;
    }
    let action = uri
        .path()
        .strip_prefix("/api/repos/")
        .and_then(|path| path.splitn(3, '/').nth(2));
    // Signed-in readers can manage their own relationship to a public repo.
    // This grants no repository write access; browser CSRF/UUID checks still apply.
    matches!(
        (method, action),
        (&Method::POST, Some("forks"))
            | (
                &Method::GET | &Method::HEAD | &Method::PUT,
                Some("subscription")
            )
            | (&Method::PUT, Some("star"))
    )
}

fn repository_tail(path: &str) -> Option<&str> {
    let mut parts = path.strip_prefix("/api/repos/")?.splitn(3, '/');
    let owner = parts.next()?;
    let repository = parts.next()?;
    parts
        .next()
        .filter(|_| !owner.is_empty() && !repository.is_empty())
}

fn dataset_integration(tail: &str) -> bool {
    if tail == "datasets/source" {
        return true;
    }
    let Some(path) = tail.strip_prefix("datasets/content/") else {
        return false;
    };
    let mut parts = path.split('/');
    matches!(
        (parts.next(), parts.next(), parts.next(), parts.next()),
        (Some(rev), Some("git" | "lfs" | "crab" | "converted"), Some(file), None)
            if rev.len() == 40 && rev.bytes().all(|byte| byte.is_ascii_hexdigit())
                && file.ends_with(".parquet")
    )
}

fn public_read_route(method: &axum::http::Method, uri: &axum::http::Uri) -> bool {
    use axum::http::Method;
    let path = uri.path();
    if let Some(tail) = crate::git::transport_tail(path) {
        return (*method == Method::POST && tail == "git-upload-pack")
            || (*method == Method::GET
                && tail == "info/refs"
                && uri.query() == Some("service=git-upload-pack"));
    }
    if !matches!(*method, Method::GET | Method::HEAD) {
        return false;
    }
    // Named reads use the repository boundary. Attachments resolve the UUID
    // and verify publication and repository access in their download handler.
    matches!(path, "/api/repos" | "/api/datasets")
        || public_attachment(path)
        || repository_tail(path).is_some_and(|tail| {
            public_discussion(tail)
                || dataset_integration(tail)
                || tail.strip_prefix("datasets/jobs/").is_some_and(|id| {
                    id.len() == 64 && id.bytes().all(|value| value.is_ascii_hexdigit())
                })
                || matches!(
                    tail,
                    "refs"
                        | "star"
                        | "commit"
                        | "commits"
                        | "tree"
                        | "tree-attribution"
                        | "search"
                        | "blob"
                        | "asset"
                        | "file"
                        | "file-preview"
                        | "changes"
                        | "diff"
                        | "blame"
                        | "archive"
                        | "lfs-content"
                        | "crab-content"
                        | "code-search"
                        | "forks"
                        | "properties"
                        | "tables"
                        | "tables/maintenance"
                        | "tables/rows"
                        | "datasets/splits"
                        | "datasets/rows"
                        | "datasets/search"
                        | "datasets/filter"
                        | "datasets/index"
                        | "datasets/profile"
                        | "datasets/parquet"
                )
        })
}

fn public_attachment(path: &str) -> bool {
    path.strip_prefix("/api/discussion-attachments/")
        .and_then(|tail| tail.split_once('/'))
        .is_some_and(|(repo, attachment)| {
            Uuid::parse_str(repo).is_ok() && Uuid::parse_str(attachment).is_ok()
        })
}

fn uuid_repository_parameter(path: &str) -> Option<&'static str> {
    if public_attachment(path) {
        return Some("repository_id");
    }
    let (_, action) = path.strip_prefix("/api/repositories/")?.split_once('/')?;
    matches!(action, "mirror" | "mirror/sync" | "mirror/credential").then_some("repository")
}

fn public_discussion(tail: &str) -> bool {
    let mut parts = tail.split('/');
    let numeric = |id: &str| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit());
    match (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) {
        (
            Some("issues" | "pulls" | "labels" | "milestones" | "discussion-search"),
            None,
            None,
            None,
            None,
        )
        | (Some("issues"), Some("pins"), None, None, None)
        | (
            Some("discussion-search"),
            Some("labels" | "milestones" | "issue-types" | "authors" | "assignees"),
            None,
            None,
            None,
        ) => true,
        (Some("issues" | "pulls" | "milestones"), Some(number), None, None, None)
        | (Some("milestones"), Some(number), Some("items"), None, None)
        | (Some("issues" | "pulls"), Some(number), Some("conversation" | "comments"), None, None) => {
            numeric(number)
        }
        (Some("issues" | "pulls"), Some(number), Some("comments"), Some(comment), None) => {
            numeric(number) && numeric(comment)
        }
        _ => false,
    }
}

fn repository_identity(headers: &axum::http::HeaderMap) -> Option<Uuid> {
    let mut values = headers.get_all("x-crab-repository-id").iter();
    let identity = values
        .next()
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<Uuid>().ok());
    if values.next().is_some() {
        return None;
    }
    identity
}

pub(crate) fn is_local_host(host: Option<&str>) -> bool {
    let Some(host) = host else {
        return false;
    };
    let Ok(authority) = host.parse::<axum::http::uri::Authority>() else {
        return false;
    };
    let hostname = authority.host();
    let ip_literal = hostname
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(hostname);
    hostname.eq_ignore_ascii_case("localhost")
        || ip_literal
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

fn command_checks_archive(path: &str) -> bool {
    // These commands enforce lifecycle transactionally. Merge recovery may
    // finish an admitted Git publication after archive; preflight must not strand it.
    path.strip_prefix("/api/repos/").is_some_and(|path| {
        matches!(
            path.split('/').nth(2),
            Some("issues" | "labels" | "pulls" | "discussions" | "fork-sync")
        )
    })
}

async fn archived_mutation_response(
    server: &Server,
    principal: &Principal,
    path: &str,
) -> Option<Response> {
    let mut segments = path.strip_prefix("/api/repos/")?.split('/');
    let owner = segments.next()?;
    let name = segments.next()?;
    let action = segments.next()?;
    let discussion_preference = matches!(action, "issues" | "pulls")
        && matches!(
            (segments.next(), segments.next(), segments.next()),
            (Some(_), Some("subscription"), None)
        );
    // Archive freezes repository content, not access or personal preferences.
    // Each handler still authorizes current access before changing its own state.
    if (matches!(action, "members" | "team-access" | "subscription" | "star")
        && segments.next().is_none())
        || discussion_preference
        || path == format!("/api/repos/{owner}/{name}/settings/integrations")
        || path == format!("/api/repos/{owner}/{name}/settings/webhooks")
        || path == format!("/api/repos/{owner}/{name}/settings/deploy-tokens")
    {
        return None;
    }
    if owner.is_empty()
        || name.is_empty()
        || path == format!("/api/repos/{owner}/{name}/settings/archive")
    {
        return None;
    }
    let repository = server
        .repositories
        .get(&(owner.to_owned(), name.to_owned()))
        .filter(|repository| principal.can_read(repository.id))?;
    app::actor(principal).ok()?;
    match crate::repository::settings::load_lifecycle(server, &repository).await {
        Ok(lifecycle) if lifecycle.archived => Some(app::Error::Archived.into_response()),
        Ok(_) => None,
        Err(error) => Some(error.into_response()),
    }
}

fn integration_api_path(path: &str) -> bool {
    let mut segments = path.split('/');
    segments.next() == Some("")
        && segments.next() == Some("api")
        && segments.next() == Some("repos")
        && segments.next().is_some_and(|value| !value.is_empty())
        && segments.next().is_some_and(|value| !value.is_empty())
        && match segments.next() {
            Some("check-runs") => segments
                .next()
                .is_none_or(|value| value == "sarif" && segments.next().is_none()),
            Some("statuses") => {
                segments.next().is_some_and(|value| !value.is_empty()) && segments.next().is_none()
            }
            Some("commits") => {
                segments.next().is_some_and(|value| !value.is_empty())
                    && match segments.next() {
                        Some("status") => segments.next().is_none(),
                        Some("check-runs") => segments
                            .next()
                            .is_none_or(|value| !value.is_empty() && segments.next().is_none()),
                        _ => false,
                    }
            }
            _ => false,
        }
}

#[cfg(test)]
#[path = "boundary_tests.rs"]
mod tests;
