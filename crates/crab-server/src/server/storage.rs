//! Probe the configured catalog and coordinated storage boundary.

use super::GIT_ADMISSION_CAPACITY;
use crate::{Config, Result, catalog::CatalogStore, transfer_admission::TransferAdmission};
use bytes::Bytes;
use crab_storage::StorageError;
use uuid::Uuid;

pub(crate) async fn repository_read_layout(
    root: &crate::storage_root::StorageRoot,
    origin: &crab_storage::StoreLayout<crab_storage::Store>,
) -> Result<Option<crab_storage::StoreLayout<crab_storage::Store>>> {
    #[cfg(feature = "provider-cdn")]
    if let Some(binding) = root.cdn.get(origin.repo_prefix()) {
        let store = binding
            .read_store(
                origin.store(),
                origin.repo_prefix(),
                env!("CARGO_PKG_VERSION"),
                std::time::Duration::from_secs(300),
                crab_storage::cdn::CdnConsumer::Server,
            )
            .await?;
        return Ok(Some(crab_storage::StoreLayout::with_global_prefix(
            store,
            origin.repo_prefix().to_owned(),
            origin.global_prefix().to_owned(),
        )));
    }
    #[cfg(not(feature = "provider-cdn"))]
    let _ = (root, origin);
    Ok(None)
}

pub(super) fn transfer_admission(catalog: &CatalogStore) -> TransferAdmission {
    TransferAdmission::new(
        catalog.root().store.clone(),
        catalog
            .root()
            .path(".crab/http-server/v1/admission")
            .to_string(),
        GIT_ADMISSION_CAPACITY,
    )
}

pub(super) async fn probe_storage_contract(
    catalog: &CatalogStore,
    transfer_admission: &TransferAdmission,
) -> Result<()> {
    let root = catalog.root();
    root.store
        .list_prefix_bounded(&root.path(".crab/http-server/v1"), 1)
        .await?;
    transfer_admission.probe().await?;

    // A unique object avoids cross-pod interference. Provider lifecycle rules
    // bound residue if a pod dies between creation and deletion.
    let path = root.path(&format!(
        ".crab/http-server/v1/auth/preflight/{}",
        Uuid::now_v7()
    ));
    root.store
        .put_overwrite(&path, Bytes::from_static(b"crab-storage-probe-v1"))
        .await?;
    match root.store.delete(&path).await {
        Ok(()) | Err(StorageError::NotFound { .. }) => {}
        Err(error) => return Err(error.into()),
    }
    match root.store.head(&path).await {
        Err(StorageError::NotFound { .. }) => Ok(()),
        Ok(_) => Err(crate::Error::StorageProbe(
            "an object remained visible after a successful delete",
        )),
        Err(error) => Err(error.into()),
    }
}

/// Validate the durable catalog and the storage coordination write path.
///
/// Returns the original configuration, storage, catalog, or coordination error.
pub async fn probe_storage(config: &Config) -> Result<()> {
    CatalogStore::with_config(config, async |catalog| {
        catalog.load().await?;
        probe_storage_contract(&catalog, &transfer_admission(&catalog)).await
    })
    .await
}

#[cfg(test)]
#[path = "storage_tests.rs"]
mod tests;
