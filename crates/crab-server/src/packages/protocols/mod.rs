pub(crate) mod cargo;
pub(crate) mod generic;
pub(crate) mod maven;
mod multipart;
pub(crate) mod npm;
mod nuget;
pub(crate) mod pypi;
pub(crate) mod rubygems;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::any,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use bytes::Bytes;
use futures_util::TryStreamExt;
use serde_json::json;
use sha2::{Digest as _, Sha256, Sha512};
use tokio::sync::OwnedSemaphorePermit;

use crate::{
    api::read_admission,
    auth::personal_tokens::Scope as PatScope,
    cells::{
        Address,
        directory::IdentityKey,
        organization::Role as OrgRole,
        package_registry::RegistryVisibility,
        package_registry::{
            ListSummariesInput, RegistryRecord,
            artifacts::{
                IndexedFile, IndexedVersion, ListPackageFiles, ListPackageFilesInput,
                ListPackageNames, ListPackageSummaries, ListRegistryVersions,
                ListRegistryVersionsInput, MAX_FILE_BYTES, MAX_VERSION_BYTES, PackageSummaryPage,
                PublishPackageAsset, PublishPackageAssetInput, PublishPackageOutcome,
                SetPackageYankOutcome,
            },
            blobs::BlobRecord,
            tokens::TokenScope,
        },
    },
    huggingface::WriteRefusal,
    packages::{
        PackageError, cell_identity, cells,
        oci::auth::{OciAction, PublishGrant, owner_role},
        package_storage, parse_token_secret, registry_for_route, resolve_registry,
        verify_registry_token,
    },
    server::{Server, http::is_local_host},
};

const MAX_PROTOCOL_UPLOAD_BYTES: usize = 256 * 1024 * 1024;
/// The most versions one index lists. Past it an index refuses rather than
/// silently omit versions, which also bounds the pages one request reads.
const MAX_INDEXED_VERSIONS: usize = 20_000;
/// The most files one index lists, for indexes that list every file.
const MAX_INDEXED_FILES: usize = 100_000;
/// The most packages an index of every package lists.
const MAX_INDEXED_PACKAGES: usize = 100_000;

pub(crate) fn router(server: Arc<Server>) -> Router<Arc<Server>> {
    Router::new()
        .route("/pkg/{owner}/{registry}/npm", any(npm::root))
        .route("/pkg/{owner}/{registry}/npm/", any(npm::root))
        .route("/pkg/{owner}/{registry}/npm/{*tail}", any(npm::dispatch))
        .route("/pkg/{owner}/{registry}/pypi", any(pypi::root))
        .route("/pkg/{owner}/{registry}/pypi/", any(pypi::root))
        .route("/pkg/{owner}/{registry}/pypi/{*tail}", any(pypi::dispatch))
        .route(
            "/pkg/{owner}/{registry}/cargo/{*tail}",
            any(cargo::dispatch),
        )
        .route(
            "/pkg/{owner}/{registry}/maven/{*tail}",
            any(maven::dispatch),
        )
        .route(
            "/pkg/{owner}/{registry}/rubygems/{*tail}",
            any(rubygems::dispatch),
        )
        .route(
            "/pkg/{owner}/{registry}/generic/{*tail}",
            any(generic::dispatch),
        )
        .route(
            "/pkg/{owner}/{registry}/nuget/{*tail}",
            any(nuget::dispatch),
        )
        .layer(DefaultBodyLimit::max(MAX_PROTOCOL_UPLOAD_BYTES))
        .layer(middleware::from_fn_with_state(server, protocol_boundary))
}

