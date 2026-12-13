//! Operator-owned CDN bindings and fixture read guards.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

use crab_auth::crab_auth_client::CdnViewerDeployment;
use crab_storage::{
    StorageProviderKind, Store,
    cdn::{
        CdnAccess, CdnConsumer, CdnProfile, CdnPublicationFile, CdnRoute, CdnTransport,
        r2_origin_bucket,
    },
};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::core::config::{AuthConfig, AuthProvider};
use crate::core::error::{CrabError, Result};

mod cloudflare;

const QUALIFICATION_TARGET_ENV: &str = "CRAB_INTERNAL_CDN_QUALIFICATION_TARGET";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct QualificationTarget {
    pub(crate) origin: String,
    pub(crate) repository_prefix: String,
    #[serde(default)]
    pub(crate) read: Option<QualificationRead>,
    #[serde(default)]
    pub(crate) managed_url: Option<String>,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct QualificationRead {
    binding_sha256: String,
    cache_root_sha256: String,
    public_export_sha256: String,
    #[serde(default)]
    mount_global_prefix_sha256: Option<String>,
}

impl QualificationRead {
    fn verify(&self, store: &Store, cache_root: &std::path::Path) -> Result<()> {
        let root = cache_root.to_str().ok_or_else(|| CrabError::AuthFailed {
            path: "the CDN qualification cache root needs a UTF-8 path".into(),
        })?;
        if self.binding_sha256 != store.cdn_binding_sha256().unwrap_or_default()
            || self.cache_root_sha256 != qualification_digest(root)
        {
            return Err(CrabError::AuthFailed {
                path: "the selected CDN binding or cache root differs from the approved qualification action".into(),
            });
        }
        if self.public_export_sha256 != store.cdn_public_export_sha256().unwrap_or_default() {
            return Err(CrabError::AuthFailed {
                path: "the selected CDN public export approval differs from the approved qualification action".into(),
            });
        }
        Ok(())
    }
}

impl QualificationTarget {
    pub(crate) fn verify_repository(&self, managed_fetch: Option<&str>) -> Result<()> {
        if self.managed_url.as_deref() != managed_fetch
            || (managed_fetch.is_some()
                && !self.read.as_ref().is_some_and(|read| {
                    read.mount_global_prefix_sha256.is_none()
                        && read.public_export_sha256.is_empty()
                }))
        {
            return Err(CrabError::AuthFailed {
                path:
                    "the repository or operation differs from the approved CDN qualification action"
                        .into(),
            });
        }
        Ok(())
    }

    pub(crate) fn verify(&self, store: &Store, prefix: &str) -> Result<()> {
        let effective = store
            .storage_scope()
            .map_or(prefix, |scope| scope.repo_prefix.as_str());
        self.require_exact(store.native_cdn_origin(), effective)?;
        if store
            .read_prefix_target_identity(&object_store::path::Path::from(effective))
            .is_none()
        {
            return Err(CrabError::AuthFailed {
                path: "the approved CDN qualification prefix does not have one native transport"
                    .into(),
            });
        }
        Ok(())
    }

    #[cfg(any(feature = "fuse", feature = "nfs"))]
    fn verify_mount<'a>(
        &'a self,
        layout: &crate::storage::StoreLayout,
        cache_root: &std::path::Path,
    ) -> Result<(&'a QualificationRead, String)> {
        let store = layout.store().as_storage();
        self.verify(store, layout.repo_prefix())?;
        let global_prefix = layout.global_prefix();
        let global_digest = qualification_digest(global_prefix);
        let read = self.read.as_ref().ok_or_else(|| CrabError::AuthFailed {
            path: "the CDN qualification mount requires an approved read configuration".into(),
        })?;
        if self.repository_prefix != layout.repo_prefix()
            || read.mount_global_prefix_sha256.as_deref() != Some(global_digest.as_str())
            || store
                .storage_scope()
                .map(|scope| scope.global_prefix.as_str())
                != Some(global_prefix)
            || store
                .read_prefix_target_identity(&object_store::path::Path::from(global_prefix))
                .is_none()
        {
            return Err(CrabError::AuthFailed {
                path: "the mount content layout differs from the approved CDN qualification view"
                    .into(),
            });
        }
        read.verify(store, cache_root)?;
        Ok((read, global_digest))
    }

    fn require_exact(&self, origin: Option<&str>, prefix: &str) -> Result<()> {
        if origin != Some(self.origin.as_str()) || prefix != self.repository_prefix {
            return Err(CrabError::AuthFailed {
                path: "the resolved native origin or repository prefix differs from the approved CDN qualification fixture"
                    .to_owned(),
            });
        }
        Ok(())
    }
}

