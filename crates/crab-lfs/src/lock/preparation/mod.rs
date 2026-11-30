//! Explicit drained retirement and complete inventory certification for string-owned locks.

use super::{
    LfsLockError, LfsLockManager, LockAuthority, LockRecord, MAX_LOCK_RECORD_BYTES, decode_record,
    unix_now,
};
use bytes::Bytes;
use crab_storage::{ETag, StorageError};
use futures_util::StreamExt;
use object_store::path::Path;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const PAGE_SIZE: usize = 8;
const MAX_RECEIPT_BYTES: u64 = 8 * 1024 * 1024;
const MAX_CERTIFICATE_BYTES: u64 = 32 * 1024;

mod certificate;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("lock preparation requires a bound storage transport identity")]
    UnboundStore,
    #[error("invalid lock preparation: {0}")]
    Invalid(&'static str),
    #[error("lock preparation source or conditional state changed; inspect it again")]
    Changed,
    #[error("lock preparation storage failed")]
    Storage(#[from] StorageError),
    #[error("lock preparation encoding failed")]
    Json(#[from] serde_json::Error),
    #[error("lock preparation encountered invalid metadata")]
    Record(#[source] Box<LfsLockError>),
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Operator {
    pub authority: LockAuthority,
    pub reason: String,
}
impl Operator {
    fn validate(&self) -> Result<(), Error> {
        if !self.authority.live()
            || matches!(self.authority, LockAuthority::Automation { .. })
            || self.reason.trim() != self.reason
            || self.reason.is_empty()
            || self.reason.chars().count() > 512
            || self.reason.chars().any(char::is_control)
        {
            return Err(Error::Invalid(
                "a live operator and a 1–512 character reason are required",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum EntryState {
    Prepared,
    RetirementRequired,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub key: String,
    pub id: String,
    pub source_digest: [u8; 32],
    pub state: EntryState,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Frame {
    pub source: [u8; 32],
    pub after: Option<String>,
    pub entries: Vec<Entry>,
    pub digest: [u8; 32],
    pub next: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Retire {
    pub source: [u8; 32],
    pub after: Option<String>,
    pub expected_frame: [u8; 32],
    pub operator: Operator,
    pub writers_drained: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Retirement {
    pub occurred_at: u64,
    pub source: [u8; 32],
    pub digest: [u8; 32],
    pub records: Vec<LockRecord>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CertificationAction {
    Advance,
    Restart,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Certify {
    pub source: [u8; 32],
    pub expected_revision: u64,
    pub action: CertificationAction,
    pub operator: Operator,
    pub writers_drained: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum Phase {
    Capturing {
        after: Option<String>,
        digest: [u8; 32],
        records: u64,
    },
    Verifying {
        after: Option<String>,
        digest: [u8; 32],
        records: u64,
        captured: [u8; 32],
        captured_records: u64,
    },
    Complete {
        digest: [u8; 32],
        records: u64,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Certificate {
    pub occurred_at: u64,
    pub format: u32,
    pub source: [u8; 32],
    pub revision: u64,
    pub intent: [u8; 32],
    pub operator: Operator,
    pub phase: Phase,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Legacy {
    path: String,
    owner: String,
    locked_at: u64,
    id: String,
    expires_at: Option<u64>,
    released_at: Option<u64>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    occurred_at: u64,
    source: [u8; 32],
    key: String,
    original: Vec<u8>,
    etag: Option<String>,
    version: Option<String>,
    operator: Operator,
    prepared: LockRecord,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    input: Retire,
    result: Retirement,
    evidence: Vec<Evidence>,
}

fn certificate_bytes(certificate: &Certificate) -> Result<Bytes, Error> {
    let bytes = serde_json::to_vec(certificate)?;
    if bytes.len() as u64 > MAX_CERTIFICATE_BYTES {
        return Err(Error::Invalid(
            "inventory certificate exceeds its bounded read ceiling",
        ));
    }
    Ok(Bytes::from(bytes))
}

impl LfsLockManager {
    /// Identifies this exact storage transport, bucket, prefix and lock namespace.
    pub fn preparation_source(&self) -> Result<[u8; 32], Error> {
        let target = self.store.target_identity().ok_or(Error::UnboundStore)?;
        let bucket = self.store.bucket_identity();
        let bytes = serde_json::to_vec(&(
            target,
            (bucket.cloud, &bucket.host, &bucket.container),
            &self.prefix,
            &self.namespace,
        ))?;
        Ok(blake3::derive_key(
            "crab lock authority preparation source v2",
            &bytes,
        ))
    }

    fn preparation_path(&self, tail: &str) -> Path {
        let namespace = blake3::hash(self.namespace.as_bytes()).to_hex();
        let prefix = self.prefix.trim_matches('/');
        Path::from(format!(
            "{prefix}/.crab/lock-authority-v2/{namespace}/{tail}"
        ))
    }

    /// Reads the durable cutover state without changing any lock or certificate.
    pub async fn preparation_status(&self) -> Result<Option<Certificate>, Error> {
        self.preparation_source()?;
        Ok(self.certificate_record().await?.map(|(record, _)| record))
    }

    pub(super) async fn require_prepared(&self) -> Result<(), LfsLockError> {
        let status = self
            .preparation_status()
            .await
            .map_err(|error| LfsLockError::Preparation(Box::new(error)))?;
        if status.is_some_and(|certificate| matches!(certificate.phase, Phase::Complete { .. })) {
            Ok(())
        } else {
            Err(LfsLockError::PreparationRequired)
        }
    }

    async fn source_page(
        &self,
        after: Option<&str>,
    ) -> Result<(Vec<(Path, Bytes, ETag)>, Option<String>), Error> {
        let prefix = Path::from(self.namespace_path());
        if after.is_some_and(|key| !key.starts_with(&format!("{prefix}/"))) {
            return Err(Error::Invalid("cursor belongs to another lock namespace"));
        }
        let mut keys = BTreeMap::new();
        let mut listing = self.store.inner().list(Some(&prefix));
        while let Some(meta) = listing.next().await {
            let meta =
                meta.map_err(|error| crab_storage::map_object_store_error(error, prefix.as_ref()))?;
            let key = meta.location.to_string();
            if after.is_some_and(|after| key.as_str() <= after) {
                continue;
            }
            keys.insert(key, meta.location);
            if keys.len() > PAGE_SIZE + 1 {
                keys.pop_last();
            }
        }
        let next = (keys.len() > PAGE_SIZE)
            .then(|| keys.keys().nth(PAGE_SIZE - 1).cloned())
            .flatten();
        if keys.len() > PAGE_SIZE {
            keys.pop_last();
        }
        let mut records = Vec::new();
        for path in keys.into_values() {
            let (bytes, etag) = self
                .store
                .get_with_etag_bounded(&path, MAX_LOCK_RECORD_BYTES)
                .await?;
            records.push((path, bytes, etag));
        }
        Ok((records, next))
    }

    fn original_digest(&self, path: &Path, body: &[u8]) -> Result<[u8; 32], Error> {
        Ok(blake3::derive_key(
            "crab retired lock source v2",
            &serde_json::to_vec(&(self.preparation_source()?, path.as_ref(), body))?,
        ))
    }

    fn legacy(&self, path: &Path, body: &[u8]) -> Result<Legacy, Error> {
        let record: Legacy = serde_json::from_slice(body).map_err(|source| {
            Error::Record(Box::new(LfsLockError::Corrupt {
                path: path.to_string(),
                source,
            }))
        })?;
        if record.path.is_empty()
            || record.id.is_empty()
            || path.filename() != Some(blake3::hash(record.path.as_bytes()).to_hex().as_str())
        {
            return Err(Error::Record(Box::new(LfsLockError::Corrupt {
                path: path.to_string(),
                source: <serde_json::Error as serde::de::Error>::custom(
                    "retained lock path or ID is invalid",
                ),
            })));
        }
        Ok(record)
    }

    /// Inspects at most eight records; the legacy decoder exists only on this maintenance path.
    pub async fn inspect_preparation(&self, after: Option<&str>) -> Result<Frame, Error> {
        self.inspected_records(after).await.map(|(frame, _)| frame)
    }

    async fn inspected_records(
        &self,
        after: Option<&str>,
    ) -> Result<(Frame, Vec<(Path, Bytes, ETag)>), Error> {
        let source = self.preparation_source()?;
        let (records, next) = self.source_page(after).await?;
        let mut entries = Vec::new();
        for (path, body, _) in &records {
            let (id, state) = match decode_record(&path, &body) {
                Ok(record) => (record.id, EntryState::Prepared),
                Err(_) => {
                    let record = self.legacy(&path, &body)?;
                    (record.id, EntryState::RetirementRequired)
                }
            };
            entries.push(Entry {
                key: path.to_string(),
                id,
                source_digest: self.original_digest(&path, &body)?,
                state,
            });
        }
        let digest = blake3::derive_key(
            "crab lock preparation frame v2",
            &serde_json::to_vec(&(source, after, &entries, &next))?,
        );
        Ok((
            Frame {
                source,
                after: after.map(str::to_owned),
                entries,
                digest,
                next,
            },
            records,
        ))
    }

    async fn immutable<T: Serialize>(&self, path: &Path, value: &T) -> Result<(), Error> {
        let bytes = serde_json::to_vec(value)?;
        if bytes.len() as u64 > MAX_RECEIPT_BYTES {
            return Err(Error::Invalid(
                "preparation receipt exceeds its read ceiling",
            ));
        }
        self.store.put(path, Bytes::from(bytes)).await?;
        Ok(())
    }

    async fn close_preparation(&self, operator: &Operator) -> Result<(), Error> {
        if let Some((mut current, etag)) = self.certificate_record().await? {
            current.revision = current
                .revision
                .checked_add(1)
                .ok_or(Error::Invalid("certificate revision exhausted"))?;
            current.operator = operator.clone();
            current.occurred_at = unix_now();
            current.phase = self.initial_phase()?;
            let bytes = certificate_bytes(&current)?;
            self.store
                .update(
                    &self.preparation_path("inventory.json"),
                    Bytes::from(bytes),
                    etag,
                )
                .await?;
        }
        Ok(())
    }

    /// Retires an exactly reviewed frame without claiming a human, local or service owner.
    pub async fn retire_preparation(&self, input: Retire) -> Result<Retirement, Error> {
        input.operator.validate()?;
        if !input.writers_drained {
            return Err(Error::Invalid(
                "HTTP and direct-storage writers must be drained",
            ));
        }
        if input.source != self.preparation_source()? {
            return Err(Error::Changed);
        }
        let digest = blake3::derive_key(
            "crab lock retirement intent v2",
            &serde_json::to_vec(&input)?,
        );
        let name = blake3::Hash::from_bytes(digest).to_hex();
        let complete_path = self.preparation_path(&format!("completed/{name}.json"));
        match self
            .store
            .get_with_etag_bounded(&complete_path, MAX_RECEIPT_BYTES)
            .await
        {
            Ok((bytes, _)) => {
                let saved: Retirement = serde_json::from_slice(&bytes)?;
                if saved.digest != digest || saved.source != input.source {
                    return Err(Error::Changed);
                }
                return Ok(saved);
            }
            Err(StorageError::NotFound { .. }) => {}
            Err(error) => return Err(error.into()),
        }
        let intent_path = self.preparation_path(&format!("intents/{name}.json"));
        let intent: Intent = match self
            .store
            .get_with_etag_bounded(&intent_path, MAX_RECEIPT_BYTES)
            .await
        {
            Ok((bytes, _)) => {
                let saved: Intent = serde_json::from_slice(&bytes)?;
                if saved.input != input || saved.result.digest != digest {
                    return Err(Error::Changed);
                }
                saved
            }
            Err(StorageError::NotFound { .. }) => {
                let (frame, records) = self.inspected_records(input.after.as_deref()).await?;
                if frame.digest != input.expected_frame {
                    return Err(Error::Changed);
                }
                let mut evidence = Vec::new();
                let occurred_at = unix_now();
                for (path, body, etag) in records {
                    if decode_record(&path, &body).is_ok() {
                        continue;
                    }
                    let original = self.legacy(&path, &body)?;
                    let prepared = LockRecord {
                        format: 2,
                        path: original.path,
                        authority: LockAuthority::Retired {
                            source_digest: self.original_digest(&path, &body)?,
                        },
                        owner: original.owner,
                        locked_at: original.locked_at,
                        id: original.id,
                        expires_at: original.expires_at,
                        released_at: Some(original.released_at.unwrap_or(occurred_at)),
                    };
                    evidence.push(Evidence {
                        occurred_at,
                        source: input.source,
                        key: path.to_string(),
                        original: body.to_vec(),
                        etag: etag.e_tag,
                        version: etag.version,
                        operator: input.operator.clone(),
                        prepared,
                    });
                }
                let saved = Intent {
                    input: input.clone(),
                    result: Retirement {
                        occurred_at,
                        source: input.source,
                        digest,
                        records: evidence
                            .iter()
                            .map(|proof| proof.prepared.clone())
                            .collect(),
                    },
                    evidence,
                };
                self.close_preparation(&input.operator).await?;
                self.immutable(&intent_path, &saved).await?;
                saved
            }
            Err(error) => return Err(error.into()),
        };
        // Preserve exact original bytes before the conditional release. An interrupted
        // frame resumes from this immutable intent, never from a new owner or ID.
        for evidence in &intent.evidence {
            let LockAuthority::Retired { source_digest } = evidence.prepared.authority else {
                return Err(Error::Invalid("retirement intent contains a live owner"));
            };
            let evidence_name = blake3::Hash::from_bytes(source_digest).to_hex();
            self.immutable(
                &self.preparation_path(&format!("evidence/{evidence_name}.json")),
                evidence,
            )
            .await?;
            let path = Path::from(evidence.key.as_str());
            let (current, etag) = self
                .store
                .get_with_etag_bounded(&path, MAX_LOCK_RECORD_BYTES)
                .await?;
            let prepared = serde_json::to_vec(&evidence.prepared)?;
            if prepared.len() as u64 > MAX_LOCK_RECORD_BYTES {
                return Err(Error::Invalid("retired lock exceeds its read ceiling"));
            }
            if current.as_ref() == prepared.as_slice() {
                continue;
            }
            if current.as_ref() != evidence.original.as_slice()
                || etag.e_tag != evidence.etag
                || etag.version != evidence.version
            {
                return Err(Error::Changed);
            }
            self.store
                .update(&path, Bytes::from(prepared), etag)
                .await?;
        }
        self.immutable(&complete_path, &intent.result).await?;
        Ok(intent.result)
    }

    fn initial_phase(&self) -> Result<Phase, Error> {
        Ok(Phase::Capturing {
            after: None,
            digest: self.seed()?,
            records: 0,
        })
    }
    fn seed(&self) -> Result<[u8; 32], Error> {
        Ok(blake3::derive_key(
            "crab lock inventory seed v2",
            &self.preparation_source()?,
        ))
    }

    /// Advances one bounded frame of two complete, ordered inventory passes.
    pub async fn certify_preparation(&self, input: Certify) -> Result<Certificate, Error> {
        input.operator.validate()?;
        if !input.writers_drained {
            return Err(Error::Invalid(
                "HTTP and direct-storage writers must be drained",
            ));
        }
        if input.source != self.preparation_source()? {
            return Err(Error::Changed);
        }
        let intent = certificate::intent(&input)?;
        let current = self.certificate_record().await?;
        if let Some((current, _)) = &current {
            if input.expected_revision.checked_add(1) == Some(current.revision) {
                return if current.intent == intent {
                    Ok(current.clone())
                } else {
                    Err(Error::Changed)
                };
            }
        }
        let revision = current
            .as_ref()
            .map_or(0, |(certificate, _)| certificate.revision);
        if revision != input.expected_revision {
            return Err(Error::Changed);
        }
        if input.action == CertificationAction::Restart {
            let certificate = Certificate {
                occurred_at: unix_now(),
                format: 2,
                source: input.source,
                revision: certificate::next_revision(revision)?,
                intent,
                operator: input.operator,
                phase: self.initial_phase()?,
            };
            let bytes = certificate_bytes(&certificate)?;
            let path = self.preparation_path("inventory.json");
            match current {
                Some((_, etag)) => {
                    self.store.update(&path, bytes, etag).await?;
                }
                None => {
                    self.store.create_strict(&path, bytes).await?;
                }
            }
            return Ok(certificate);
        }
        let phase = match current.as_ref() {
            Some((certificate, _)) => certificate.phase.clone(),
            None => self.initial_phase()?,
        };
        if matches!(phase, Phase::Complete { .. }) {
            return current
                .map(|(certificate, _)| certificate)
                .ok_or(Error::Changed);
        }
        let (after, mut digest, mut count) = match &phase {
            Phase::Capturing {
                after,
                digest,
                records,
            }
            | Phase::Verifying {
                after,
                digest,
                records,
                ..
            } => (after.as_deref(), *digest, *records),
            Phase::Complete { .. } => return Err(Error::Changed),
        };
        let (records, next) = self.source_page(after).await?;
        for (path, bytes, _) in records {
            let record =
                decode_record(&path, &bytes).map_err(|error| Error::Record(Box::new(error)))?;
            if let LockAuthority::Retired { source_digest } = record.authority {
                let name = blake3::Hash::from_bytes(source_digest).to_hex();
                let (proof, _) = self
                    .store
                    .get_with_etag_bounded(
                        &self.preparation_path(&format!("evidence/{name}.json")),
                        MAX_RECEIPT_BYTES,
                    )
                    .await?;
                let evidence: Evidence = serde_json::from_slice(&proof)?;
                if evidence.source != input.source
                    || evidence.key != path.as_ref()
                    || evidence.prepared != record
                    || self.original_digest(&path, &evidence.original)? != source_digest
                {
                    return Err(Error::Changed);
                }
            }
            digest = blake3::derive_key(
                "crab lock inventory entry v2",
                &serde_json::to_vec(&(digest, path.as_ref(), blake3::hash(&bytes).as_bytes()))?,
            );
            count = count
                .checked_add(1)
                .ok_or(Error::Invalid("inventory count exhausted"))?;
        }
        let phase = match phase {
            Phase::Capturing { .. } if next.is_some() => Phase::Capturing {
                after: next,
                digest,
                records: count,
            },
            Phase::Capturing { .. } => Phase::Verifying {
                after: None,
                digest: self.seed()?,
                records: 0,
                captured: digest,
                captured_records: count,
            },
            Phase::Verifying {
                captured,
                captured_records,
                ..
            } if next.is_some() => Phase::Verifying {
                after: next,
                digest,
                records: count,
                captured,
                captured_records,
            },
            Phase::Verifying {
                captured,
                captured_records,
                ..
            } => {
                if digest != captured || count != captured_records {
                    return Err(Error::Changed);
                }
                Phase::Complete {
                    digest,
                    records: count,
                }
            }
            Phase::Complete { .. } => return Err(Error::Changed),
        };
        let certificate = Certificate {
            occurred_at: unix_now(),
            format: 2,
            source: input.source,
            revision: certificate::next_revision(revision)?,
            intent,
            operator: input.operator,
            phase,
        };
        let bytes = certificate_bytes(&certificate)?;
        let path = self.preparation_path("inventory.json");
        match current {
            Some((_, etag)) => {
                self.store.update(&path, bytes, etag).await?;
            }
            None => {
                self.store.create_strict(&path, bytes).await?;
            }
        }
        Ok(certificate)
    }
}

#[cfg(test)]
mod tests;
