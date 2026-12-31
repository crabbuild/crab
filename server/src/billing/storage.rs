use super::delivery::Delivery;
use super::{Billing, Error};

/// Payload footprint of one authenticated native repository view at an instant.
/// Only a native integrity proof may construct this observation. Retention
/// history, assets and shared placements require separate evidence for rating.
pub(crate) struct NativeStorage {
    pub(crate) state_digest: String,
    pub(crate) observed_at: i64,
    pub(crate) git_bytes: u64,
    pub(crate) xet_bytes: u64,
    pub(crate) lfs_bytes: u64,
}

impl Billing {
    pub(crate) async fn observe_native_storage(
        &self,
        repository: &Delivery,
        placement_generation: u64,
        sample: &NativeStorage,
    ) -> Result<(), Error> {
        let integer = |value| i64::try_from(value).map_err(|_| Error::InvalidPeriod);
        use crate::cells::billing::meter::{Observe, Sample};
        let row = Sample {
            source: repository.source(placement_generation)?,
            state_digest: sample.state_digest.clone(),
            observed_at: sample.observed_at,
            git_bytes: integer(sample.git_bytes)?,
            xet_bytes: integer(sample.xet_bytes)?,
            lfs_bytes: integer(sample.lfs_bytes)?,
        };
        super::write::<Observe>(&self.cells, row).await?;
        Ok(())
    }
}
