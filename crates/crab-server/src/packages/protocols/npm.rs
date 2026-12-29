use std::sync::Arc;

use axum::{
    Json,
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use bytes::Bytes;
use serde_json::{Map, Value, json};

use super::{
    AuthorizedProtocol, CommitAssetParams, ProtocolAction, ProtocolError, authorize_protocol,
    indexed_versions, public_base_url, read_upload, stage_and_commit_asset, stream_blob_response,
    yank_applied,
};
use crate::{
    cells::{
        Address,
        package_registry::artifacts::{
            DeletePackageTag, DeletePackageTagInput, IndexedVersion, PackageTagView,
            PackageVersionActionInput, ResolvePackageAsset, ResolvePackageAssetInput,
            SetPackageTag, SetPackageTagInput, SetPackageYank, SetPackageYankInput,
            SoftDeletePackageVersion,
        },
    },
    packages::{ECOSYSTEM_NPM, MAX_YANK_REASON_BYTES, cell_identity, cells, package_tags},
    server::Server,
};

const MAX_NPM_PUBLISH_BYTES: usize = 128 * 1024 * 1024;
const NPM_ABBREVIATED_ACCEPT: &str = "application/vnd.npm.install-v1+json";

pub(super) async fn root() -> Result<Response, ProtocolError> {
    Err(ProtocolError::not_found("missing npm package path"))
}

pub(super) async fn dispatch(
    State(server): State<Arc<Server>>,
    Path((owner, registry, tail)): Path<(String, String, String)>,
    method: Method,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, ProtocolError> {
    let trimmed = tail.trim_start_matches('/');
    if trimmed == "-/whoami" {
        if method != Method::GET {
            return Err(ProtocolError::method_not_allowed());
        }
        let auth = authorize_protocol(
            &server,
            &headers,
            &owner,
            &registry,
            ECOSYSTEM_NPM,
            ProtocolAction::Read,
        )
        .await?;
        return Ok(Json(json!({ "username": auth.actor })).into_response());
    }

    if let Some(rest) = trimmed.strip_prefix("-/package/")
        && let Some((raw_pkg, after)) = rest.split_once("/dist-tags")
    {
        let package = normalize_npm_name(raw_pkg)?;
        if after.is_empty() {
            if method != Method::GET {
                return Err(ProtocolError::method_not_allowed());
            }
            let auth = authorize_protocol(
                &server,
                &headers,
                &owner,
                &registry,
                ECOSYSTEM_NPM,
                ProtocolAction::Read,
            )
            .await?;
            let tags: Map<String, Value> = package_tags(&server, auth.registry.id, &package)
                .await?
                .into_iter()
                .map(|t| (t.tag, Value::String(t.version)))
                .collect();
            return Ok(Json(Value::Object(tags)).into_response());
        }
        if let Some(tag) = after.strip_prefix('/')
            && !tag.is_empty()
        {
            return handle_dist_tag(
                &server, &headers, &owner, &registry, &package, tag, method, body,
            )
            .await;
        }
    }

    if let Some((target, _revision)) = trimmed.rsplit_once("/-rev/") {
        return handle_npm_unpublish(&server, &headers, &owner, &registry, target, method, body)
            .await;
    }

    if let Some((raw_pkg, filename)) = trimmed.rsplit_once("/-/") {
        let package = normalize_npm_name(raw_pkg)?;
        if filename.is_empty() || filename.contains('/') || filename == ".." || filename == "." {
            return Err(ProtocolError::bad_request("invalid npm tarball filename"));
        }
        if !matches!(method, Method::GET | Method::HEAD) {
            return Err(ProtocolError::method_not_allowed());
        }
        let auth = authorize_protocol(
            &server,
            &headers,
            &owner,
            &registry,
            ECOSYSTEM_NPM,
            ProtocolAction::Read,
        )
        .await?;
        let Some(resolved) = cells(&server)
            .map_err(ProtocolError::from)?
            .query::<ResolvePackageAsset>(
                Address::PackageRegistry(auth.registry.id),
                None,
                ResolvePackageAssetInput {
                    package: Some(package),
                    version: None,
                    filename: Some(filename.to_owned()),
                },
            )
            .await?
            .output
        else {
            return Err(ProtocolError::not_found("npm tarball not found"));
        };
        return stream_blob_response(
            &server,
            &auth.registry,
            &resolved.blob,
            &resolved.asset.media_type,
            &headers,
            method == Method::HEAD,
        )
        .await;
    }

    let package = normalize_npm_name(trimmed)?;
    match method {
        Method::GET | Method::HEAD => {
            let auth = authorize_protocol(
                &server,
                &headers,
                &owner,
                &registry,
                ECOSYSTEM_NPM,
                ProtocolAction::Read,
            )
            .await?;
            let versions = indexed_versions(&server, &auth, Some(&package)).await?;
            let Some(newest) = versions.last() else {
                return Err(ProtocolError::not_found("npm package not found"));
            };
            let tags = package_tags(&server, auth.registry.id, &package).await?;
            let abbreviated = headers
                .get(header::ACCEPT)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|accept| accept.contains(NPM_ABBREVIATED_ACCEPT));
            // Only full packuments carry the README, the newest version's.
            let readme = if abbreviated {
                String::new()
            } else {
                description(&server, &auth, newest).await?
            };
            let tarballs = format!(
                "{}/pkg/{owner}/{registry}/npm/{}/-/",
                public_base_url(&headers, &server),
                package.replace('/', "%2F")
            );
            let doc = build_packument(&tarballs, &package, &versions, &tags, readme, abbreviated);
            let body_bytes = serde_json::to_vec(&doc)
                .map_err(|_| ProtocolError::unavailable("failed to encode packument"))?;
            let mut resp = if method == Method::HEAD {
                StatusCode::OK.into_response()
            } else {
                (StatusCode::OK, body_bytes.clone()).into_response()
            };
            let ct = if abbreviated {
                "application/vnd.npm.install-v1+json"
            } else {
                "application/json"
            };
            resp.headers_mut()
                .insert(header::CONTENT_TYPE, HeaderValue::from_static(ct));
            if let Ok(len) = HeaderValue::from_str(&body_bytes.len().to_string()) {
                resp.headers_mut().insert(header::CONTENT_LENGTH, len);
            }
            Ok(resp)
        }
        Method::PUT => {
            handle_npm_publish(&server, &headers, &owner, &registry, &package, body).await
        }
        _ => Err(ProtocolError::method_not_allowed()),
    }
}

async fn handle_dist_tag(
    server: &Server,
    headers: &HeaderMap,
    owner: &str,
    registry: &str,
    package: &str,
    tag: &str,
    method: Method,
    body: Body,
) -> Result<Response, ProtocolError> {
    match method {
        Method::PUT => {
            let auth = authorize_protocol(
                server,
                headers,
                owner,
                registry,
                ECOSYSTEM_NPM,
                ProtocolAction::Write,
            )
            .await?;
            let raw = axum::body::to_bytes(body, 16 * 1024)
                .await
                .map_err(|_| ProtocolError::bad_request("invalid dist-tag payload"))?;
            let target_version: String = serde_json::from_slice(&raw).map_err(|_| {
                ProtocolError::bad_request("dist-tag body must be a JSON version string")
            })?;
            auth.grant.recheck(server, &auth.registry).await?;
            let outcome = cells(server)
                .map_err(ProtocolError::from)?
                .command::<SetPackageTag>(
                    Address::PackageRegistry(auth.registry.id),
                    cell_identity().map_err(ProtocolError::from)?,
                    SetPackageTagInput {
                        package: package.to_owned(),
                        tag: tag.to_owned(),
                        target_version,
                        expected_revision: None,
                        actor: auth.actor,
                    },
                )
                .await?
                .output;
            match outcome {
                crate::cells::package_registry::artifacts::SetPackageTagOutcome::Updated {
                    ..
                } => Ok(Json(json!({ "ok": true })).into_response()),
                crate::cells::package_registry::artifacts::SetPackageTagOutcome::TargetNotFound => {
                    Err(ProtocolError::not_found("target package version not found"))
                }
                crate::cells::package_registry::artifacts::SetPackageTagOutcome::Conflict {
                    ..
                } => Err(ProtocolError::conflict("dist-tag revision conflict")),
            }
        }
        Method::DELETE => {
            // Removing a tag moves a pointer, like adding one; content is untouched.
            let auth = authorize_protocol(
                server,
                headers,
                owner,
                registry,
                ECOSYSTEM_NPM,
                ProtocolAction::Write,
            )
            .await?;
            cells(server)
                .map_err(ProtocolError::from)?
                .command::<DeletePackageTag>(
                    Address::PackageRegistry(auth.registry.id),
                    cell_identity().map_err(ProtocolError::from)?,
                    DeletePackageTagInput {
                        package: package.to_owned(),
                        tag: tag.to_owned(),
                        actor: auth.actor,
                    },
                )
                .await?;
            Ok(Json(json!({ "ok": true })).into_response())
        }
        _ => Err(ProtocolError::method_not_allowed()),
    }
}

async fn handle_npm_publish(
    server: &Server,
    headers: &HeaderMap,
    owner: &str,
    registry: &str,
    package: &str,
    body: Body,
) -> Result<Response, ProtocolError> {
    let auth = authorize_protocol(
        server,
        headers,
        owner,
        registry,
        ECOSYSTEM_NPM,
        ProtocolAction::Write,
    )
    .await?;
    let (_reservation, raw) = read_upload(server, headers, body, MAX_NPM_PUBLISH_BYTES).await?;
    let payload: Value = serde_json::from_slice(&raw)
        .map_err(|_| ProtocolError::bad_request("invalid npm publish JSON"))?;

    let versions = payload
        .get("versions")
        .and_then(Value::as_object)
        .ok_or_else(|| ProtocolError::bad_request("missing npm versions map"))?;
    let Some(attachments) = payload
        .get("_attachments")
        .and_then(Value::as_object)
        .filter(|attachments| !attachments.is_empty())
    else {
        return set_npm_deprecations(server, &auth, package, versions).await;
    };

    let dist_tags = payload
        .get("dist-tags")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    let (attachment_name, attachment_obj) = attachments
        .iter()
        .next()
        .ok_or_else(|| ProtocolError::bad_request("no tarball in _attachments"))?;
    let filename = attachment_name
        .rsplit('/')
        .next()
        .unwrap_or(attachment_name)
        .to_owned();
    let encoded_data = attachment_obj
        .get("data")
        .and_then(Value::as_str)
        .ok_or_else(|| ProtocolError::bad_request("attachment missing base64 data"))?;
    let decoded_tarball = STANDARD
        .decode(encoded_data)
        .map_err(|_| ProtocolError::bad_request("invalid base64 tarball data"))?;

    let (version_key, ver_meta) = versions
        .iter()
        .next()
        .ok_or_else(|| ProtocolError::bad_request("versions map cannot be empty"))?;
    let version = ver_meta
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or(version_key)
        .to_owned();
    let display_name = ver_meta
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(package)
        .to_owned();

    let tags: Vec<String> = dist_tags
        .iter()
        .filter(|(_, val)| val.as_str() == Some(version.as_str()))
        .map(|(k, _)| k.clone())
        .collect();

    let summary = ver_meta
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let license = ver_meta
        .get("license")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let author = ver_meta.get("author").and_then(|a| {
        a.as_str()
            .map(ToOwned::to_owned)
            .or_else(|| a.get("name").and_then(Value::as_str).map(ToOwned::to_owned))
    });
    let homepage = ver_meta
        .get("homepage")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    // npm 7 and later send the README in the version manifest, older clients
    // beside it.
    let description = [payload.get("readme"), ver_meta.get("readme")]
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .find(|readme| !readme.is_empty())
        .unwrap_or(&summary)
        .to_owned();

    // The README is kept once, as the description that full packuments
    // serve, rather than in the metadata every index page carries.
    let mut clean_meta = ver_meta.clone();
    if let Some(obj) = clean_meta.as_object_mut() {
        obj.remove("dist");
        obj.remove("readme");
    }

    stage_and_commit_asset(
        server,
        &auth,
        Bytes::from(decoded_tarball),
        CommitAssetParams {
            package: package.to_owned(),
            display_name,
            version,
            summary,
            description,
            license,
            author,
            homepage,
            metadata_json: Some(clean_meta.to_string()),
            filename,
            media_type: "application/gzip".to_owned(),
            asset_metadata_json: None,
            tags,
            allow_multi_asset: false,
        },
    )
    .await?;

    Ok((StatusCode::CREATED, Json(json!({ "ok": true }))).into_response())
}

/// Applies `npm deprecate`, which re-sends the packument without attachments
/// and sets `deprecated` (empty to undo) on the versions it changes. The message
/// is the version's yank reason, which packuments serve as `deprecated`.
async fn set_npm_deprecations(
    server: &Server,
    auth: &AuthorizedProtocol,
    package: &str,
    versions: &Map<String, Value>,
) -> Result<Response, ProtocolError> {
    let current = indexed_versions(server, auth, Some(package)).await?;
    // A publish that lost its tarball must still fail rather than look applied.
    if versions
        .keys()
        .any(|version| !current.iter().any(|v| &v.version == version))
    {
        return Err(ProtocolError::bad_request("missing npm _attachments map"));
    }
    for ver in &current {
        let Some(message) = versions
            .get(&ver.version)
            .and_then(|meta| meta.get("deprecated"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        if message.len() > MAX_YANK_REASON_BYTES {
            return Err(ProtocolError::bad_request(format!(
                "deprecation messages are limited to {MAX_YANK_REASON_BYTES} bytes"
            )));
        }
        let reason = (!message.is_empty()).then(|| message.to_owned());
        // Clients echo every served message; only changed ones are edits.
        if reason == deprecation(ver) {
            continue;
        }
        auth.grant.recheck(server, &auth.registry).await?;
        let outcome = cells(server)?
            .command::<SetPackageYank>(
                Address::PackageRegistry(auth.registry.id),
                cell_identity()?,
                SetPackageYankInput {
                    package: package.to_owned(),
                    version: ver.version.clone(),
                    yanked: reason.is_some(),
                    reason,
                    actor: auth.actor.clone(),
                },
            )
            .await?
            .output;
        yank_applied(outcome, "package version not found")?;
    }
    Ok(Json(json!({ "ok": true })).into_response())
}

/// Applies `npm unpublish`. npm removes versions by writing the packument back
/// without them (`PUT {pkg}/-rev/{rev}`) and then deleting their tarballs, or
/// removes a whole package with `DELETE {pkg}/-rev/{rev}`. Each removal is the
/// registry's soft delete, which owners can restore within its window.
async fn handle_npm_unpublish(
    server: &Server,
    headers: &HeaderMap,
    owner: &str,
    registry: &str,
    target: &str,
    method: Method,
    body: Body,
) -> Result<Response, ProtocolError> {
    let auth = authorize_protocol(
        server,
        headers,
        owner,
        registry,
        ECOSYSTEM_NPM,
        ProtocolAction::Delete,
    )
    .await?;
    let (package, removed, retag) = match (method, target.rsplit_once("/-/")) {
        (Method::DELETE, Some((path, filename))) => {
            let package = tarball_package(path)?;
            let unscoped = package.rsplit('/').next().unwrap_or(&package);
            let Some(version) = filename
                .strip_prefix(unscoped)
                .and_then(|rest| rest.strip_prefix('-'))
                .and_then(|rest| rest.strip_suffix(".tgz"))
                .map(ToOwned::to_owned)
            else {
                return Err(ProtocolError::not_found("npm tarball not found"));
            };
            (package, vec![version], Vec::new())
        }
        (Method::DELETE, None) => {
            let package = normalize_npm_name(target)?;
            let versions = indexed_versions(server, &auth, Some(&package)).await?;
            if versions.is_empty() {
                return Err(ProtocolError::not_found("npm package not found"));
            }
            let removed = versions.into_iter().map(|v| v.version);
            (package, removed.collect(), Vec::new())
        }
        (Method::PUT, None) => {
            let package = normalize_npm_name(target)?;
            let (_reservation, raw) =
                read_upload(server, headers, body, MAX_NPM_PUBLISH_BYTES).await?;
            let payload: Value = serde_json::from_slice(&raw)
                .map_err(|_| ProtocolError::bad_request("invalid npm packument JSON"))?;
            let kept = payload
                .get("versions")
                .and_then(Value::as_object)
                .ok_or_else(|| ProtocolError::bad_request("missing npm versions map"))?;
            let versions = indexed_versions(server, &auth, Some(&package)).await?;
            if versions.is_empty() {
                return Err(ProtocolError::not_found("npm package not found"));
            }
            let (remaining, removed): (Vec<String>, Vec<String>) = versions
                .into_iter()
                .map(|v| v.version)
                .partition(|version| kept.contains_key(version));
            // Deleting a version drops its tags. Keep those the client moved to a
            // remaining version, as npm does for `latest`.
            let retag = package_tags(server, auth.registry.id, &package)
                .await?
                .into_iter()
                .filter(|tag| removed.contains(&tag.version))
                .filter_map(|tag| {
                    let moved = payload.get("dist-tags")?.get(&tag.tag)?.as_str()?;
                    remaining
                        .iter()
                        .any(|version| version == moved)
                        .then(|| (tag.tag, moved.to_owned()))
                })
                .collect();
            (package, removed, retag)
        }
        _ => return Err(ProtocolError::method_not_allowed()),
    };
    // Each edit commits independently. The account may lose its owner role
    // while we read the packument or remove an earlier version.
    for version in removed {
        auth.grant.recheck(server, &auth.registry).await?;
        cells(server)?
            .command::<SoftDeletePackageVersion>(
                Address::PackageRegistry(auth.registry.id),
                cell_identity()?,
                PackageVersionActionInput {
                    package: package.clone(),
                    version,
                    actor: auth.actor.clone(),
                },
            )
            .await?;
    }
    for (tag, target_version) in retag {
        auth.grant.recheck(server, &auth.registry).await?;
        cells(server)?
            .command::<SetPackageTag>(
                Address::PackageRegistry(auth.registry.id),
                cell_identity()?,
                SetPackageTagInput {
                    package: package.clone(),
                    tag,
                    target_version,
                    expected_revision: None,
                    actor: auth.actor.clone(),
                },
            )
            .await?;
    }
    Ok(Json(json!({ "ok": true })).into_response())
}

/// npm deletes a tarball at its URL path joined onto the registry URL, which
/// repeats the registry prefix, so the package is the path's last one or two
/// (scoped) segments.
fn tarball_package(path: &str) -> Result<String, ProtocolError> {
    let mut segments = path.rsplit('/');
    let name = segments.next().unwrap_or_default();
    match segments.next().filter(|scope| scope.starts_with('@')) {
        Some(scope) => normalize_npm_name(&format!("{scope}/{name}")),
        None => normalize_npm_name(name),
    }
}

/// A version's description: the README npm published with it.
async fn description(
    server: &Server,
    auth: &AuthorizedProtocol,
    version: &IndexedVersion,
) -> Result<String, ProtocolError> {
    Ok(cells(server)?
        .query::<ResolvePackageAsset>(
            Address::PackageRegistry(auth.registry.id),
            None,
            ResolvePackageAssetInput {
                package: Some(version.package.clone()),
                version: Some(version.version.clone()),
                filename: None,
            },
        )
        .await?
        .output
        .map(|resolved| resolved.version.description)
        .unwrap_or_default())
}

/// The packument of `versions`, oldest first, whose tarballs are under
/// `tarballs`.
fn build_packument(
    tarballs: &str,
    package: &str,
    versions: &[IndexedVersion],
    tags: &[PackageTagView],
    readme: String,
    abbreviated: bool,
) -> Value {
    let mut dist_tags = Map::new();
    for tag in tags {
        dist_tags.insert(tag.tag.clone(), Value::String(tag.version.clone()));
    }
    if !dist_tags.contains_key("latest")
        && let Some(newest) = versions.last()
    {
        dist_tags.insert("latest".to_owned(), Value::String(newest.version.clone()));
    }

    let mut versions_map = Map::new();
    let mut time_map = Map::new();

    for ver in versions {
        let mut ver_obj: Map<String, Value> = ver
            .metadata_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Map<String, Value>>(raw).ok())
            .unwrap_or_default();

        ver_obj.insert("name".into(), Value::String(package.to_owned()));
        ver_obj.insert("version".into(), Value::String(ver.version.clone()));
        if let Some(reason) = deprecation(ver) {
            ver_obj.insert("deprecated".into(), Value::String(reason));
        }

        if let Some(file) = &ver.file {
            let mut dist = Map::new();
            dist.insert(
                "tarball".into(),
                Value::String(format!("{tarballs}{}", file.filename)),
            );
            if let Some(shasum) = &file.sha1 {
                dist.insert("shasum".into(), Value::String(shasum.clone()));
            }
            if let Some(sri) = &file.sha512_sri {
                dist.insert("integrity".into(), Value::String(sri.clone()));
            }
            ver_obj.insert("dist".into(), Value::Object(dist));
        }

        if abbreviated {
            let mut mini = Map::new();
            for key in [
                "name",
                "version",
                "dependencies",
                "devDependencies",
                "optionalDependencies",
                "peerDependencies",
                "bin",
                "directories",
                "engines",
                "dist",
                "deprecated",
                "os",
                "cpu",
            ] {
                if let Some(v) = ver_obj.get(key) {
                    mini.insert(key.to_owned(), v.clone());
                }
            }
            versions_map.insert(ver.version.clone(), Value::Object(mini));
        } else {
            versions_map.insert(ver.version.clone(), Value::Object(ver_obj));
        }

        time_map.insert(ver.version.clone(), npm_time(ver.created_at_ms));
    }
    let modified = versions
        .iter()
        .map(|v| v.updated_at_ms)
        .chain(tags.iter().map(|t| t.updated_at_ms))
        .max()
        .map_or(Value::Null, npm_time);
    if let Some(created) = versions.iter().map(|v| v.created_at_ms).min() {
        time_map.insert("created".into(), npm_time(created));
    }
    time_map.insert("modified".into(), modified.clone());

    if abbreviated {
        json!({
            "name": package,
            "modified": modified,
            "dist-tags": dist_tags,
            "versions": versions_map,
        })
    } else {
        json!({
            "_id": package,
            "name": package,
            "dist-tags": dist_tags,
            "versions": versions_map,
            "time": time_map,
            "readme": readme,
        })
    }
}

/// The `deprecated` message npm clients see for a version; yanks are deprecations.
fn deprecation(version: &IndexedVersion) -> Option<String> {
    version.yanked.then(|| {
        version
            .yank_reason
            .clone()
            .unwrap_or_else(|| "This version has been deprecated".to_owned())
    })
}

/// npm clients `Date.parse` packument times and drop every version whose time is
/// not a date, so install fails with ENOVERSIONS unless these are ISO 8601.
fn npm_time(ms: u64) -> Value {
    time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
        .ok()
        .and_then(|at| {
            at.format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
        .map_or(Value::Null, Value::String)
}

pub(crate) fn normalize_npm_name(raw: &str) -> Result<String, ProtocolError> {
    let decoded = urlencoding::decode(raw)
        .map_err(|_| ProtocolError::bad_request("invalid npm package URL encoding"))?;
    let trimmed = decoded.trim().trim_matches('/');
    if trimmed.is_empty() || trimmed.len() > 214 || trimmed.contains("..") {
        return Err(ProtocolError::bad_request("invalid npm package name"));
    }
    if let Some(rest) = trimmed.strip_prefix('@') {
        let Some((scope, pkg)) = rest.split_once('/') else {
            return Err(ProtocolError::bad_request(
                "scoped npm name must be @scope/name",
            ));
        };
        if !valid_npm_part(scope) || !valid_npm_part(pkg) {
            return Err(ProtocolError::bad_request(
                "invalid scoped npm package name",
            ));
        }
        return Ok(format!(
            "@{}/{}",
            scope.to_ascii_lowercase(),
            pkg.to_ascii_lowercase()
        ));
    }
    if !valid_npm_part(trimmed) {
        return Err(ProtocolError::bad_request("invalid npm package name"));
    }
    Ok(trimmed.to_ascii_lowercase())
}

fn valid_npm_part(part: &str) -> bool {
    !part.is_empty()
        && !part.starts_with('.')
        && !part.starts_with('_')
        && part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}