async fn protocol_boundary(
    State(server): State<Arc<Server>>,
    request: Request,
    next: Next,
) -> Response {
    let host = request
        .headers()
        .get("host")
        .and_then(|value| value.to_str().ok());
    let valid_host = is_local_host(host)
        || server
            .auth
            .as_ref()
            .is_some_and(|auth| auth.allows_host(host));
    if !valid_host {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(request).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProtocolAction {
    Read,
    Write,
    Delete,
}

pub(crate) struct AuthorizedProtocol {
    pub grant: PublishGrant,
    pub registry: RegistryRecord,
    pub actor: String,
}

#[derive(Debug)]
pub(crate) struct ProtocolError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
    pub challenge: bool,
}

impl ProtocolError {
    pub(crate) fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            code: "invalid_request",
            message: message.into(),
            challenge: false,
        }
    }

    pub(crate) fn unauthorized(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            code: "unauthorized",
            message: message.into(),
            challenge: true,
        }
    }

    pub(crate) fn forbidden(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            code: "forbidden",
            message: message.into(),
            challenge: false,
        }
    }

    pub(crate) fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            code: "not_found",
            message: message.into(),
            challenge: false,
        }
    }

    pub(crate) fn conflict(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "conflict",
            message: message.into(),
            challenge: false,
        }
    }

    pub(crate) fn method_not_allowed() -> Self {
        Self {
            status: StatusCode::METHOD_NOT_ALLOWED,
            code: "method_not_allowed",
            message: "HTTP method not supported for this endpoint".into(),
            challenge: false,
        }
    }

    pub(crate) fn unavailable(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "unavailable",
            message: message.into(),
            challenge: false,
        }
    }

    fn too_large(maximum: usize) -> Self {
        Self {
            status: StatusCode::PAYLOAD_TOO_LARGE,
            code: "too_large",
            message: format!("this server accepts uploads of up to {maximum} bytes"),
            challenge: false,
        }
    }

    pub(crate) fn range_not_satisfiable() -> Self {
        Self {
            status: StatusCode::RANGE_NOT_SATISFIABLE,
            code: "range_not_satisfiable",
            message: "requested byte range cannot be satisfied".into(),
            challenge: false,
        }
    }
}

impl From<PackageError> for ProtocolError {
    fn from(err: PackageError) -> Self {
        match err {
            PackageError::Invalid(msg) => Self::bad_request(msg),
            PackageError::NotFound => Self::not_found("package registry or artifact not found"),
            PackageError::Conflict(msg) => Self::conflict(msg),
            PackageError::Cell(crate::cells::Error::AccessDenied) => {
                Self::forbidden("registry write access denied")
            }
            PackageError::Unavailable | PackageError::Cell(_) | PackageError::Storage(_) => {
                Self::unavailable("package registry service temporarily unavailable")
            }
        }
    }
}

impl From<crate::cells::Error> for ProtocolError {
    fn from(err: crate::cells::Error) -> Self {
        PackageError::Cell(err).into()
    }
}

impl IntoResponse for ProtocolError {
    fn into_response(self) -> Response {
        let mut resp = (
            self.status,
            Json(json!({
                "error": self.message,
                "code": self.code,
                "errors": [{ "detail": self.message }],
            })),
        )
            .into_response();
        if self.challenge {
            let _ = resp.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static(
                    "Basic realm=\"crab-packages\", Bearer realm=\"crab-packages\"",
                ),
            );
        }
        if self.status == StatusCode::SERVICE_UNAVAILABLE {
            resp.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        }
        resp
    }
}

pub(crate) async fn authorize_protocol(
    server: &Server,
    headers: &HeaderMap,
    owner: &str,
    registry_slug: &str,
    expected_ecosystem: &str,
    action: ProtocolAction,
) -> Result<AuthorizedProtocol, ProtocolError> {
    let auth = verify_access(
        server,
        headers,
        owner,
        registry_slug,
        expected_ecosystem,
        action,
    )
    .await?;
    if action != ProtocolAction::Read && auth.registry.writes_paused {
        return Err(ProtocolError::forbidden(
            "registry content writes are paused",
        ));
    }
    Ok(auth)
}

