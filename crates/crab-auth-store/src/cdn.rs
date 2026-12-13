//! Compose refreshable viewer authority with the selected origin store.

use std::{
    sync::Arc,
    time::{Duration, SystemTime},
};

use crab_auth::{
    CloudCredentials, CredentialProvider, CredentialResolution,
    cdn::{CdnProvider, CdnViewerGrant},
};
use crab_storage::{
    BuiltObjectStore, ReadAuthorization, StorageError, Store,
    cdn::{
        CdnAccess, CdnConsumer, CdnCredential, CdnCredentials, CdnProfile, CdnRoute, CdnTransport,
    },
};
use futures_util::FutureExt;
use object_store::path::Path;

use crate::{
    AuthStoreError, Result, build_object_store_from_credentials,
    refreshing_store::{
        ReadAuthority, RefreshingObjectStore, RefreshingStoreParts, to_object_store_error,
    },
    store_from_built,
};

/// Builds a direct read store with origin and viewer authority refreshed together.
///
/// The initial resolution must come from the supplied provider for this
/// repository and operation. Rotation must preserve the native target, the
/// captured view, and the approved viewer route.
pub fn build_direct_cdn_store<P: CredentialProvider + ?Sized + 'static>(
    provider: Arc<P>,
    bucket: String,
    source_repo: String,
    operation: String,
    resolution: CredentialResolution,
    timeout: Duration,
    consumer: CdnConsumer,
) -> Result<Store> {
    let (built, authority) = direct_backend(&bucket, resolution)?;
    let repository_prefix = source_repo.clone();
    let request = (bucket.clone(), source_repo.clone(), operation.clone());
    let refreshing = Arc::new(RefreshingObjectStore::new_bound(
        provider,
        bucket.clone(),
        source_repo,
        operation,
        (backend_parts(&built), authority.clone()),
        move |provider| {
            let (bucket, source_repo, operation) = request.clone();
            async move {
                let next = provider
                    .refresh_for(&bucket, &source_repo, &operation)
                    .await
                    .map_err(to_object_store_error)?;
                let (built, authority) =
                    direct_backend(&bucket, next).map_err(to_object_store_error)?;
                Ok((backend_parts(&built), authority))
            }
            .boxed()
        },
    ));
    bind_read_store(
        &bucket,
        None,
        &repository_prefix,
        built,
        &authority,
        refreshing,
        timeout,
        Some((consumer, CdnProfile::Direct)),
    )
}

pub(crate) fn bind_read_store<P: Send + Sync + ?Sized + 'static>(
    bucket: &str,
    endpoint: Option<&str>,
    repository_prefix: &str,
    mut built: BuiltObjectStore,
    authority: &ReadAuthority,
    refreshing: Arc<RefreshingObjectStore<P>>,
    timeout: Duration,
    context: Option<(CdnConsumer, CdnProfile)>,
) -> Result<Store> {
    built.inner = refreshing.clone();
    built.signer = built.signer.map(|_| refreshing.clone() as _);
    built.multipart = built.multipart.map(|_| refreshing.clone() as _);
    let mut store = store_from_built(bucket, endpoint, built);
    if let Some(scope) = &authority.scope {
        store = store.with_storage_scope(scope.clone());
    }
    store = store.with_read_authorization(refreshing.clone(), repository_prefix)?;
    if let (Some(grant), Some((consumer, profile))) = (&authority.viewer, context) {
        store = attach_route(
            store,
            grant,
            Arc::new(Viewer(refreshing)),
            timeout,
            consumer,
            profile,
        )?;
    }
    Ok(store)
}

fn direct_backend(
    bucket: &str,
    resolution: CredentialResolution,
) -> Result<(BuiltObjectStore, ReadAuthority)> {
    let expires_at = match &resolution.credentials {
        CloudCredentials::Aws { expires_at, .. }
        | CloudCredentials::Gcp { expires_at, .. }
        | CloudCredentials::Azure { expires_at, .. } => *expires_at,
        _ => {
            return Err(AuthStoreError::InvalidCredentials {
                reason: "direct CDN authorization requires expiring native credentials".into(),
            });
        }
    };
    let built = build_object_store_from_credentials(bucket, resolution.credentials)?;
    let authority =
        ReadAuthority::new(&built, resolution.storage_scope, resolution.cdn, expires_at)?;
    Ok((built, authority))
}

pub(crate) fn backend_parts(built: &BuiltObjectStore) -> RefreshingStoreParts {
    RefreshingStoreParts {
        inner: Arc::clone(&built.inner),
        signer: built.signer.clone(),
        multipart: built.multipart.clone(),
        multipart_identity: built.multipart_identity.clone(),
        target_identity: built.target_identity,
    }
}

struct Viewer<P: ?Sized>(Arc<RefreshingObjectStore<P>>);

#[async_trait::async_trait]
impl<P: Send + Sync + ?Sized + 'static> ReadAuthorization for RefreshingObjectStore<P> {
    async fn check(&self) -> crab_storage::Result<()> {
        self.viewer(None)
            .await
            .map(|_| ())
            .map_err(|source| StorageError::ObjectStore { source })
    }
}

#[async_trait::async_trait]
impl<P: Send + Sync + ?Sized + 'static> CdnCredentials for Viewer<P> {
    async fn credential(
        &self,
        key: &Path,
        rejected: Option<u64>,
    ) -> crab_storage::Result<Option<CdnCredential>> {
        let (generation, grant) = self
            .0
            .viewer(rejected)
            .await
            .map_err(|source| StorageError::ObjectStore { source })?;
        viewer_credential(&grant.ok_or_else(scope_changed)?, generation, key)
    }
}

fn attach_route(
    store: Store,
    grant: &CdnViewerGrant,
    credentials: Arc<dyn CdnCredentials>,
    timeout: Duration,
    consumer: CdnConsumer,
    profile: CdnProfile,
) -> Result<Store> {
    let target = store.target_identity().copied().ok_or_else(scope_changed)?;
    Ok(store.with_cdn_route(
        CdnRoute::new(
            target,
            grant.repo_prefix.clone(),
            grant.global_prefix.clone(),
            CdnAccess::Private(credentials),
            CdnTransport::new(&grant.base_url)?,
            timeout,
        )
        .for_consumer(consumer, profile),
    )?)
}

fn viewer_credential(
    grant: &CdnViewerGrant,
    generation: u64,
    key: &Path,
) -> crab_storage::Result<Option<CdnCredential>> {
    let now = SystemTime::now();
    let Some(token) = grant.viewer_for_object(key.as_ref(), now) else {
        if grant.expires_at
            <= now
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |age| age.as_secs())
        {
            return Err(StorageError::AuthExpired {
                path: key.to_string(),
            });
        }
        return Ok(None);
    };
    let token = token.expose_secret().to_owned();
    let credential = match grant.provider {
        CdnProvider::Cloudfront | CdnProvider::CloudCdn => CdnCredential::cookie(generation, token),
        CdnProvider::FrontDoor => CdnCredential::bearer(generation, token),
    };
    let expires_at = SystemTime::UNIX_EPOCH
        .checked_add(Duration::from_secs(grant.expires_at))
        .ok_or_else(scope_changed)?;
    Ok(Some(credential.with_expiration(expires_at)))
}

pub(crate) fn scope_changed() -> StorageError {
    StorageError::Forbidden {
        path: "CDN refresh changed the authorized route; resolve a new operation".into(),
    }
}

#[cfg(test)]
#[path = "cdn_tests.rs"]
mod tests;
