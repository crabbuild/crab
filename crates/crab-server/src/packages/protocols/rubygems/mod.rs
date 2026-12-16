//! RubyGems: `gem push` and `gem yank`, the compact index Bundler and
//! RubyGems resolve with, the Marshal specifications `gem install` loads, the
//! legacy `specs.4.8.gz` indexes, and gem downloads.

mod gemspec;
mod marshal;

#[cfg(test)]
mod tests;

use std::{collections::BTreeMap, io::Write as _, sync::Arc};

use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use flate2::{
    Compression,
    write::{GzEncoder, ZlibEncoder},
};
use md5::{Digest as _, Md5};
use serde::{Serialize, de::DeserializeOwned};

use self::gemspec::{Resolution, Specification, prerelease, split_version_key};
use super::{
    AuthorizedProtocol, CommitAssetParams, ProtocolAction, ProtocolError, authorize_protocol,
    read_upload, stage_and_commit_asset, stream_blob_response,
};
use crate::{
    cells::{
        Address,
        package_registry::artifacts::{
            IndexedVersion, ListActivePackageVersions, ListRegistryVersions, MAX_INDEXED_VERSIONS,
            ResolvePackageAsset, ResolvePackageAssetInput, ResolvedPackageAsset, SetPackageYank,
            SetPackageYankInput,
        },
    },
    packages::{ECOSYSTEM_RUBYGEMS, cell_identity, cells, storage::hex_lower},
    server::Server,
};

const MAX_GEM_BYTES: usize = 256 * 1024 * 1024;
const MAX_YANK_FORM_BYTES: usize = 64 * 1024;
/// Gem names may contain `-` before a digit, so a file name can split into a
/// name and version in several ways. Each split costs one read.
const MAX_NAME_SPLITS: usize = 8;
const TEXT: &str = "text/plain; charset=utf-8";
const BINARY: &str = "application/octet-stream";

pub(super) async fn dispatch(
    State(server): State<Arc<Server>>,
    Path((owner, registry, tail)): Path<(String, String, String)>,
    method: Method,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, ProtocolError> {
    let path = tail.trim_start_matches('/');
    if path == "api/v1/gems" && method == Method::POST {
        return push(&server, &headers, &owner, &registry, body).await;
    }
    if path == "api/v1/gems/yank" && method == Method::DELETE {
        return yank(&server, &headers, &owner, &registry, body).await;
    }
    if !matches!(method, Method::GET | Method::HEAD) {
        return Err(ProtocolError::method_not_allowed());
    }
    let auth = authorize_protocol(
        &server,
        &headers,
        &owner,
        &registry,
        ECOSYSTEM_RUBYGEMS,
        ProtocolAction::Read,
    )
    .await?;
    let head = method == Method::HEAD;
    // RubyGems probes `versions` before each resolution only to learn that
    // the compact index exists, so the probe skips the registry-wide read.
    if path == "versions" && head {
        return Ok(([(header::CONTENT_TYPE, TEXT)]).into_response());
    }
    let (content_type, body) = match path {
        "versions" => (
            TEXT,
            versions_file(&indexed(&server, &auth).await?).into_bytes(),
        ),
        "names" => (
            TEXT,
            names_file(&indexed(&server, &auth).await?).into_bytes(),
        ),
        "specs.4.8.gz" => (
            BINARY,
            specs_file(&indexed(&server, &auth).await?, Listing::Released)?,
        ),
        "latest_specs.4.8.gz" => (
            BINARY,
            specs_file(&indexed(&server, &auth).await?, Listing::Latest)?,
        ),
        "prerelease_specs.4.8.gz" => (
            BINARY,
            specs_file(&indexed(&server, &auth).await?, Listing::Prerelease)?,
        ),
        _ => {
            if let Some(name) = path.strip_prefix("info/") {
                (TEXT, info(&server, &auth, name).await?.into_bytes())
            } else if let Some(full_name) = path
                .strip_prefix("quick/Marshal.4.8/")
                .and_then(|file| file.strip_suffix(".gemspec.rz"))
            {
                (
                    BINARY,
                    quick_specification(&server, &auth, full_name).await?,
                )
            } else if let Some(full_name) = path
                .strip_prefix("gems/")
                .and_then(|file| file.strip_suffix(".gem"))
            {
                let gem = resolve_gem(&server, &auth, full_name).await?;
                return stream_blob_response(
                    &server,
                    &auth.registry,
                    &gem.blob,
                    BINARY,
                    &headers,
                    head,
                )
                .await;
            } else {
                return Err(ProtocolError::not_found("unknown RubyGems endpoint"));
            }
        }
    };
    let length = body.len();
    let body = if head {
        Body::empty()
    } else {
        Body::from(body)
    };
    Ok((
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
            (header::CONTENT_LENGTH, HeaderValue::from(length)),
        ],
        body,
    )
        .into_response())
}