async fn verify_access(
    server: &Server,
    headers: &HeaderMap,
    owner: &str,
    registry_slug: &str,
    expected_ecosystem: &str,
    action: ProtocolAction,
) -> Result<AuthorizedProtocol, ProtocolError> {
    let registry = match resolve_registry(server, owner, registry_slug).await? {
        Some(route) if route.ecosystem == expected_ecosystem => {
            registry_for_route(server, &route).await?
        }
        _ => None,
    };
    // Unknown registries answer exactly like ones the caller cannot read, so a
    // response never reveals whether a private registry exists.
    let Some(secret) = extract_auth_secret(headers)? else {
        return match registry {
            Some(registry)
                if action == ProtocolAction::Read
                    && registry.visibility == RegistryVisibility::Public =>
            {
                Ok(AuthorizedProtocol {
                    registry,
                    actor: "anonymous".into(),
                    grant: PublishGrant::Anonymous,
                })
            }
            _ => Err(ProtocolError::unauthorized(
                "authentication required for package registry",
            )),
        };
    };
    if parse_token_secret(&secret).is_some() {
        let verified = match &registry {
            Some(registry) => verify_registry_token(server, registry.id, &secret).await?,
            None => None,
        };
        let (Some(registry), Some(verified)) = (registry, verified) else {
            return Err(ProtocolError::unauthorized("invalid or revoked token"));
        };
        if !scope_allows_protocol_action(verified.scope, action) {
            return Err(ProtocolError::forbidden(
                "registry token scope is insufficient for this operation",
            ));
        }
        return Ok(AuthorizedProtocol {
            registry,
            actor: format!("token:{}", verified.token_id),
            grant: PublishGrant::Registry,
        });
    }
    let Some(principal) = (match &server.auth {
        Some(auth) => auth.verify_oci_personal_token(&secret).await,
        None => None,
    }) else {
        return Err(ProtocolError::unauthorized("invalid package credential"));
    };
    let Some(identity) = principal.identity() else {
        return Err(ProtocolError::unauthorized("invalid credential"));
    };
    let key = IdentityKey {
        issuer: identity.issuer.clone(),
        subject: identity.subject.clone(),
    };
    let role = match &registry {
        Some(registry) => owner_role(server, &key, &registry.owner)
            .await
            .map_err(|_| ProtocolError::unavailable("failed to verify membership"))?,
        None => None,
    };
    let has_repo = principal
        .personal_token()
        .is_some_and(|pat| pat.has(PatScope::Repo));
    let member = has_repo && role.is_some();
    let Some(registry) =
        registry.filter(|registry| member || registry.visibility == RegistryVisibility::Public)
    else {
        return Err(ProtocolError::not_found("package registry not found"));
    };
    let allowed = match action {
        ProtocolAction::Read => true,
        ProtocolAction::Write => member,
        // Deleting is registry administration, as in the management API.
        ProtocolAction::Delete => has_repo && role == Some(OrgRole::Owner),
    };
    if !allowed {
        return Err(ProtocolError::forbidden(
            "account permissions are insufficient for this organization registry",
        ));
    }
    let pat = principal
        .personal_token()
        .ok_or_else(|| ProtocolError::unauthorized("invalid package credential"))?;
    Ok(AuthorizedProtocol {
        grant: PublishGrant::Personal(
            pat.grant_identity().0,
            match action {
                ProtocolAction::Read => OciAction::Pull,
                ProtocolAction::Write => OciAction::Push,
                ProtocolAction::Delete => OciAction::Delete,
            },
        ),
        registry,
        actor: format!("{}:{}", identity.issuer, identity.subject),
    })
}

/// Reads a buffered upload after reserving memory for it in the budget shared
/// with Hub writes, so concurrent large publishes get a retryable 503 instead
/// of exhausting memory. Hold the reservation until the upload is stored.
pub(crate) async fn read_upload(
    server: &Server,
    headers: &HeaderMap,
    body: Body,
    maximum: usize,
) -> Result<(OwnedSemaphorePermit, Bytes), ProtocolError> {
    server
        .hub_writes
        .read_body(server, "package", headers, body, 0, maximum)
        .await
        .map_err(|refusal| match refusal {
            WriteRefusal::TooLarge(maximum) => ProtocolError::too_large(maximum),
            WriteRefusal::Busy => {
                ProtocolError::unavailable("upload capacity is busy; retry shortly")
            }
            WriteRefusal::TimedOut => ProtocolError {
                status: StatusCode::REQUEST_TIMEOUT,
                code: "timeout",
                message: "timed out receiving the upload".into(),
                challenge: false,
            },
            WriteRefusal::InvalidLength => ProtocolError::bad_request("invalid content length"),
            WriteRefusal::Unreadable => ProtocolError::bad_request("the upload could not be read"),
        })
}

