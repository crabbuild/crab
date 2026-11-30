use crate::auth::ActorAuthority;
use bytes::Bytes;
use crab_storage::{ETag, StorageError, Store, StoreLayout};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

mod source;
const BATCH: usize = 8;
const MAX_REVISION: u64 = 9_007_199_254_740_991;
const MAX_CERTIFICATE_BYTES: u64 = 32 * 1024;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("Invalid publication preparation: {0}")]
    Invalid(&'static str),
    #[error("Publication preparation source or conditional state changed; inspect it again")]
    Changed,
    #[error("Publication preparation storage failed")]
    Storage(#[from] StorageError),
    #[error("Publication preparation encoding failed")]
    Json(#[from] serde_json::Error),
    #[error("Publication preparation found invalid capsule evidence")]
    Metadata(#[from] crab_metadata::error::MetadataError),
}
type Result<T> = std::result::Result<T, Error>;

struct Checkpoint {
    certificate: Certificate,
    etag: ETag,
    bytes: Bytes,
}

const INITIALIZER_REASON: &str = "Initialize unpublished repository publication reservations";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Operator {
    pub authority: ActorAuthority,
    pub reason: String,
}
impl Operator {
    fn validate(&self) -> Result<()> {
        self.authority.validate().map_err(Error::Invalid)?;
        if !matches!(
            self.authority,
            ActorAuthority::Account { .. } | ActorAuthority::Local
        ) || !crate::catalog::identity::valid_reason(&self.reason)
        {
            return Err(Error::Invalid(
                "An explicit human/local operator and reason are required",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Committed,
    Aborted,
    Unattempted,
    Unresolved,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub plan: String,
    pub source_digest: [u8; 32],
    pub activation: Option<String>,
    pub outcome: Outcome,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Frame {
    pub source: [u8; 32],
    pub after: Option<String>,
    pub entries: Vec<Entry>,
    pub next: Option<String>,
    pub digest: [u8; 32],
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Action {
    Advance,
    Restart,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Certify {
    pub source: [u8; 32],
    pub expected_revision: u64,
    pub action: Action,
    pub operator: Operator,
    pub writers_drained: bool,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Phase {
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
pub(crate) struct Certificate {
    pub format: u32,
    pub source: [u8; 32],
    pub revision: u64,
    pub intent: [u8; 32],
    pub operator: Operator,
    pub phase: Phase,
}

pub(crate) fn source(
    store: &Store,
    layout: &StoreLayout<Store>,
    repository: Uuid,
) -> Result<[u8; 32]> {
    if repository.is_nil() {
        return Err(Error::Invalid("Repository identity must not be nil"));
    }
    let target = store.target_identity().ok_or(Error::Invalid(
        "Publication preparation requires a provider-bound storage transport",
    ))?;
    let bucket = store.bucket_identity();
    Ok(blake3::derive_key(
        "crab account publication preparation source v2",
        &serde_json::to_vec(&(
            target,
            (bucket.cloud, &bucket.host, &bucket.container),
            layout.repo_prefix(),
            repository,
        ))?,
    ))
}
fn path(layout: &StoreLayout<Store>) -> object_store::path::Path {
    layout.repo_path(".crab/publication-previews-v2/inventory.json")
}
fn checkpoint_path(layout: &StoreLayout<Store>, revision: u64) -> object_store::path::Path {
    layout.repo_path(&format!(
        ".crab/publication-previews-v2/checkpoints/{revision:016x}.json"
    ))
}
fn seed(source: [u8; 32]) -> [u8; 32] {
    blake3::derive_key("crab publication inventory seed v2", &source)
}
fn intent(input: &Certify) -> Result<[u8; 32]> {
    Ok(blake3::derive_key(
        "crab publication certification intent v2",
        &serde_json::to_vec(input)?,
    ))
}
fn valid_plan(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn frames(count: u64) -> u64 {
    // Round after subtracting so corrupt u64::MAX counts cannot overflow.
    count.saturating_sub(1) / BATCH as u64 + 1
}
fn validate(value: &Certificate, expected: [u8; 32]) -> Result<()> {
    let seed = seed(expected);
    let summary = |digest: &[u8; 32], records: u64| records != 0 || *digest == seed;
    let cursor = |after: &Option<String>, digest: &[u8; 32], records: u64| {
        summary(digest, records)
            && match after {
                None => records == 0,
                Some(key) => valid_plan(key) && records > 0 && records.is_multiple_of(BATCH as u64),
            }
    };
    let valid = match &value.phase {
        Phase::Capturing {
            after,
            digest,
            records,
        } => cursor(after, digest, *records) && value.revision >= (*records / BATCH as u64).max(1),
        Phase::Verifying {
            after,
            digest,
            records,
            captured,
            captured_records,
        } => {
            cursor(after, digest, *records)
                && summary(captured, *captured_records)
                && (after.is_none() || *records < *captured_records)
                && value.revision >= frames(*captured_records) + *records / BATCH as u64
        }
        Phase::Complete { digest, records } => {
            summary(digest, *records) && value.revision >= frames(*records) * 2
        }
    };
    if value.format != 2
        || value.source != expected
        || !(1..=MAX_REVISION).contains(&value.revision)
        || !valid
    {
        return Err(Error::Changed);
    }
    value.operator.validate()?;
    let action = if matches!(&value.phase, Phase::Capturing { after: None, .. }) {
        Action::Restart
    } else {
        Action::Advance
    };
    if value.intent
        != intent(&Certify {
            source: expected,
            expected_revision: value.revision - 1,
            action,
            operator: value.operator.clone(),
            writers_drained: true,
        })?
    {
        return Err(Error::Changed);
    }
    Ok(())
}
async fn load(
    store: &Store,
    layout: &StoreLayout<Store>,
    repository: Uuid,
) -> Result<Option<Checkpoint>> {
    let expected = source(store, layout, repository)?;
    match store
        .get_with_etag_bounded(&path(layout), MAX_CERTIFICATE_BYTES)
        .await
    {
        Ok((bytes, etag)) => {
            let value = serde_json::from_slice(&bytes)?;
            validate(&value, expected)?;
            Ok(Some(Checkpoint {
                certificate: value,
                etag,
                bytes,
            }))
        }
        Err(StorageError::NotFound { .. }) => Ok(None),
        Err(error) => Err(error.into()),
    }
}
pub(crate) async fn status(
    store: &Store,
    layout: &StoreLayout<Store>,
    repository: Uuid,
) -> Result<Option<Certificate>> {
    Ok(load(store, layout, repository)
        .await?
        .map(|value| value.certificate))
}
pub(super) async fn require_ready(
    store: &Store,
    layout: &StoreLayout<Store>,
    repository: Uuid,
) -> crate::app::Result<[u8; 32]> {
    let value = status(store, layout, repository)
        .await?
        .filter(|value| matches!(value.phase, Phase::Complete { .. }))
        .ok_or(crate::app::Error::Invalid(
            "Prepare retained publication reservations before issuing or replaying publication previews",
        ))?;
    Ok(value.source)
}
pub(crate) async fn inspect(
    store: &Store,
    layout: &StoreLayout<Store>,
    repository: Uuid,
    after: Option<&str>,
    cancel: &CancellationToken,
) -> Result<Frame> {
    if after.is_some_and(|value| !valid_plan(value)) {
        return Err(Error::Invalid("Publication inventory cursor is invalid"));
    }
    let source = source(store, layout, repository)?;
    let (entries, next) = source::page(store, layout, after, cancel).await?;
    let digest = blake3::derive_key(
        "crab publication inventory frame v2",
        &serde_json::to_vec(&(source, after, &entries, &next))?,
    );
    Ok(Frame {
        source,
        after: after.map(str::to_owned),
        entries,
        next,
        digest,
    })
}
pub(crate) async fn certify(
    store: &Store,
    layout: &StoreLayout<Store>,
    repository: Uuid,
    input: Certify,
    cancel: &CancellationToken,
) -> Result<Certificate> {
    input.operator.validate()?;
    if !input.writers_drained {
        return Err(Error::Invalid(
            "Original HTTP and direct-storage publication writers must be drained",
        ));
    }
    let expected = source(store, layout, repository)?;
    if input.source != expected {
        return Err(Error::Changed);
    }
    let request = intent(&input)?;
    let current = load(store, layout, repository).await?;
    if let Some(checkpoint) = &current {
        let value = &checkpoint.certificate;
        if input.expected_revision.checked_add(1) == Some(value.revision) {
            return if value.intent == request {
                Ok(value.clone())
            } else {
                Err(Error::Changed)
            };
        }
    }
    let revision = current
        .as_ref()
        .map_or(0, |value| value.certificate.revision);
    if input.expected_revision != revision {
        return Err(Error::Changed);
    }
    let mut phase = current.as_ref().map_or(
        Phase::Capturing {
            after: None,
            digest: seed(expected),
            records: 0,
        },
        |value| value.certificate.phase.clone(),
    );
    if input.action == Action::Restart {
        phase = Phase::Capturing {
            after: None,
            digest: seed(expected),
            records: 0,
        };
    } else {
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
            Phase::Complete { .. } => {
                return current.map(|value| value.certificate).ok_or(Error::Changed);
            }
        };
        let page = inspect(store, layout, repository, after, cancel).await?;
        for entry in page.entries {
            if entry.outcome == Outcome::Unresolved {
                return Err(Error::Invalid(
                    "An attempted publication is unresolved; settle its exact activation before certification",
                ));
            }
            digest = blake3::derive_key(
                "crab publication inventory entry v2",
                &serde_json::to_vec(&(digest, &entry))?,
            );
            count = count
                .checked_add(1)
                .ok_or(Error::Invalid("Publication inventory count exhausted"))?;
        }
        phase = match phase {
            Phase::Capturing { .. } if page.next.is_some() => Phase::Capturing {
                after: page.next,
                digest,
                records: count,
            },
            Phase::Capturing { .. } => Phase::Verifying {
                after: None,
                digest: seed(expected),
                records: 0,
                captured: digest,
                captured_records: count,
            },
            Phase::Verifying {
                captured,
                captured_records,
                ..
            } if page.next.is_some() => Phase::Verifying {
                after: page.next,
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
                if captured != digest || captured_records != count {
                    return Err(Error::Changed);
                }
                Phase::Complete {
                    digest,
                    records: count,
                }
            }
            Phase::Complete { .. } => return Err(Error::Changed),
        };
    }
    let value = Certificate {
        format: 2,
        source: expected,
        revision: revision
            .checked_add(1)
            .filter(|value| *value <= MAX_REVISION)
            .ok_or(Error::Invalid("Publication certificate revision exhausted"))?,
        intent: request,
        operator: input.operator,
        phase,
    };
    let bytes = Bytes::from(serde_json::to_vec(&value)?);
    if bytes.len() as u64 > MAX_CERTIFICATE_BYTES {
        return Err(Error::Invalid(
            "Publication certificate exceeds its bounded read ceiling",
        ));
    }
    let saved = match current {
        Some(previous) => {
            // Archive exact acknowledged bytes before superseding progress or
            // attribution. A failed CAS cannot erase the prior operator.
            store
                .put(
                    &checkpoint_path(layout, previous.certificate.revision),
                    previous.bytes,
                )
                .await?;
            store.update(&path(layout), bytes, previous.etag).await
        }
        None => store.create_strict_with_etag(&path(layout), bytes).await,
    };
    match saved {
        Ok(_) => Ok(value),
        Err(StorageError::StateConflict { .. }) => match load(store, layout, repository).await? {
            Some(winner) if winner.certificate == value => Ok(winner.certificate),
            _ => Err(Error::Changed),
        },
        Err(error) => Err(error.into()),
    }
}

/// Certifies an unpublished repository after the caller fences its catalog and Cell writers.
pub(crate) async fn initialize_unpublished(
    store: &Store,
    layout: &StoreLayout<Store>,
    repository: Uuid,
    cancel: &CancellationToken,
) -> Result<()> {
    let operator = Operator {
        authority: ActorAuthority::Local,
        reason: INITIALIZER_REASON.into(),
    };
    loop {
        if cancel.is_cancelled() {
            return Err(Error::Invalid("Publication inventory was cancelled"));
        }
        let current = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(Error::Invalid("Publication inventory was cancelled")),
            current = status(store, layout, repository) => current?,
        };
        if current
            .as_ref()
            .is_some_and(|value| matches!(value.phase, Phase::Complete { .. }))
        {
            return Ok(());
        }
        if current
            .as_ref()
            .is_some_and(|value| value.operator != operator)
        {
            return Err(Error::Changed);
        }
        let input = Certify {
            source: source(store, layout, repository)?,
            expected_revision: current.map_or(0, |value| value.revision),
            action: Action::Advance,
            operator: operator.clone(),
            writers_drained: true,
        };
        tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(Error::Invalid("Publication inventory was cancelled")),
            result = certify(store, layout, repository, input, cancel) => { result?; }
        }
    }
}

#[cfg(test)]
mod tests;