async fn push(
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
        ECOSYSTEM_RUBYGEMS,
        ProtocolAction::Write,
    )
    .await?;
    let (_reservation, gem) = read_upload(server, headers, body, MAX_GEM_BYTES).await?;
    let spec = {
        let gem = gem.clone();
        tokio::task::spawn_blocking(move || Specification::from_gem(&gem))
            .await
            .map_err(|_| ProtocolError::unavailable("failed to read the gem"))?
            .map_err(ProtocolError::bad_request)?
    };
    let version = spec.version_key();
    let filename = format!("{}-{version}.gem", spec.name);
    stage_and_commit_asset(
        server,
        &auth,
        gem,
        CommitAssetParams {
            package: spec.name.clone(),
            display_name: spec.name.clone(),
            version: version.clone(),
            summary: spec.summary,
            description: spec.description,
            license: (!spec.details.licenses.is_empty()).then(|| spec.details.licenses.join(", ")),
            author: (!spec.details.authors.is_empty()).then(|| spec.details.authors.join(", ")),
            homepage: spec.homepage,
            metadata_json: Some(to_json(&spec.resolution)?),
            filename,
            media_type: BINARY.to_owned(),
            asset_metadata_json: Some(to_json(&spec.details)?),
            tags: Vec::new(),
            allow_multi_asset: false,
        },
    )
    .await?;
    Ok(text(format!(
        "Successfully registered gem: {} ({version})",
        spec.name
    )))
}

/// `gem yank`: a form naming the gem, its version and, for platform gems, the
/// platform.
async fn yank(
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
        ECOSYSTEM_RUBYGEMS,
        ProtocolAction::Write,
    )
    .await?;
    let (_reservation, form) = read_upload(server, headers, body, MAX_YANK_FORM_BYTES).await?;
    let mut fields: BTreeMap<String, String> =
        url::form_urlencoded::parse(&form).into_owned().collect();
    let name = fields
        .remove("gem_name")
        .filter(|name| gemspec::valid_name(name))
        .ok_or_else(|| ProtocolError::bad_request("gem_name is missing or invalid"))?;
    let version = fields
        .remove("version")
        .filter(|version| gemspec::valid_version(version))
        .ok_or_else(|| ProtocolError::bad_request("version is missing or invalid"))?;
    let version = match fields
        .remove("platform")
        .filter(|platform| !platform.is_empty() && platform != gemspec::RUBY)
    {
        Some(platform) => format!("{version}-{platform}"),
        None => version,
    };
    let yanked = cells(server)?
        .command::<SetPackageYank>(
            Address::PackageRegistry(auth.registry.id),
            cell_identity()?,
            SetPackageYankInput {
                package: name.clone(),
                version: version.clone(),
                yanked: true,
                reason: None,
                actor: auth.actor,
            },
        )
        .await?
        .output;
    if yanked.is_none() {
        return Err(ProtocolError::not_found("gem version not found"));
    }
    Ok(text(format!(
        "Successfully deleted gem: {name} ({version})"
    )))
}

/// Every version in the registry, for the indexes that name all gems. A
/// registry past the read's bound refuses, rather than serve an index that
/// silently omits gems.
async fn indexed(
    server: &Server,
    auth: &AuthorizedProtocol,
) -> Result<Vec<IndexedVersion>, ProtocolError> {
    let versions = cells(server)?
        .query::<ListRegistryVersions>(Address::PackageRegistry(auth.registry.id), None, ())
        .await?
        .output;
    if versions.len() > MAX_INDEXED_VERSIONS {
        return Err(ProtocolError {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            code: "index_too_large",
            message: format!(
                "this registry holds more than {MAX_INDEXED_VERSIONS} gem versions, more than its index lists; delete unused versions"
            ),
            challenge: false,
        });
    }
    Ok(versions)
}

