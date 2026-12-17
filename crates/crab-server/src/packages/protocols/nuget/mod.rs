//! NuGet: the V3 service index, `dotnet nuget push` with unlisting and
//! relisting, the package content that restore reads, registrations and
//! search.

mod manifest;

#[cfg(test)]
mod tests;

use std::sync::Arc;

use axum::{
    body::Body,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

use self::manifest::{Manifest, Registration, Version};
use super::{
    AuthorizedProtocol, CommitAssetParams, ProtocolAction, ProtocolError, authorize_protocol,
    multipart::{extract_multipart_boundary, parse_multipart},
    public_base_url, read_upload, stage_and_commit_asset, stream_blob_response,
};
use crate::{
    cells::{
        Address,
        package_registry::artifacts::{
            ListPackageSummaries, ListPackageVersions, ListPackageVersionsInput,
            PackageVersionRecord, ResolvePackageAsset, ResolvePackageAssetInput, SetPackageYank,
            SetPackageYankInput,
        },
    },
    packages::{ECOSYSTEM_NUGET, cell_identity, cells},
    server::Server,
};

/// nuget.org accepts packages of up to 250 MB.
const MAX_PACKAGE_BYTES: usize = 256 * 1024 * 1024;
/// Every search hit costs one read of its versions.
const MAX_SEARCH_TAKE: usize = 100;
const API_KEY: &str = "x-nuget-apikey";
const JSON: &str = "application/json";
const NUPKG: &str = "application/octet-stream";
/// Packages that declare no type are ordinary dependencies.
const DEPENDENCY: &str = "Dependency";

pub(super) async fn dispatch(
    State(server): State<Arc<Server>>,
    Path((owner, registry, tail)): Path<(String, String, String)>,
    RawQuery(query): RawQuery,
    method: Method,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, ProtocolError> {
    let path = tail.trim_start_matches('/');
    let publication = match path {
        "api/v2/package" => Some(""),
        _ => path.strip_prefix("api/v2/package/"),
    };
    if let Some(target) = publication {
        return publish(&server, &headers, &owner, &registry, &method, target, body).await;
    }
    if !matches!(method, Method::GET | Method::HEAD) {
        return Err(ProtocolError::method_not_allowed());
    }
    let auth = authorize_protocol(
        &server,
        &headers,
        &owner,
        &registry,
        ECOSYSTEM_NUGET,
        ProtocolAction::Read,
    )
    .await?;
    let head = method == Method::HEAD;
    let base = format!(
        "{}/pkg/{owner}/{registry}/nuget",
        public_base_url(&headers, &server)
    );
    let segments: Vec<&str> = path.split('/').collect();
    let document = match segments.as_slice() {
        ["v3", "index.json"] => service_index(&base),
        ["search"] => search(&server, &auth, &base, query.as_deref()).await?,
        ["registration", id, "index.json"] => {
            let id = id.to_ascii_lowercase();
            registration(&base, &id, &releases(&server, &auth, &id).await?)?
        }
        ["registration", id, leaf] => {
            let not_found = || ProtocolError::not_found("package version not found");
            let version = leaf
                .strip_suffix(".json")
                .and_then(Version::parse)
                .ok_or_else(not_found)?;
            let id = id.to_ascii_lowercase();
            let releases = releases(&server, &auth, &id).await?;
            let release = releases
                .iter()
                .find(|release| release.version == version)
                .ok_or_else(not_found)?;
            registration_leaf(&base, &id, release)
        }
        ["v3-flatcontainer", id, "index.json"] => {
            let releases = releases(&server, &auth, &id.to_ascii_lowercase()).await?;
            if releases.is_empty() {
                return Err(ProtocolError::not_found("package not found"));
            }
            let versions: Vec<String> = releases
                .iter()
                .map(|release| release.version.key())
                .collect();
            json!({ "versions": versions })
        }
        ["v3-flatcontainer", id, version, file] => {
            return content(&server, &auth, &headers, id, version, file, head).await;
        }
        _ => return Err(ProtocolError::not_found("unknown NuGet endpoint")),
    };
    Ok(respond(JSON, document.to_string().into_bytes(), head))
}

/// Pushing, unlisting and relisting authenticate with the API key, which
/// NuGet sends beside any credentials configured for the source: the key,
/// not a read-only source credential, decides what the request may do.
async fn publish(
    server: &Server,
    headers: &HeaderMap,
    owner: &str,
    registry: &str,
    method: &Method,
    target: &str,
    body: Body,
) -> Result<Response, ProtocolError> {
    let mut headers = headers.clone();
    if let Some(key) = headers.get(API_KEY).cloned() {
        headers.insert(header::AUTHORIZATION, key);
    }
    let auth = authorize_protocol(
        server,
        &headers,
        owner,
        registry,
        ECOSYSTEM_NUGET,
        ProtocolAction::Write,
    )
    .await?;
    let segments: Vec<&str> = target.trim_end_matches('/').split('/').collect();
    match (method, segments.as_slice()) {
        (&Method::PUT, [""]) => push(server, &headers, &auth, body).await,
        (&Method::DELETE, [id, version]) => set_listed(server, auth, id, version, false).await,
        (&Method::POST, [id, version]) => set_listed(server, auth, id, version, true).await,
        _ => Err(ProtocolError::method_not_allowed()),
    }
}

/// `dotnet nuget push`: one multipart part holding the `.nupkg`.
async fn push(
    server: &Server,
    headers: &HeaderMap,
    auth: &AuthorizedProtocol,
    body: Body,
) -> Result<Response, ProtocolError> {
    let boundary = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(extract_multipart_boundary)
        .ok_or_else(|| ProtocolError::bad_request("expected a multipart/form-data package"))?;
    let (_reservation, form) = read_upload(server, headers, body, MAX_PACKAGE_BYTES).await?;
    let (_, package) = parse_multipart(&form, &boundary)?
        .file
        .ok_or_else(|| ProtocolError::bad_request("the upload holds no package"))?;
    let manifest = {
        let package = package.clone();
        tokio::task::spawn_blocking(move || Manifest::from_package(&package))
            .await
            .map_err(|_| ProtocolError::unavailable("failed to read the package"))?
            .map_err(ProtocolError::bad_request)?
    };
    let id = manifest.id.to_ascii_lowercase();
    let version = manifest.version.key();
    let metadata_json = serde_json::to_string(&manifest.registration)
        .map_err(|_| ProtocolError::unavailable("failed to encode package metadata"))?;
    stage_and_commit_asset(
        server,
        auth,
        package,
        CommitAssetParams {
            filename: format!("{id}.{version}.nupkg"),
            package: id,
            display_name: manifest.id,
            version,
            // Search shows the description where a package has no summary.
            summary: manifest
                .summary
                .unwrap_or_else(|| manifest.description.clone()),
            description: manifest.description,
            license: manifest.license_expression,
            author: Some(manifest.authors).filter(|authors| !authors.is_empty()),
            homepage: manifest.project_url,
            metadata_json: Some(metadata_json),
            media_type: NUPKG.to_owned(),
            asset_metadata_json: Some(json!({ "nuspec": manifest.nuspec }).to_string()),
            tags: Vec::new(),
            allow_multi_asset: false,
        },
    )
    .await?;
    Ok(StatusCode::CREATED.into_response())
}

/// NuGet's delete unlists a version: restore still downloads it by exact
/// version, but search and the newest-version lookup skip it.
async fn set_listed(
    server: &Server,
    auth: AuthorizedProtocol,
    id: &str,
    version: &str,
    listed: bool,
) -> Result<Response, ProtocolError> {
    let not_found = || ProtocolError::not_found("package version not found");
    let version = Version::parse(version).ok_or_else(not_found)?;
    let changed = cells(server)?
        .command::<SetPackageYank>(
            Address::PackageRegistry(auth.registry.id),
            cell_identity()?,
            SetPackageYankInput {
                package: id.to_ascii_lowercase(),
                version: version.key(),
                yanked: !listed,
                reason: None,
                actor: auth.actor,
            },
        )
        .await?
        .output;
    if changed.is_none() {
        return Err(not_found());
    }
    Ok(if listed {
        StatusCode::OK
    } else {
        StatusCode::NO_CONTENT
    }
    .into_response())
}

async fn content(
    server: &Server,
    auth: &AuthorizedProtocol,
    headers: &HeaderMap,
    id: &str,
    version: &str,
    file: &str,
    head: bool,
) -> Result<Response, ProtocolError> {
    let not_found = || ProtocolError::not_found("package file not found");
    let id = id.to_ascii_lowercase();
    let version = Version::parse(version).ok_or_else(not_found)?.key();
    let nupkg = format!("{id}.{version}.nupkg");
    let file = file.to_ascii_lowercase();
    let wants_nuspec = file == format!("{id}.nuspec");
    if file != nupkg && !wants_nuspec {
        return Err(not_found());
    }
    let package = cells(server)?
        .query::<ResolvePackageAsset>(
            Address::PackageRegistry(auth.registry.id),
            None,
            ResolvePackageAssetInput {
                package: Some(id),
                version: Some(version),
                filename: Some(nupkg),
            },
        )
        .await?
        .output
        .ok_or_else(not_found)?;
    if !wants_nuspec {
        return stream_blob_response(server, &auth.registry, &package.blob, NUPKG, headers, head)
            .await;
    }
    let nuspec = package
        .asset
        .asset_metadata_json
        .as_deref()
        .and_then(|json| serde_json::from_str::<Value>(json).ok())
        .and_then(|stored| stored["nuspec"].as_str().map(str::to_owned))
        .ok_or_else(not_found)?;
    Ok(respond("application/xml", nuspec.into_bytes(), head))
}

fn service_index(base: &str) -> Value {
    // NuGet finds a resource by its exact `@type`. dotnet's search takes the
    // `3.0.0-beta` alias and ignores the bare type and `3.5.0`, which other
    // tools read, so the index names every alias nuget.org does.
    let resources: Vec<Value> = [
        ("api/v2/package", "PackagePublish/2.0.0"),
        ("v3-flatcontainer/", "PackageBaseAddress/3.0.0"),
        ("registration/", "RegistrationsBaseUrl/3.6.0"),
        ("registration/", "RegistrationsBaseUrl"),
        ("search", "SearchQueryService"),
        ("search", "SearchQueryService/3.0.0-beta"),
        ("search", "SearchQueryService/3.0.0-rc"),
        ("search", "SearchQueryService/3.5.0"),
    ]
    .into_iter()
    .map(|(path, kind)| json!({ "@id": format!("{base}/{path}"), "@type": kind }))
    .collect();
    json!({ "version": "3.0.0", "resources": resources })
}

/// A version and the registration metadata its push recorded.
struct Release {
    version: Version,
    record: PackageVersionRecord,
    registration: Registration,
}

/// Every non-deleted version of a package, oldest first in NuGet order.
async fn releases(
    server: &Server,
    auth: &AuthorizedProtocol,
    id: &str,
) -> Result<Vec<Release>, ProtocolError> {
    let mut releases = Vec::new();
    let mut after = None;
    loop {
        let page = cells(server)?
            .query::<ListPackageVersions>(
                Address::PackageRegistry(auth.registry.id),
                None,
                ListPackageVersionsInput {
                    package: id.to_owned(),
                    after,
                },
            )
            .await?
            .output;
        after = page.versions.last().map(|record| record.version.clone());
        releases.extend(page.versions.into_iter().filter_map(|record| {
            // A version without registration metadata was not pushed by NuGet.
            let registration = serde_json::from_str(record.metadata_json.as_deref()?).ok()?;
            Some(Release {
                version: Version::parse(&record.version)?,
                record,
                registration,
            })
        }));
        if !page.more || after.is_none() {
            break;
        }
    }
    releases.sort_by(|left, right| left.version.cmp(&right.version));
    Ok(releases)
}

/// A registration index with every version inlined in one page.
fn registration(base: &str, id: &str, releases: &[Release]) -> Result<Value, ProtocolError> {
    let (Some(lower), Some(upper)) = (releases.first(), releases.last()) else {
        return Err(ProtocolError::not_found("package not found"));
    };
    let index = format!("{base}/registration/{id}/index.json");
    let items = releases
        .iter()
        .map(|release| {
            let key = release.version.key();
            let content = package_content(base, id, &key);
            let record = &release.record;
            let mut entry = serde_json::to_value(&release.registration)
                .map_err(|_| ProtocolError::unavailable("failed to encode package metadata"))?;
            if let Value::Object(fields) = &mut entry {
                fields.extend([
                    ("id".to_owned(), json!(record.display_name)),
                    ("authors".to_owned(), json!(record.author)),
                    ("description".to_owned(), json!(record.description)),
                    ("summary".to_owned(), json!(record.summary)),
                    ("licenseExpression".to_owned(), json!(record.license)),
                    ("projectUrl".to_owned(), json!(record.homepage)),
                    ("listed".to_owned(), json!(!record.yanked)),
                    ("published".to_owned(), published(record)),
                    ("packageContent".to_owned(), json!(content)),
                ]);
            }
            Ok(json!({
                "@id": format!("{base}/registration/{id}/{key}.json"),
                "catalogEntry": entry,
                "packageContent": content,
                "registration": index,
            }))
        })
        .collect::<Result<Vec<Value>, ProtocolError>>()?;
    Ok(json!({
        "@id": index,
        "count": 1,
        "items": [{
            "@id": format!(
                "{index}#page/{}/{}",
                lower.version.normalized(),
                upper.version.normalized()
            ),
            "count": items.len(),
            "lower": lower.version.normalized(),
            "upper": upper.version.normalized(),
            "items": items,
        }],
    }))
}

/// The document a registration leaf's `@id` names.
fn registration_leaf(base: &str, id: &str, release: &Release) -> Value {
    let key = release.version.key();
    json!({
        "@id": format!("{base}/registration/{id}/{key}.json"),
        "@type": ["Package", "http://schema.nuget.org/catalog#Permalink"],
        "listed": !release.record.yanked,
        "packageContent": package_content(base, id, &key),
        "published": published(&release.record),
        "registration": format!("{base}/registration/{id}/index.json"),
    })
}

fn package_content(base: &str, id: &str, key: &str) -> String {
    format!("{base}/v3-flatcontainer/{id}/{key}/{id}.{key}.nupkg")
}

/// Unlisted versions carry nuget.org's 1900 publication date, which older
/// clients read as unlisted.
fn published(record: &PackageVersionRecord) -> Value {
    if record.yanked {
        return json!("1900-01-01T00:00:00+00:00");
    }
    time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(record.created_at_ms) * 1_000_000)
        .ok()
        .and_then(|at| {
            at.format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
        .map_or(Value::Null, Value::String)
}

/// Packages whose id contains the query, each with its listed versions.
async fn search(
    server: &Server,
    auth: &AuthorizedProtocol,
    base: &str,
    query: Option<&str>,
) -> Result<Value, ProtocolError> {
    let mut text = String::new();
    let mut skip = 0;
    let mut take = 20;
    let mut prerelease = false;
    let mut package_type = None;
    for (key, value) in url::form_urlencoded::parse(query.unwrap_or_default().as_bytes()) {
        match key.as_ref() {
            "q" => text = value.trim().to_ascii_lowercase(),
            "skip" => skip = value.parse().unwrap_or(0),
            "take" => take = value.parse().unwrap_or(take).min(MAX_SEARCH_TAKE),
            "prerelease" => prerelease = value.eq_ignore_ascii_case("true"),
            "packageType" if !value.is_empty() => package_type = Some(value.into_owned()),
            _ => {}
        }
    }
    let matches = cells(server)?
        .query::<ListPackageSummaries>(Address::PackageRegistry(auth.registry.id), None, text)
        .await?
        .output;
    let mut data = Vec::new();
    for summary in matches.iter().skip(skip).take(take) {
        let id = &summary.package;
        let listed: Vec<Release> = releases(server, auth, id)
            .await?
            .into_iter()
            .filter(|release| {
                !release.record.yanked && (prerelease || !release.version.is_prerelease())
            })
            .collect();
        let Some(latest) = listed.last() else {
            continue;
        };
        let types = &latest.registration.package_types;
        if let Some(wanted) = &package_type {
            let declared = types
                .iter()
                .any(|kind| kind.name.eq_ignore_ascii_case(wanted));
            if !declared && !(types.is_empty() && wanted.eq_ignore_ascii_case(DEPENDENCY)) {
                continue;
            }
        }
        let index = format!("{base}/registration/{id}/index.json");
        let versions: Vec<Value> = listed
            .iter()
            .map(|release| {
                json!({
                    "version": release.registration.version,
                    "@id": format!("{base}/registration/{id}/{}.json", release.version.key()),
                })
            })
            .collect();
        let types = if types.is_empty() {
            json!([{ "name": DEPENDENCY }])
        } else {
            json!(types)
        };
        let record = &latest.record;
        data.push(json!({
            "@id": index,
            "@type": "Package",
            "registration": index,
            "id": record.display_name,
            "version": latest.registration.version,
            "description": record.description,
            "summary": record.summary,
            "title": latest.registration.title,
            "iconUrl": latest.registration.icon_url,
            "licenseUrl": latest.registration.license_url,
            "projectUrl": record.homepage,
            "tags": latest.registration.tags,
            "authors": record.author,
            "packageTypes": types,
            "verified": false,
            "versions": versions,
        }));
    }
    Ok(json!({ "totalHits": matches.len(), "data": data }))
}

fn respond(content_type: &'static str, body: Vec<u8>, head: bool) -> Response {
    let length = body.len();
    let body = if head {
        Body::empty()
    } else {
        Body::from(body)
    };
    (
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
            (header::CONTENT_LENGTH, HeaderValue::from(length)),
        ],
        body,
    )
        .into_response()
}
