use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use super::MANAGED_SCHEMA_VERSION;
use super::api::invalid;
use super::discovery::{DiscoveryDocument, validate_authority, validate_https_url};
use crate::error::{AuthError, Result};
use serde::{Deserialize, Serialize};

/// Reference to a PEM bundle installed by an enterprise administrator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnterpriseCaReference {
    pub pem_file: PathBuf,
}

/// TLS trust configuration for one exact managed-service authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceTrust {
    #[serde(default = "enabled")]
    pub system_roots: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enterprise_ca: Option<EnterpriseCaReference>,
}

impl Default for ServiceTrust {
    fn default() -> Self {
        Self {
            system_roots: true,
            enterprise_ca: None,
        }
    }
}

/// Validated discovery metadata persisted without credentials or tokens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CachedDiscovery {
    pub document: DiscoveryDocument,
    pub retrieved_at_unix_seconds: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
}

impl CachedDiscovery {
    #[must_use]
    pub fn is_fresh_at(&self, now_unix_seconds: u64) -> bool {
        now_unix_seconds.saturating_sub(self.retrieved_at_unix_seconds)
            <= u64::from(self.document.cache.max_age_seconds)
    }
}

/// Non-secret client configuration bound to one exact service authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceProfile {
    pub schema_version: u16,
    pub authority: String,
    pub discovery_origin: String,
    #[serde(default)]
    pub trust: ServiceTrust,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery: Option<CachedDiscovery>,
}

impl ServiceProfile {
    /// Creates a profile whose discovery origin is pinned to its exact authority.
    pub fn new(authority: impl Into<String>, trust: ServiceTrust) -> Result<Self> {
        let authority = authority.into();
        let profile = Self {
            schema_version: MANAGED_SCHEMA_VERSION,
            discovery_origin: format!("https://{authority}"),
            authority,
            trust,
            discovery: None,
        };
        profile.validate()?;
        Ok(profile)
    }

    /// Creates a profile from a canonical HTTPS authority root.
    pub fn from_origin(origin: &str, trust: ServiceTrust) -> Result<Self> {
        let parsed = validate_https_url(origin, "service origin")?;
        let authority = parsed.host_str().ok_or_else(|| {
            AuthError::InvalidManagedContract("service origin has no authority".to_owned())
        })?;
        if parsed.port().is_some()
            || parsed.path() != "/"
            || origin.trim_end_matches('/') != format!("https://{authority}")
        {
            return invalid("service origin must be the canonical HTTPS authority root");
        }
        Self::new(authority, trust)
    }

    /// Validates the profile binding and any cached discovery metadata.
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != MANAGED_SCHEMA_VERSION {
            return invalid("unsupported managed service profile schema version");
        }
        validate_authority(&self.authority)?;
        let origin = validate_https_url(&self.discovery_origin, "discovery_origin")?;
        if origin.host_str() != Some(self.authority.as_str())
            || origin.port().is_some()
            || origin.path() != "/"
        {
            return invalid("discovery origin must be the HTTPS root of the configured authority");
        }
        if let Some(ca) = &self.trust.enterprise_ca
            && (!ca.pem_file.is_absolute() || ca.pem_file.as_os_str().is_empty())
        {
            return invalid("enterprise CA reference must be an absolute PEM file path");
        }
        if !self.trust.system_roots && self.trust.enterprise_ca.is_none() {
            return invalid("service profile must configure at least one TLS trust source");
        }
        if let Some(cached) = &self.discovery {
            cached.document.validate(&self.authority, &[1])?;
            validate_etag(cached.etag.as_deref())?;
        }
        Ok(())
    }

    #[must_use]
    pub fn discovery_url(&self) -> String {
        format!(
            "{}/.well-known/crab",
            self.discovery_origin.trim_end_matches('/')
        )
    }
}

/// Atomic on-disk store with one JSON profile per exact authority.
pub struct ServiceProfileStore {
    root: PathBuf,
}

