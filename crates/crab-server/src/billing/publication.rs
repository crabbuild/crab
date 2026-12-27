use super::write;
use crate::cells::billing::publication::{
    self as git, Frontier, Identity, Observation, Part, Receipt,
};
use crab_metadata::capsule_protocol::{
    CapsuleTransactionRecord, CapsuleTransactionStatus, MAX_CAPSULE_TRANSACTION_RECORD_BYTES,
};
use crab_storage::{Store, StoreLayout};
use crab_write::capsule_protocol::ActivationFrontier;
use futures_util::TryStreamExt;
use object_store::{ObjectMeta, path::Path};
use uuid::Uuid;

use crate::cells::repository::git_publication::{BillingCommit, BillingOwner};

use super::{Billing, Error};

// The base root can exceed a Cell request and the head set is unbounded
// in bytes. Frame the canonical root followed by ref heads in name order.
// Only the immutable seal makes staged parts visible to projection.
pub(super) struct Capture<'a> {
    billing: &'a Billing,
    manifest: Frontier,
    buffer: Vec<u8>,
}

impl<'a> Capture<'a> {
    pub(super) fn new(billing: &'a Billing, identity: Identity, activation: String) -> Self {
        Self {
            billing,
            manifest: Frontier {
                identity,
                activation,
                refs: 0,
                parts: 0,
            },
            buffer: Vec::new(),
        }
    }

    pub(super) async fn append(&mut self, bytes: &[u8]) -> Result<(), Error> {
        let size = u32::try_from(bytes.len()).map_err(|_| Error::Reconcile)?;
        for mut input in [size.to_le_bytes().as_slice(), bytes] {
            while !input.is_empty() {
                let n = (git::PART_BYTES - self.buffer.len()).min(input.len());
                self.buffer.extend_from_slice(&input[..n]);
                input = &input[n..];
                if self.buffer.len() == git::PART_BYTES {
                    self.flush().await?;
                }
            }
        }
        Ok(())
    }

    async fn flush(&mut self) -> Result<(), Error> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let part = Part {
            repository: self.manifest.identity.repository,
            activation: self.manifest.activation.clone(),
            index: self.manifest.parts,
            contents: std::mem::take(&mut self.buffer),
        };
        if !write::<git::Stage>(&self.billing.cells, part).await?.output {
            return Err(Error::Reconcile);
        }
        self.manifest.parts += 1;
        Ok(())
    }

    pub(super) async fn seal(mut self, count: i64) -> Result<(), Error> {
        self.flush().await?;
        self.manifest.refs = count;
        if !write::<git::Seal>(&self.billing.cells, self.manifest)
            .await?
            .output
        {
            return Err(Error::Reconcile);
        }
        Ok(())
    }
}

pub(super) struct Publication {
    pub owner: (Uuid, i64, i64),
    pub activation: String,
    pub transaction_id: String,
    pub record: Vec<u8>,
    pub root_record: Vec<u8>,
    pub heads: Vec<(String, Vec<u8>)>,
}

impl Billing {
    pub(super) async fn publication(
        &self,
        repository: Uuid,
        sequence: i64,
    ) -> Result<Option<Publication>, Error> {
        let Some((r, Some(o))) = self.read::<git::Lookup>((repository, sequence)).await? else {
            return Ok(None);
        };
        let Some(f) = self
            .read::<git::Manifest>((repository, o.activation.clone()))
            .await?
        else {
            return Ok(None);
        };
        let id = &f.identity;
        if id.repository != repository
            || (id.organization, id.epoch, id.generation, &id.transaction)
                != (
                    r.identity.organization,
                    r.identity.epoch,
                    r.identity.generation,
                    &r.identity.transaction,
                )
        {
            return Err(Error::Reconcile);
        }
        let mut buffer = Vec::new();
        let mut root = None;
        let mut heads = Vec::new();
        for index in 0..f.parts {
            let bytes = self
                .read::<git::Contents>((repository, o.activation.clone(), index))
                .await?;
            buffer.extend_from_slice(&bytes);
            let mut rest = buffer.as_slice();
            while let Some((size, data)) = rest.split_first_chunk::<4>() {
                let size = u32::from_le_bytes(*size) as usize;
                let Some((body, tail)) = data.split_at_checked(size) else {
                    break;
                };
                if root.is_none() {
                    let decoded =
                        crab_metadata::capsule_protocol::RootRecord::decode(body.to_vec().into())
                            .map_err(Error::PublicationRecord)?;
                    if decoded.digest() != id.root {
                        return Err(Error::Reconcile);
                    }
                    root = Some(decoded.bytes().to_vec());
                } else {
                    let head = crab_metadata::capsule_protocol::CapsuleRefHead::decode(body)
                        .map_err(Error::PublicationRecord)?;
                    heads.push((head.ref_name().to_owned(), body.to_vec()));
                }
                rest = tail;
            }
            buffer.drain(..buffer.len() - rest.len());
        }
        if !buffer.is_empty() || heads.len() as i64 != f.refs {
            return Err(Error::Reconcile);
        }
        Ok(Some(Publication {
            owner: (id.organization, id.epoch, id.generation),
            activation: o.activation,
            transaction_id: id.transaction.clone(),
            record: o.record,
            root_record: root.ok_or(Error::Reconcile)?,
            heads,
        }))
    }

