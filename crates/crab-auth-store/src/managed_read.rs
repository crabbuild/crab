use std::{sync::Arc, time::Duration};

use crab_auth::{TransferGrant, TransferTransport};
use crab_storage::{
    BuiltObjectStore, StorageError,
    cdn::{CdnConsumer, CdnProfile},
};
use futures_util::{FutureExt, future::BoxFuture};

use crate::{
    ManagedStore, Result, build_managed_direct,
    cdn::{backend_parts, bind_read_store, scope_changed},
    managed_grant_expiry, managed_grant_scope,
    refreshing_store::{ReadAuthority, RefreshingObjectStore, to_object_store_error},
};

pub(crate) fn build_managed_read_store<P: Send + Sync + 'static>(
    source: Arc<P>,
    grant: TransferGrant,
    consumer: Option<CdnConsumer>,
    refresh: impl Fn(Arc<P>) -> BoxFuture<'static, object_store::Result<TransferGrant>>
    + Send
    + Sync
    + 'static,
) -> Result<ManagedStore> {
    let TransferTransport::Direct { direct } = &grant.transport else {
        return Err(scope_changed().into());
    };
    let (built, authority) = managed_backend(&grant)?;
    let repository_prefix = grant.storage_scope.repository_prefix;
    let mut permissions = grant.permissions;
    permissions.sort_unstable();
    let binding = Arc::new((
        grant.schema_version,
        grant.repository_id,
        grant.operation,
        permissions,
    ));
    let refreshing = Arc::new(RefreshingObjectStore::new_bound(
        source,
        direct.container.clone(),
        repository_prefix.clone(),
        format!("{:?}", grant.operation),
        (backend_parts(&built), authority.clone()),
        move |source| {
            let next = refresh(source);
            let binding = Arc::clone(&binding);
            async move {
                let mut grant = next.await?;
                grant.permissions.sort_unstable();
                let (version, repository, operation, permissions) = binding.as_ref();
                // A validated grant may still describe a different authority
                // than the one whose data and view this operation captured.
                if grant.schema_version != *version
                    || grant.repository_id != *repository
                    || grant.operation != *operation
                    || grant.permissions != *permissions
                {
                    return Err(to_object_store_error(scope_changed()));
                }
                let (built, authority) = managed_backend(&grant).map_err(to_object_store_error)?;
                Ok((backend_parts(&built), authority))
            }
            .boxed()
        },
    ));
    let store = bind_read_store(
        &direct.container,
        direct.endpoint.as_deref(),
        &repository_prefix,
        built,
        &authority,
        refreshing,
        Duration::from_secs(300),
        consumer.map(|consumer| (consumer, CdnProfile::Managed)),
    )?;
    Ok(ManagedStore {
        store,
        repository_prefix,
    })
}

fn managed_backend(grant: &TransferGrant) -> Result<(BuiltObjectStore, ReadAuthority)> {
    let TransferTransport::Direct { direct } = &grant.transport else {
        return Err(scope_changed().into());
    };
    if grant.storage_scope.staging.is_some()
        || direct.object_prefix != grant.storage_scope.repository_prefix
    {
        return Err(StorageError::Forbidden {
            path: "managed read credential does not match its repository scope".into(),
        }
        .into());
    }
    let expires_at = managed_grant_expiry(grant)?;
    let built = build_managed_direct(direct, expires_at)?;
    let authority = ReadAuthority::new(
        &built,
        Some(managed_grant_scope(grant)),
        grant.cdn.clone(),
        expires_at,
    )?;
    Ok((built, authority))
}

#[cfg(test)]
#[path = "managed_read_tests.rs"]
mod tests;
