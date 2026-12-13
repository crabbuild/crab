//! Conditional ownership of an immutable captured-read root.

use std::sync::Arc;
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use futures_util::TryStreamExt;
use object_store::{ObjectStore, ObjectStoreExt, UpdateVersion, path::Path};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::gc_fence::gc_fence_path;
use crate::push_lock::{backend_unix_time, create_strict, store_error, update};
use crate::{CoordinationError, DEFAULT_GC_FENCE_QUARANTINE, Result};

/// Backend lifetime of an active read claim between conditional renewals.
pub const READ_RETENTION_TTL: Duration = Duration::from_secs(300);
const MAX_CLAIM_BYTES: u64 = 4096;

/// Immutable descriptor whose dependencies remain live while its claim is retained.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetainedReadRoot {
    hash: String,
    size: u64,
}

impl RetainedReadRoot {
    /// Bind a nonempty descriptor to its canonical BLAKE3 digest and encoded length.
    pub fn new(hash: String, size: u64) -> Result<Self> {
        let root = Self { hash, size };
        root.validate("read retention root")?;
        Ok(root)
    }

    #[must_use]
    pub fn hash(&self) -> &str {
        &self.hash
    }

    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }

    fn validate(&self, path: &str) -> Result<()> {
        if self.size == 0
            || !blake3::Hash::from_hex(&self.hash)
                .is_ok_and(|hash| hash.to_hex().as_str() == self.hash)
        {
            return Err(malformed(path, "invalid captured descriptor identity"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ClaimState {
    Active,
    Released,
    Retired,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Claim {
    version: u32,
    incarnation: String,
    sequence: u64,
    state: ClaimState,
    root: RetainedReadRoot,
}

impl Claim {
    fn encode(&self, path: &str) -> Result<Bytes> {
        serde_json::to_vec(self)
            .map(Bytes::from)
            .map_err(|source| CoordinationError::Serialize {
                key: path.to_owned(),
                context: "read retention claim",
                source,
            })
    }

    fn decode(path: &str, bytes: &[u8]) -> Result<Self> {
        let claim: Self =
            serde_json::from_slice(bytes).map_err(|source| CoordinationError::Serialize {
                key: path.to_owned(),
                context: "read retention claim",
                source,
            })?;
        if claim.version != 1
            || !uuid::Uuid::try_parse(&claim.incarnation)
                .is_ok_and(|id| id.get_version_num() == 7 && id.to_string() == claim.incarnation)
        {
            return Err(malformed(
                path,
                "unsupported version or invalid incarnation",
            ));
        }
        claim.root.validate(path)?;
        Ok(claim)
    }
}

/// The last acknowledged incarnation and sequence of one retained read claim.
/// A service must authenticate its holder and bind this revision to the exact
/// native target and claim path before accepting it on another request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadRetentionRevision {
    incarnation: String,
    sequence: u64,
}

/// Exclusive renewal owner for one reader's private conditional claim.
///
/// The caller publishes its immutable descriptor first, then validates both GC
/// domain barriers after creation and before admitting reads. Keep ownership
/// through every admitted read; stop and drain them before releasing. This type
/// does not start a worker or renew on drop.
#[must_use = "retain and renew the claim through captured reads, then drain and release"]
pub struct ReadRetentionLease {
    store: Arc<dyn ObjectStore>,
    path: Path,
    claim: Claim,
    version: UpdateVersion,
    deadline: Option<Instant>,
}

impl ReadRetentionLease {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Create a unique claim without overwriting or recovering an existing owner.
    ///
    /// An uncertain creation is abandoned, never retried with the same claim path.
    pub async fn create(
        store: Arc<dyn ObjectStore>,
        path: Path,
        root: RetainedReadRoot,
    ) -> Result<Self> {
        root.validate(path.as_ref())?;
        if path.as_ref().is_empty() {
            return Err(malformed(path.as_ref(), "claim path is empty"));
        }
        let claim = Claim {
            version: 1,
            incarnation: uuid::Uuid::now_v7().to_string(),
            sequence: 0,
            state: ClaimState::Active,
            root,
        };
        let deadline = renewal_deadline(&path)?;
        let version = create_strict(&store, &path, claim.encode(path.as_ref())?)
            .await
            .map_err(|source| store_error(path.as_ref(), source))?;
        let lease = Self {
            store,
            path,
            claim,
            version,
            deadline: Some(deadline),
        };
        lease.ensure_valid()?;
        Ok(lease)
    }

    /// Reject locally expired or uncertain ownership before admitting more reads.
    pub fn ensure_valid(&self) -> Result<()> {
        if self
            .deadline
            .is_some_and(|deadline| Instant::now() < deadline)
        {
            return Ok(());
        }
        Err(lost(&self.path))
    }

    /// Return the conservative local deadline of the current acknowledged renewal.
    pub fn deadline(&self) -> Result<Instant> {
        self.ensure_valid()?;
        self.deadline.ok_or_else(|| lost(&self.path))
    }

    /// Return a revision a trusted holder may use for the next request.
    pub fn revision(&self) -> Result<ReadRetentionRevision> {
        self.ensure_valid()?;
        Ok(ReadRetentionRevision {
            incarnation: self.claim.incarnation.clone(),
            sequence: self.claim.sequence,
        })
    }

    /// Conditionally renew a previously acknowledged revision across requests.
    /// Uses the repository's native GC clock and returns ownership only after
    /// a successful conditional write. An uncertain or stale revision is lost.
    pub async fn renew_acknowledged(
        store: Arc<dyn ObjectStore>,
        path: Path,
        repository: &str,
        revision: &ReadRetentionRevision,
    ) -> Result<Self> {
        let started = Instant::now();
        let (claim, version, modified) = load_acknowledged(&store, &path, revision).await?;
        let deadline =
            active_deadline(&store, &path, repository, &claim, started, modified).await?;
        let mut lease = Self {
            store,
            path,
            claim,
            version,
            deadline: Some(deadline),
        };
        lease.renew().await?;
        Ok(lease)
    }

    /// Verify one active incarnation for issuer credential renewal without changing
    /// its claim. A concurrent lease renewal can advance its sequence. The caller
    /// must already authenticate the holder and select the exact native claim path.
    pub async fn verify_active_incarnation(
        store: &Arc<dyn ObjectStore>,
        path: &Path,
        repository: &str,
        incarnation: &str,
    ) -> Result<Instant> {
        let started = Instant::now();
        let (claim, _, modified) = load_claim(store, path).await?;
        if claim.incarnation != incarnation {
            return Err(lost(path));
        }
        active_deadline(store, path, repository, &claim, started, modified).await
    }

    /// Release a specific acknowledged revision after readers have drained.
    /// Repeating its completed release succeeds until GC removes the claim.
    pub async fn release_acknowledged(
        store: Arc<dyn ObjectStore>,
        path: Path,
        revision: &ReadRetentionRevision,
    ) -> Result<()> {
        let (claim, version, _) = load_acknowledged(&store, &path, revision).await?;
        if claim.state == ClaimState::Released {
            return Ok(());
        }
        if claim.state != ClaimState::Active {
            return Err(lost(&path));
        }
        Self {
            store,
            path,
            claim,
            version,
            deadline: None,
        }
        .release()
        .await
    }

    /// Renew by changing the sequence under the last acknowledged provider version.
    ///
    /// Failure or cancellation permanently loses this owner. A delayed successful
    /// response cannot extend the local deadline from its arrival time.
    pub async fn renew(&mut self) -> Result<()> {
        self.ensure_valid()?;
        // Clearing before I/O makes cancellation terminal too. A content-derived
        // ETag must change, or a stale GC retirement could overwrite renewal.
        self.deadline = None;
        let deadline = renewal_deadline(&self.path)?;
        self.claim.sequence = self
            .claim
            .sequence
            .checked_add(1)
            .ok_or_else(|| lost(&self.path))?;
        let version = update(
            &self.store,
            &self.path,
            self.claim.encode(self.path.as_ref())?,
            self.version.clone(),
        )
        .await
        .map_err(|source| store_error(self.path.as_ref(), source))?;
        if Instant::now() >= deadline {
            return Err(lost(&self.path));
        }
        self.version = version;
        self.deadline = Some(deadline);
        Ok(())
    }

    /// Release only this acknowledged version after all captured reads have drained.
    pub async fn release(mut self) -> Result<()> {
        self.deadline = None;
        self.claim.state = ClaimState::Released;
        update(
            &self.store,
            &self.path,
            self.claim.encode(self.path.as_ref())?,
            self.version,
        )
        .await
        .map_err(|source| store_error(self.path.as_ref(), source))?;
        Ok(())
    }
}

/// Capture one claim's GC root, conditionally retiring an expired active owner.
///
/// The caller holds sweep admission and supplies a fresh backend-clock sample.
/// Retirement retains the root through the same uncertainty quarantine as a
/// crashed writer. None permits reclaiming this terminal claim and descriptor;
/// decode, storage and conditional conflicts abort the sweep instead.
pub async fn retained_read_root(
    store: &Arc<dyn ObjectStore>,
    path: &Path,
    backend_now: i64,
) -> Result<Option<RetainedReadRoot>> {
    if backend_now <= 0 {
        return Err(malformed(path.as_ref(), "invalid backend clock sample"));
    }
    let (mut claim, version, modified) = load_claim(store, path).await?;
    let lifetime = match claim.state {
        ClaimState::Released => return Ok(None),
        ClaimState::Active => READ_RETENTION_TTL,
        ClaimState::Retired => DEFAULT_GC_FENCE_QUARANTINE,
    };
    let expires = i64::try_from(lifetime.as_secs())
        .ok()
        .and_then(|seconds| modified.checked_add(seconds))
        .ok_or_else(|| malformed(path.as_ref(), "claim expiry overflows"))?;
    if backend_now < expires {
        return Ok(Some(claim.root));
    }
    if claim.state == ClaimState::Retired {
        return Ok(None);
    }
    claim.state = ClaimState::Retired;
    update(store, path, claim.encode(path.as_ref())?, version)
        .await
        .map_err(|source| store_error(path.as_ref(), source))?;
    // The retirement write starts a new backend-age quarantine. This sweep
    // must retain the root even if the prior active claim was very old.
    Ok(Some(claim.root))
}

/// Read a claim conservatively without expiring owners or writing during GC planning.
///
/// Retired claims remain roots until repository GC completes their quarantine
/// and removes them. Renewals change versions, not this immutable root identity.
pub async fn load_read_retention_root(
    store: &Arc<dyn ObjectStore>,
    path: &Path,
) -> Result<Option<RetainedReadRoot>> {
    let (claim, _, _) = load_claim(store, path).await?;
    Ok((claim.state != ClaimState::Released).then_some(claim.root))
}

async fn load_acknowledged(
    store: &Arc<dyn ObjectStore>,
    path: &Path,
    revision: &ReadRetentionRevision,
) -> Result<(Claim, UpdateVersion, i64)> {
    let (claim, version, modified) = load_claim(store, path).await?;
    if claim.incarnation != revision.incarnation || claim.sequence != revision.sequence {
        return Err(lost(path));
    }
    Ok((claim, version, modified))
}

async fn load_claim(
    store: &Arc<dyn ObjectStore>,
    path: &Path,
) -> Result<(Claim, UpdateVersion, i64)> {
    let object = store
        .get(path)
        .await
        .map_err(|source| store_error(path.as_ref(), source))?;
    if object.meta.size > MAX_CLAIM_BYTES {
        return Err(malformed(path.as_ref(), "claim exceeds its byte bound"));
    }
    let version = UpdateVersion {
        e_tag: object.meta.e_tag.clone(),
        version: object.meta.version.clone(),
    };
    let modified = object.meta.last_modified.timestamp();
    if modified <= 0 {
        return Err(malformed(
            path.as_ref(),
            "invalid backend modification time",
        ));
    }
    let mut bytes = BytesMut::new();
    let mut stream = object.into_stream();
    while let Some(chunk) = stream
        .try_next()
        .await
        .map_err(|source| store_error(path.as_ref(), source))?
    {
        if bytes.len().saturating_add(chunk.len()) as u64 > MAX_CLAIM_BYTES {
            return Err(malformed(path.as_ref(), "claim exceeds its byte bound"));
        }
        bytes.extend_from_slice(&chunk);
    }
    let claim = Claim::decode(path.as_ref(), &bytes)?;
    Ok((claim, version, modified))
}

fn renewal_deadline(path: &Path) -> Result<Instant> {
    // Renew before half the backend lifetime. Even a delayed renewal accepted
    // before this new deadline precedes expiry of the last acknowledged claim.
    Instant::now()
        .checked_add(READ_RETENTION_TTL / 2)
        .ok_or_else(|| lost(path))
}

async fn active_deadline(
    store: &Arc<dyn ObjectStore>,
    path: &Path,
    repository: &str,
    claim: &Claim,
    started: Instant,
    modified: i64,
) -> Result<Instant> {
    if claim.state != ClaimState::Active {
        return Err(lost(path));
    }
    let clock = Path::from(gc_fence_path(repository)?);
    let now = backend_unix_time(store, &clock).await?;
    acknowledged_deadline(path, started, modified, now)
}

fn acknowledged_deadline(
    path: &Path,
    started: Instant,
    modified: i64,
    backend_now: i64,
) -> Result<Instant> {
    let elapsed = backend_now
        .checked_sub(modified)
        .and_then(|seconds| u64::try_from(seconds).ok())
        .and_then(|seconds| seconds.checked_add(1))
        .ok_or_else(|| lost(path))?;
    // Charge the provider clock's whole-second precision and all time since
    // request entry before allowing the next conditional write.
    (READ_RETENTION_TTL / 2)
        .checked_sub(Duration::from_secs(elapsed))
        .and_then(|remaining| started.checked_add(remaining))
        .filter(|deadline| Instant::now() < *deadline)
        .ok_or_else(|| lost(path))
}

fn lost(path: &Path) -> CoordinationError {
    CoordinationError::ReadRetentionLost {
        path: path.to_string(),
    }
}

fn malformed(path: &str, reason: &str) -> CoordinationError {
    CoordinationError::ReadRetentionMalformed {
        path: path.to_owned(),
        reason: reason.to_owned(),
    }
}

#[cfg(test)]
#[path = "read_retention_tests.rs"]
mod tests;
