//! Static credential resolution for cloud SDK default chains.

use async_trait::async_trait;
use crab_types::storage::StorageProviderKind;

use crate::client_config::StaticAuthConfig;
use crate::credential_provider::CredentialProvider;
use crate::credentials::{CloudCredentials, CredentialResolution};
use crate::error::{AuthError, Result};

/// Resolves static environment-chain credentials for a concrete storage provider.
#[derive(Debug, Clone, Copy)]
pub struct StaticCredentialResolver {
    storage_provider: StorageProviderKind,
}

impl StaticCredentialResolver {
    /// Creates a static credential resolver for an already selected provider.
    #[must_use]
    pub fn new(storage_provider: StorageProviderKind) -> Self {
        Self { storage_provider }
    }

    /// Returns the concrete provider used for static-env store construction.
    #[must_use]
    pub fn resolved_provider(self) -> StorageProviderKind {
        self.storage_provider
    }

    /// Returns the static-env credential sentinel consumed by storage construction.
    #[must_use]
    pub fn resolve(self) -> CredentialResolution {
        CredentialResolution::new(CloudCredentials::StaticEnv {
            provider: self.storage_provider,
        })
    }

    /// Static environment-chain credentials are refreshed by the provider SDK.
    #[must_use]
    pub fn needs_refresh(self) -> bool {
        false
    }

    /// Static environment-chain credentials have no crab-managed identity.
    #[must_use]
    pub fn identity(self) -> Option<&'static str> {
        None
    }
}

/// Credential provider for cloud SDK default-chain credentials.
#[derive(Debug, Clone)]
pub struct StaticProvider {
    resolver: StaticCredentialResolver,
}

impl StaticProvider {
    /// Creates a provider for an already selected static credential provider.
    #[must_use]
    pub fn new(config: StaticAuthConfig) -> Self {
        Self {
            resolver: StaticCredentialResolver::new(config.storage_provider),
        }
    }

    /// Returns the concrete storage provider selected for static credentials.
    #[must_use]
    pub fn resolved_provider(&self) -> StorageProviderKind {
        self.resolver.resolved_provider()
    }
}

#[async_trait]
impl CredentialProvider for StaticProvider {
    type Error = AuthError;

    async fn resolve(
        &self,
        _bucket: &str,
        _prefix: &str,
        _operation: &str,
    ) -> Result<CredentialResolution> {
        Ok(self.resolver.resolve())
    }

    fn needs_refresh(&self) -> bool {
        self.resolver.needs_refresh()
    }

    async fn refresh(&self) -> Result<CredentialResolution> {
        self.resolve("", "", "").await
    }

    fn identity(&self) -> Option<&str> {
        self.resolver.identity()
    }
}

#[cfg(test)]
#[path = "static_credentials_tests.rs"]
mod tests;
