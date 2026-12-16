use std::{collections::BTreeMap, sync::Arc};

use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use serde_json::json;

use super::{
    CommitAssetParams, ProtocolAction, ProtocolError, authorize_protocol, stage_and_commit_asset,
    stream_blob_response,
};
use crate::{
    cells::{
        Address,
        package_registry::artifacts::{
            ListActivePackageVersions, ListPackageSummaries, ResolvePackageAsset,
            ResolvePackageAssetInput,
        },
    },
    packages::{ECOSYSTEM_PYPI, cells},
    server::Server,
};

const MAX_PYPI_UPLOAD_BYTES: usize = 256 * 1024 * 1024;
const PYPI_SIMPLE_JSON_CT: &str = "application/vnd.pypi.simple.v1+json";

pub(super) async fn root(
    State(server): State<Arc<Server>>,
    Path((owner, registry)): Path<(String, String)>,
    method: Method,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, ProtocolError> {
    if method != Method::POST {
        return Err(ProtocolError::method_not_allowed());
    }
    handle_twine_upload(&server, &headers, &owner, &registry, body).await
}

pub(super) async fn dispatch(
    State(server): State<Arc<Server>>,
    Path((owner, registry, tail)): Path<(String, String, String)>,
    method: Method,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, ProtocolError> {
    let trimmed = tail.trim_matches('/');
    if trimmed.is_empty() || trimmed == "upload" {
        if method != Method::POST {
            return Err(ProtocolError::method_not_allowed());
        }
        return handle_twine_upload(&server, &headers, &owner, &registry, body).await;
    }

    if trimmed == "simple" {
        if !matches!(method, Method::GET | Method::HEAD) {
            return Err(ProtocolError::method_not_allowed());
        }
        return handle_simple_root(&server, &headers, &owner, &registry, method == Method::HEAD)
            .await;
    }

    if let Some(project) = trimmed.strip_prefix("simple/") {
        if !matches!(method, Method::GET | Method::HEAD) {
            return Err(ProtocolError::method_not_allowed());
        }
        return handle_simple_project(
            &server,
            &headers,
            &owner,
            &registry,
            project,
            method == Method::HEAD,
        )
        .await;
    }

    if let Some(rest) = trimmed.strip_prefix("files/") {
        if !matches!(method, Method::GET | Method::HEAD) {
            return Err(ProtocolError::method_not_allowed());
        }
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() != 3 {
            return Err(ProtocolError::not_found("invalid PyPI file path"));
        }
        let package = normalize_pep503_name(parts[0])?;
        let version = parts[1];
        let filename = parts[2];
        let auth = authorize_protocol(
            &server,
            &headers,
            &owner,
            &registry,
            ECOSYSTEM_PYPI,
            ProtocolAction::Read,
        )
        .await?;
        let Some(resolved) = cells(&server)
            .map_err(ProtocolError::from)?
            .query::<ResolvePackageAsset>(
                Address::PackageRegistry(auth.registry.id),
                None,
                ResolvePackageAssetInput {
                    package,
                    version: Some(version.to_owned()),
                    filename: filename.to_owned(),
                },
            )
            .await?
            .output
        else {
            return Err(ProtocolError::not_found("PyPI distribution file not found"));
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

    Err(ProtocolError::not_found("unknown PyPI endpoint"))
}

async fn handle_simple_root(
    server: &Server,
    headers: &HeaderMap,
    owner: &str,
    registry: &str,
    head_only: bool,
) -> Result<Response, ProtocolError> {
    let auth = authorize_protocol(
        server,
        headers,
        owner,
        registry,
        ECOSYSTEM_PYPI,
        ProtocolAction::Read,
    )
    .await?;
    let summaries = cells(server)
        .map_err(ProtocolError::from)?
        .query::<ListPackageSummaries>(
            Address::PackageRegistry(auth.registry.id),
            None,
            String::new(),
        )
        .await?
        .output;

    if wants_simple_json(headers) {
        let projects: Vec<_> = summaries
            .iter()
            .map(|p| json!({ "name": p.package }))
            .collect();
        let body = serde_json::to_vec(&json!({
            "meta": { "api-version": "1.1" },
            "projects": projects,
        }))
        .map_err(|_| ProtocolError::unavailable("failed to encode Simple API JSON"))?;
        return build_typed_response(PYPI_SIMPLE_JSON_CT, body, head_only);
    }

    let mut html = String::from(
        "<!DOCTYPE html><html><head><meta name=\"pypi:repository-version\" content=\"1.1\"></head><body>\n",
    );
    for pkg in &summaries {
        let escaped = escape_html(&pkg.package);
        html.push_str(&format!(
            "  <a href=\"/pkg/{owner}/{registry}/pypi/simple/{escaped}/\">{escaped}</a><br/>\n"
        ));
    }
    html.push_str("</body></html>\n");
    build_typed_response("text/html; charset=utf-8", html.into_bytes(), head_only)
}

async fn handle_simple_project(
    server: &Server,
    headers: &HeaderMap,
    owner: &str,
    registry: &str,
    raw_project: &str,
    head_only: bool,
) -> Result<Response, ProtocolError> {
    let project = normalize_pep503_name(raw_project)?;
    let auth = authorize_protocol(
        server,
        headers,
        owner,
        registry,
        ECOSYSTEM_PYPI,
        ProtocolAction::Read,
    )
    .await?;
    let Some(detail) = cells(server)
        .map_err(ProtocolError::from)?
        .query::<ListActivePackageVersions>(
            Address::PackageRegistry(auth.registry.id),
            None,
            project.clone(),
        )
        .await?
        .output
    else {
        return Err(ProtocolError::not_found("PyPI project not found"));
    };

    if wants_simple_json(headers) {
        let mut files = Vec::new();
        for ver in &detail.versions {
            let meta: serde_json::Value = ver
                .record
                .metadata_json
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_else(|| json!({}));
            let req_py = meta.get("requires_python").and_then(|v| v.as_str());
            for asset in &ver.assets {
                let sha256_hex = asset
                    .digest
                    .strip_prefix("sha256:")
                    .unwrap_or(&asset.digest);
                let mut hashes = json!({ "sha256": sha256_hex });
                if let Some(md5) = &asset.md5 {
                    hashes["md5"] = json!(md5);
                }
                let mut entry = json!({
                    "filename": asset.filename,
                    "url": format!(
                        "/pkg/{owner}/{registry}/pypi/files/{}/{}/{}",
                        project, ver.record.version, asset.filename
                    ),
                    "hashes": hashes,
                    "size": asset.size,
                });
                if let Some(rp) = req_py
                    && !rp.is_empty()
                {
                    entry["requires-python"] = json!(rp);
                }
                if ver.record.yanked {
                    entry["yanked"] = ver
                        .record
                        .yank_reason
                        .as_deref()
                        .map_or(json!(true), |r| json!(r));
                }
                files.push(entry);
            }
        }
        let body = serde_json::to_vec(&json!({
            "meta": { "api-version": "1.1" },
            "name": project,
            "files": files,
        }))
        .map_err(|_| ProtocolError::unavailable("failed to encode Simple API JSON"))?;
        return build_typed_response(PYPI_SIMPLE_JSON_CT, body, head_only);
    }

    let mut html = format!(
        "<!DOCTYPE html><html><head><meta name=\"pypi:repository-version\" content=\"1.1\"><title>Links for {}</title></head><body><h1>Links for {}</h1>\n",
        escape_html(&project),
        escape_html(&project)
    );
    for ver in &detail.versions {
        let meta: serde_json::Value = ver
            .record
            .metadata_json
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_else(|| json!({}));
        let req_py = meta.get("requires_python").and_then(|v| v.as_str());
        for asset in &ver.assets {
            let sha256_hex = asset
                .digest
                .strip_prefix("sha256:")
                .unwrap_or(&asset.digest);
            let href = format!(
                "/pkg/{owner}/{registry}/pypi/files/{}/{}/{}#sha256={sha256_hex}",
                escape_html(&project),
                escape_html(&ver.record.version),
                escape_html(&asset.filename)
            );
            let mut attrs = String::new();
            if let Some(rp) = req_py
                && !rp.is_empty()
            {
                attrs.push_str(&format!(" data-requires-python=\"{}\"", escape_html(rp)));
            }
            if ver.record.yanked {
                let reason = ver.record.yank_reason.as_deref().unwrap_or("yanked");
                attrs.push_str(&format!(" data-yanked=\"{}\"", escape_html(reason)));
            }
            html.push_str(&format!(
                "  <a href=\"{href}\"{attrs}>{}</a><br/>\n",
                escape_html(&asset.filename)
            ));
        }
    }
    html.push_str("</body></html>\n");
    build_typed_response("text/html; charset=utf-8", html.into_bytes(), head_only)
}

async fn handle_twine_upload(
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
        ECOSYSTEM_PYPI,
        ProtocolAction::Write,
    )
    .await?;
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| ProtocolError::bad_request("missing multipart Content-Type"))?;
    let boundary = extract_multipart_boundary(content_type)
        .ok_or_else(|| ProtocolError::bad_request("missing multipart boundary parameter"))?;

    let (_reservation, raw) =
        super::read_upload(server, headers, body, MAX_PYPI_UPLOAD_BYTES).await?;
    let mut form = parse_multipart(&raw, &boundary)?;

    let raw_name = form
        .first_text("name")
        .ok_or_else(|| ProtocolError::bad_request("missing package name field"))?
        .to_owned();
    let package = normalize_pep503_name(&raw_name)?;
    let version = form
        .first_text("version")
        .filter(|v| !v.is_empty() && !v.contains('/'))
        .ok_or_else(|| ProtocolError::bad_request("missing or invalid version field"))?
        .to_owned();

    let (filename, file_bytes) = form
        .file
        .take()
        .ok_or_else(|| ProtocolError::bad_request("missing distribution content file"))?;
    if filename.is_empty() || filename.contains('/') || filename.contains("..") {
        return Err(ProtocolError::bad_request("invalid PyPI filename"));
    }

    let digests = super::asset_digests(file_bytes.clone())
        .await
        .ok_or_else(|| ProtocolError::unavailable("failed to hash PyPI distribution"))?;
    if let Some(declared_sha) = form.first_text("sha256_digest").filter(|s| !s.is_empty()) {
        let normalized_sha = format!("sha256:{}", declared_sha.to_ascii_lowercase());
        if normalized_sha != digests.sha256 {
            return Err(ProtocolError::bad_request(
                "declared sha256_digest does not match uploaded file",
            ));
        }
    }
    if let Some(declared_md5) = form.first_text("md5_digest").filter(|s| !s.is_empty())
        && !declared_md5.eq_ignore_ascii_case(&digests.md5)
    {
        return Err(ProtocolError::bad_request(
            "declared md5_digest does not match uploaded file",
        ));
    }

    let summary = form.first_text("summary").unwrap_or("").to_owned();
    let description = form.first_text("description").unwrap_or("").to_owned();
    let license = form
        .first_text("license")
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let author = form
        .first_text("author")
        .or_else(|| form.first_text("author_email"))
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let homepage = form
        .first_text("home_page")
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let meta_json = json!({
        "requires_python": form.first_text("requires_python"),
        "requires_dist": form.fields.get("requires_dist").cloned().unwrap_or_default(),
        "classifiers": form.fields.get("classifiers").cloned().unwrap_or_default(),
        "metadata_version": form.first_text("metadata_version"),
        "filetype": form.first_text("filetype"),
        "pyversion": form.first_text("pyversion"),
    });
    let asset_meta = json!({
        "filetype": form.first_text("filetype"),
        "pyversion": form.first_text("pyversion"),
    });
    let media_type = if filename.ends_with(".whl") {
        "application/zip"
    } else if filename.ends_with(".tar.gz") || filename.ends_with(".tgz") {
        "application/gzip"
    } else {
        "application/octet-stream"
    };

    stage_and_commit_asset(
        server,
        &auth,
        file_bytes,
        CommitAssetParams {
            package,
            display_name: raw_name.trim().to_owned(),
            version,
            summary,
            description,
            license,
            author,
            homepage,
            metadata_json: Some(meta_json.to_string()),
            filename,
            media_type: media_type.to_owned(),
            asset_metadata_json: Some(asset_meta.to_string()),
            tags: Vec::new(),
            allow_multi_asset: true,
        },
    )
    .await?;

    Ok((StatusCode::OK, "OK").into_response())
}

fn wants_simple_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|accept| accept.contains(PYPI_SIMPLE_JSON_CT))
}

