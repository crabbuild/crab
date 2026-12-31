use std::sync::Arc;

use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};

use super::{
    AuthorizedProtocol, CommitAssetParams, ProtocolAction, ProtocolError, authorize_protocol,
    indexed_files, indexed_versions, stage_and_commit_asset, stream_blob_response,
};
use crate::{
    cells::{
        Address,
        package_registry::artifacts::{IndexedFile, ResolvePackageAsset, ResolvePackageAssetInput},
    },
    packages::{ECOSYSTEM_MAVEN, cells, storage::hex_lower},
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
            let auth = authorize_protocol(
                &server,
                &headers,
                &owner,
                &registry,
                ECOSYSTEM_MAVEN,
                ProtocolAction::Write,
            )
            .await?;
            // Clients upload each file's checksums after it, so a mismatch means
            // the stored bytes differ from what the client built: fail the deploy.
            // The registry generates metadata itself, so client metadata
            // checksums describe nothing stored.
            if !base_tail.ends_with("/maven-metadata.xml") {
                let raw = axum::body::to_bytes(body, 1024)
                    .await
                    .map_err(|_| ProtocolError::bad_request("invalid Maven checksum"))?;
                let uploaded = std::str::from_utf8(&raw)
                    .ok()
                    .and_then(|text| text.split_whitespace().next())
                    .unwrap_or_default();
                let stored = asset_checksum(&server, &auth, base_tail, checksum_ext).await?;
                if uploaded.is_empty() || !uploaded.eq_ignore_ascii_case(&stored) {
                    return Err(ProtocolError::bad_request(
                        "Maven checksum does not match the stored file",
                    ));
                }
            }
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
            let (_reservation, bytes) =
                super::read_upload(&server, &headers, body, MAX_MAVEN_UPLOAD_BYTES).await?;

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
                        package: Some(package),
                        version: Some(version.to_owned()),
                        filename: Some(filename.to_owned()),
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
    let Some((&artifact, group)) = segments.split_last().filter(|(_, group)| !group.is_empty())
    else {
        return Err(ProtocolError::bad_request("invalid Maven metadata path"));
    };
    let auth = authorize_protocol(
        server,
        headers,
        owner,
        registry,
        ECOSYSTEM_MAVEN,
        ProtocolAction::Read,
    )
    .await?;
    // Resolvers read `{group}/{artifact}/{version}-SNAPSHOT/maven-metadata.xml`
    // to find the newest snapshot build. An artifact ID may also end in
    // `-SNAPSHOT`, so only a stored version makes the path a snapshot's.
    if let [snapshot_group @ .., snapshot_artifact, version] = segments.as_slice()
        && !snapshot_group.is_empty()
        && version.ends_with("-SNAPSHOT")
    {
        let snapshot_group = snapshot_group.join(".");
        let package = format!("{snapshot_group}:{snapshot_artifact}");
        // Every stored version has a file, so files say the version is stored.
        let files = indexed_files(server, &auth, &package, Some(version)).await?;
        if !files.is_empty() {
            let (timestamp, build) = latest_snapshot_build(snapshot_artifact, version, &files)
                .ok_or_else(|| ProtocolError::not_found("Maven snapshot metadata not found"))?;
            return Ok(format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<metadata modelVersion=\"1.1.0\">\n  <groupId>{}</groupId>\n  <artifactId>{}</artifactId>\n  <version>{}</version>\n  <versioning>\n    <snapshot>\n      <timestamp>{timestamp}</timestamp>\n      <buildNumber>{build}</buildNumber>\n    </snapshot>\n    <lastUpdated>{}</lastUpdated>\n  </versioning>\n</metadata>\n",
                escape_xml(&snapshot_group),
                escape_xml(snapshot_artifact),
                escape_xml(version),
                timestamp.replace('.', ""),
            ));
        }
    }
    let group = group.join(".");
    let versions = indexed_versions(server, &auth, Some(&format!("{group}:{artifact}"))).await?;
    if versions.is_empty() {
        return Err(ProtocolError::not_found("Maven metadata not found"));
    }

    // Versions arrive oldest first; `release` must never name a snapshot.
    let latest = versions.last().map(|v| v.version.as_str());
    let release = versions
        .iter()
        .rev()
        .map(|v| v.version.as_str())
        .find(|v| !v.ends_with("-SNAPSHOT"));
    let tag = |name: &str, value: Option<&str>| {
        value.map_or_else(String::new, |v| {
            format!("    <{name}>{}</{name}>\n", escape_xml(v))
        })
    };
    let (group, artifact) = (escape_xml(&group), escape_xml(artifact));
    let versions_xml: String = versions
        .iter()
        .map(|v| format!("      <version>{}</version>\n", escape_xml(&v.version)))
        .collect();
    Ok(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<metadata>\n  <groupId>{group}</groupId>\n  <artifactId>{artifact}</artifactId>\n  <versioning>\n{}{}    <versions>\n{versions_xml}    </versions>\n  </versioning>\n</metadata>\n",
        tag("latest", latest),
        tag("release", release),
    ))
}

