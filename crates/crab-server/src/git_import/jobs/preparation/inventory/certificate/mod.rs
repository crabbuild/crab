use super::super::{StorageError, valid_digest};
use super::{Coverage, Entry, Error, Page, Query, StorageRoot, Uuid, scan};
use bytes::Bytes;
use crab_storage::ETag;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio_util::sync::CancellationToken;

const KEY: &str = ".crab/http-server/v2/git-imports/inventory.json";
const MAX_BYTES: u64 = 32 * 1024;
const MAX_VERSION: u64 = 9_007_199_254_740_991;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Certificate {
    schema_version: u32,
    source: String,
    actor: Uuid,
    reason: String,
    occurred_at_ms: u64,
    revision: u64,
    inventory_count: u64,
    phase: Phase,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum Phase {
    Capturing {
        after: Option<String>,
        pass: Summary,
    },
    Verifying {
        after: Option<String>,
        pass: Summary,
        captured: Summary,
    },
    Complete {
        summary: Summary,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Summary {
    entries: u64,
    digest: String,
}

impl Summary {
    fn new(source: &str) -> Self {
        Self {
            entries: 0,
            digest: blake3::Hash::from_bytes(blake3::derive_key(
                "crab retained import inventory seed v1",
                source.as_bytes(),
            ))
            .to_hex()
            .to_string(),
        }
    }

    fn absorb(&mut self, entries: &[Entry]) -> Result<(), Error> {
        for entry in entries {
            let Coverage::Prepared { frame, destination } = &entry.preparation else {
                return Err(Error::Invalid(
                    "Prepare every retained import before certifying its inventory",
                ));
            };
            let original = entry.source_digest.as_ref().ok_or(Error::Invalid(
                "Import inventory has no verified original digest",
            ))?;
            let binding =
                serde_json::to_vec(&(&self.digest, &entry.key, original, frame, destination))?;
            self.digest = blake3::Hash::from_bytes(blake3::derive_key(
                "crab retained import inventory entry v1",
                &binding,
            ))
            .to_hex()
            .to_string();
            self.entries = self
                .entries
                .checked_add(1)
                .filter(|count| *count <= MAX_VERSION)
                .ok_or(Error::Invalid("Import inventory count exceeds its limit"))?;
        }
        Ok(())
    }

    fn valid(&self, source: &str, count: u64) -> bool {
        self.entries <= count
            && valid_digest(&self.digest)
            && (self.entries != 0 || *self == Self::new(source))
    }
}

impl Certificate {
    fn complete(&self) -> bool {
        matches!(self.phase, Phase::Complete { .. })
    }

    fn valid(&self) -> bool {
        if self.schema_version != 1
            || !valid_digest(&self.source)
            || self.actor.is_nil()
            || !crate::catalog::identity::valid_reason(&self.reason)
            || !(1..=MAX_VERSION).contains(&self.occurred_at_ms)
            || !(1..=MAX_VERSION).contains(&self.revision)
            || self.inventory_count > MAX_VERSION
        {
            return false;
        }
        let checkpoint = |after: &Option<String>, pass: &Summary| {
            pass.valid(&self.source, self.inventory_count)
                && match after {
                    Some(key) => {
                        Entry::parse(key).is_ok()
                            && pass.entries > 0
                            && pass.entries < self.inventory_count
                    }
                    None => pass.entries == 0,
                }
        };
        match &self.phase {
            Phase::Capturing { after, pass } => after.is_some() && checkpoint(after, pass),
            Phase::Verifying {
                after,
                pass,
                captured,
            } => {
                checkpoint(after, pass)
                    && captured.entries == self.inventory_count
                    && captured.valid(&self.source, self.inventory_count)
            }
            Phase::Complete { summary } => {
                summary.entries == self.inventory_count
                    && summary.valid(&self.source, self.inventory_count)
            }
        }
    }

    fn advance(&mut self, page: Page) -> Result<(), Error> {
        if page.scanned != self.inventory_count {
            return Err(Error::Conflict);
        }
        let (mut pass, captured) = match &self.phase {
            Phase::Capturing { pass, .. } => (pass.clone(), None),
            Phase::Verifying { pass, captured, .. } => (pass.clone(), Some(captured.clone())),
            Phase::Complete { .. } => return Ok(()),
        };
        pass.absorb(&page.entries)?;
        self.phase = match (page.next, captured) {
            (Some(after), None) => Phase::Capturing {
                after: Some(after),
                pass,
            },
            (Some(after), Some(captured)) => Phase::Verifying {
                after: Some(after),
                pass,
                captured,
            },
            (None, None) if pass.entries == self.inventory_count => Phase::Verifying {
                after: None,
                pass: Summary::new(&self.source),
                captured: pass,
            },
            (None, Some(captured)) if pass == captured => Phase::Complete { summary: pass },
            _ => return Err(Error::Conflict),
        };
        self.revision = self
            .revision
            .checked_add(1)
            .filter(|revision| *revision <= MAX_VERSION)
            .ok_or(Error::Invalid("Import inventory revision limit reached"))?;
        if !self.valid() {
            return Err(Error::Invalid("Import inventory checkpoint is invalid"));
        }
        Ok(())
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Advance {
    expected_source: String,
    expected_revision: u64,
    pub actor: Uuid,
    pub reason: String,
    writers_drained: bool,
}

impl Advance {
    fn matches(&self, current: &Certificate) -> bool {
        self.expected_source == current.source
            && self.actor == current.actor
            && self.reason == current.reason
    }
}

async fn load(root: &StorageRoot) -> Result<Option<(Certificate, ETag)>, Error> {
    match root
        .store
        .get_with_etag_bounded(&root.path(KEY), MAX_BYTES)
        .await
    {
        Ok((bytes, etag)) => {
            let state: Certificate = serde_json::from_slice(&bytes)?;
            if !state.valid() {
                return Err(Error::Invalid("Import inventory certificate is invalid"));
            }
            Ok(Some((state, etag)))
        }
        Err(StorageError::NotFound { .. }) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(crate) async fn status(root: &StorageRoot) -> Result<Option<Certificate>, Error> {
    Ok(load(root).await?.map(|(state, _)| state))
}

pub(crate) async fn admitted(
    root: &StorageRoot,
    source: &str,
    cancel: &CancellationToken,
) -> Result<bool, Error> {
    if !valid_digest(source) {
        return Err(Error::Invalid("Preparation source is invalid"));
    }
    let work = async {
        if let Some((certificate, _)) = load(root).await? {
            return Ok(certificate.source == source && certificate.complete());
        }
        // A fresh source needs no migration write. Any retained key, including
        // an unsupported shape, requires the complete private certification.
        let prefix = root.path(".crab/http-server/v1/git-imports");
        Ok(root
            .store
            .list_stream(&prefix)
            .next()
            .await
            .transpose()?
            .is_none())
    };
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(Error::Cancelled),
        result = work => result,
    }
}

pub(crate) async fn advance(
    root: &StorageRoot,
    source: &str,
    input: Advance,
    cancel: &CancellationToken,
) -> Result<Certificate, Error> {
    if input.expected_source != source || input.expected_revision > MAX_VERSION {
        return Err(Error::Conflict);
    }
    if !valid_digest(source)
        || input.actor.is_nil()
        || !crate::catalog::identity::valid_reason(&input.reason)
        || !input.writers_drained
    {
        return Err(Error::Invalid(
            "Inventory certification requires a registered operator, reason and drained original writers",
        ));
    }
    let work = async {
        let (mut current, etag) = match load(root).await? {
            Some((current, etag)) => {
                if !input.matches(&current) {
                    return Err(Error::Conflict);
                }
                // One revision names one transition. A lost reply must recover
                // that checkpoint instead of consuming the following page.
                if input.expected_revision.checked_add(1) == Some(current.revision) {
                    return Ok(current);
                }
                if input.expected_revision != current.revision {
                    return Err(Error::Conflict);
                }
                if current.complete() {
                    return Ok(current);
                }
                (current, Some(etag))
            }
            None => {
                if input.expected_revision != 0 {
                    return Err(Error::Conflict);
                }
                let occurred_at_ms =
                    u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())?;
                (
                    Certificate {
                        schema_version: 1,
                        source: source.into(),
                        actor: input.actor,
                        reason: input.reason.clone(),
                        occurred_at_ms,
                        revision: 0,
                        inventory_count: 0,
                        phase: Phase::Capturing {
                            after: None,
                            pass: Summary::new(source),
                        },
                    },
                    None,
                )
            }
        };
        let after = match &current.phase {
            Phase::Capturing { after, .. } | Phase::Verifying { after, .. } => after.clone(),
            Phase::Complete { .. } => return Ok(current),
        };
        let page = scan(root, source, Query { after }, cancel).await?;
        if etag.is_none() {
            current.inventory_count = page.scanned;
        }
        current.advance(page)?;
        let bytes = Bytes::from(serde_json::to_vec(&current)?);
        let saved = match etag {
            Some(etag) => root.store.update(&root.path(KEY), bytes, etag).await,
            None => {
                root.store
                    .create_strict_with_etag(&root.path(KEY), bytes)
                    .await
            }
        };
        match saved {
            Ok(_) => Ok(current),
            Err(StorageError::StateConflict { .. }) => match load(root).await? {
                Some((winner, _))
                    if winner.revision == current.revision && input.matches(&winner) =>
                {
                    Ok(winner)
                }
                _ => Err(Error::Conflict),
            },
            Err(error) => Err(error.into()),
        }
    };
    // A completed step is durable even if cancellation races its response;
    // repeating its expected revision recovers it through the same CAS record.
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(Error::Cancelled),
        result = work => result,
    }
}

#[cfg(test)]
mod tests;