/// Errors raised while classifying a repository against installed profiles.
#[derive(Debug, thiserror::Error)]
pub enum ServiceProfileLocatorError {
    /// The repository URL is malformed.
    #[error(transparent)]
    Url(#[from] crab_git::UrlError),
    /// Installed profile state could not be read or validated.
    #[error("managed service profile for {authority} is invalid: {source}")]
    Profile {
        authority: String,
        #[source]
        source: AuthError,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ActiveServiceProfile {
    schema_version: u16,
    authority: String,
}

impl ServiceProfileStore {
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// Writes a validated profile atomically without storing token material.
    pub fn store(&self, profile: &ServiceProfile) -> Result<()> {
        profile.validate()?;
        let bytes = serde_json::to_vec_pretty(profile)
            .map_err(|source| AuthError::SerializeServiceProfile { source })?;
        self.write_atomic(&self.profile_path(&profile.authority), &bytes)
    }

    /// Loads and revalidates the profile for exactly `authority`.
    pub fn load(&self, authority: &str) -> Result<Option<ServiceProfile>> {
        validate_authority(authority)?;
        let path = self.profile_path(authority);
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let profile: ServiceProfile = serde_json::from_slice(&bytes)
            .map_err(|source| AuthError::ParseServiceProfile { source })?;
        profile.validate()?;
        if profile.authority != authority {
            return invalid("stored service profile authority does not match its lookup key");
        }
        Ok(Some(profile))
    }

    /// Lists every installed profile in authority order.
    ///
    /// Invalid profile documents fail the whole read so callers never offer a
    /// selector whose authority binding has not been validated.
    pub fn list(&self) -> Result<Vec<ServiceProfile>> {
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut authorities = Vec::new();
        for entry in entries {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let file_name = entry.file_name();
            let Some(file_name) = file_name.to_str() else {
                continue;
            };
            let Some(authority) = file_name.strip_suffix(".json") else {
                continue;
            };
            if authority == "active" {
                continue;
            }
            validate_authority(authority)?;
            authorities.push(authority.to_owned());
        }
        authorities.sort_unstable();

        let mut profiles = Vec::with_capacity(authorities.len());
        for authority in authorities {
            if let Some(profile) = self.load(&authority)? {
                profiles.push(profile);
            }
        }
        Ok(profiles)
    }

    /// Classifies a Crab URL using the exact installed-profile set.
    ///
    /// This performs no network discovery. A malformed installed profile is an
    /// error and never causes its authority to fall back to direct storage.
    pub fn classify_repository_url(
        &self,
        url: &str,
    ) -> std::result::Result<crab_git::RepositoryLocator, ServiceProfileLocatorError> {
        let parsed = crab_git::CrabUrl::parse(url)?;
        let has_profile = self
            .load(&parsed.bucket)
            .map_err(|source| ServiceProfileLocatorError::Profile {
                authority: parsed.bucket.clone(),
                source,
            })?
            .is_some();
        Ok(crab_git::RepositoryLocator::parse(url, |_| has_profile)?)
    }

    /// Selects an installed profile without copying credentials into profile storage.
    pub fn set_active(&self, authority: &str) -> Result<()> {
        self.require(authority)?;
        let active = ActiveServiceProfile {
            schema_version: MANAGED_SCHEMA_VERSION,
            authority: authority.to_owned(),
        };
        let bytes = serde_json::to_vec_pretty(&active)
            .map_err(|source| AuthError::SerializeServiceProfile { source })?;
        self.write_atomic(&self.root.join("active.json"), &bytes)
    }

    /// Loads the active profile and rejects stale or mismatched selectors.
    pub fn active(&self) -> Result<Option<ServiceProfile>> {
        let bytes = match fs::read(self.root.join("active.json")) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let active: ActiveServiceProfile = serde_json::from_slice(&bytes)
            .map_err(|source| AuthError::ParseServiceProfile { source })?;
        if active.schema_version != MANAGED_SCHEMA_VERSION {
            return invalid("unsupported active service profile schema version");
        }
        self.require(&active.authority).map(Some)
    }

    pub(crate) fn require(&self, authority: &str) -> Result<ServiceProfile> {
        self.load(authority)?
            .ok_or_else(|| AuthError::ManagedProfileNotFound {
                authority: authority.to_owned(),
            })
    }

    fn profile_path(&self, authority: &str) -> PathBuf {
        self.root.join(format!("{authority}.json"))
    }

    fn write_atomic(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        fs::create_dir_all(&self.root)?;
        let mut temporary = tempfile::NamedTempFile::new_in(&self.root)?;
        temporary.write_all(bytes)?;
        temporary.write_all(b"\n")?;
        temporary.as_file().sync_all()?;
        temporary
            .persist(path)
            .map_err(|error| AuthError::Io(error.error))?;
        sync_directory(&self.root)
    }
}

/// Returns the service-profile directory adjacent to the protected token cache.
#[must_use]
pub fn service_profile_directory(token_cache_directory: &Path) -> PathBuf {
    token_cache_directory
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join("service-profiles")
}

/// Returns the isolated encrypted-token cache key for one managed authority.
pub fn managed_token_cache_key(authority: &str) -> Result<String> {
    validate_authority(authority)?;
    Ok(format!("managed-{authority}"))
}

pub(super) fn validate_etag(etag: Option<&str>) -> Result<()> {
    if let Some(etag) = etag
        && (etag.is_empty() || etag.len() > 512 || etag.chars().any(char::is_control))
    {
        return invalid("discovery ETag is invalid");
    }
    Ok(())
}

fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    fs::File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

const fn enabled() -> bool {
    true
}

#[cfg(test)]
#[path = "profile_tests.rs"]
mod tests;
