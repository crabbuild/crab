use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crab_auth::{
    CrabAuthClientConfig, CredentialProvider, CredentialResolution, cdn_checkout::validate_issuer,
    crab_auth_client::CdnViewerDeployment,
};
use crab_storage::{
    Store,
    cdn::{
        CdnAccess, CdnConsumer, CdnPolicy, CdnProfile, CdnPublicationFile, CdnRoute, CdnTransport,
        CdnVisibility,
    },
};
use tokio_util::sync::CancellationToken;

use crate::{Error, ErrorKind, Result, client::ResolvedRepository};

/// Trusted issuer used to authorize a private direct repository read.
#[derive(Debug, Clone)]
pub struct CdnIssuerOptions(CrabAuthClientConfig);

impl CdnIssuerOptions {
    /// Select an HTTPS Crab Auth endpoint and an existing local OIDC login.
    pub fn new(
        endpoint: &str,
        oidc_issuer: &str,
        oidc_client_id: &str,
        token_cache_directory: impl AsRef<Path>,
    ) -> Result<Self> {
        let path = token_cache_directory
            .as_ref()
            .to_str()
            .ok_or_else(|| invalid("CDN issuer token-cache directory must be Unicode"))?;
        let config = CrabAuthClientConfig {
            endpoint: endpoint.to_owned(),
            issuer_url: oidc_issuer.to_owned(),
            client_id: oidc_client_id.to_owned(),
            token_cache_path: path.to_owned(),
            client_version: env!("CARGO_PKG_VERSION").to_owned(),
        };
        validate_issuer(&config).map_err(|source| {
            Error::with_source(ErrorKind::InvalidInput, "invalid CDN issuer", source)
        })?;
        Ok(Self(config))
    }
}

/// Opt-in CDN binding for one direct native origin and source repository.
#[derive(Debug, Clone)]
pub struct DirectCdnOptions {
    deployment: CdnViewerDeployment,
    access: Access,
    publication: Option<CdnPublicationFile>,
}

#[derive(Debug, Clone)]
enum Access {
    Public(String),
    Private(CdnIssuerOptions),
}

impl DirectCdnOptions {
    /// Select an isolated public export. Omit the approval to use native reads.
    pub fn public_export(
        origin: &str,
        repository_prefix: &str,
        export_origin: &str,
        base_url: &str,
        publication: Option<CdnPublicationFile>,
    ) -> Result<Self> {
        let mut options = Self::new(
            origin,
            repository_prefix,
            base_url,
            Access::Public(export_origin.to_owned()),
        )?;
        options.publication = publication;
        Ok(options)
    }

    /// Select a private export. Omit approval to use the issuer's native authorization.
    pub fn private_export(
        origin: &str,
        repository_prefix: &str,
        base_url: &str,
        issuer: CdnIssuerOptions,
        approval_sha256: Option<&str>,
    ) -> Result<Self> {
        let mut options = Self::new(origin, repository_prefix, base_url, Access::Private(issuer))?;
        options.deployment =
            options
                .deployment
                .with_approval(approval_sha256)
                .map_err(|source| {
                    Error::with_source(
                        ErrorKind::InvalidInput,
                        "invalid private CDN approval",
                        source,
                    )
                })?;
        Ok(options)
    }

    fn new(origin: &str, repository_prefix: &str, base_url: &str, access: Access) -> Result<Self> {
        let deployment =
            CdnViewerDeployment::new(origin, repository_prefix, base_url).map_err(|source| {
                Error::with_source(
                    ErrorKind::InvalidInput,
                    "invalid direct CDN binding",
                    source,
                )
            })?;
        if let Access::Public(export) = &access {
            deployment
                .validate_public_export(export)
                .map_err(|source| {
                    Error::with_source(ErrorKind::InvalidInput, "invalid public CDN export", source)
                })?;
        }
        Ok(Self {
            deployment,
            access,
            publication: None,
        })
    }

    pub(crate) fn validate_origin(&self, store: &Store) -> Result<()> {
        if store.native_cdn_origin() != Some(self.deployment.origin.as_str()) {
            return Err(invalid(
                "CDN binding does not match the selected native origin",
            ));
        }
        Ok(())
    }