fn extract_auth_secret(headers: &HeaderMap) -> Result<Option<String>, ProtocolError> {
    let Some(raw) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty())
    else {
        return Ok(None);
    };
    if raw.len() > 2048 {
        return Err(ProtocolError::unauthorized(
            "authorization header too large",
        ));
    }
    if let Some((scheme, rest)) = raw.split_once(' ') {
        if scheme.eq_ignore_ascii_case("bearer") {
            let tok = rest.trim();
            return if tok.is_empty() {
                Err(ProtocolError::unauthorized("empty bearer token"))
            } else {
                Ok(Some(tok.to_owned()))
            };
        }
        if scheme.eq_ignore_ascii_case("basic") {
            let decoded = STANDARD
                .decode(rest.trim())
                .map_err(|_| ProtocolError::unauthorized("invalid basic authorization"))?;
            let pair = std::str::from_utf8(&decoded)
                .map_err(|_| ProtocolError::unauthorized("invalid basic credentials encoding"))?;
            let (_, password) = pair
                .split_once(':')
                .ok_or_else(|| ProtocolError::unauthorized("basic auth missing separator"))?;
            return if password.is_empty() {
                Err(ProtocolError::unauthorized("empty password"))
            } else {
                Ok(Some(password.to_owned()))
            };
        }
    }
    // Cargo sparse clients pass the token directly in Authorization without a Bearer prefix.
    Ok(Some(raw.to_owned()))
}

fn scope_allows_protocol_action(scope: TokenScope, action: ProtocolAction) -> bool {
    match action {
        ProtocolAction::Read => scope.allows_pull(),
        ProtocolAction::Write => scope.allows_push(),
        ProtocolAction::Delete => scope.allows_delete(),
    }
}

pub(crate) struct AssetDigests {
    pub sha256: String,
    pub sha1: String,
    pub sha512_sri: String,
    pub md5: String,
}

/// Hashes on the blocking pool: four digests over an upload of up to 256 MiB
/// would otherwise stall a runtime worker. `None` means the task did not finish.
pub(crate) async fn asset_digests(bytes: Bytes) -> Option<AssetDigests> {
    tokio::task::spawn_blocking(move || compute_asset_digests(&bytes))
        .await
        .ok()
}

pub(crate) fn compute_asset_digests(bytes: &[u8]) -> AssetDigests {
    let sha256_bytes = Sha256::digest(bytes);
    let sha512_bytes = Sha512::digest(bytes);
    let md5_bytes: [u8; 16] = <md5::Md5 as md5::Digest>::digest(bytes).into();
    let mut sha1_hasher = gix_hash::hasher(gix_hash::Kind::Sha1);
    sha1_hasher.update(bytes);
    let sha1 = sha1_hasher
        .try_finalize()
        .map(|oid| oid.to_hex().to_string())
        .unwrap_or_default();
    AssetDigests {
        sha256: format!(
            "sha256:{}",
            crate::packages::storage::hex_lower(&sha256_bytes)
        ),
        sha1,
        sha512_sri: format!("sha512-{}", STANDARD.encode(sha512_bytes)),
        md5: crate::packages::storage::hex_lower(&md5_bytes),
    }
}

pub(crate) struct CommitAssetParams {
    pub package: String,
    pub display_name: String,
    pub version: String,
    pub summary: String,
    pub description: String,
    pub license: Option<String>,
    pub author: Option<String>,
    pub homepage: Option<String>,
    pub metadata_json: Option<String>,
    pub filename: String,
    pub media_type: String,
    pub asset_metadata_json: Option<String>,
    pub tags: Vec<String>,
    pub allow_multi_asset: bool,
}

