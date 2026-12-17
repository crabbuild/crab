use crab_auth::TransferOperation;
use crab_storage::cdn::CdnConsumer;
use tokio_util::sync::CancellationToken;

use super::{build_store_for_consumer, open_repository_root};
use crate::core::config::Config;
use crate::core::error::Result;
use crate::storage::store::Store;

/// Store and physical repository prefix selected for one repository locator.
pub struct RepositoryStore {
    pub store: Store,
    pub repository_prefix: String,
    pub capsule_root: crab_metadata::capsule_protocol::RootSnapshot,
    pub view_retention: Option<crab_auth::crab_auth_client::ViewRetention>,
}

/// Open a direct repository and retain the authorized root for subsequent reads.
pub async fn build_repository_store(
    config: &Config,
    repository: crab_git::DirectRepository,
    operation: TransferOperation,
    consumer: CdnConsumer,
    cancel: &CancellationToken,
) -> Result<RepositoryStore> {
    // Reject malformed or retired qualification targets before credential resolution.
    crate::core::cdn::qualification_target()?;
    let repository_prefix = repository.repo_prefix.clone();
    let canonical_url = format!("crab://{}/{}", repository.bucket, repository_prefix);
    let resolved = build_store_for_consumer(
        config,
        crab_git::url::CrabUrl::from(repository),
        transfer_operation_name(operation, consumer),
        consumer,
        cancel,
    )
    .await?;
    let capsule_root =
        open_repository_root(&resolved.store, &repository_prefix, &canonical_url).await?;
    Ok(RepositoryStore {
        store: resolved.store,
        repository_prefix,
        capsule_root,
        view_retention: resolved.view_retention,
    })
}

pub(super) fn transfer_operation_name(
    operation: TransferOperation,
    consumer: CdnConsumer,
) -> &'static str {
    if consumer == CdnConsumer::Mount {
        return "mount";
    }
    match operation {
        TransferOperation::Clone => "clone",
        TransferOperation::Fetch => "fetch",
        TransferOperation::Hydrate => "hydrate",
        TransferOperation::PushUpload => "push-upload",
    }
}