    #[cfg(feature = "local")]
    pub(crate) fn matches_checkout(
        &self,
        locator: &crate::RepositoryLocator,
        consumer: CdnConsumer,
    ) -> bool {
        self.can_delegate_checkout(consumer)
            && locator.direct_prefix().ok() == Some(self.deployment.source_repo.as_str())
    }

    #[cfg(feature = "local")]
    pub(crate) fn can_delegate_checkout(&self, consumer: CdnConsumer) -> bool {
        self.edge_enabled(consumer) || self.uses_checkout_issuer()
    }

    #[cfg(feature = "local")]
    pub(crate) fn worktree_locator(&self, source: &str) -> Option<crate::RepositoryLocator> {
        let (bucket, prefix) = source.strip_prefix("crab://")?.split_once('/')?;
        if bucket != self.deployment.bucket || prefix != self.deployment.source_repo {
            return None;
        }
        crate::RepositoryLocator::new(prefix).ok()
    }

    #[cfg(feature = "local")]
    pub(crate) fn uses_checkout_issuer(&self) -> bool {
        matches!(&self.access, Access::Private(_))
    }

    fn edge_enabled(&self, consumer: CdnConsumer) -> bool {
        if match self.access {
            Access::Public(_) => self.publication.is_none(),
            Access::Private(_) => self.deployment.approval_sha256().is_none(),
        } {
            return false;
        }
        self.deployment.storage_provider().is_some_and(|provider| {
            CdnPolicy {
                edge: provider.into(),
                consumer,
                profile: CdnProfile::Direct,
                visibility: match self.access {
                    Access::Public(_) => CdnVisibility::Public,
                    Access::Private(_) => CdnVisibility::Private,
                },
            }
            .enabled()
        })
    }

    #[cfg(feature = "local")]
    pub(crate) fn checkout_binding(
        &self,
        selected: &ResolvedRepository,
        worktree: &Path,
        consumer: CdnConsumer,
    ) -> Result<crab_auth::cdn_checkout::CdnCheckoutBinding> {
        self.validate_origin(&selected.store)?;
        let target_identity = selected
            .store
            .target_identity()
            .copied()
            .ok_or_else(|| invalid("CDN checkout requires a resolved physical target"))?;
        Ok(crab_auth::cdn_checkout::CdnCheckoutBinding {
            worktree: worktree.to_path_buf(),
            require_configured_source: false,
            origin: self.deployment.origin.clone(),
            export_origin: match &self.access {
                Access::Public(export) => Some(export.clone()),
                Access::Private(_) => None,
            },
            publication: self.publication.clone(),
            approval_sha256: self.deployment.approval_sha256().map(str::to_owned),
            source_repo: self.deployment.source_repo.clone(),
            base_url: self.deployment.base_url.clone(),
            target_identity,
            consumer: match consumer {
                CdnConsumer::Sdk => crab_auth::cdn_checkout::CdnCheckoutConsumer::Sdk,
                CdnConsumer::Desktop => crab_auth::cdn_checkout::CdnCheckoutConsumer::Desktop,
                _ => return Err(invalid("CDN checkout requires an SDK or desktop read")),
            },
            scope: selected.store.storage_scope().cloned(),
            issuer: match &self.access {
                Access::Public(_) => None,
                Access::Private(issuer) => Some(crab_auth::cdn_checkout::CdnCheckoutIssuer {
                    config: issuer.0.clone(),
                    principal: selected.checkout_principal.ok_or_else(|| {
                        invalid("private CDN checkout requires a captured principal")
                    })?,
                }),
            },
        })
    }