pub(crate) async fn stage_and_commit_asset(
    server: &Server,
    auth: &AuthorizedProtocol,
    bytes: Bytes,
    params: CommitAssetParams,
) -> Result<(PublishPackageOutcome, AssetDigests, u64), ProtocolError> {
    let digests = asset_digests(bytes.clone())
        .await
        .ok_or_else(|| ProtocolError::unavailable("failed to hash package asset"))?;
    let size = bytes.len() as u64;
    let storage = package_storage(server)?;
    let staged = storage
        .stage_body_to_blob(
            &server.local_staging,
            &server.cancellation,
            auth.registry.id,
            auth.registry.storage_generation,
            Body::from(bytes),
            Some(&digests.sha256),
        )
        .await
        .map_err(|err| ProtocolError::from(PackageError::Storage(err)))?;

    let outcome = auth
        .grant
        .commit(
            server,
            &auth.registry,
            cells(server)?.command::<PublishPackageAsset>(
                Address::PackageRegistry(auth.registry.id),
                cell_identity()?,
                PublishPackageAssetInput {
                    package: params.package,
                    display_name: params.display_name,
                    version: params.version,
                    summary: params.summary,
                    description: params.description,
                    license: params.license,
                    author: params.author,
                    homepage: params.homepage,
                    metadata_json: params.metadata_json,
                    filename: params.filename,
                    digest: staged.digest.clone(),
                    sha1: (!digests.sha1.is_empty()).then(|| digests.sha1.clone()),
                    sha512_sri: Some(digests.sha512_sri.clone()),
                    md5: Some(digests.md5.clone()),
                    media_type: params.media_type,
                    size: staged.size,
                    locator_id: staged.locator_id,
                    storage_generation: auth.registry.storage_generation,
                    storage_kind: staged.storage_kind,
                    asset_metadata_json: params.asset_metadata_json,
                    tags: params.tags,
                    allow_multi_asset: params.allow_multi_asset,
                    actor: auth.actor.clone(),
                },
            ),
            storage.delete_blob_best_effort(
                auth.registry.id,
                auth.registry.storage_generation,
                staged.locator_id,
                staged.storage_kind,
            ),
        )
        .await?
        .output;

    if !matches!(
        outcome,
        PublishPackageOutcome::Published {
            discard_staged_blob: false,
            ..
        }
    ) {
        storage
            .delete_blob_best_effort(
                auth.registry.id,
                auth.registry.storage_generation,
                staged.locator_id,
                staged.storage_kind,
            )
            .await;
    }
    match outcome {
        PublishPackageOutcome::Published { .. } => Ok((outcome, digests, size)),
        PublishPackageOutcome::VersionExists => Err(ProtocolError::conflict(
            "package version already exists and cannot be overwritten",
        )),
        PublishPackageOutcome::AssetConflict => Err(ProtocolError::conflict(
            "asset filename already published with different content",
        )),
        PublishPackageOutcome::VersionDeleted => Err(ProtocolError::conflict(
            "package version is soft-deleted; restore or use a new version",
        )),
        PublishPackageOutcome::FilenameTaken { package } => Err(ProtocolError::conflict(format!(
            "package {package} already publishes a file with this name"
        ))),
        PublishPackageOutcome::TooLarge => Err(ProtocolError {
            status: StatusCode::PAYLOAD_TOO_LARGE,
            code: "too_large",
            message: format!(
                "package metadata is too large: this server stores up to {MAX_VERSION_BYTES} bytes \
                 of metadata per version and {MAX_FILE_BYTES} per file"
            ),
            challenge: false,
        }),
    }
}

/// Every non-deleted version of one package, or of the whole registry, each
/// package's in publication order, read a page at a time.
pub(crate) async fn indexed_versions(
    server: &Server,
    auth: &AuthorizedProtocol,
    package: Option<&str>,
) -> Result<Vec<IndexedVersion>, ProtocolError> {
    let mut versions = Vec::new();
    let mut after = None;
    loop {
        let page = cells(server)?
            .query::<ListRegistryVersions>(
                Address::PackageRegistry(auth.registry.id),
                None,
                ListRegistryVersionsInput {
                    package: package.map(str::to_owned),
                    after,
                },
            )
            .await?
            .output;
        versions.extend(page.versions);
        if versions.len() > MAX_INDEXED_VERSIONS {
            return Err(index_too_large(MAX_INDEXED_VERSIONS, "versions"));
        }
        after = page.next;
        if after.is_none() {
            return Ok(versions);
        }
    }
}

/// The names of every package with a live version, in name order, read a
/// page at a time.
pub(crate) async fn indexed_names(
    server: &Server,
    auth: &AuthorizedProtocol,
) -> Result<Vec<String>, ProtocolError> {
    let mut names: Vec<String> = Vec::new();
    loop {
        let page = cells(server)?
            .query::<ListPackageNames>(
                Address::PackageRegistry(auth.registry.id),
                None,
                names.last().cloned(),
            )
            .await?
            .output;
        names.extend(page.names);
        if names.len() > MAX_INDEXED_PACKAGES {
            return Err(index_too_large(MAX_INDEXED_PACKAGES, "packages"));
        }
        if !page.more {
            return Ok(names);
        }
    }
}

