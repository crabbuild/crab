use super::{Billing, Error, Upload, write};
use crate::cells::{
    Address, CellClient,
    billing::custody::{Multipart, Part, Sessions},
};
use std::collections::HashMap;
use uuid::Uuid;

async fn update(cells: &CellClient, part: Part) -> Result<(), Error> {
    if !write::<Multipart>(cells, part).await?.output {
        return Err(Error::Conflict);
    }
    Ok(())
}

impl Billing {
    pub(crate) async fn open_multipart(
        &self,
        payer: Uuid,
        repository: Uuid,
        upload: Uuid,
        initiated: u64,
    ) -> Result<(), Error> {
        let initiated = i64::try_from(initiated).map_err(|_| Error::Reconcile)?;
        update(
            &self.cells,
            Part::Open {
                payer,
                repository,
                upload,
                initiated,
            },
        )
        .await
    }

    pub(crate) async fn multipart_sessions(
        &self,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, bool>, Error> {
        let mut sessions = HashMap::new();
        for page in ids.chunks(128) {
            sessions.extend(
                self.cells
                    .query::<Sessions>(Address::Billing, None, page.to_vec())
                    .await?
                    .output,
            );
        }
        Ok(sessions)
    }

    pub(crate) async fn prune_empty_multipart(&self, cutoff: u64) -> Result<(), Error> {
        let cutoff = i64::try_from(cutoff).map_err(|_| Error::Reconcile)?;
        update(&self.cells, Part::Prune(cutoff)).await
    }

    pub(crate) async fn close_multipart(&self, upload: Uuid) -> Result<(), Error> {
        update(&self.cells, Part::Close(upload)).await
    }

    pub(crate) async fn release_multipart(&self, upload: Uuid) -> Result<(), Error> {
        update(&self.cells, Part::Release(upload)).await
    }
}

impl Upload {
    pub(crate) async fn bind_part(&self, upload: Uuid, key: &str) -> Result<(), Error> {
        update(&self.cells, Part::Bind(self.ticket, upload, key.to_owned())).await
    }

    pub(crate) async fn retain_part(&self, upload: Uuid, bytes: u64) -> Result<(), Error> {
        let bytes = i64::try_from(bytes).map_err(|_| Error::Reconcile)?;
        update(&self.cells, Part::Retain(self.ticket, upload, bytes)).await
    }
}