async fn info(
    server: &Server,
    auth: &AuthorizedProtocol,
    name: &str,
) -> Result<String, ProtocolError> {
    let gem = cells(server)?
        .query::<ListActivePackageVersions>(
            Address::PackageRegistry(auth.registry.id),
            None,
            name.to_owned(),
        )
        .await?
        .output
        .ok_or_else(|| ProtocolError::not_found("gem not found"))?;
    // The detail read lists newest first; the index lists in publication order.
    let rows = gem.versions.iter().rev().map(|version| Row {
        version: &version.record.version,
        yanked: version.record.yanked,
        resolution: version.record.metadata_json.as_deref(),
        digest: version.assets.first().map(|asset| asset.digest.as_str()),
    });
    Ok(info_file(rows).0)
}

/// One version, as both the per-gem and the registry-wide read return it.
struct Row<'a> {
    version: &'a str,
    yanked: bool,
    resolution: Option<&'a str>,
    digest: Option<&'a str>,
}

impl<'a> From<&'a IndexedVersion> for Row<'a> {
    fn from(version: &'a IndexedVersion) -> Self {
        Self {
            version: &version.version,
            yanked: version.yanked,
            resolution: version.metadata_json.as_deref(),
            digest: version.digest.as_deref(),
        }
    }
}

/// The compact index `info/{gem}` file and the versions it lists, in
/// publication order. `versions` carries each info file's MD5, and Bundler
/// refetches an info file whenever the two disagree, so both reads build the
/// file here from rows in the same order.
fn info_file<'a>(rows: impl IntoIterator<Item = Row<'a>>) -> (String, Vec<&'a str>) {
    let mut file = String::from("---\n");
    let mut versions = Vec::new();
    for row in rows.into_iter().filter(|row| !row.yanked) {
        let resolution = row
            .resolution
            .and_then(|json| serde_json::from_str::<Resolution>(json).ok());
        let checksum = row.digest.and_then(|digest| digest.strip_prefix("sha256:"));
        let (Some(resolution), Some(checksum)) = (resolution, checksum) else {
            continue;
        };
        file.push_str(&info_line(row.version, &resolution, checksum));
        file.push('\n');
        versions.push(row.version);
    }
    (file, versions)
}