    pub(crate) async fn record_git_frontier(
        &self,
        repository: Uuid,
        owner: BillingOwner,
        placement: u64,
        frontier: ActivationFrontier<'_>,
    ) -> Result<(), Error> {
        let identity = Identity {
            organization: owner.organization,
            repository,
            epoch: i64::from(owner.ownership_epoch),
            generation: i64::try_from(placement).map_err(|_| Error::Reconcile)?,
            transaction: frontier.transaction.to_owned(),
            root: frontier.base.digest().to_owned(),
        };
        let mut capture = Capture::new(self, identity, frontier.activation.to_owned());
        capture.append(frontier.base.bytes().as_ref()).await?;
        let mut heads = frontier.heads().collect::<Vec<_>>();
        heads.sort_unstable_by_key(|head| head.ref_name());
        if heads
            .windows(2)
            .any(|pair| pair[0].ref_name() == pair[1].ref_name())
        {
            return Err(Error::Reconcile);
        }
        for head in &heads {
            let bytes = head.encode().map_err(Error::PublicationRecord)?;
            capture.append(&bytes).await?;
        }
        capture.seal(heads.len() as i64).await
    }

    pub(crate) async fn record_git_publication(
        &self,
        repository: Uuid,
        layout: &StoreLayout<Store>,
        receipt: &BillingCommit,
    ) -> Result<(), Error> {
        let capsule = &receipt.capsule;
        let evidence = Receipt {
            identity: Identity {
                organization: receipt.owner.organization,
                repository,
                epoch: i64::from(receipt.owner.ownership_epoch),
                generation: i64::try_from(receipt.placement).map_err(|_| Error::InvalidPeriod)?,
                transaction: capsule.transaction_id.clone(),
                root: capsule.base_root_digest.clone(),
            },
            sequence: receipt.sequence,
            acknowledged_ms: receipt.acknowledged_at_ms,
            run_hash: capsule.run_hash.clone(),
            run_size: i64::try_from(capsule.run_size).map_err(|_| Error::InvalidPeriod)?,
        };
        // Recovery can run after pin retirement reclaimed both provider versions.
        // Check the entire original receipt before reusing the durable observation.
        if let Some((prior, observation)) = self
            .read::<git::Lookup>((repository, receipt.sequence))
            .await?
        {
            if prior != evidence {
                return Err(Error::Reconcile);
            }
            if let Some(observation) = observation {
                return if Some(&observation.activation) == receipt.activation.as_ref() {
                    Ok(())
                } else {
                    Err(Error::Reconcile)
                };
            }
        } else {
            // Persist the pending receipt before provider I/O. A failed observation
            // must still prevent estimates from claiming complete coverage.
            self.save_publication(evidence.clone(), None).await?;
        }
        let Some(activation) = receipt.activation.as_deref() else {
            return Ok(());
        };
        let (record, observed) =
            read_transaction(layout.store(), &layout.capsule_transaction_path(activation)).await?;
        let decoded =
            CapsuleTransactionRecord::decode(&record).map_err(Error::PublicationRecord)?;
        if decoded.status() != CapsuleTransactionStatus::Committed
            || decoded.activation_id() != activation
            || decoded.transaction_id() != capsule.transaction_id
        {
            return Err(Error::Reconcile);
        }
        let (marker, marker_meta) = read_transaction(
            layout.store(),
            &layout.capsule_committed_transaction_path(activation),
        )
        .await?;
        if marker != record {
            return Err(Error::Reconcile);
        }
        // Both bodies were verified before pin retirement. These clocks and
        // versions remain observations until the deployment qualifies them.
        let observed = Observation {
            activation: activation.to_owned(),
            record,
            version: observed.version,
            etag: observed.e_tag,
            modified_ms: observed.last_modified.timestamp_millis(),
            marker_ms: marker_meta.last_modified.timestamp_millis(),
        };
        self.save_publication(evidence, Some(observed)).await
    }

    pub(super) async fn save_publication(
        &self,
        r: Receipt,
        o: Option<Observation>,
    ) -> Result<(), Error> {
        if !write::<git::Record>(&self.cells, (r, o)).await?.output {
            return Err(Error::Reconcile);
        }
        Ok(())
    }
}

async fn read_transaction(store: &Store, path: &Path) -> Result<(Vec<u8>, ObjectMeta), Error> {
    // A separate stat could observe another version from the body we verify.
    let (meta, _, stream) = store
        .get_stream(path, None)
        .await
        .map_err(Error::PublicationStorage)?;
    if meta.size > MAX_CAPSULE_TRANSACTION_RECORD_BYTES {
        return Err(Error::Reconcile);
    }
    let body = stream
        .try_fold(Vec::new(), |mut body, chunk| async move {
            body.extend_from_slice(&chunk);
            Ok(body)
        })
        .await
        .map_err(Error::PublicationStorage)?;
    Ok((body, meta))
}