/// Up to `limit` packages whose name contains `text`, after its first `skip`
/// matches, with the number of all matches. A page that its byte budget cut
/// short is filled from the next.
pub(crate) async fn matching_packages(
    server: &Server,
    auth: &AuthorizedProtocol,
    text: &str,
    skip: u64,
    limit: usize,
) -> Result<PackageSummaryPage, ProtocolError> {
    let mut found = PackageSummaryPage::default();
    loop {
        let listed = found.packages.len();
        let page = cells(server)?
            .query::<ListPackageSummaries>(
                Address::PackageRegistry(auth.registry.id),
                None,
                ListSummariesInput {
                    // Only the first read pays the protocol's offset and count.
                    after: found.packages.last().map(|item| item.package.clone()),
                    name_contains: text.to_owned(),
                    skip: if listed == 0 { skip } else { 0 },
                    limit: limit - listed,
                },
            )
            .await?
            .output;
        if listed == 0 {
            found.total = page.total;
        }
        let exhausted = !page.more || page.packages.is_empty();
        found.packages.extend(page.packages);
        found.packages.truncate(limit);
        if exhausted || found.packages.len() >= limit {
            return Ok(found);
        }
    }
}

/// Every file of one package's non-deleted versions, or of one version, in
/// version-key and file-name order, read a page at a time.
pub(crate) async fn indexed_files(
    server: &Server,
    auth: &AuthorizedProtocol,
    package: &str,
    version: Option<&str>,
) -> Result<Vec<IndexedFile>, ProtocolError> {
    let mut files: Vec<IndexedFile> = Vec::new();
    loop {
        let page = cells(server)?
            .query::<ListPackageFiles>(
                Address::PackageRegistry(auth.registry.id),
                None,
                ListPackageFilesInput {
                    package: package.to_owned(),
                    version: version.map(str::to_owned),
                    after: files
                        .last()
                        .map(|file| (file.version.clone(), file.filename.clone())),
                },
            )
            .await?
            .output;
        files.extend(page.files);
        if files.len() > MAX_INDEXED_FILES {
            return Err(index_too_large(MAX_INDEXED_FILES, "files"));
        }
        if !page.more {
            return Ok(files);
        }
    }
}

/// Clients retry a 5xx, but an index past its cap stays too large until
/// versions are deleted, so it answers 409, which they report instead.
fn index_too_large(limit: usize, entries: &str) -> ProtocolError {
    ProtocolError {
        status: StatusCode::CONFLICT,
        code: "index_too_large",
        message: format!(
            "this index would list more than {limit} {entries}; delete unused versions"
        ),
        challenge: false,
    }
}

/// Answers a yank, or its undoing, with 404 for a version not published and
/// 413 for a reason the version cannot hold.
pub(crate) fn yank_applied(
    outcome: SetPackageYankOutcome,
    missing: &'static str,
) -> Result<(), ProtocolError> {
    match outcome {
        SetPackageYankOutcome::Updated(_) => Ok(()),
        SetPackageYankOutcome::NotFound => Err(ProtocolError::not_found(missing)),
        SetPackageYankOutcome::TooLarge => Err(ProtocolError {
            status: StatusCode::PAYLOAD_TOO_LARGE,
            code: "too_large",
            message: format!(
                "this reason would grow the version's metadata past {MAX_VERSION_BYTES} bytes; \
                 use a shorter one"
            ),
            challenge: false,
        }),
    }
}