pub(crate) fn qualification_target() -> Result<Option<QualificationTarget>> {
    let Some(value) = std::env::var_os(QUALIFICATION_TARGET_ENV) else {
        return Ok(None);
    };
    value
        .to_str()
        .filter(|value| value.len() <= 1024)
        .and_then(|value| serde_json::from_str::<QualificationTarget>(value).ok())
        .filter(|target| !target.origin.is_empty() && !target.repository_prefix.is_empty())
        .map(Some)
        .ok_or_else(|| CrabError::Configuration {
            key: QUALIFICATION_TARGET_ENV.to_owned(),
            origin: "an approved native origin and repository prefix are required".to_owned(),
        })
}

pub(crate) fn qualification_digest(bytes: impl AsRef<[u8]>) -> String {
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    crab_git::lfs_pointer::hex_encode(&digest)
}

pub(crate) fn verify_qualification_cache(cache: &crate::core::config::CacheConfig) -> Result<()> {
    if cache.service_url.is_some() && qualification_target()?.is_some() {
        return Err(CrabError::AuthFailed {
            path: "the CDN qualification workload requires an isolated local cache".into(),
        });
    }
    Ok(())
}

pub(crate) fn verify_qualification_read(store: &Store) -> Result<()> {
    // A remote mount still runs the native target guard in its Git child.
    // The mount's Xet binding is checked by the mounted reader instead.
    if let Some(read) = qualification_target()?
        .and_then(|target| target.read)
        .filter(|read| read.mount_global_prefix_sha256.is_none())
    {
        read.verify(store, &crab_cache::default_cache_root())?;
        tracing::debug!(
            target: "crab::cdn::qualification_read",
            parent: None,
            binding_sha256 = read.binding_sha256.as_str(),
            cache_root_sha256 = read.cache_root_sha256.as_str(),
            public_export_sha256 = read.public_export_sha256.as_str(),
            "CDN qualification verified read configuration"
        );
    }
    Ok(())
}

#[cfg(any(feature = "fuse", feature = "nfs"))]
pub(crate) fn verify_qualification_mount(layout: &crate::storage::StoreLayout) -> Result<()> {
    let Some(expected) = qualification_target()? else {
        return Ok(());
    };
    let (read, global_prefix_sha256) =
        expected.verify_mount(layout, &crab_cache::default_cache_root())?;
    tracing::debug!(
        target: "crab::cdn::qualification_mount",
        parent: None,
        source_sha = env!("CRAB_BUILD_SOURCE_SHA"),
        target_triple = env!("CRAB_BUILD_TARGET"),
        cargo_profile = env!("CRAB_BUILD_PROFILE"),
        cargo_features = env!("CRAB_BUILD_FEATURES"),
        qualification_feature = crab_storage::cdn::qualification_enabled(),
        release_policy_sha256 = %crab_storage::cdn::release_policy_sha256(),
        origin_sha256 = %qualification_digest(&expected.origin),
        prefix_sha256 = %qualification_digest(format!("{}/", layout.repo_prefix())),
        global_prefix_sha256 = global_prefix_sha256.as_str(),
        binding_sha256 = read.binding_sha256.as_str(),
        cache_root_sha256 = read.cache_root_sha256.as_str(),
        public_export_sha256 = read.public_export_sha256.as_str(),
        "CDN qualification verified mount read configuration"
    );
    Ok(())
}

pub(crate) fn reject_managed_qualification() -> Result<()> {
    if qualification_target()?.is_some() {
        return Err(CrabError::AuthFailed {
            path: "the CDN qualification workload requires a direct repository".into(),
        });
    }
    Ok(())
}

pub(crate) fn verify_qualification_target(store: &Store, prefix: &str) -> Result<()> {
    if let Some(expected) = qualification_target()? {
        expected.verify(store, prefix)?;
        let origin_digest = qualification_digest(&expected.origin);
        let prefix_digest = qualification_digest(format!("{}/", expected.repository_prefix));
        // The guard may restrict an ordinary release build. Only the compiled
        // release policy and Cargo feature can enable edge delivery.
        tracing::debug!(
            target: "crab::cdn::qualification",
            parent: None,
            source_sha = env!("CRAB_BUILD_SOURCE_SHA"),
            target_triple = env!("CRAB_BUILD_TARGET"),
            cargo_profile = env!("CRAB_BUILD_PROFILE"),
            cargo_features = env!("CRAB_BUILD_FEATURES"),
            qualification_feature = crab_storage::cdn::qualification_enabled(),
            release_policy_sha256 = %crab_storage::cdn::release_policy_sha256(),
            origin_sha256 = origin_digest.as_str(),
            prefix_sha256 = prefix_digest.as_str(),
            "CDN qualification verified native target"
        );
    }
    Ok(())
}

