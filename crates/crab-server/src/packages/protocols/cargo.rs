use std::sync::Arc;

use axum::{
    Json,
    body::Body,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use serde_json::{Value, json};

use super::{
    CommitAssetParams, ProtocolAction, ProtocolError, authorize_protocol, public_base_url,
    read_upload, stage_and_commit_asset, stream_blob_response,
};
use crate::{
    cells::{
        Address,
        package_registry::artifacts::{
            ListActivePackageVersions, ListPackageSummaries, ResolvePackageAsset,
            ResolvePackageAssetInput, SetPackageYank, SetPackageYankInput,
        },
    },
    packages::{ECOSYSTEM_CARGO, cell_identity, cells},
    server::Server,
};

const MAX_CARGO_PUBLISH_BYTES: usize = 64 * 1024 * 1024;

pub(super) async fn dispatch(
    State(server): State<Arc<Server>>,
    Path((owner, registry, tail)): Path<(String, String, String)>,
    RawQuery(query): RawQuery,
    method: Method,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, ProtocolError> {
    let trimmed = tail.trim_start_matches('/');
    if trimmed == "index/config.json" {
        if !matches!(method, Method::GET | Method::HEAD) {
            return Err(ProtocolError::method_not_allowed());
        }
        let auth = authorize_protocol(
            &server,
            &headers,
            &owner,
            &registry,
            ECOSYSTEM_CARGO,
            ProtocolAction::Read,
        )
        .await?;
        let base = public_base_url(&headers, &server);
        let config = json!({
            "dl": format!("{base}/pkg/{owner}/{registry}/cargo/api/v1/crates/{{crate}}/{{version}}/download"),
            "api": format!("{base}/pkg/{owner}/{registry}/cargo"),
            "auth-required": auth.registry.visibility != crate::cells::package_registry::RegistryVisibility::Public,
        });
        return Ok(Json(config).into_response());
    }

    if let Some(index_tail) = trimmed.strip_prefix("index/") {
        if !matches!(method, Method::GET | Method::HEAD) {
            return Err(ProtocolError::method_not_allowed());
        }
        return handle_sparse_index(
            &server,
            &headers,
            &owner,
            &registry,
            index_tail,
            method == Method::HEAD,
        )
        .await;
    }

    if trimmed == "api/v1/crates/new" {
        if method != Method::PUT {
            return Err(ProtocolError::method_not_allowed());
        }
        return handle_cargo_publish(&server, &headers, &owner, &registry, body).await;
    }

    if trimmed == "api/v1/crates" {
        if method != Method::GET {
            return Err(ProtocolError::method_not_allowed());
        }
        return handle_cargo_search(&server, &headers, &owner, &registry, query.as_deref()).await;
    }

    if let Some(rest) = trimmed.strip_prefix("api/v1/crates/") {
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() == 3 {
            let crate_norm = normalize_cargo_name(parts[0])?;
            let version = parts[1];
            let action = parts[2];
            if action == "download" && matches!(method, Method::GET | Method::HEAD) {
                let auth = authorize_protocol(
                    &server,
                    &headers,
                    &owner,
                    &registry,
                    ECOSYSTEM_CARGO,
                    ProtocolAction::Read,
                )
                .await?;
                let detail = cells(&server)
                    .map_err(ProtocolError::from)?
                    .query::<ListActivePackageVersions>(
                        Address::PackageRegistry(auth.registry.id),
                        None,
                        crate_norm.clone(),
                    )
                    .await?
                    .output
                    .ok_or_else(|| ProtocolError::not_found("crate not found"))?;
                let display_filename = format!("{}-{version}.crate", detail.display_name);
                let norm_filename = format!("{crate_norm}-{version}.crate");
                let resolved = {
                    let first = cells(&server)
                        .map_err(ProtocolError::from)?
                        .query::<ResolvePackageAsset>(
                            Address::PackageRegistry(auth.registry.id),
                            None,
                            ResolvePackageAssetInput {
                                package: crate_norm.clone(),
                                version: Some(version.to_owned()),
                                filename: display_filename,
                            },
                        )
                        .await?
                        .output;
                    if first.is_some() {
                        first
                    } else {
                        cells(&server)
                            .map_err(ProtocolError::from)?
                            .query::<ResolvePackageAsset>(
                                Address::PackageRegistry(auth.registry.id),
                                None,
                                ResolvePackageAssetInput {
                                    package: crate_norm,
                                    version: Some(version.to_owned()),
                                    filename: norm_filename,
                                },
                            )
                            .await?
                            .output
                    }
                }
                .ok_or_else(|| ProtocolError::not_found("crate version download not found"))?;
                return stream_blob_response(
                    &server,
                    &auth.registry,
                    &resolved.blob,
                    "application/x-tar",
                    &headers,
                    method == Method::HEAD,
                )
                .await;
            }
            if (action == "yank" && method == Method::DELETE)
                || (action == "unyank" && method == Method::PUT)
            {
                let yanked = action == "yank";
                let auth = authorize_protocol(
                    &server,
                    &headers,
                    &owner,
                    &registry,
                    ECOSYSTEM_CARGO,
                    ProtocolAction::Write,
                )
                .await?;
                let updated = cells(&server)
                    .map_err(ProtocolError::from)?
                    .command::<SetPackageYank>(
                        Address::PackageRegistry(auth.registry.id),
                        cell_identity().map_err(ProtocolError::from)?,
                        SetPackageYankInput {
                            package: crate_norm,
                            version: version.to_owned(),
                            yanked,
                            reason: None,
                            actor: auth.actor,
                        },
                    )
                    .await?
                    .output;
                if updated.is_none() {
                    return Err(ProtocolError::not_found("crate version not found"));
                }
                return Ok(Json(json!({ "ok": true })).into_response());
            }
        }
    }

    Err(ProtocolError::not_found("unknown Cargo registry endpoint"))
}

/// Answers `cargo search` the way crates.io does: crates whose name contains
/// the query, limited to `per_page`, with the total number of matches.
async fn handle_cargo_search(
    server: &Server,
    headers: &HeaderMap,
    owner: &str,
    registry: &str,
    query: Option<&str>,
) -> Result<Response, ProtocolError> {
    let auth = authorize_protocol(
        server,
        headers,
        owner,
        registry,
        ECOSYSTEM_CARGO,
        ProtocolAction::Read,
    )
    .await?;
    let mut text = String::new();
    let mut per_page = 10;
    for (key, value) in url::form_urlencoded::parse(query.unwrap_or_default().as_bytes()) {
        match key.as_ref() {
            "q" => text = value.trim().to_ascii_lowercase().replace('_', "-"),
            "per_page" => per_page = value.parse().unwrap_or(per_page).clamp(1, 100),
            _ => {}
        }
    }
    let matches = cells(server)?
        .query::<ListPackageSummaries>(Address::PackageRegistry(auth.registry.id), None, text)
        .await?
        .output;
    let crates: Vec<Value> = matches
        .iter()
        .take(per_page)
        .map(|summary| {
            json!({
                "name": summary.display_name,
                "max_version": summary.latest_version.clone().unwrap_or_default(),
                "description": summary.summary,
            })
        })
        .collect();
    Ok(Json(json!({ "crates": crates, "meta": { "total": matches.len() } })).into_response())
}

async fn handle_sparse_index(
    server: &Server,
    headers: &HeaderMap,
    owner: &str,
    registry: &str,
    index_tail: &str,
    head_only: bool,
) -> Result<Response, ProtocolError> {
    let raw_name = extract_sparse_crate_name(index_tail)?;
    let crate_norm = normalize_cargo_name(raw_name)?;
    let auth = authorize_protocol(
        server,
        headers,
        owner,
        registry,
        ECOSYSTEM_CARGO,
        ProtocolAction::Read,
    )
    .await?;
    let Some(detail) = cells(server)
        .map_err(ProtocolError::from)?
        .query::<ListActivePackageVersions>(
            Address::PackageRegistry(auth.registry.id),
            None,
            crate_norm,
        )
        .await?
        .output
    else {
        return Err(ProtocolError::not_found("crate index entry not found"));
    };

    let mut lines = String::new();
    for ver in detail.versions.iter().rev() {
        let Some(asset) = ver.assets.first() else {
            continue;
        };
        let cksum = asset
            .digest
            .strip_prefix("sha256:")
            .unwrap_or(&asset.digest);
        let meta: Value = ver
            .record
            .metadata_json
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_else(|| json!({}));
        let deps = meta.get("deps").cloned().unwrap_or_else(|| json!([]));
        let features = meta.get("features").cloned().unwrap_or_else(|| json!({}));
        let entry = json!({
            "name": detail.display_name,
            "vers": ver.record.version,
            "deps": deps,
            "cksum": cksum,
            "features": features,
            "yanked": ver.record.yanked,
            "links": meta.get("links").cloned().unwrap_or(Value::Null),
            "rust_version": meta.get("rust_version").cloned().unwrap_or(Value::Null),
            "v": 2,
        });
        let line = serde_json::to_string(&entry)
            .map_err(|_| ProtocolError::unavailable("failed to encode sparse index line"))?;
        lines.push_str(&line);
        lines.push('\n');
    }

    let bytes = lines.into_bytes();
    let len = bytes.len();
    let mut resp = if head_only {
        StatusCode::OK.into_response()
    } else {
        (StatusCode::OK, bytes).into_response()
    };
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    if let Ok(cl) = HeaderValue::from_str(&len.to_string()) {
        resp.headers_mut().insert(header::CONTENT_LENGTH, cl);
    }
    Ok(resp)
}

async fn handle_cargo_publish(
    server: &Server,
    headers: &HeaderMap,
    owner: &str,
    registry: &str,
    body: Body,
) -> Result<Response, ProtocolError> {
    let auth = authorize_protocol(
        server,
        headers,
        owner,
        registry,
        ECOSYSTEM_CARGO,
        ProtocolAction::Write,
    )
    .await?;
    let (_reservation, raw) = read_upload(server, headers, body, MAX_CARGO_PUBLISH_BYTES).await?;
    if raw.len() < 8 {
        return Err(ProtocolError::bad_request("truncated Cargo publish body"));
    }
    let meta_len = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize;
    let meta_end = 4_usize
        .checked_add(meta_len)
        .filter(|&end| end + 4 <= raw.len())
        .ok_or_else(|| ProtocolError::bad_request("invalid Cargo metadata length prefix"))?;
    let mut meta: Value = serde_json::from_slice(&raw[4..meta_end])
        .map_err(|_| ProtocolError::bad_request("invalid Cargo publish JSON metadata"))?;
    let crate_len = u32::from_le_bytes([
        raw[meta_end],
        raw[meta_end + 1],
        raw[meta_end + 2],
        raw[meta_end + 3],
    ]) as usize;
    let crate_start = meta_end + 4;
    let crate_end = crate_start
        .checked_add(crate_len)
        .filter(|&end| end <= raw.len())
        .ok_or_else(|| ProtocolError::bad_request("invalid Cargo crate payload length prefix"))?;
    let crate_bytes = Bytes::copy_from_slice(&raw[crate_start..crate_end]);

    let display_name = meta
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| ProtocolError::bad_request("missing crate name"))?
        .to_owned();
    let package = normalize_cargo_name(&display_name)?;
    let version = meta
        .get("vers")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty() && !v.contains('/'))
        .ok_or_else(|| ProtocolError::bad_request("missing crate vers"))?
        .to_owned();

    let summary = meta
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let license = meta
        .get("license")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let homepage = meta
        .get("homepage")
        .or_else(|| meta.get("repository"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let filename = format!("{display_name}-{version}.crate");
    let deps = match meta.get("deps").and_then(Value::as_array) {
        Some(deps) => deps
            .iter()
            .map(index_dependency)
            .collect::<Result<Vec<_>, _>>()?,
        None => Vec::new(),
    };
    if let Some(fields) = meta.as_object_mut() {
        fields.insert("deps".to_owned(), Value::Array(deps));
    }

    stage_and_commit_asset(
        server,
        &auth,
        crate_bytes,
        CommitAssetParams {
            package,
            display_name,
            version,
            summary: summary.clone(),
            description: meta
                .get("readme")
                .and_then(Value::as_str)
                .unwrap_or(&summary)
                .to_owned(),
            license,
            author: meta
                .get("authors")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            homepage,
            metadata_json: Some(meta.to_string()),
            filename,
            media_type: "application/x-tar".to_owned(),
            asset_metadata_json: None,
            tags: Vec::new(),
            allow_multi_asset: false,
        },
    )
    .await?;

    Ok(Json(json!({
        "warnings": {
            "invalid_categories": [],
            "invalid_badges": [],
            "other": []
        }
    }))
    .into_response())
}

/// Converts one `cargo publish` dependency into its sparse index form.
///
/// Publish names the real package plus the manifest rename; the index names the
/// rename, moves the real name to `package`, and calls the requirement `req`.
/// Cargo rejects publish-shaped entries, so no dependent crate could resolve.
fn index_dependency(dep: &Value) -> Result<Value, ProtocolError> {
    let text = |key: &str| dep.get(key).and_then(Value::as_str);
    let (Some(package), Some(req)) = (text("name"), text("version_req")) else {
        return Err(ProtocolError::bad_request(
            "invalid Cargo dependency metadata",
        ));
    };
    let (name, renamed) = match text("explicit_name_in_toml") {
        Some(rename) => (rename, Some(package)),
        None => (package, None),
    };
    let field = |key: &str, default: Value| dep.get(key).cloned().unwrap_or(default);
    Ok(json!({
        "name": name,
        "req": req,
        "features": field("features", json!([])),
        "optional": field("optional", Value::Bool(false)),
        "default_features": field("default_features", Value::Bool(true)),
        "target": field("target", Value::Null),
        "kind": field("kind", json!("normal")),
        "registry": field("registry", Value::Null),
        "package": renamed,
    }))
}

fn extract_sparse_crate_name(index_tail: &str) -> Result<&str, ProtocolError> {
    let parts: Vec<&str> = index_tail.trim_matches('/').split('/').collect();
    match parts.as_slice() {
        ["1", name] | ["2", name] | ["3", _, name] | [_, _, name] => Ok(name),
        _ => Err(ProtocolError::not_found("invalid sparse index path")),
    }
}

pub(crate) fn normalize_cargo_name(raw: &str) -> Result<String, ProtocolError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(ProtocolError::bad_request("invalid Cargo crate name"));
    }
    Ok(trimmed.to_ascii_lowercase().replace('_', "-"))
}