    pub(crate) async fn resolve(
        &self,
        mut selected: ResolvedRepository,
        consumer: CdnConsumer,
        operation: &str,
        cancel: &CancellationToken,
    ) -> Result<ResolvedRepository> {
        if selected.managed || selected.prefix != self.deployment.source_repo {
            return Ok(selected);
        }
        if cancel.is_cancelled() {
            return Err(Error::new(
                ErrorKind::Cancelled,
                "CDN authorization cancelled",
            ));
        }
        self.validate_origin(&selected.store)?;
        let timeout = Duration::from_secs(300);
        match &self.access {
            Access::Public(export) => {
                let Some(publication) = &self.publication else {
                    return Ok(selected);
                };
                let target =
                    selected.store.target_identity().copied().ok_or_else(|| {
                        invalid("CDN binding requires a resolved physical target")
                    })?;
                let transport = CdnTransport::new(&self.deployment.base_url).map_err(|source| {
                    Error::with_source(ErrorKind::InvalidInput, "invalid CDN transport", source)
                })?;
                let route = CdnRoute::new(
                    target,
                    selected.prefix.clone(),
                    None,
                    CdnAccess::Public,
                    transport,
                    timeout,
                )
                .for_consumer(consumer, CdnProfile::Direct)
                .with_publication(
                    &selected.store,
                    publication,
                    export,
                    Some(&crab_auth_store::azure_cdn::AzureCdnAuthority),
                )
                .await
                .map_err(|source| {
                    Error::with_source(
                        ErrorKind::InvalidInput,
                        "invalid public CDN publication approval",
                        source,
                    )
                })?;
                selected.store = selected.store.with_cdn_route(route).map_err(|source| {
                    Error::with_source(
                        ErrorKind::InvalidInput,
                        "cannot attach public CDN route",
                        source,
                    )
                })?;
            }
            Access::Private(issuer) => {
                let provider = Arc::new(
                    crab_auth::create_crab_auth_provider(issuer.0.clone())
                        .and_then(|provider| provider.with_cdn(self.deployment.clone()))
                        .map_err(|source| {
                            Error::with_source(
                                ErrorKind::Authentication,
                                "cannot open CDN issuer",
                                source,
                            )
                        })?
                        .with_viewer_grants(self.edge_enabled(consumer)),
                );
                let resolution = tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Err(Error::new(ErrorKind::Cancelled, "CDN authorization cancelled")),
                    result = provider.resolve(&self.deployment.bucket, &selected.prefix, operation) => result
                        .map_err(|source| Error::with_source(ErrorKind::Authentication, "CDN issuer rejected repository read", source))?,
                };
                #[cfg(feature = "local")]
                {
                    selected.checkout_principal = provider.cdn_principal();
                }
                let resolved = self.bind_issuer_store(
                    selected,
                    Arc::clone(&provider),
                    resolution,
                    timeout,
                    consumer,
                    operation,
                )?;
                #[cfg(feature = "files")]
                let resolved = {
                    let mut resolved = resolved;
                    if resolved.store.storage_scope().is_some() {
                        let source = format!(
                            "crab://{}/{}",
                            self.deployment.bucket, self.deployment.source_repo
                        );
                        resolved.view_issuer = Some((provider, source));
                    }
                    resolved
                };
                return Ok(resolved);
            }
        }
        Ok(selected)
    }

    fn bind_issuer_store<P: CredentialProvider + 'static>(
        &self,
        mut selected: ResolvedRepository,
        provider: Arc<P>,
        resolution: CredentialResolution,
        timeout: Duration,
        consumer: CdnConsumer,
        operation: &str,
    ) -> Result<ResolvedRepository> {
        let store = crab_auth_store::cdn::build_direct_cdn_store(
            provider,
            self.deployment.bucket.clone(),
            self.deployment.source_repo.clone(),
            operation.to_owned(),
            resolution,
            timeout,
            consumer,
        )
        .map_err(|source| {
            Error::with_source(
                ErrorKind::Authentication,
                "cannot open the issuer's direct origin",
                source,
            )
        })?;
        self.validate_origin(&store)?;
        if store.target_identity() != selected.store.target_identity() {
            return Err(invalid("CDN issuer selected a different physical target"));
        }
        if let Some(scope) = store.storage_scope() {
            selected.prefix.clone_from(&scope.repo_prefix);
        }
        selected.store = store;
        // The issuer can select a narrower principal than the direct options.
        // Isolate its cache until there is a stable issuer-bound principal key.
        selected.namespace = format!("direct-issuer:{}", uuid::Uuid::now_v7().simple());
        Ok(selected)
    }
}

fn invalid(message: &'static str) -> Error {
    Error::new(ErrorKind::InvalidInput, message)
}

#[cfg(test)]
#[path = "cdn_tests.rs"]
mod tests;
