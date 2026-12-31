pub(crate) mod oci;
pub(crate) mod protocols;
pub(crate) mod retention;
pub(crate) mod storage;
pub(crate) mod xet;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    app::mutation_identity,
    cells::{
        Address, CellClient, Error as CellError,
        package_registry::{
            ConfigureRegistry, ConfigureRegistryInput, GetRegistry, PolicyUpdateOutcome,
            RegistryRecord, RegistryVisibility, RetireRegistry, RetireRegistryInput,
            UpdateRegistryPolicy, UpdateRegistryPolicyInput,
            artifacts::{ListPackageTags, ListPackageTagsInput, PackageTagView},
            tokens::{
                CreateToken, CreateTokenInput, RevokeToken, RevokeTokenInput, TokenScope,
                TokenSummary, VerifiedToken, VerifyToken, VerifyTokenInput,
            },
        },
        package_registry_catalog::{
            ActivateRegistry, ActivateRegistryInput, BeginRetireRegistry, FinishRetireRegistry,
            GetRegistryRoute, ListOwnerRegistries, ListOwnerRegistriesInput,
            ListOwnerRegistriesOutput, RegistryRoute, ReserveOutcome, ReserveRegistry,
            ReserveRegistryInput, RetireRouteInput, RouteTransitionOutcome,
        },
    },
    server::Server,
};

pub(crate) use storage::PackageStorageRoot;

pub(crate) const TOKEN_PREFIX: &str = "crab_pkg_";
pub(crate) const ECOSYSTEM_OCI: &str = "oci";
pub(crate) const ECOSYSTEM_NPM: &str = "npm";
pub(crate) const ECOSYSTEM_PYPI: &str = "pypi";
pub(crate) const ECOSYSTEM_CARGO: &str = "cargo";
pub(crate) const ECOSYSTEM_MAVEN: &str = "maven";
pub(crate) const ECOSYSTEM_NUGET: &str = "nuget";
pub(crate) const ECOSYSTEM_RUBYGEMS: &str = "rubygems";
pub(crate) const ECOSYSTEM_GENERIC: &str = "generic";
/// The longest yank or deprecation message clients may set. The Cell also
/// refuses any message that would grow a version past its metadata limit.
pub(crate) const MAX_YANK_REASON_BYTES: usize = 16 * 1024;