/// Optional edge endpoint for one native bucket and physical repository.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CdnBinding {
    origin: String,
    export_origin: Option<String>,
    publication: Option<CdnPublicationFile>,
    approval_sha256: Option<String>,
    repo_prefix: String,
    base_url: String,
    #[serde(default)]
    access: Access,
    viewer_token_file: Option<PathBuf>,
    #[serde(skip)]
    trusted_issuer: Option<AuthConfig>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Access {
    #[default]
    Private,
    Public,
}

impl CdnBinding {
    pub(crate) fn bind_trusted_issuer(entries: &mut [Self], auth: &AuthConfig) {
        if auth.provider == AuthProvider::CrabAuth {
            for binding in entries.iter_mut().filter(|binding| {
                binding.access == Access::Private && binding.viewer_token_file.is_none()
            }) {
                binding.trusted_issuer = Some(auth.clone());
            }
        }
    }

    fn origin_target(&self) -> Option<(StorageProviderKind, &str)> {
        let (provider, bucket) = if let Some(bucket) = self.origin.strip_prefix("s3://") {
            (StorageProviderKind::S3, bucket)
        } else if let Some(bucket) = self.origin.strip_prefix("gs://") {
            (StorageProviderKind::Gcs, bucket)
        } else {
            let (account, container) = self
                .origin
                .strip_prefix("https://")?
                .split_once(".blob.core.windows.net/")?;
            if !(3..=24).contains(&account.len())
                || !account
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            {
                return None;
            }
            (StorageProviderKind::Azure, container)
        };
        (!bucket.is_empty()
            && bucket.bytes().all(|b| {
                b.is_ascii_lowercase()
                    || b.is_ascii_digit()
                    || b == b'-'
                    || (provider != StorageProviderKind::Azure && matches!(b, b'.' | b'_'))
            }))
        .then_some((provider, bucket))
    }

    pub(crate) fn validate_all(entries: &mut [Self]) -> Result<()> {
        let mut seen = BTreeSet::new();
        let mut viewer_routes = BTreeSet::new();
        for entry in entries {
            if r2_origin_bucket(&entry.origin).is_some() {
                entry.validate_r2()?;
            } else {
                if entry.viewer_token_file.is_some() {
                    return Err(config_error(
                        "viewer_token_file requires a private Cloudflare R2 binding",
                    ));
                }
                entry.validate_provider_binding()?;
            }
            if !seen.insert((&entry.origin, &entry.repo_prefix)) {
                return Err(config_error("duplicate origin and repository prefix"));
            }
            if !viewer_routes.insert(format!("{}/{}", entry.base_url, entry.repo_prefix)) {
                return Err(config_error("CDN viewer path is bound more than once"));
            }
        }
        Ok(())
    }

    fn validate_provider_binding(&mut self) -> Result<()> {
        let deployment = CdnViewerDeployment::new(&self.origin, &self.repo_prefix, &self.base_url)
            .and_then(|deployment| deployment.with_approval(self.approval_sha256.as_deref()))
            .map_err(|_| config_error("invalid native origin, repository prefix or HTTPS base"))?;
        match (self.access, self.export_origin.as_deref()) {
            (Access::Public, Some(export)) if self.approval_sha256.is_none() => {
                deployment.validate_public_export(export)?;
            }
            (Access::Private, None) => {
                if self.publication.is_some() {
                    return Err(config_error(
                        "only public CDN bindings can use a publication receipt",
                    ));
                }
            }
            _ => return Err(config_error("public CDN requires export_origin")),
        }
        self.base_url = deployment.base_url;
        Ok(())
    }

