//! Go module discovery for repositories hosted here.

use axum::{
    extract::Request,
    http::{Method, header},
    response::{Html, IntoResponse, Response},
};

use crate::{
    config::{reserved_owner, valid_repository_component},
    server::Server,
};

/// The `go-import` page that `go get {host}/{owner}/{name}[/package]` reads,
/// or `None` when the request is not Go module discovery.
///
/// The page names the repository from the path alone, as GitHub's does, so it
/// reads no repository state and reveals nothing about private repositories.
/// Go then fetches the module over Git with the caller's own credentials.
pub(crate) fn page(server: &Server, request: &Request) -> Option<Response> {
    let discovery = request.method() == Method::GET
        && request
            .uri()
            .query()
            .is_some_and(|query| query.split('&').any(|pair| pair == "go-get=1"));
    if !discovery {
        return None;
    }
    let mut segments = request.uri().path().trim_start_matches('/').split('/');
    let (owner, name) = (segments.next()?, segments.next()?);
    if reserved_owner(owner)
        || !valid_repository_component(owner)
        || !valid_repository_component(name)
    {
        return None;
    }
    // The boundary admitted this Host, so it is the module path's own host.
    let host = request.headers().get(header::HOST)?.to_str().ok()?;
    let origin = server.public_origin(Some(host))?;
    let page = format!(
        "<!DOCTYPE html>\n<html><head><meta name=\"go-import\" content=\"{host}/{owner}/{name} git {origin}/{owner}/{name}.git\"></head><body></body></html>\n"
    );
    Some(([(header::CACHE_CONTROL, "no-cache")], Html(page)).into_response())
}