pub(crate) fn is_supported_ecosystem(value: &str) -> bool {
    matches!(
        value,
        ECOSYSTEM_OCI
            | ECOSYSTEM_NPM
            | ECOSYSTEM_PYPI
            | ECOSYSTEM_CARGO
            | ECOSYSTEM_MAVEN
            | ECOSYSTEM_NUGET
            | ECOSYSTEM_RUBYGEMS
            | ECOSYSTEM_GENERIC
    )
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum PackageError {
    #[error("package registry service is unavailable")]
    Unavailable,
    #[error("{0}")]
    Invalid(&'static str),
    #[error("package registry was not found")]
    NotFound,
    #[error("package registry conflict: {0}")]
    Conflict(&'static str),
    #[error("Cell operation failed")]
    Cell(#[from] CellError),
    #[error("package storage failed")]
    Storage(#[from] storage::PackageStorageError),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreatedRegistryToken {
    pub summary: TokenSummary,
    pub secret: String,
}

pub(crate) fn valid_owner(owner: &str) -> bool {
    !owner.is_empty()
        && owner.len() <= 64
        && owner
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
        && !owner.starts_with('-')
        && !owner.ends_with('-')
}

pub(crate) fn valid_registry_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 64
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
        && !slug.starts_with('-')
        && !slug.ends_with('-')
}

/// Validates an OCI repository image name according to OCI Distribution v1.1.1.
pub(crate) fn valid_image_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 255 {
        return false;
    }
    name.split('/').all(valid_image_component)
}

fn valid_image_component(component: &str) -> bool {
    if component.is_empty() || component == "." || component == ".." {
        return false;
    }
    let bytes = component.as_bytes();
    let is_alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    if !is_alnum(bytes[0]) || !is_alnum(bytes[bytes.len() - 1]) {
        return false;
    }
    let mut i = 0;
    while i < bytes.len() {
        if is_alnum(bytes[i]) {
            i += 1;
            continue;
        }
        if bytes[i] == b'.' {
            i += 1;
            if i >= bytes.len() || !is_alnum(bytes[i]) {
                return false;
            }
        } else if bytes[i] == b'_' {
            i += 1;
            if i < bytes.len() && bytes[i] == b'_' {
                i += 1;
            }
            if i >= bytes.len() || !is_alnum(bytes[i]) {
                return false;
            }
        } else if bytes[i] == b'-' {
            while i < bytes.len() && bytes[i] == b'-' {
                i += 1;
            }
            if i >= bytes.len() || !is_alnum(bytes[i]) {
                return false;
            }
        } else {
            return false;
        }
    }
    true
}

/// Validates an OCI tag according to OCI Distribution v1.1.1.
pub(crate) fn valid_tag(tag: &str) -> bool {
    if tag.is_empty() || tag.len() > 128 {
        return false;
    }
    let bytes = tag.as_bytes();
    let first = bytes[0];
    if !(first.is_ascii_alphanumeric() || first == b'_') {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

pub(crate) fn valid_sha256_digest(digest: &str) -> bool {
    let Some(hex) = digest.strip_prefix("sha256:") else {
        return false;
    };
    hex.len() == 64
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn issue_token_secret(registry_id: Uuid, token_id: Uuid) -> (String, [u8; 32]) {
    let raw: [u8; 32] = rand::random();
    let hex = storage::hex_lower(&raw);
    let plaintext = format!(
        "{TOKEN_PREFIX}{}.{}.{}",
        registry_id.simple(),
        token_id.simple(),
        hex
    );
    let digest = *blake3::hash(plaintext.as_bytes()).as_bytes();
    (plaintext, digest)
}

pub(crate) fn parse_token_secret(raw: &str) -> Option<(Uuid, Uuid, [u8; 32])> {
    let tail = raw.strip_prefix(TOKEN_PREFIX)?;
    let (reg_part, rest) = tail.split_once('.')?;
    let (token_part, secret_hex) = rest.split_once('.')?;
    let registry_id = Uuid::parse_str(reg_part).ok().filter(|id| !id.is_nil())?;
    let token_id = Uuid::parse_str(token_part).ok().filter(|id| !id.is_nil())?;
    if secret_hex.len() != 64 || !secret_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let digest = *blake3::hash(raw.as_bytes()).as_bytes();
    Some((registry_id, token_id, digest))
}

pub(crate) fn cells(server: &Server) -> Result<&CellClient, PackageError> {
    server.cells.as_deref().ok_or(PackageError::Unavailable)
}

pub(crate) fn package_storage(server: &Server) -> Result<&PackageStorageRoot, PackageError> {
    server
        .package_storage
        .as_ref()
        .ok_or(PackageError::Unavailable)
}

pub(crate) fn cell_identity() -> Result<crate::cells::MutationIdentity, PackageError> {
    mutation_identity().map_err(|_| PackageError::Unavailable)
}

pub(crate) async fn ensure_catalog_initialized(cells: &CellClient) -> Result<(), PackageError> {
    cells.initialize(Address::PackageRegistryCatalog).await?;
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "registry creation takes owner, slug, ecosystem, presentation, visibility, actor, and idempotency key"
)]
pub(crate) async fn create_registry(
    server: &Server,
    owner: &str,
    slug: &str,
    ecosystem: &str,
    display_name: String,
    description: String,
    visibility: RegistryVisibility,
    actor: &str,
    request_id: Uuid,
) -> Result<RegistryRecord, PackageError> {
    if !valid_owner(owner) {
        return Err(PackageError::Invalid("registry owner handle is invalid"));
    }
    if !valid_registry_slug(slug) {
        return Err(PackageError::Invalid("registry slug is invalid"));
    }
    if !is_supported_ecosystem(ecosystem) {
        return Err(PackageError::Invalid(
            "unsupported package registry ecosystem",
        ));
    }
    if request_id.is_nil() {
        return Err(PackageError::Invalid("creation request_id is invalid"));
    }
    let cells = cells(server)?;
    ensure_catalog_initialized(cells).await?;
    let registry_id = Uuid::now_v7();
    let reserve = cells
        .command::<ReserveRegistry>(
            Address::PackageRegistryCatalog,
            cell_identity()?,
            ReserveRegistryInput {
                owner: owner.to_owned(),
                slug: slug.to_owned(),
                registry_id,
                ecosystem: ecosystem.to_owned(),
                creation_request_id: request_id,
            },
        )
        .await?
        .output;
    let route = match reserve {
        ReserveOutcome::Reserved(route) => route,
        ReserveOutcome::Conflict => {
            return Err(PackageError::Conflict(
                "package registry slug is already in use",
            ));
        }
    };

    let target = Address::PackageRegistry(route.registry_id);
    cells.initialize(target).await?;
    let record = cells
        .command::<ConfigureRegistry>(
            target,
            cell_identity()?,
            ConfigureRegistryInput {
                id: route.registry_id,
                owner: owner.to_owned(),
                slug: slug.to_owned(),
                ecosystem: ecosystem.to_owned(),
                display_name,
                description,
                visibility,
                actor: actor.to_owned(),
            },
        )
        .await?
        .output;

    let activate = cells
        .command::<ActivateRegistry>(
            Address::PackageRegistryCatalog,
            cell_identity()?,
            ActivateRegistryInput {
                owner: owner.to_owned(),
                slug: slug.to_owned(),
                registry_id: route.registry_id,
            },
        )
        .await?
        .output;
    match activate {
        RouteTransitionOutcome::Updated(_) => Ok(record),
        RouteTransitionOutcome::NotFound => Err(PackageError::NotFound),
        RouteTransitionOutcome::Conflict => {
            Err(PackageError::Conflict("registry route state conflicted"))
        }
    }
}

pub(crate) async fn resolve_registry(
    server: &Server,
    owner: &str,
    slug: &str,
) -> Result<Option<RegistryRoute>, PackageError> {
    if !valid_owner(owner) || !valid_registry_slug(slug) {
        return Ok(None);
    }
    let cells = cells(server)?;
    match cells
        .query::<crate::cells::package_registry_catalog::ResolveRegistry>(
            Address::PackageRegistryCatalog,
            None,
            crate::cells::package_registry_catalog::ResolveRegistryInput {
                owner: owner.to_owned(),
                slug: slug.to_owned(),
            },
        )
        .await
    {
        Ok(observed) => Ok(observed.output),
        Err(CellError::NotInitialized) => Ok(None),
        Err(err) => Err(PackageError::Cell(err)),
    }
}

pub(crate) async fn get_registry_by_id(
    server: &Server,
    registry_id: Uuid,
) -> Result<Option<RegistryRecord>, PackageError> {
    if registry_id.is_nil() {
        return Ok(None);
    }
    let cells = cells(server)?;
    let route = match cells
        .query::<GetRegistryRoute>(Address::PackageRegistryCatalog, None, registry_id)
        .await
    {
        Ok(observed) => observed.output,
        Err(CellError::NotInitialized) => return Ok(None),
        Err(err) => return Err(PackageError::Cell(err)),
    };
    let Some(route) = route else {
        return Ok(None);
    };
    registry_for_route(server, &route).await
}

/// The catalog already established that the route was active. Bind the
/// result to its immutable UUID even if its slug has since been reused.
pub(crate) async fn registry_for_route(
    server: &Server,
    route: &RegistryRoute,
) -> Result<Option<RegistryRecord>, PackageError> {
    match cells(server)?
        .query::<GetRegistry>(Address::PackageRegistry(route.registry_id), None, ())
        .await
    {
        Ok(observed) => Ok(observed.output.filter(|record| {
            !record.retired
                && record.id == route.registry_id
                && record.owner == route.owner
                && record.slug == route.slug
                && record.ecosystem == route.ecosystem
        })),
        Err(CellError::NotInitialized) => Ok(None),
        Err(err) => Err(PackageError::Cell(err)),
    }
}

/// Every tag on one package's non-deleted versions, read a page at a time.
pub(crate) async fn package_tags(
    server: &Server,
    registry_id: Uuid,
    package: &str,
) -> Result<Vec<PackageTagView>, PackageError> {
    let mut tags: Vec<PackageTagView> = Vec::new();
    loop {
        let page = cells(server)?
            .query::<ListPackageTags>(
                Address::PackageRegistry(registry_id),
                None,
                ListPackageTagsInput {
                    package: package.to_owned(),
                    after: tags.last().map(|tag| tag.tag.clone()),
                },
            )
            .await?
            .output;
        tags.extend(page.tags);
        if !page.more {
            return Ok(tags);
        }
    }
}

pub(crate) async fn list_owner_registries(
    server: &Server,
    owner: &str,
    after_slug: Option<String>,
    limit: usize,
    ecosystem: Option<String>,
    prefix: String,
) -> Result<ListOwnerRegistriesOutput, PackageError> {
    if ecosystem
        .as_deref()
        .is_some_and(|value| !is_supported_ecosystem(value))
    {
        return Err(PackageError::Invalid(
            "unsupported package registry ecosystem",
        ));
    }
    if prefix.len() > 64
        || !prefix
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
        || after_slug
            .as_deref()
            .is_some_and(|slug| !valid_registry_slug(slug))
    {
        return Err(PackageError::Invalid("invalid registry prefix or cursor"));
    }
    if !valid_owner(owner) {
        return Ok(ListOwnerRegistriesOutput {
            items: Vec::new(),
            next_slug: None,
        });
    }
    let cells = cells(server)?;
    match cells
        .query::<ListOwnerRegistries>(
            Address::PackageRegistryCatalog,
            None,
            ListOwnerRegistriesInput {
                owner: owner.to_owned(),
                after_slug,
                limit,
                ecosystem,
                prefix,
            },
        )
        .await
    {
        Ok(observed) => Ok(observed.output),
        Err(CellError::NotInitialized) => Ok(ListOwnerRegistriesOutput {
            items: Vec::new(),
            next_slug: None,
        }),
        Err(err) => Err(PackageError::Cell(err)),
    }
}

pub(crate) async fn update_registry_policy(
    server: &Server,
    registry_id: Uuid,
    input: UpdateRegistryPolicyInput,
) -> Result<RegistryRecord, PackageError> {
    let cells = cells(server)?;
    let outcome = cells
        .command::<UpdateRegistryPolicy>(
            Address::PackageRegistry(registry_id),
            cell_identity()?,
            input,
        )
        .await?
        .output;
    match outcome {
        PolicyUpdateOutcome::Updated(record) => Ok(record),
        PolicyUpdateOutcome::Conflict { .. } => {
            Err(PackageError::Conflict("registry policy revision changed"))
        }
        PolicyUpdateOutcome::Retired => Err(PackageError::NotFound),
    }
}

pub(crate) async fn retire_registry(
    server: &Server,
    registry_id: Uuid,
    actor: &str,
    request_id: Uuid,
) -> Result<RegistryRecord, PackageError> {
    let cells = cells(server)?;
    let begin = cells
        .command::<BeginRetireRegistry>(
            Address::PackageRegistryCatalog,
            cell_identity()?,
            RetireRouteInput {
                registry_id,
                retirement_request_id: request_id,
            },
        )
        .await?
        .output;
    match begin {
        RouteTransitionOutcome::Updated(_) => {}
        RouteTransitionOutcome::NotFound => return Err(PackageError::NotFound),
        RouteTransitionOutcome::Conflict => {
            return Err(PackageError::Conflict("registry retirement conflicted"));
        }
    }
    let retired = cells
        .command::<RetireRegistry>(
            Address::PackageRegistry(registry_id),
            cell_identity()?,
            RetireRegistryInput {
                actor: actor.to_owned(),
            },
        )
        .await?
        .output;
    let _ = cells
        .command::<FinishRetireRegistry>(
            Address::PackageRegistryCatalog,
            cell_identity()?,
            RetireRouteInput {
                registry_id,
                retirement_request_id: request_id,
            },
        )
        .await?;
    Ok(retired)
}

pub(crate) async fn create_registry_token(
    server: &Server,
    registry_id: Uuid,
    name: String,
    scope: TokenScope,
    expires_at_ms: Option<u64>,
    created_by: &str,
) -> Result<CreatedRegistryToken, PackageError> {
    let cells = cells(server)?;
    let token_id = Uuid::now_v7();
    let (secret, secret_digest) = issue_token_secret(registry_id, token_id);
    let summary = cells
        .command::<CreateToken>(
            Address::PackageRegistry(registry_id),
            cell_identity()?,
            CreateTokenInput {
                token_id,
                name,
                scope,
                secret_digest,
                created_by: created_by.to_owned(),
                expires_at_ms,
            },
        )
        .await?
        .output;
    Ok(CreatedRegistryToken { summary, secret })
}

pub(crate) async fn revoke_registry_token(
    server: &Server,
    registry_id: Uuid,
    token_id: Uuid,
    actor: &str,
) -> Result<(), PackageError> {
    let cells = cells(server)?;
    let revoked = cells
        .command::<RevokeToken>(
            Address::PackageRegistry(registry_id),
            cell_identity()?,
            RevokeTokenInput {
                token_id,
                actor: actor.to_owned(),
            },
        )
        .await?
        .output;
    if !revoked {
        return Err(PackageError::NotFound);
    }
    Ok(())
}

pub(crate) async fn verify_registry_token(
    server: &Server,
    registry_id: Uuid,
    raw_token: &str,
) -> Result<Option<VerifiedToken>, PackageError> {
    let Some((token_registry_id, token_id, secret_digest)) = parse_token_secret(raw_token) else {
        return Ok(None);
    };
    if token_registry_id != registry_id {
        return Ok(None);
    }
    let cells = cells(server)?;
    match cells
        .query::<VerifyToken>(
            Address::PackageRegistry(registry_id),
            None,
            VerifyTokenInput {
                token_id,
                secret_digest,
            },
        )
        .await
    {
        Ok(observed) => Ok(observed.output),
        Err(CellError::NotInitialized) => Ok(None),
        Err(err) => Err(PackageError::Cell(err)),
    }
}