fn build_typed_response(
    content_type: &'static str,
    body: Vec<u8>,
    head_only: bool,
) -> Result<Response, ProtocolError> {
    let len = body.len();
    let mut resp = if head_only {
        StatusCode::OK.into_response()
    } else {
        (StatusCode::OK, body).into_response()
    };
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    if let Ok(cl) = HeaderValue::from_str(&len.to_string()) {
        resp.headers_mut().insert(header::CONTENT_LENGTH, cl);
    }
    Ok(resp)
}

pub(crate) fn normalize_pep503_name(raw: &str) -> Result<String, ProtocolError> {
    let trimmed = raw.trim().trim_matches('/');
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err(ProtocolError::bad_request("invalid PyPI project name"));
    }
    let mut out = String::with_capacity(trimmed.len());
    let mut prev_dash = false;
    for ch in trimmed.chars() {
        if matches!(ch, '-' | '_' | '.') {
            if !prev_dash && !out.is_empty() {
                out.push('-');
                prev_dash = true;
            }
        } else if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else {
            return Err(ProtocolError::bad_request(
                "invalid PyPI project name character",
            ));
        }
    }
    let out = out.trim_end_matches('-').to_owned();
    if out.is_empty() {
        return Err(ProtocolError::bad_request("invalid PyPI project name"));
    }
    Ok(out)
}

