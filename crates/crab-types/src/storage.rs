use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Operator-approved file and digest of a sealed public CDN export receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CdnPublicationFile {
    pub path: std::path::PathBuf,
    pub sha256: String,
}

/// Check whether two canonical CDN origins use separate disclosure boundaries.
///
/// The caller validates both origin names. S3 and GCS isolate by bucket and
/// Azure isolates by storage account because the account enables anonymous access.
#[must_use]
pub fn public_cdn_export_is_isolated(source: &str, export: &str) -> bool {
    match (source.split_once("://"), export.split_once("://")) {
        (Some(("s3", source)), Some(("s3", export)))
        | (Some(("gs", source)), Some(("gs", export))) => source != export,
        (Some(("https", source)), Some(("https", export))) => source
            .split_once(".blob.core.windows.net/")
            .zip(export.split_once(".blob.core.windows.net/"))
            .is_some_and(|((source, _), (export, _))| source != export),
        _ => false,
    }
}

/// Physical storage provider behind a repository or object URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StorageProviderKind {
    /// AWS S3 or an S3-compatible endpoint.
    S3,
    /// Google Cloud Storage.
    Gcs,
    /// Azure Blob Storage.
    Azure,
    /// Local filesystem or in-memory storage used by tests.
    Local,
}

impl StorageProviderKind {
    /// Parse a user-facing cloud provider alias.
    ///
    /// Returns `None` for `local`/`file` because callers that build production
    /// object stores must opt into local storage explicitly.
    #[must_use]
    pub fn parse_cloud_alias(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "aws" | "s3" => Some(Self::S3),
            "gcp" | "gcs" | "gs" | "google" => Some(Self::Gcs),
            "azure" | "az" | "abs" => Some(Self::Azure),
            _ => None,
        }
    }
}

/// Stable identity for a cloud bucket, scheme-agnostic.
///
/// Two URLs that resolve to the same physical bucket produce equal identities
/// even when they use different URL schemes. `host` and `container` are
/// normalized at construction by lowercasing and trimming trailing slashes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BucketIdentity {
    /// Underlying physical storage provider.
    pub cloud: StorageProviderKind,
    /// Bucket or account host.
    pub host: String,
    /// Bucket or container name.
    pub container: String,
}

impl BucketIdentity {
    /// Builds an identity with normalized host and container fields.
    #[must_use]
    pub fn new(
        cloud: StorageProviderKind,
        host: impl Into<String>,
        container: impl Into<String>,
    ) -> Self {
        Self {
            cloud,
            host: normalize_identity_component(host.into()),
            container: normalize_identity_component(container.into()),
        }
    }

    /// Sentinel identity for local, in-memory, or otherwise unset stores.
    #[must_use]
    pub fn local_unset() -> Self {
        Self {
            cloud: StorageProviderKind::Local,
            host: String::new(),
            container: String::new(),
        }
    }
}

/// Scoped object-store prefixes issued by auth for path-limited repository views.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StorageScope {
    pub repo_prefix: String,
    pub global_prefix: String,
    pub source_repo: String,
    pub scope_hash: String,
}

fn normalize_identity_component(mut value: String) -> String {
    while value.ends_with('/') {
        value.pop();
    }
    value.make_ascii_lowercase();
    value
}

#[cfg(test)]
#[path = "storage_tests.rs"]
mod tests;
