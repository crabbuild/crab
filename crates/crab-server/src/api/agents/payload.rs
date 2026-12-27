//! Only Rust can open private replay pages. Neither the worker nor the
//! browser receives an object key, encryption key or storage credential.
use super::*;
use crate::cells::agents::{Change, Journal, Page, Record, page_path};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit, Payload},
};
use crab_storage::ImmutableCreateOutcome;

const NONCE: usize = 24;
const TAG: usize = 16;

impl Writer<'_> {
    fn cipher(&self) -> Result<XChaCha20Poly1305> {
        let key = self
            .server
            .auth
            .as_ref()
            .and_then(|a| a.agent_key())
            .ok_or(Error::CellUnavailable)?;
        Ok(XChaCha20Poly1305::new(key.into()))
    }

    fn binding(&self, id: Uuid, deadline: i64, page: &Page) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&(
            self.key(id),
            self.repo.ownership_epoch,
            &self.actor,
            deadline,
            page,
        ))?)
    }

    fn decrypt(&self, bytes: &[u8], aad: &[u8], page: &Page) -> Result<Vec<u8>> {
        if bytes.len() != NONCE + page.bytes + TAG {
            return Err(Error::CellUnavailable);
        }
        let (nonce, body) = bytes.split_at(NONCE);
        let clear = self
            .cipher()?
            .decrypt(XNonce::from_slice(nonce), Payload { msg: body, aad })
            .map_err(|_| Error::CellUnavailable)?;
        if clear.len() != page.bytes || blake3::hash(&clear).to_string() != page.digest {
            return Err(Error::CellUnavailable);
        }
        Ok(clear)
    }

    pub(super) async fn store_page(
        &self,
        id: Uuid,
        source: &Source,
        attempt: Uuid,
        log: &Journal,
        start: usize,
    ) -> Result<Option<Page>> {
        let end = log
            .archive
            .pending
            .as_ref()
            .map_or(log.revision(), |(p, _)| p.end);
        let records = log.records.get(start..end).ok_or(Error::Conflict)?;
        let bytes = serde_json::to_vec(records)?;
        if bytes.len() < cells::agents::PAGE_TARGET {
            return Ok(None);
        }
        self.permit(id, source).await?;
        let page = Page::from_bytes(start, end, &bytes);
        let aad = self.binding(id, log.deadline, &page)?;
        let nonce: [u8; NONCE] = rand::random();
        let body = self
            .cipher()?
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: &bytes,
                    aad: &aad,
                },
            )
            .map_err(|_| Error::CellUnavailable)?;
        let path = page_path(&self.repo, id, start);
        let encoded = [nonce.as_slice(), body.as_slice()].concat();
        let limit = encoded.len() as u64;
        // Include the reservation round trip in the write window. A suspended
        // or cancelled uploader must not revive a key after retirement.
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            self.update(
                id,
                attempt,
                log.revision(),
                Change::ReservePage(page.clone()),
            )
            .await?;
            // The Cell owns a cleanup locator before the Repository holds
            // space. A lost reply on either side cannot leak a slot or bytes.
            if start == 0 && !self.control(id, queue::Control::ReserveArchive).await? {
                return Err(Error::Conflict);
            }
            let write = self
                .repo
                .store
                .create_or_read_immutable(&path, encoded.into(), limit)
                .await;
            // Lost acknowledgements and concurrent retries can leave a valid
            // page encrypted under a different nonce. Authenticate it in place.
            let existing = match write {
                Ok(ImmutableCreateOutcome::Created(_)) => return Ok(()),
                Ok(ImmutableCreateOutcome::Existing { bytes, .. }) => bytes,
                Err(error) => match self.repo.store.get_with_etag_bounded(&path, limit).await {
                    Ok((bytes, _)) => bytes,
                    Err(_) => return Err(error.into()),
                },
            };
            self.decrypt(&existing, &aad, &page)?;
            Ok::<_, Error>(())
        })
        .await
        .map_err(|_| Error::CellUnavailable)??;
        Ok(Some(page))
    }

    pub(super) async fn read_page(
        &self,
        id: Uuid,
        source: &Source,
        deadline: i64,
        page: &Page,
    ) -> Result<Vec<Record>> {
        if page.start >= page.end || page.bytes > 63 * 1024 {
            return Err(Error::CellUnavailable);
        }
        let path = page_path(&self.repo, id, page.start);
        let aad = self.binding(id, deadline, page)?;
        let limit = (NONCE + page.bytes + TAG) as u64;
        let (bytes, _) = self
            .repo
            .store
            .get_with_etag_bounded(&path, limit)
            .await
            .map_err(|_| Error::CellUnavailable)?;
        let clear = self.decrypt(&bytes, &aad, page)?;
        let records: Vec<Record> = serde_json::from_slice(&clear)?;
        if records.len() != page.end - page.start {
            return Err(Error::CellUnavailable);
        }
        self.permit(id, source).await?;
        Ok(records)
    }

    pub(super) async fn restore(&self, id: Uuid, source: &Source, log: &mut Journal) -> Result<()> {
        if log.archive.pages.is_empty() {
            return Ok(());
        }
        let mut records = Vec::new();
        for page in &log.archive.pages {
            if page.start != records.len() {
                return Err(Error::CellUnavailable);
            }
            records.extend(self.read_page(id, source, log.deadline, page).await?);
        }
        // Preserve the compact journal on failure. The lease owner still needs
        // its original revision to durably interrupt a damaged conversation.
        records.append(&mut log.records);
        log.records = records;
        let pending = log.archive.pending.take();
        log.archive = Default::default();
        log.archive.pending = pending;
        Ok(())
    }
}
