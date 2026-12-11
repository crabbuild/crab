use std::sync::Arc;

use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};

use super::{
    CommitAssetParams, ProtocolAction, ProtocolError, authorize_protocol, stage_and_commit_asset,
    stream_blob_response,
};
use crate::{
    cells::{
        Address,
        package_registry::artifacts::{
            ListActivePackageVersions, ResolvePackageAsset, ResolvePackageAssetInput,
        },
    },
    packages::{ECOSYSTEM_MAVEN, cells},
    server::Server,
};

const MAX_MAVEN_UPLOAD_BYTES: usize = 256 * 1024 * 1024;

pub(super) async fn dispatch(
    State(server): State<Arc<Server>>,
    Path((owner, registry, tail)): Path<(String, String, String)>,
    method: Method,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, ProtocolError> {
    let trimmed = tail.trim_matches('/');
    if trimmed.is_empty() {
        return Err(ProtocolError::not_found("empty Maven repository path"));
    }
    let segments: Vec<&str> = trimmed.split('/').collect();
    if segments
        .iter()
        .any(|s| s.is_empty() || *s == "." || *s == "..")
    {
        return Err(ProtocolError::bad_request("invalid Maven path segment"));
    }

    if let Some((base_tail, checksum_ext)) = split_checksum_suffix(trimmed) {
        if method == Method::PUT {
            let _auth = authorize_protocol(
                &server,
                &headers,
                &owner,
                &registry,
                ECOSYSTEM_MAVEN,
                ProtocolAction::Write,
            )
            .await?;
            return Ok(StatusCode::CREATED.into_response());
        }
        if !matches!(method, Method::GET | Method::HEAD) {
            return Err(ProtocolError::method_not_allowed());
        }
        return serve_checksum_or_metadata_checksum(
            &server,
            &headers,
            &owner,
            &registry,
            base_tail,
            checksum_ext,
            method == Method::HEAD,
        )
        .await;
    }

    if trimmed.ends_with("/maven-metadata.xml") {
        if method == Method::PUT {
            let _auth = authorize_protocol(
                &server,
                &headers,
                &owner,
                &registry,
                ECOSYSTEM_MAVEN,
                ProtocolAction::Write,
            )
            .await?;
            return Ok(StatusCode::OK.into_response());
        }
        if !matches!(method, Method::GET | Method::HEAD) {
            return Err(ProtocolError::method_not_allowed());
        }
        let xml = build_maven_metadata_xml(&server, &headers, &owner, &registry, trimmed).await?;
        return text_response(
            "application/xml; charset=utf-8",
            xml.into_bytes(),
            method == Method::HEAD,
        );
    }

    if segments.len() < 4 {
        return Err(ProtocolError::bad_request(
            "Maven artifact path must be {group}/{artifact}/{version}/{filename}",
        ));
    }
    let filename = segments[segments.len() - 1];
    let version = segments[segments.len() - 2];
    let artifact = segments[segments.len() - 3];
    let group = segments[..segments.len() - 3].join(".");
    let package = format!("{group}:{artifact}");

    match method {
        Method::PUT => {
            let auth = authorize_protocol(
                &server,
                &headers,
                &owner,
                &registry,
                ECOSYSTEM_MAVEN,
                ProtocolAction::Write,
            )
            .await?;
            let bytes = axum::body::to_bytes(body, MAX_MAVEN_UPLOAD_BYTES)
                .await
                .map_err(|_| ProtocolError::bad_request("Maven artifact exceeds size limit"))?;

            let mut summary = String::new();
            let mut license = None;
            let mut homepage = None;
            let mut metadata_json = None;
            if filename.ends_with(".pom")
                && let Ok(xml) = std::str::from_utf8(&bytes)
            {
                summary = extract_xml_tag(xml, "description").unwrap_or_default();
                license = extract_xml_tag(xml, "name").filter(|_| xml.contains("<licenses>"));
                homepage = extract_xml_tag(xml, "url");
                metadata_json = Some(
                    serde_json::json!({
                        "groupId": group,
                        "artifactId": artifact,
                        "version": version,
                        "packaging": extract_xml_tag(xml, "packaging"),
                    })
                    .to_string(),
                );
            }

            let media_type = if filename.ends_with(".pom") || filename.ends_with(".xml") {
                "application/xml"
            } else if filename.ends_with(".jar") || filename.ends_with(".war") {
                "application/java-archive"
            } else {
                "application/octet-stream"
            };

            stage_and_commit_asset(
                &server,
                &auth,
                bytes,
                CommitAssetParams {
                    package: package.clone(),
                    display_name: package,
                    version: version.to_owned(),
                    summary: summary.clone(),
                    description: summary,
                    license,
                    author: None,
                    homepage,
                    metadata_json,
                    filename: filename.to_owned(),
                    media_type: media_type.to_owned(),
                    asset_metadata_json: None,
                    tags: Vec::new(),
                    allow_multi_asset: true,
                },
            )
            .await?;

            Ok(StatusCode::CREATED.into_response())
        }
        Method::GET | Method::HEAD => {
            let auth = authorize_protocol(
                &server,
                &headers,
                &owner,
                &registry,
                ECOSYSTEM_MAVEN,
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
                return Err(ProtocolError::not_found("Maven artifact not found"));
            };
            stream_blob_response(
                &server,
                &auth.registry,
                &resolved.blob,
                &resolved.asset.media_type,
                &headers,
                method == Method::HEAD,
            )
            .await
        }
        _ => Err(ProtocolError::method_not_allowed()),
    }
}

async fn build_maven_metadata_xml(
    server: &Server,
    headers: &HeaderMap,
    owner: &str,
    registry: &str,
    trimmed: &str,
) -> Result<String, ProtocolError> {
    let prefix = trimmed.trim_end_matches("/maven-metadata.xml");
    let segments: Vec<&str> = prefix.split('/').collect();
    if segments.len() < 2 {
        return Err(ProtocolError::bad_request("invalid Maven metadata path"));
    }
    let artifact = segments[segments.len() - 1];
    let group = segments[..segments.len() - 1].join(".");
    let package = format!("{group}:{artifact}");
    let auth = authorize_protocol(
        server,
        headers,
        owner,
        registry,
        ECOSYSTEM_MAVEN,
        ProtocolAction::Read,
    )
    .await?;
    let Some(detail) = cells(server)
        .map_err(ProtocolError::from)?
        .query::<ListActivePackageVersions>(
            Address::PackageRegistry(auth.registry.id),
            None,
            package,
        )
        .await?
        .output
    else {
        return Err(ProtocolError::not_found("Maven metadata not found"));
    };

    let latest = detail
        .versions
        .first()
        .map(|v| v.record.version.as_str())
        .unwrap_or("");
    let versions_xml: String = detail
        .versions
        .iter()
        .rev()
        .map(|v| {
            format!(
                "      <version>{}</version>\n",
                escape_xml(&v.record.version)
            )
        })
        .collect();
    Ok(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<metadata>\n  <groupId>{}</groupId>\n  <artifactId>{}</artifactId>\n  <versioning>\n    <latest>{}</latest>\n    <release>{}</release>\n    <versions>\n{versions_xml}    </versions>\n  </versioning>\n</metadata>\n",
        escape_xml(&group),
        escape_xml(artifact),
        escape_xml(latest),
        escape_xml(latest),
    ))
}