/// `VERSION[-PLATFORM] DEP:REQ&REQ,...|checksum:SHA256[,ruby:REQ][,rubygems:REQ]`,
/// listing runtime dependencies only, as rubygems.org does.
fn info_line(version: &str, resolution: &Resolution, checksum: &str) -> String {
    let constraints = |requirement: &gemspec::Requirement| {
        requirement
            .iter()
            .map(|(operator, version)| format!("{operator} {version}"))
            .collect::<Vec<_>>()
            .join("&")
    };
    let dependencies = resolution
        .dependencies
        .iter()
        .filter(|dependency| !dependency.development)
        .map(|dependency| {
            format!(
                "{}:{}",
                dependency.name,
                constraints(&dependency.requirement)
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let mut line = format!("{version} {dependencies}|checksum:{checksum}");
    for (key, requirement) in [
        ("ruby", &resolution.required_ruby_version),
        ("rubygems", &resolution.required_rubygems_version),
    ] {
        if requirement
            .iter()
            .any(|(operator, version)| (operator.as_str(), version.as_str()) != (">=", "0"))
        {
            line.push_str(&format!(",{key}:{}", constraints(requirement)));
        }
    }
    line
}

/// The compact index `versions` file: each gem with installable versions,
/// those versions, and the MD5 of the gem's info file.
fn versions_file(versions: &[IndexedVersion]) -> String {
    let mut file = String::from("---\n");
    for gem in versions.chunk_by(|left, right| left.package == right.package) {
        let (info, listed) = info_file(gem.iter().map(Row::from));
        if listed.is_empty() {
            continue;
        }
        let checksum = hex_lower(&Md5::digest(info.as_bytes()));
        file.push_str(&format!(
            "{} {} {checksum}\n",
            gem[0].package,
            listed.join(",")
        ));
    }
    file
}

fn names_file(versions: &[IndexedVersion]) -> String {
    let mut file = String::from("---\n");
    for gem in versions.chunk_by(|left, right| left.package == right.package) {
        if gem.iter().any(|version| !version.yanked) {
            file.push_str(&gem[0].package);
            file.push('\n');
        }
    }
    file
}

#[derive(Clone, Copy)]
enum Listing {
    Released,
    Latest,
    Prerelease,
}

/// A legacy index, which `gem sources --add`, `gem search` and
/// `gem list --remote` read: gzipped Marshal tuples of every installable
/// release, the newest release per gem and platform, or every prerelease.
fn specs_file(versions: &[IndexedVersion], listing: Listing) -> Result<Vec<u8>, ProtocolError> {
    let installable = versions
        .iter()
        .filter(|version| !version.yanked)
        .map(|version| {
            let (number, platform) = split_version_key(&version.version);
            (version.package.as_str(), number, platform)
        });
    let tuples: Vec<_> = match listing {
        Listing::Released => installable
            .filter(|(_, number, _)| !prerelease(number))
            .collect(),
        Listing::Prerelease => installable
            .filter(|(_, number, _)| prerelease(number))
            .collect(),
        Listing::Latest => {
            let mut latest = BTreeMap::new();
            for (name, number, platform) in installable.filter(|(_, number, _)| !prerelease(number))
            {
                latest
                    .entry((name, platform))
                    .and_modify(|newest: &mut &str| {
                        if gemspec::compare_versions(number, newest).is_gt() {
                            *newest = number;
                        }
                    })
                    .or_insert(number);
            }
            latest
                .into_iter()
                .map(|((name, platform), number)| (name, number, platform))
                .collect()
        }
    };
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(&marshal::tuples(&tuples))
        .and_then(|()| encoder.finish())
        .map_err(|_| ProtocolError::unavailable("failed to compress the gem index"))
}

/// `quick/Marshal.4.8/{gem}.gemspec.rz`: the specification `gem install`
/// loads before it downloads a gem, rebuilt from what publication stored.
async fn quick_specification(
    server: &Server,
    auth: &AuthorizedProtocol,
    full_name: &str,
) -> Result<Vec<u8>, ProtocolError> {
    let gem = resolve_gem(server, auth, full_name).await?;
    let (version, _) = split_version_key(&gem.version.version);
    let spec = Specification {
        name: gem.version.package.clone(),
        version: version.to_owned(),
        summary: gem.version.summary.clone(),
        description: gem.version.description.clone(),
        homepage: gem.version.homepage.clone(),
        resolution: from_json(gem.version.metadata_json.as_deref())?,
        details: from_json(gem.asset.asset_metadata_json.as_deref())?,
    };
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(&marshal::specification(&spec))
        .and_then(|()| encoder.finish())
        .map_err(|_| ProtocolError::unavailable("failed to compress the gem specification"))
}

/// The gem file `{full_name}.gem`, unless its version is yanked: rubygems.org
/// deletes yanked gems, and a lockfile pinned to one must fail, not install it.
async fn resolve_gem(
    server: &Server,
    auth: &AuthorizedProtocol,
    full_name: &str,
) -> Result<ResolvedPackageAsset, ProtocolError> {
    let filename = format!("{full_name}.gem");
    let splits = full_name
        .match_indices('-')
        .map(|(index, _)| (&full_name[..index], &full_name[index + 1..]))
        .filter(|(name, version)| {
            gemspec::valid_name(name) && version.starts_with(|c: char| c.is_ascii_digit())
        })
        .take(MAX_NAME_SPLITS);
    for (name, version) in splits {
        let resolved = cells(server)?
            .query::<ResolvePackageAsset>(
                Address::PackageRegistry(auth.registry.id),
                None,
                ResolvePackageAssetInput {
                    package: name.to_owned(),
                    version: Some(version.to_owned()),
                    filename: filename.clone(),
                },
            )
            .await?
            .output;
        match resolved {
            Some(gem) if !gem.version.yanked => return Ok(gem),
            Some(_) => break,
            None => {}
        }
    }
    Err(ProtocolError::not_found("gem not found"))
}

fn text(message: String) -> Response {
    ([(header::CONTENT_TYPE, TEXT)], message).into_response()
}

fn to_json(value: &impl Serialize) -> Result<String, ProtocolError> {
    serde_json::to_string(value)
        .map_err(|_| ProtocolError::unavailable("failed to encode gem metadata"))
}

/// Gem metadata that publication stored. A version without it was not
/// published through this protocol, so it has no specification to serve.
fn from_json<T: DeserializeOwned>(json: Option<&str>) -> Result<T, ProtocolError> {
    json.and_then(|json| serde_json::from_str(json).ok())
        .ok_or_else(|| ProtocolError::not_found("gem specification not found"))
}
