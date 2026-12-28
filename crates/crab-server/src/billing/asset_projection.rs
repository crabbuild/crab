use crate::cells::billing::assets::{Change, Interval, Metadata};

use crate::{
    catalog::CatalogStore,
    cells::{billing::assets as native, repository::asset_retention::Receipt},
    repository::Repository,
};

use super::{
    Billing, Error,
    assets::{asset_target, matches_placement, verify_asset_size},
    retirement_capture::RetirementCut,
};

impl Billing {
    pub(super) async fn project_asset_retention(
        &self,
        catalog: &CatalogStore,
        repository: &Repository,
        retired: Option<&RetirementCut>,
    ) -> Result<(), Error> {
        let retirement_event = retired.map(|cut| cut.event);
        let scope = super::capacity::target(repository)?;
        let baseline = self
            .header(
                scope,
                &catalog.root().provider_namespace,
                repository.layout.repo_prefix(),
            )
            .await?
            .filter(|h| h.retired == retirement_event && !h.sealed)
            .and_then(|h| h.asset)
            .filter(|a| a.completed.is_some())
            .map(|a| a.id);
        let Some(baseline) = baseline else {
            return Ok(());
        };
        for _ in 0..16 {
            let (previous, anchor) = self
                .read::<native::Position>(baseline)
                .await?
                .ok_or(Error::Reconcile)?;
            let receipts = self
                .read::<native::Receipts>((repository.id, previous, retired.map(|cut| cut.assets)))
                .await?;
            if receipts.is_empty() {
                return Ok(());
            }
            let mut transitions = Vec::with_capacity(receipts.len());
            let mut sequence = previous;
            let mut digest = anchor.clone();
            for native::Evidence {
                sequence: position,
                digest: expected,
                receipt: body,
                ..
            } in receipts
            {
                let receipt: Receipt =
                    serde_json::from_value(body).map_err(Error::AssetReceiptEncoding)?;
                sequence = sequence.checked_add(1).ok_or(Error::Reconcile)?;
                if position != sequence
                    || receipt.sequence != sequence
                    || receipt.previous != digest
                    || receipt.digest()? != expected
                {
                    return Err(Error::Reconcile);
                }
                let target = asset_target(repository, &receipt.asset, &receipt.sha256)?;
                let reference = target.reference;
                let object_key = target.key.to_string();
                let encoded_bytes = i64::try_from(receipt.size).map_err(|_| Error::Reconcile)?;
                let sha256 = receipt.sha256;
                let change = if target.retained {
                    let meta = verify_asset_size(repository, &target.key, receipt.size).await?;
                    let metadata = Metadata {
                        sha256,
                        encoded_bytes,
                        provider_etag: meta.e_tag,
                        provider_version: meta.version,
                        provider_last_modified_ms: meta.last_modified.timestamp_millis(),
                    };
                    Change::Retain(Interval {
                        reference,
                        object_key,
                        opened_sequence: sequence,
                        closed_sequence: None,
                        metadata,
                    })
                } else {
                    Change::Release {
                        reference,
                        object_key,
                        sha256,
                        encoded_bytes,
                    }
                };
                transitions.push((expected.clone(), change));
                digest = Some(expected);
            }
            if retired.is_none() {
                let record = catalog
                    .current_repository(repository.id)
                    .await
                    .map_err(Error::AssetCatalog)?;
                if !matches_placement(catalog, &record, repository) {
                    return Err(Error::Reconcile);
                }
            }
            let input = (repository.id, baseline, (previous, anchor), transitions);
            if !self
                .inventory(crate::cells::billing::inventory::Change::Apply(
                    retirement_event,
                    input,
                ))
                .await?
            {
                return Err(Error::Reconcile);
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) async fn save_assets(
        &self,
        baseline: uuid::Uuid,
        page: Vec<Interval>,
        head: Option<native::Cursor>,
    ) -> Result<(), Error> {
        if !super::write::<native::Seed>(&self.cells, (baseline, page, head))
            .await?
            .output
        {
            return Err(Error::Reconcile);
        }
        Ok(())
    }
}