/// Newest `(timestamp, buildNumber)` among a snapshot's deployed files, which
/// are named `{artifact}-{base}-{yyyyMMdd.HHmmss}-{build}[-{classifier}].{ext}`.
fn latest_snapshot_build(
    artifact: &str,
    version: &str,
    files: &[IndexedFile],
) -> Option<(String, u64)> {
    let prefix = format!("{artifact}-{}-", version.strip_suffix("-SNAPSHOT")?);
    files
        .iter()
        .filter_map(|file| {
            let rest = file.filename.strip_prefix(&prefix)?;
            let (timestamp, rest) = rest.split_at_checked(15)?;
            let well_formed = timestamp.bytes().enumerate().all(|(i, b)| {
                if i == 8 {
                    b == b'.'
                } else {
                    b.is_ascii_digit()
                }
            });
            if !well_formed {
                return None;
            }
            let build = rest.strip_prefix('-')?;
            let end = build
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(build.len());
            Some((timestamp.to_owned(), build[..end].parse().ok()?))
        })
        .max()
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
            Some(&digests.sha512_sri),
            Some(&digests.md5),
            ext,
        );
        return text_response("text/plain; charset=utf-8", val.into_bytes(), head_only);
    }
    let auth = authorize_protocol(
        server,
        headers,
        owner,
        registry,
        ECOSYSTEM_MAVEN,
        ProtocolAction::Read,
    )
    .await?;
    let val = asset_checksum(server, &auth, base_tail, ext).await?;
    text_response("text/plain; charset=utf-8", val.into_bytes(), head_only)
}

/// The stored file's checksum in the hex form of `ext`.
async fn asset_checksum(
    server: &Server,
    auth: &AuthorizedProtocol,
    base_tail: &str,
    ext: &str,
) -> Result<String, ProtocolError> {
    let segments: Vec<&str> = base_tail.split('/').collect();
    if segments.len() < 4 {
        return Err(ProtocolError::not_found("checksum target not found"));
    }
    let filename = segments[segments.len() - 1];
    let version = segments[segments.len() - 2];
    let artifact = segments[segments.len() - 3];
    let group = segments[..segments.len() - 3].join(".");
    let package = format!("{group}:{artifact}");
    let Some(resolved) = cells(server)
        .map_err(ProtocolError::from)?
        .query::<ResolvePackageAsset>(
            Address::PackageRegistry(auth.registry.id),
            None,
            ResolvePackageAssetInput {
                package: Some(package),
                version: Some(version.to_owned()),
                filename: Some(filename.to_owned()),
            },
        )
        .await?
        .output
    else {
        return Err(ProtocolError::not_found("Maven asset not found"));
    };
    Ok(select_checksum(
        &resolved.asset.digest,
        resolved.asset.sha1.as_deref(),
        resolved.asset.sha512_sri.as_deref(),
        resolved.asset.md5.as_deref(),
        ext,
    ))
}

fn select_checksum(
    sha256: &str,
    sha1: Option<&str>,
    sha512_sri: Option<&str>,
    md5: Option<&str>,
    ext: &str,
) -> String {
    match ext {
        ".sha256" => sha256.strip_prefix("sha256:").unwrap_or(sha256).to_owned(),
        ".sha512" => sha512_sri
            .and_then(|sri| sri.strip_prefix("sha512-"))
            .and_then(|encoded| STANDARD.decode(encoded).ok())
            .map(|raw| hex_lower(&raw))
            .unwrap_or_default(),
        ".sha1" => sha1.unwrap_or_default().to_owned(),
        ".md5" => md5.unwrap_or_default().to_owned(),
        _ => String::new(),
    }
}

pub(crate) fn validate_maven_upload(
    package: &str,
    filename: &str,
) -> Result<(), crate::packages::PackageError> {
    if !package.split_once(':').is_some_and(|(group, artifact)| {
        group.split('.').all(|part| !part.is_empty())
            && !matches!(artifact, "" | "." | "..")
            && !artifact.contains(':')
    }) {
        return Err(crate::packages::PackageError::Invalid(
            "use groupId:artifactId for Maven",
        ));
    }
    if filename == "maven-metadata.xml" || split_checksum_suffix(filename).is_some() {
        return Err(crate::packages::PackageError::Invalid(
            "Maven metadata and checksums are generated automatically",
        ));
    }
    Ok(())
}

fn split_checksum_suffix(path: &str) -> Option<(&str, &str)> {
    for ext in [".sha256", ".sha512", ".sha1", ".md5"] {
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
