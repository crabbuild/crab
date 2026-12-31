//! A recoverable background run keeps the original Git capture through owner loss.
use super::*;
use crate::cells::repository::iceberg_query::{Reader, ReaderClaim};
use crab_coordination::read_retention::ReadRetentionLease;

pub(in crate::iceberg) async fn renew(
    catalog: &Catalog,
    lease: Attempt,
) -> Result<(), CatalogError> {
    let server = &catalog.server;
    let repo = &catalog.repository;
    let action = if let Some(reader) = read::<Reader>(server, repo, lease).await? {
        let layout = &repo.layout;
        let renewed = ReadRetentionLease::renew_acknowledged(
            Arc::clone(layout.store().inner()),
            layout.read_retention_claim_path(&reader.owner),
            layout.repo_prefix(),
            &reader.revision,
        )
        .await
        .map_err(|_| CatalogError::InputExpired)?;
        Action::RenewReader {
            previous: reader.revision,
            next: renewed.revision().map_err(|_| CatalogError::InputExpired)?,
        }
    } else {
        Action::Renew
    };
    change(server, repo, lease, action).await?;
    Ok(())
}

pub(in crate::iceberg) async fn release(repo: &Repository, reader: ReaderClaim) {
    let layout = &repo.layout;
    let release = ReadRetentionLease::release_acknowledged(
        Arc::clone(layout.store().inner()),
        layout.read_retention_claim_path(&reader.owner),
        &reader.revision,
    );
    // A lost release reply leaves the private capture for provider expiry.
    if !matches!(
        tokio::time::timeout(Duration::from_secs(3), release).await,
        Ok(Ok(()))
    ) {
        tracing::warn!(repository=%repo.id, "SQL reader release pending expiry");
    }
}