pub(crate) async fn stream_blob_response(
    server: &Server,
    registry: &RegistryRecord,
    blob: &BlobRecord,
    media_type: &str,
    headers: &HeaderMap,
    head_only: bool,
) -> Result<Response, ProtocolError> {
    let range = if let Some(val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        parse_single_range(val, blob.size)?
    } else {
        None
    };
    if head_only {
        let mut response = StatusCode::OK.into_response();
        set_blob_headers(&mut response, media_type, &blob.digest, blob.size, None)?;
        return Ok(response);
    }
    // Keep the bulk slot through the last transmitted bytes. The management
    // middleware releases its permit as soon as the response is constructed.
    let transfer = read_admission::acquire_registry(server)
        .await
        .map_err(|_| ProtocolError::unavailable("package downloads are busy"))?;
    let storage = package_storage(server)?;
    let (total, actual_range, stream) = storage
        .read_blob(
            registry.id,
            blob.storage_generation,
            blob.locator_id,
            blob.storage_kind,
            range.clone(),
        )
        .await
        .map_err(|err| ProtocolError::from(PackageError::Storage(err)))?;
    let status = if range.is_some() {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };
    let body = Body::from_stream(stream.map_err(std::io::Error::other));
    let mut response = (status, body).into_response();
    set_blob_headers(
        &mut response,
        media_type,
        &blob.digest,
        total,
        range.map(|_| actual_range),
    )?;
    Ok(read_admission::retain(response, transfer))
}

fn parse_single_range(
    header_val: &str,
    total_size: u64,
) -> Result<Option<std::ops::Range<u64>>, ProtocolError> {
    let trimmed = header_val.trim();
    let Some(spec) = trimmed
        .strip_prefix("bytes=")
        .or_else(|| trimmed.strip_prefix("BYTES="))
    else {
        return Ok(None);
    };
    if spec.contains(',') || total_size == 0 {
        return Err(ProtocolError::range_not_satisfiable());
    }
    let Some((start_str, end_str)) = spec.trim().split_once('-') else {
        return Err(ProtocolError::range_not_satisfiable());
    };
    if start_str.is_empty() {
        let suffix: u64 = end_str
            .parse()
            .ok()
            .filter(|v| *v > 0)
            .ok_or_else(ProtocolError::range_not_satisfiable)?;
        let start = total_size.saturating_sub(suffix);
        return Ok(Some(start..total_size));
    }
    let start: u64 = start_str
        .parse()
        .map_err(|_| ProtocolError::range_not_satisfiable())?;
    if start >= total_size {
        return Err(ProtocolError::range_not_satisfiable());
    }
    let end_inclusive = if end_str.is_empty() {
        total_size - 1
    } else {
        end_str
            .parse::<u64>()
            .map_err(|_| ProtocolError::range_not_satisfiable())?
            .min(total_size - 1)
    };
    if end_inclusive < start {
        return Err(ProtocolError::range_not_satisfiable());
    }
    Ok(Some(start..(end_inclusive + 1)))
}

fn set_blob_headers(
    response: &mut Response,
    media_type: &str,
    digest: &str,
    total_size: u64,
    actual_range: Option<std::ops::Range<u64>>,
) -> Result<(), ProtocolError> {
    let ct = HeaderValue::from_str(media_type)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    response.headers_mut().insert(header::CONTENT_TYPE, ct);
    response
        .headers_mut()
        .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Ok(etag) = HeaderValue::from_str(&format!("\"{digest}\"")) {
        response.headers_mut().insert(header::ETAG, etag);
    }
    if let Some(range) = actual_range {
        let len = range.end.saturating_sub(range.start);
        if let Ok(cl) = HeaderValue::from_str(&len.to_string()) {
            response.headers_mut().insert(header::CONTENT_LENGTH, cl);
        }
        if range.end > range.start
            && let Ok(cr) = HeaderValue::from_str(&format!(
                "bytes {}-{}/{}",
                range.start,
                range.end - 1,
                total_size
            ))
        {
            response.headers_mut().insert(header::CONTENT_RANGE, cr);
        }
    } else if let Ok(cl) = HeaderValue::from_str(&total_size.to_string()) {
        response.headers_mut().insert(header::CONTENT_LENGTH, cl);
    }
    Ok(())
}

pub(crate) fn public_base_url(headers: &HeaderMap, server: &Server) -> String {
    if let Some(host) = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        let scheme = if is_local_host(Some(host)) {
            "http"
        } else {
            "https"
        };
        return format!("{scheme}://{host}");
    }
    if let Some(auth) = &server.auth {
        return auth.origin().trim_end_matches('/').to_owned();
    }
    "http://localhost:8788".to_owned()
}