fn escape_html(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

struct ParsedMultipart {
    fields: BTreeMap<String, Vec<String>>,
    file: Option<(String, Bytes)>,
}

impl ParsedMultipart {
    fn first_text(&self, name: &str) -> Option<&str> {
        self.fields
            .get(name)
            .and_then(|vals| vals.first())
            .map(String::as_str)
    }
}

fn extract_multipart_boundary(content_type: &str) -> Option<String> {
    for part in content_type.split(';').skip(1) {
        let trimmed = part.trim();
        if let Some(rest) = trimmed
            .strip_prefix("boundary=")
            .or_else(|| trimmed.strip_prefix("BOUNDARY="))
        {
            let cleaned = rest.trim().trim_matches('"');
            if !cleaned.is_empty() {
                return Some(cleaned.to_owned());
            }
        }
    }
    None
}

fn parse_multipart(raw: &[u8], boundary: &str) -> Result<ParsedMultipart, ProtocolError> {
    let marker = format!("--{boundary}").into_bytes();
    let mut pos = find_subslice(raw, &marker, 0)
        .ok_or_else(|| ProtocolError::bad_request("multipart boundary not found in body"))?;
    let mut fields: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut file: Option<(String, Bytes)> = None;

    while pos + marker.len() < raw.len() {
        pos += marker.len();
        if raw[pos..].starts_with(b"--") {
            break;
        }
        if raw[pos..].starts_with(b"\r\n") {
            pos += 2;
        } else if raw[pos..].starts_with(b"\n") {
            pos += 1;
        } else {
            return Err(ProtocolError::bad_request(
                "malformed multipart boundary line",
            ));
        }
        let Some(hdr_end_rel) = find_subslice(&raw[pos..], b"\r\n\r\n", 0) else {
            return Err(ProtocolError::bad_request(
                "malformed multipart part headers",
            ));
        };
        let hdr_bytes = &raw[pos..pos + hdr_end_rel];
        let body_start = pos + hdr_end_rel + 4;
        let Some(next_boundary_rel) = find_subslice(&raw[body_start..], &marker, 0) else {
            return Err(ProtocolError::bad_request("unterminated multipart part"));
        };
        let mut body_end = body_start + next_boundary_rel;
        if body_end >= body_start + 2 && &raw[body_end - 2..body_end] == b"\r\n" {
            body_end -= 2;
        } else if body_end > body_start && raw[body_end - 1] == b'\n' {
            body_end -= 1;
        }
        let hdr_str = std::str::from_utf8(hdr_bytes)
            .map_err(|_| ProtocolError::bad_request("invalid UTF-8 in multipart headers"))?;
        let (field_name, filename) = parse_content_disposition(hdr_str)?;
        let part_slice = &raw[body_start..body_end];
        if let Some(fname) = filename {
            if field_name == "content" || file.is_none() {
                file = Some((fname, Bytes::copy_from_slice(part_slice)));
            }
        } else if let Ok(text) = std::str::from_utf8(part_slice) {
            fields.entry(field_name).or_default().push(text.to_owned());
        }
        pos = body_start + next_boundary_rel;
    }

    Ok(ParsedMultipart { fields, file })
}

fn find_subslice(haystack: &[u8], needle: &[u8], start: usize) -> Option<usize> {
    if needle.is_empty() || haystack.len() < start + needle.len() {
        return None;
    }
    haystack[start..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|rel| start + rel)
}

fn parse_content_disposition(hdrs: &str) -> Result<(String, Option<String>), ProtocolError> {
    let mut name = None;
    let mut filename = None;
    for line in hdrs.lines() {
        let lower = line.to_ascii_lowercase();
        if !lower.starts_with("content-disposition:") {
            continue;
        }
        for param in line.split(';') {
            let p = param.trim();
            if let Some(val) = p.strip_prefix("name=") {
                name = Some(val.trim().trim_matches('"').to_owned());
            } else if let Some(val) = p.strip_prefix("filename=") {
                filename = Some(val.trim().trim_matches('"').to_owned());
            }
        }
    }
    let name = name.ok_or_else(|| ProtocolError::bad_request("multipart part missing name"))?;
    Ok((name, filename))
}