    pub(crate) fn private_request<'a>(
        entries: &'a [Self],
        bucket: &str,
        prefix: &str,
    ) -> Result<Option<(Vec<CdnViewerDeployment>, &'a AuthConfig)>> {
        let candidates = entries.iter().filter(|binding| {
            binding.access == Access::Private
                && binding.viewer_token_file.is_none()
                && binding.repo_prefix == prefix
                && binding
                    .origin_target()
                    .is_some_and(|(_, target)| target == bucket)
        });
        let Some(binding) = candidates.clone().next() else {
            return Ok(None);
        };
        let issuer = binding.trusted_issuer.as_ref().ok_or_else(|| {
            config_error("private CDN bindings require Crab Auth in user configuration")
        })?;
        let deployments = candidates
            .map(|binding| binding.private_deployment(prefix))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(Some((deployments, issuer)))
    }

    pub(crate) async fn attach_direct(
        entries: &[Self],
        store: Store,
        prefix: &str,
        timeout: Duration,
        consumer: CdnConsumer,
    ) -> Result<Store> {
        if let Some((binding, token_file)) = entries.iter().find_map(|binding| {
            binding
                .viewer_token_file
                .as_ref()
                .filter(|_| {
                    binding.repo_prefix == prefix
                        && store.native_cdn_origin() == Some(binding.origin.as_str())
                })
                .map(|token_file| (binding, token_file))
        }) {
            return binding.attach_r2(store, token_file, timeout, consumer);
        }
        let Some(binding) = Self::for_selected_origin(entries, &store, prefix, Access::Public)?
        else {
            return Ok(store);
        };
        if store.storage_scope().is_some() {
            return Err(config_error(
                "public CDN cannot serve a filtered repository view",
            ));
        }
        let Some(publication) = &binding.publication else {
            return Ok(store);
        };
        let export = binding
            .export_origin
            .as_deref()
            .ok_or_else(|| config_error("public CDN requires export_origin"))?;
        let target = store
            .target_identity()
            .copied()
            .ok_or_else(|| config_error("CDN requires a resolved physical target"))?;
        let route = CdnRoute::new(
            target,
            prefix.to_owned(),
            None,
            CdnAccess::Public,
            CdnTransport::new(&binding.base_url)?,
            timeout,
        )
        .for_consumer(consumer, CdnProfile::Direct)
        .with_publication(
            &store,
            publication,
            export,
            Some(&crab_auth_store::azure_cdn::AzureCdnAuthority),
        )
        .await?;
        Ok(store.with_cdn_route(route)?)
    }

    pub(crate) fn private_request_for_selected_origin<'a>(
        entries: &'a [Self],
        store: &Store,
        prefix: &str,
    ) -> Result<Option<(CdnViewerDeployment, &'a AuthConfig)>> {
        let Some(binding) = Self::for_selected_origin(entries, store, prefix, Access::Private)?
        else {
            return Ok(None);
        };
        let issuer = binding.trusted_issuer.as_ref().ok_or_else(|| {
            config_error("private CDN bindings require Crab Auth in user configuration")
        })?;
        Ok(Some((binding.private_deployment(prefix)?, issuer)))
    }

    fn private_deployment(&self, prefix: &str) -> crab_auth::error::Result<CdnViewerDeployment> {
        CdnViewerDeployment::new(&self.origin, prefix, &self.base_url)?
            .with_approval(self.approval_sha256.as_deref())
    }

    fn for_selected_origin<'a>(
        entries: &'a [Self],
        store: &Store,
        prefix: &str,
        access: Access,
    ) -> Result<Option<&'a Self>> {
        let bucket = store.bucket_identity();
        for candidate in entries.iter().filter(|entry| {
            entry.access == access
                && entry.repo_prefix == prefix
                && entry.origin_target() == Some((bucket.cloud, bucket.container.as_str()))
        }) {
            let origin = store
                .native_cdn_origin()
                .ok_or_else(|| config_error("CDN binding requires a supported native origin"))?;
            if origin == candidate.origin {
                return Ok(Some(candidate));
            }
        }
        Ok(None)
    }
}

fn config_error(reason: &str) -> CrabError {
    CrabError::Configuration {
        key: "cdn".into(),
        origin: reason.into(),
    }
}

#[cfg(test)]
mod tests;

#[test]
fn qualification_pins_a_managed_fetch_to_its_logical_repository() {
    let url = "crab://issuer.example/org/models";
    let mut expected: QualificationTarget = serde_json::from_value(serde_json::json!({
        "origin": "s3://qualification-bucket",
        "repository_prefix": "crab-cdn-qualification/approved",
        "managed_url": url,
        "read": {
            "binding_sha256": "a".repeat(64),
            "cache_root_sha256": "b".repeat(64),
            "public_export_sha256": "",
        },
    }))
    .unwrap();

    assert!(expected.verify_repository(Some(url)).is_ok());
    assert!(expected.verify_repository(None).is_err());
    assert!(
        expected
            .verify_repository(Some("crab://issuer.example/org/neighbor"))
            .is_err()
    );
    expected.read = None;
    assert!(expected.verify_repository(Some(url)).is_err());
    expected.managed_url = None;
    assert!(expected.verify_repository(Some(url)).is_err());
    assert!(expected.verify_repository(None).is_ok());
}
