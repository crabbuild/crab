use axum::{
    body::Body,
    extract::Request,
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
include!(concat!(env!("OUT_DIR"), "/assets.rs"));

pub(crate) async fn serve(request: Request) -> Response {
    if request.method() != Method::GET && request.method() != Method::HEAD {
        return (StatusCode::METHOD_NOT_ALLOWED, [("allow", "GET, HEAD")]).into_response();
    }
    let path = request.uri().path().trim_start_matches('/');
    let asset = ASSETS.iter().find(|(name, _)| *name == path);
    // Application deep links must survive reloads. Reserve service namespaces
    // and recognize only browser pages so missing APIs/assets still return 404.
    let components: Vec<_> = path.trim_end_matches('/').split('/').collect();
    let valid_id = |id: &str| uuid::Uuid::parse_str(id).is_ok_and(|id| !id.is_nil());
    let valid_organization = |segment: &str| {
        let id = match segment.rsplit_once("--") {
            Some((slug, id)) if !slug.is_empty() => id,
            Some(_) => return false,
            None => segment,
        };
        valid_id(id)
    };
    // Mirror the page routes of packages/ui (app/index.tsx and
    // lib/repository-route.ts); a page missing here returns 404 on reload.
    let global_route = match components.as_slice() {
        [
            "-",
            "profile" | "notifications" | "code-search" | "discussion-search" | "organizations"
            | "public" | "work" | "repositories" | "datasets" | "settings" | "new" | "import",
        ]
        | ["-", "notifications", "watched" | "subscriptions"]
        | ["-", "repositories", "personal" | "new" | "import"]
        | ["-", "login", "device"]
        | ["-", "organizations", "new"]
        | [
            "-",
            "settings",
            "profile"
            | "account"
            | "appearance"
            | "notifications"
            | "git-access"
            | "tokens"
            | "s3-keys"
            | "organizations"
            | "repositories"
            | "saved-replies"
            | "review-availability",
        ] => true,
        ["-", "users" | "repository-transfers", id] | ["-", "users", id, "repositories"] => {
            valid_id(id)
        }
        ["-", "organizations", id] | ["-", "organizations", id, "invitation" | "projects"] => {
            valid_organization(id)
        }
        ["-", "organizations", organization, "projects", project] => {
            valid_organization(organization) && valid_id(project)
        }
        _ => false,
    };
    let application_route = path.is_empty()
        || global_route
        || (components.len() == 1 && crate::catalog::valid_organization_handle(components[0]))
        || (components.len() >= 2
            && !crate::config::reserved_owner(components[0])
            && (components.len() == 2
                || (components.len() == 3
                    && matches!(
                        components[2],
                        "actions"
                            | "agents"
                            | "code-search"
                            | "fork-compare"
                            | "forks"
                            | "projects"
                            | "rulesets"
                            | "datasets"
                            | "tables"
                    ))
                || matches!(
                    components.as_slice(),
                    [_, _, "fork-compare" | "datasets" | "tables", _]
                )
                || matches!(components.as_slice(), [_, _, "projects", id]
                    if uuid::Uuid::parse_str(id).is_ok_and(|id| !id.is_nil()))
                || matches!(components.as_slice(), [_, _, "actions", "runs", id] | [_, _, "agents", id]
                    if id.len() == 36 && uuid::Uuid::parse_str(id).is_ok())
                || matches!(
                    components[2],
                    "tree"
                        | "blob"
                        | "blame"
                        | "commits"
                        | "commit"
                        | "issues"
                        | "pulls"
                        | "pull"
                        | "compare"
                        | "branches"
                        | "tags"
                        | "releases"
                        | "settings"
                        | "labels"
                        | "milestones"
                        | "results"
                        | "new"
                        | "upload"
                        | "edit"
                        | "delete"
                ))
            && components
                .iter()
                .all(|part| !part.is_empty() && !matches!(*part, "." | "..")));
    let asset = asset.or_else(|| {
        application_route
            .then(|| ASSETS.iter().find(|(name, _)| *name == "index.html"))
            .flatten()
    });
    let Some((name, bytes)) = asset else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let content_type = match name.rsplit('.').next() {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("json") => "application/json",
        Some("wasm") => "application/wasm",
        Some("woff2") => "font/woff2",
        Some("png") => "image/png",
        _ => "application/octet-stream",
    };
    let cache = if name.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let body = if request.method() == Method::HEAD {
        Body::empty()
    } else {
        Body::from(*bytes)
    };
    (
        [
            ("content-type", content_type.to_owned()),
            ("content-length", bytes.len().to_string()),
            ("cache-control", cache.to_owned()),
        ],
        body,
    )
        .into_response()
}

#[cfg(test)]
#[path = "assets_tests.rs"]
mod tests;