async fn serve_checksum_or_metadata_checksum(
    server: &Server,
    headers: &HeaderMap,
    owner: &str,
    registry: &str,
    base_tail: &str,
    ext: &str,
    head_only: bool,
) -> Result<Response, ProtocolError> {
    if base_tail.ends_with("/maven-metadata.xml") {
        let xml = build_maven_metadata_xml(server, headers, owner, registry, base_tail).await?;
        let digests = super::compute_asset_digests(xml.as_bytes());
        let val = select_checksum(
            &digests.sha256,
            Some(&digests.sha1),
            Some(&digests.md5),
            ext,
        );
        return text_response("text/plain; charset=utf-8", val.into_bytes(), head_only);
    }
    let segments: Vec<&str> = base_tail.split('/').collect();
    if segments.len() < 4 {
        return Err(ProtocolError::not_found("checksum target not found"));
    }
    let filename = segments[segments.len() - 1];
    let version = segments[segments.len() - 2];
    let artifact = segments[segments.len() - 3];
    let group = segments[..segments.len() - 3].join(".");
    let package = format!("{group}:{artifact}");
    let auth = authorize_protocol(
        server,
        headers,
        owner,
        registry,
        ECOSYSTEM_MAVEN,
        ProtocolAction::Read,
    )
    .await?;
    let Some(resolved) = cells(server)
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
        return Err(ProtocolError::not_found("Maven asset not found"));
    };
    let val = select_checksum(
        &resolved.asset.digest,
        resolved.asset.sha1.as_deref(),
        resolved.asset.md5.as_deref(),
        ext,
    );
    text_response("text/plain; charset=utf-8", val.into_bytes(), head_only)
}

fn select_checksum(sha256: &str, sha1: Option<&str>, md5: Option<&str>, ext: &str) -> String {
    match ext {
        ".sha256" => sha256.strip_prefix("sha256:").unwrap_or(sha256).to_owned(),
        ".sha1" => sha1.unwrap_or_default().to_owned(),
        ".md5" => md5.unwrap_or_default().to_owned(),
        _ => String::new(),
    }
}

fn split_checksum_suffix(path: &str) -> Option<(&str, &str)> {
    for ext in [".sha256", ".sha1", ".md5"] {
        if let Some(base) = path.strip_suffix(ext) {
            return Some((base, ext));
        }
    }
    None
}

fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = start + xml[start..].find(&close)?;
    let val = xml[start..end].trim();
    (!val.is_empty()).then(|| val.to_owned())
}

fn escape_xml(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn text_response(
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
