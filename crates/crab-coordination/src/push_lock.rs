//! Storage-backed short-TTL lease for serializing repository mutations.

use std::collections::{HashSet, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use futures_util::StreamExt;
use object_store::path::Path;
use object_store::{ObjectStore, ObjectStoreExt, PutMode, PutOptions, UpdateVersion};
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::error::{CoordinationError, Result};

/// Default TTL for a push lock: five minutes.
pub const DEFAULT_PUSH_LOCK_TTL: Duration = Duration::from_secs(300);

/// Internal resource serializing Git object-locator publication.
pub const GIT_OBJECT_LOCATOR_RESOURCE: &str = "git-object-locator";
/// Internal resource electing one long-lived Git generation repair owner.
pub const GIT_GENERATION_OWNER_RESOURCE: &str = "git-generation-owner";
/// Internal resource serializing unified manifest publication.
pub const GIT_MANIFEST_RESOURCE: &str = "git-manifest";
/// Internal resource serializing LFS lock mutations with Git publication.
pub const LFS_LOCKS_RESOURCE: &str = "lfs-locks";
/// Internal resource serializing ref-name creation/deletion and initial imports.
pub const GIT_REF_NAMESPACE_RESOURCE: &str = "git-ref-namespace";
/// Internal resource used when a push has no destination ref.
pub const BATCH_RESOURCE: &str = "batch";
/// Internal resource serializing history recovery without existing refs.
pub const HISTORY_RECOVERY_RESOURCE: &str = "history-recovery";
/// Internal resource serializing destructive repository maintenance.
pub const REPOSITORY_MAINTENANCE_RESOURCE: &str = "repository-maintenance";

const COORDINATION_RETRY_MAX_ATTEMPTS: u32 = 5;
const COORDINATION_RETRY_BASE_MILLIS: u64 = 100;
const COORDINATION_RETRY_CAP_MILLIS: u64 = 10_000;

/// JSON payload stored in a push-lock object.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PushLockPayload {
    /// Unique holder identity for one push attempt.
    pub holder: String,
    /// Client-estimated Unix expiry used for diagnostics; zero means released.
    pub expires_at: u64,
    /// Lease duration measured from the backend-authored object modification time.
    #[serde(default)]
    pub lease_secs: u64,
}

impl PushLockPayload {
    /// Creates a live push-lock payload for `holder`.
    #[must_use]
    pub fn new(holder: impl Into<String>, expires_at: u64, lease_secs: u64) -> Self {
        Self {
            holder: holder.into(),
            expires_at,
            lease_secs,
        }
    }

    /// Creates the released tombstone payload for `holder`.
    #[must_use]
    pub fn released(holder: impl Into<String>) -> Self {
        Self {
            holder: holder.into(),
            expires_at: 0,
            lease_secs: 0,
        }
    }

    /// Returns true when the lock has been explicitly released.
    #[must_use]
    pub fn is_released(&self) -> bool {
        self.expires_at == 0
    }

    /// Returns true when the lock has expired at `now_unix`.
    #[must_use]
    pub fn is_expired_at(&self, now_unix: u64) -> bool {
        self.expires_at != 0 && self.expires_at <= now_unix
    }
}

/// Canonical object key for a push lock protecting a full Git ref.
///
/// `ref_name` must begin with exactly one `refs/` prefix.
pub fn push_lock_path(prefix: &str, ref_name: &str) -> Result<String> {
    validate_repo_prefix(prefix)?;
    validate_full_ref(ref_name)?;
    Ok(format!("{prefix}/locks/{ref_name}/lock"))
}

/// Canonical object key for a lock protecting an internal repository resource.
pub fn internal_lock_path(prefix: &str, resource: &str) -> Result<String> {
    validate_repo_prefix(prefix)?;
    validate_resource(resource)?;
    Ok(format!("{prefix}/locks/internal/{resource}/lock"))
}

/// Object prefix containing all push locks for a repository.
pub fn push_locks_prefix(prefix: &str) -> Result<String> {
    validate_repo_prefix(prefix)?;
    Ok(format!("{prefix}/locks"))
}

fn validate_repo_prefix(prefix: &str) -> Result<()> {
    if valid_key(prefix) {
        return Ok(());
    }
    Err(invalid_lock_target(prefix, "repository prefix"))
}

fn validate_full_ref(ref_name: &str) -> Result<()> {
    if !ref_name.starts_with("refs/")
        || ref_name.starts_with("refs/refs/")
        || !valid_key(ref_name)
        || ref_name.contains("..")
        || ref_name.contains("@{")
        || ref_name.chars().any(|ch| {
            ch.is_control() || matches!(ch, ' ' | '~' | '^' | ':' | '?' | '*' | '[' | '\\')
        })
        || ref_name.split('/').any(|segment| {
            segment.starts_with('.') || segment.ends_with('.') || segment.ends_with(".lock")
        })
    {
        return Err(invalid_lock_target(ref_name, "full Git ref"));
    }
    Ok(())
}

fn validate_resource(resource: &str) -> Result<()> {
    let valid = !resource.is_empty()
        && !resource.starts_with('-')
        && !resource.ends_with('-')
        && !resource.contains("--")
        && resource
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
    if valid {
        return Ok(());
    }
    Err(invalid_lock_target(resource, "internal resource"))
}

fn valid_key(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('/')
        && !value.ends_with('/')
        && !value.contains("//")
        && value
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

fn invalid_lock_target(value: &str, kind: &str) -> CoordinationError {
    CoordinationError::Configuration {
        key: value.to_owned(),
        origin: format!("invalid {kind} for object-store lock"),
    }
}

/// Short-TTL lease for serializing mutations under one repository key.
pub struct PushLock {
    store: Arc<dyn ObjectStore>,
    path: String,
    ttl: Duration,
    holder: String,
    etag: Option<UpdateVersion>,
    released: bool,
}

#[derive(Default)]
pub(crate) struct BackendClock {
    sample: Option<(i64, Instant)>,
}

impl BackendClock {
    pub(crate) async fn now(&mut self, store: &Arc<dyn ObjectStore>, anchor: &Path) -> Result<i64> {
        // Backend time anchors lease age; monotonic elapsed avoids trusting the
        // client's wall clock while a bounded acquisition owner is alive.
        if let Some((sample, sampled_at)) = self.sample {
            return Ok(sample.saturating_add(
                i64::try_from(sampled_at.elapsed().as_secs()).unwrap_or(i64::MAX),
            ));
        }
        let sample = backend_unix_time(store, anchor).await?;
        self.sample = Some((sample, Instant::now()));
        Ok(sample)
    }
}

/// Reusable state for repeated lock acquisitions against one object store.
///
/// The context remembers paths that already exist and one backend clock
/// sample. Reuse it only with the store supplied to [`Self::new`].
pub struct PushLockAcquireContext {
    store: Arc<dyn ObjectStore>,
    known_paths: HashSet<String>,
    backend_clock: BackendClock,
}

impl PushLockAcquireContext {
    /// Creates an acquisition context scoped to one object store.
    #[must_use]
    pub fn new(store: Arc<dyn ObjectStore>) -> Self {
        Self {
            store,
            known_paths: HashSet::new(),
            backend_clock: BackendClock::default(),
        }
    }

    /// Acquires the lease protecting a full Git ref.
    ///
    /// Returns an error when the ref is invalid, another holder owns the
    /// lease, or the object store cannot complete the conditional operation.
    pub async fn acquire_ref(
        &mut self,
        prefix: &str,
        ref_name: &str,
        ttl: Duration,
    ) -> Result<PushLock> {
        let path = push_lock_path(prefix, ref_name)?;
        self.acquire_path(ref_name, path, ttl).await
    }

    /// Acquires the lease protecting an internal repository resource.
    ///
    /// Returns an error when the resource is invalid, another holder owns the
    /// lease, or the object store cannot complete the conditional operation.
    pub async fn acquire_internal(
        &mut self,
        prefix: &str,
        resource: &str,
        ttl: Duration,
    ) -> Result<PushLock> {
        let path = internal_lock_path(prefix, resource)?;
        self.acquire_path(resource, path, ttl).await
    }

    /// Attempts to acquire an internal lease without waiting behind a holder.
    ///
    /// A live lease is conservatively reported as held without probing backend
    /// time. If the diagnostic expiry says that reclamation may be necessary,
    /// the normal backend-authored expiry check is used before returning.
    /// Transient object-store failures are retried within a bounded probe
    /// budget; a live holder is still reported immediately.
    pub async fn try_acquire_internal(
        &mut self,
        prefix: &str,
        resource: &str,
        ttl: Duration,
    ) -> Result<PushLock> {
        let path = internal_lock_path(prefix, resource)?;
        self.try_acquire_path(resource, path, ttl).await
    }

    async fn acquire_path(
        &mut self,
        target: &str,
        path: String,
        ttl: Duration,
    ) -> Result<PushLock> {
        let holder = generate_holder_id();
        let expires_at = lease_expiry(ttl)?;
        let body = serialize_payload(
            &path,
            &PushLockPayload::new(&holder, expires_at, ttl.as_secs()),
        )?;
        let etag = match self
            .claim(&path, target, body, ContentionCheck::Authoritative)
            .await?
        {
            ContendedAcquire::Acquired(etag) => etag,
            ContendedAcquire::Held {
                holder,
                expires_at_unix,
            } => {
                return Err(CoordinationError::PushLockHeld {
                    ref_name: target.to_owned(),
                    holder,
                    expires_at_unix,
                });
            }
        };
        debug!(lock_path = %path, %holder, ttl_secs = ttl.as_secs(), "push lock acquired");
        Ok(PushLock {
            store: Arc::clone(&self.store),
            path,
            ttl,
            holder,
            etag: Some(etag),
            released: false,
        })
    }

    async fn claim(
        &mut self,
        path: &str,
        target: &str,
        body: Bytes,
        check: ContentionCheck,
    ) -> Result<ContendedAcquire> {
        let key = Path::from(path);
        let first = self.known_paths.insert(path.to_owned());
        // Only the provider can award the lease. A stale release token loses
        // the CAS and takes the same holder/expiry check as a failed create.
        let result = if let Some(version) = take_release(&self.store, path) {
            update(&self.store, &key, body.clone(), version).await
        } else if first {
            create_strict(&self.store, &key, body.clone()).await
        } else {
            return acquire_contended(
                &self.store,
                &key,
                target,
                body,
                check,
                &mut self.backend_clock,
            )
            .await;
        };
        match result {
            Ok(version) => Ok(ContendedAcquire::Acquired(version)),
            Err(
                object_store::Error::AlreadyExists { .. }
                | object_store::Error::Precondition { .. }
                | object_store::Error::NotFound { .. },
            ) => {
                acquire_contended(
                    &self.store,
                    &key,
                    target,
                    body,
                    check,
                    &mut self.backend_clock,
                )
                .await
            }
            Err(source) => Err(store_error(path, source)),
        }
    }

    async fn try_acquire_path(
        &mut self,
        target: &str,
        path: String,
        ttl: Duration,
    ) -> Result<PushLock> {
        let holder = generate_holder_id();
        let expires_at = lease_expiry(ttl)?;
        let body = serialize_payload(
            &path,
            &PushLockPayload::new(&holder, expires_at, ttl.as_secs()),
        )?;
        let mut attempt = 0_u32;
        loop {
            let result = self
                .claim(&path, target, body.clone(), ContentionCheck::NonBlocking)
                .await;
            match result {
                Ok(ContendedAcquire::Acquired(etag)) => {
                    debug!(
                        lock_path = %path,
                        holder,
                        ttl_secs = ttl.as_secs(),
                        "push lock acquired without waiting"
                    );
                    return Ok(PushLock {
                        store: Arc::clone(&self.store),
                        path,
                        ttl,
                        holder,
                        etag: Some(etag),
                        released: false,
                    });
                }
                Ok(ContendedAcquire::Held {
                    holder,
                    expires_at_unix,
                }) => {
                    return Err(CoordinationError::PushLockHeld {
                        ref_name: target.to_owned(),
                        holder,
                        expires_at_unix,
                    });
                }
                Err(error)
                    if coordination_error_is_retryable(&error)
                        && attempt + 1 < COORDINATION_RETRY_MAX_ATTEMPTS =>
                {
                    let delay = coordination_retry_delay(&path, &holder, attempt);
                    debug!(
                        lock_path = %path,
                        retry_attempt = attempt + 1,
                        retry_limit = COORDINATION_RETRY_MAX_ATTEMPTS,
                        delay_ms = delay.as_millis(),
                        "retrying transient push-lock probe"
                    );
                    tokio::time::sleep(delay).await;
                    attempt += 1;
                }
                Err(error) => return Err(error),
            }
        }
    }
}

impl PushLock {
    /// Acquires the lease protecting a full Git ref.
    pub async fn acquire_ref(
        store: &Arc<dyn ObjectStore>,
        prefix: &str,
        ref_name: &str,
        ttl: Duration,
    ) -> Result<Self> {
        let path = push_lock_path(prefix, ref_name)?;
        Self::acquire_path(store, ref_name, path, ttl).await
    }

    /// Acquires the lease protecting an internal repository resource.
    pub async fn acquire_internal(
        store: &Arc<dyn ObjectStore>,
        prefix: &str,
        resource: &str,
        ttl: Duration,
    ) -> Result<Self> {
        let path = internal_lock_path(prefix, resource)?;
        Self::acquire_path(store, resource, path, ttl).await
    }

    async fn acquire_path(
        store: &Arc<dyn ObjectStore>,
        target: &str,
        path: String,
        ttl: Duration,
    ) -> Result<Self> {
        PushLockAcquireContext::new(Arc::clone(store))
            .acquire_path(target, path, ttl)
            .await
    }

    /// Acquires the lease protecting a full Git ref with the default TTL.
    pub async fn acquire_ref_default(
        store: &Arc<dyn ObjectStore>,
        prefix: &str,
        ref_name: &str,
    ) -> Result<Self> {
        Self::acquire_ref(store, prefix, ref_name, DEFAULT_PUSH_LOCK_TTL).await
    }

    /// Acquires the lease protecting an internal resource with the default TTL.
    pub async fn acquire_internal_default(
        store: &Arc<dyn ObjectStore>,
        prefix: &str,
        resource: &str,
    ) -> Result<Self> {
        Self::acquire_internal(store, prefix, resource, DEFAULT_PUSH_LOCK_TTL).await
    }

    /// Releases the lease with a holder-checked compare-and-swap tombstone.
    pub async fn release(mut self) -> Result<()> {
        let result =
            release_with_known_etag(&self.store, &self.path, &self.holder, self.etag.clone()).await;
        self.released = true;
        result
    }

    /// Returns the object-store key containing this lease.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Returns this lease's unique holder identity.
    #[must_use]
    pub fn holder(&self) -> &str {
        &self.holder
    }

    /// Returns this lease's configured lifetime.
    #[must_use]
    pub fn ttl(&self) -> Duration {
        self.ttl
    }

    /// Extends the lease using a holder-checked compare-and-swap update.
    pub async fn renew(&mut self) -> Result<()> {
        self.etag = Some(
            renew_one(
                &self.store,
                &self.path,
                &self.holder,
                self.ttl,
                self.etag.clone(),
            )
            .await?,
        );
        Ok(())
    }

    /// Renews a non-released claim only while its stored holder matches.
    ///
    /// Background owners without the current CAS token use the same bounded
    /// renewal policy as [`Self::renew`]. A released or replaced claim fails.
    pub async fn renew_if_holder(
        store: &Arc<dyn ObjectStore>,
        path: &str,
        holder: &str,
        ttl: Duration,
    ) -> Result<()> {
        renew_one(store, path, holder, ttl, None).await?;
        Ok(())
    }

    /// Marks every expired lease beneath `prefix` released.
    pub async fn reclaim_expired(store: &Arc<dyn ObjectStore>, prefix: &str) -> Result<u64> {
        let locks_prefix = Path::from(push_locks_prefix(prefix)?);
        let objects = store
            .list(Some(&locks_prefix))
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|source| store_error(locks_prefix.as_ref(), source))?;
        let now = backend_unix_time(store, &locks_prefix).await?;
        let mut reclaimed = 0;
        for meta in objects {
            let key = meta.location.as_ref();
            if !key.ends_with("/lock") {
                continue;
            }
            match expire_stale_lock_at(store, &meta.location, key, now).await {
                Ok(true) => reclaimed += 1,
                Ok(false)
                | Err(CoordinationError::ObjectStore {
                    source: object_store::Error::NotFound { .. },
                    ..
                })
                | Err(CoordinationError::MalformedPushLock { .. }) => {}
                Err(error) => warn!(lock = %key, %error, "failed to reclaim lock"),
            }
        }
        if reclaimed > 0 {
            info!(reclaimed, "expired push locks reclaimed");
        }
        Ok(reclaimed)
    }

    /// Repairs one expired lease by writing a released tombstone.
    pub async fn repair_expired(store: &Arc<dyn ObjectStore>, key: &str) -> Result<bool> {
        let object_path = Path::from(key);
        let now = backend_unix_time(store, &object_path).await?;
        expire_stale_lock_at(store, &Path::from(key), key, now).await
    }

    /// Release one ref lease only while its stored holder still matches.
    pub async fn release_ref_if_holder(
        store: &Arc<dyn ObjectStore>,
        prefix: &str,
        ref_name: &str,
        holder: &str,
    ) -> Result<bool> {
        let path = push_lock_path(prefix, ref_name)?;
        release_if_holder_checked(store, &path, holder).await
    }

    /// Return whether a ref lease currently carries a non-released claim.
    ///
    /// This is an immediate handoff signal, not an acquisition decision: it
    /// deliberately avoids a backend-clock probe and may conservatively report
    /// an expired claimant until the next acquirer reclaims it.
    pub async fn ref_lease_is_claimed(
        store: &Arc<dyn ObjectStore>,
        prefix: &str,
        ref_name: &str,
    ) -> Result<bool> {
        let path = push_lock_path(prefix, ref_name)?;
        lease_is_claimed(store, &path).await
    }

    /// Return whether an internal lease is active by its diagnostic expiry.
    ///
    /// This one-read hint may disagree under client clock skew; callers may use
    /// it only to hand derived work to an owner, never to decide correctness.
    pub async fn internal_lease_is_active(
        store: &Arc<dyn ObjectStore>,
        prefix: &str,
        resource: &str,
    ) -> Result<bool> {
        let path = internal_lock_path(prefix, resource)?;
        let object_path = Path::from(path.as_str());
        let (body, _) = match get_with_version(store, &object_path).await {
            Ok(lock) => lock,
            Err(object_store::Error::NotFound { .. }) => return Ok(false),
            Err(source) => return Err(store_error(&path, source)),
        };
        deserialize_payload(&path, &body)
            .map(|payload| !payload.is_released() && !payload.is_expired_at(unix_now()))
    }

    /// Record that a contender observed `predecessor_holder` on a ref lease.
    ///
    /// One fixed object per ref is overwritten across handoffs. The marker is
    /// advisory and carries the predecessor identity so stale handoffs cannot
    /// suppress publication by a later owner.
    pub async fn announce_ref_successor(
        store: &Arc<dyn ObjectStore>,
        prefix: &str,
        ref_name: &str,
        predecessor_holder: &str,
    ) -> Result<()> {
        if predecessor_holder.is_empty() {
            return Err(CoordinationError::Configuration {
                key: predecessor_holder.to_owned(),
                origin: "push successor predecessor holder must not be empty".to_owned(),
            });
        }
        let path = format!("{}.successor", push_lock_path(prefix, ref_name)?);
        store
            .put(
                &Path::from(path.as_str()),
                Bytes::copy_from_slice(predecessor_holder.as_bytes()).into(),
            )
            .await
            .map(|_| ())
            .map_err(|source| store_error(&path, source))
    }

    /// Return whether a contender announced a handoff from this exact holder.
    pub async fn ref_successor_was_announced(
        store: &Arc<dyn ObjectStore>,
        prefix: &str,
        ref_name: &str,
        predecessor_holder: &str,
    ) -> Result<bool> {
        let path = format!("{}.successor", push_lock_path(prefix, ref_name)?);
        let result = match store.get(&Path::from(path.as_str())).await {
            Ok(result) => result,
            Err(object_store::Error::NotFound { .. }) => return Ok(false),
            Err(source) => return Err(store_error(&path, source)),
        };
        result
            .bytes()
            .await
            .map(|body| body.as_ref() == predecessor_holder.as_bytes())
            .map_err(|source| store_error(&path, source))
    }
}

impl Drop for PushLock {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        let store = self.store.clone();
        let path = self.path.clone();
        let holder = self.holder.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                if let Err(error) = release_if_holder(&store, &path, &holder).await {
                    warn!(lock_path = %path, %error, "failed to release push lock on drop");
                }
            });
        }
    }
}

// Keep only successful tombstone CAS results. A weak identity prevents
// cross-store version reuse and does not keep the backend client alive.
struct Released {
    store: Weak<dyn ObjectStore>,
    path: String,
    version: UpdateVersion,
}

static RELEASES: Mutex<VecDeque<Released>> = Mutex::new(VecDeque::new());

fn take_release(store: &Arc<dyn ObjectStore>, path: &str) -> Option<UpdateVersion> {
    let mut releases = RELEASES.lock().ok()?;
    let store = Arc::downgrade(store);
    let index = releases
        .iter()
        .rposition(|r| r.path == path && r.store.ptr_eq(&store))?;
    releases.remove(index).map(|r| r.version)
}

async fn renew_one(
    store: &Arc<dyn ObjectStore>,
    path: &str,
    holder: &str,
    ttl: Duration,
    etag: Option<UpdateVersion>,
) -> Result<UpdateVersion> {
    // Renewal retries must finish before the next lease window expires. A
    // late retry could let a slow owner outlive a legitimate reclamation.
    // Reject an invalid diagnostic expiry before a holder lookup or CAS.
    // Each retry recomputes it because the wall clock may have advanced.
    lease_expiry(ttl)?;
    let deadline = Instant::now()
        .checked_add((ttl / 3).max(Duration::from_secs(1)))
        .ok_or_else(|| CoordinationError::Configuration {
            key: "lease duration exceeds the monotonic deadline range".into(),
            origin: "push lock renewal".into(),
        })?;
    retry_coordination_operation_until(path, holder, deadline, || {
        renew_one_once(store, path, holder, ttl, etag.clone())
    })
    .await
}

async fn renew_one_once(
    store: &Arc<dyn ObjectStore>,
    path: &str,
    holder: &str,
    ttl: Duration,
    etag: Option<UpdateVersion>,
) -> Result<UpdateVersion> {
    if let Some(etag) = etag.filter(has_cas_token) {
        let object_path = Path::from(path);
        let body = serialize_payload(
            path,
            &PushLockPayload::new(holder, lease_expiry(ttl)?, ttl.as_secs()),
        )?;
        return match update(store, &object_path, body, etag).await {
            Ok(etag) => Ok(etag),
            Err(object_store::Error::AlreadyExists { .. })
            | Err(object_store::Error::Precondition { .. }) => {
                renew_one_after_cas_conflict(store, path, holder, ttl).await
            }
            Err(source) => Err(store_error(path, source)),
        };
    }

    renew_one_after_cas_conflict(store, path, holder, ttl).await
}

async fn renew_one_after_cas_conflict(
    store: &Arc<dyn ObjectStore>,
    path: &str,
    holder: &str,
    ttl: Duration,
) -> Result<UpdateVersion> {
    let object_path = Path::from(path);
    let (body, etag) = get_with_version(store, &object_path)
        .await
        .map_err(|source| store_error(path, source))?;
    let payload = deserialize_payload(path, &body)?;
    if payload.holder != holder {
        return Err(CoordinationError::PushLockHeld {
            ref_name: path.to_owned(),
            holder: payload.holder,
            expires_at_unix: Some(payload.expires_at),
        });
    }
    // A tombstone keeps the previous holder for diagnostics, not authority.
    // Successor handoff or repair may revoke a claim while its heartbeat is
    // still running; refreshing that payload would resurrect the old owner.
    if payload.is_released() {
        return Err(CoordinationError::CasConflict {
            path: path.to_owned(),
            expected_etag: etag.e_tag,
        });
    }
    let body = serialize_payload(
        path,
        &PushLockPayload::new(holder, lease_expiry(ttl)?, ttl.as_secs()),
    )?;
    update(store, &object_path, body, etag)
        .await
        .map_err(|source| store_error(path, source))
}

enum ContendedAcquire {
    Acquired(UpdateVersion),
    Held {
        holder: String,
        expires_at_unix: Option<u64>,
    },
}

enum ContentionCheck {
    Authoritative,
    NonBlocking,
}

fn authoritative_expiry(payload: &PushLockPayload, last_modified: i64) -> Option<u64> {
    if payload.is_released() {
        return None;
    }
    // Locks written before backend-authored leases shipped have no
    // `lease_secs`. Their client expiry remains the migration boundary;
    // otherwise a crashed legacy writer would hold the ref forever.
    if payload.lease_secs == 0 {
        return Some(payload.expires_at);
    }
    u64::try_from(last_modified)
        .ok()
        .map(|modified| modified.saturating_add(payload.lease_secs))
}

fn lease_expired(payload: &PushLockPayload, last_modified: i64, backend_now: i64) -> bool {
    authoritative_expiry(payload, last_modified)
        .and_then(|expires| i64::try_from(expires).ok())
        .is_some_and(|expires| expires <= backend_now)
}

pub(crate) fn backend_clock_path(anchor: &Path) -> Path {
    Path::from(format!("{}/clock", anchor.as_ref()))
}

pub(crate) async fn backend_unix_time(store: &Arc<dyn ObjectStore>, anchor: &Path) -> Result<i64> {
    // One reusable clock object supplies backend time without leaking a key
    // for every blocked contender when cleanup fails.
    let probe = backend_clock_path(anchor);
    store
        .put(&probe, Bytes::new().into())
        .await
        .map_err(|source| store_error(probe.as_ref(), source))?;
    store
        .head(&probe)
        .await
        .map(|metadata| metadata.last_modified.timestamp())
        .map_err(|source| store_error(probe.as_ref(), source))
}

async fn acquire_contended(
    store: &Arc<dyn ObjectStore>,
    object_path: &Path,
    ref_name: &str,
    body: Bytes,
    check: ContentionCheck,
    backend_clock: &mut BackendClock,
) -> Result<ContendedAcquire> {
    let (existing_body, reclaim_etag, last_modified) =
        match get_with_version_and_modified(store, object_path).await {
            Ok(existing) => existing,
            Err(object_store::Error::NotFound { .. }) => {
                return match create_strict(store, object_path, body).await {
                    Ok(etag) => Ok(ContendedAcquire::Acquired(etag)),
                    Err(object_store::Error::AlreadyExists { .. })
                    | Err(object_store::Error::Precondition { .. }) => {
                        let (holder, expires_at_unix) =
                            lock_holder_snapshot(store, object_path).await;
                        Ok(ContendedAcquire::Held {
                            holder,
                            expires_at_unix,
                        })
                    }
                    Err(source) => Err(store_error(object_path.as_ref(), source)),
                };
            }
            Err(source) => return Err(store_error(object_path.as_ref(), source)),
        };

    let existing = match serde_json::from_slice::<PushLockPayload>(&existing_body) {
        Ok(existing) => existing,
        Err(_) => {
            return Ok(ContendedAcquire::Held {
                holder: String::new(),
                expires_at_unix: None,
            });
        }
    };
    if !existing.is_released() {
        // A nonblocking contender may conservatively decline a diagnostic
        // live lease. Reclamation still uses backend age and the version from
        // this same read, so a successor cannot be overwritten after inspection.
        if matches!(check, ContentionCheck::NonBlocking) && !existing.is_expired_at(unix_now()) {
            let expires_at_unix = authoritative_expiry(&existing, last_modified);
            return Ok(ContendedAcquire::Held {
                holder: existing.holder,
                expires_at_unix,
            });
        }
        let now = backend_clock.now(store, object_path).await?;
        if !lease_expired(&existing, last_modified, now) {
            let expires_at_unix = authoritative_expiry(&existing, last_modified);
            return Ok(ContendedAcquire::Held {
                holder: existing.holder,
                expires_at_unix,
            });
        }
    }

    // An explicit release is already authoritative. Sampling backend time is
    // only required before reclaiming a live lease whose age could be skewed.
    debug!(ref_name, prior_holder = %existing.holder, "reclaiming available push lock");
    match update(store, object_path, body, reclaim_etag).await {
        Ok(etag) => Ok(ContendedAcquire::Acquired(etag)),
        Err(object_store::Error::AlreadyExists { .. })
        | Err(object_store::Error::Precondition { .. }) => {
            let (holder, expires_at_unix) = lock_holder_snapshot(store, object_path).await;
            Ok(ContendedAcquire::Held {
                holder,
                expires_at_unix,
            })
        }
        Err(source) => Err(store_error(object_path.as_ref(), source)),
    }
}

fn has_cas_token(etag: &UpdateVersion) -> bool {
    etag.e_tag.is_some() || etag.version.is_some()
}

async fn lock_holder_snapshot(
    store: &Arc<dyn ObjectStore>,
    object_path: &Path,
) -> (String, Option<u64>) {
    match get_with_version_and_modified(store, object_path).await {
        Ok((body, _, last_modified)) => match serde_json::from_slice::<PushLockPayload>(&body) {
            Ok(payload) => {
                let expires_at_unix = authoritative_expiry(&payload, last_modified);
                (payload.holder, expires_at_unix)
            }
            Err(_) => (String::new(), None),
        },
        Err(_) => (String::new(), None),
    }
}

async fn lease_is_claimed(store: &Arc<dyn ObjectStore>, path: &str) -> Result<bool> {
    let object_path = Path::from(path);
    let (body, _) = match get_with_version(store, &object_path).await {
        Ok(lock) => lock,
        Err(object_store::Error::NotFound { .. }) => return Ok(false),
        Err(source) => return Err(store_error(path, source)),
    };
    deserialize_payload(path, &body).map(|payload| !payload.is_released())
}

pub(crate) async fn release_with_known_etag(
    store: &Arc<dyn ObjectStore>,
    path: &str,
    holder: &str,
    etag: Option<UpdateVersion>,
) -> Result<()> {
    retry_coordination_operation(path, holder, || {
        release_with_known_etag_once(store, path, holder, etag.clone())
    })
    .await
}

async fn release_with_known_etag_once(
    store: &Arc<dyn ObjectStore>,
    path: &str,
    holder: &str,
    etag: Option<UpdateVersion>,
) -> Result<()> {
    if let Some(etag) = etag
        && has_cas_token(&etag)
    {
        let object_path = Path::from(path);
        let body = serialize_payload(path, &PushLockPayload::released(holder))?;
        return match update(store, &object_path, body, etag).await {
            Ok(version) => {
                if has_cas_token(&version)
                    && let Ok(mut releases) = RELEASES.lock()
                {
                    if releases.len() == 256 {
                        releases.pop_front();
                    }
                    releases.push_back(Released {
                        store: Arc::downgrade(store),
                        path: path.to_owned(),
                        version,
                    });
                }
                Ok(())
            }

            Err(object_store::Error::AlreadyExists { .. })
            | Err(object_store::Error::Precondition { .. }) => {
                release_if_holder(store, path, holder).await
            }
            Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(source) => Err(store_error(path, source)),
        };
    }
    release_if_holder(store, path, holder).await
}

pub(crate) async fn release_if_holder(
    store: &Arc<dyn ObjectStore>,
    path: &str,
    holder: &str,
) -> Result<()> {
    retry_coordination_operation(path, holder, || {
        release_if_holder_checked(store, path, holder)
    })
    .await
    .map(|_| ())
}

async fn retry_coordination_operation<T, F, Fut>(
    path: &str,
    holder: &str,
    operation: F,
) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    retry_coordination_operation_with_deadline(path, holder, None, operation).await
}

async fn retry_coordination_operation_until<T, F, Fut>(
    path: &str,
    holder: &str,
    deadline: Instant,
    operation: F,
) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    retry_coordination_operation_with_deadline(path, holder, Some(deadline), operation).await
}

async fn retry_coordination_operation_with_deadline<T, F, Fut>(
    path: &str,
    holder: &str,
    deadline: Option<Instant>,
    mut operation: F,
) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let mut attempt = 0_u32;
    let mut last_error = None;
    loop {
        let result = match deadline {
            Some(deadline) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(coordination_retry_deadline(path, last_error.take()));
                }
                match tokio::time::timeout(remaining, operation()).await {
                    Ok(result) => result,
                    Err(_) => return Err(coordination_retry_deadline(path, last_error.take())),
                }
            }
            None => operation().await,
        };
        match result {
            Ok(value) => return Ok(value),
            Err(error)
                if coordination_error_is_retryable(&error)
                    && attempt + 1 < COORDINATION_RETRY_MAX_ATTEMPTS =>
            {
                let delay = coordination_retry_delay(path, holder, attempt);
                debug!(
                    lock_path = %path,
                    retry_attempt = attempt + 1,
                    retry_limit = COORDINATION_RETRY_MAX_ATTEMPTS,
                    delay_ms = delay.as_millis(),
                    "retrying transient coordination operation"
                );
                if let Some(deadline) = deadline {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if delay >= remaining {
                        return Err(coordination_retry_deadline(path, Some(error)));
                    }
                }
                last_error = Some(error);
                tokio::time::sleep(delay).await;
                attempt += 1;
            }
            Err(error) => return Err(error),
        }
    }
}

fn coordination_retry_deadline(path: &str, source: Option<CoordinationError>) -> CoordinationError {
    let source = source.unwrap_or_else(|| CoordinationError::Configuration {
        key: path.to_owned(),
        origin: "coordination operation timed out before completion".to_owned(),
    });
    CoordinationError::RetryDeadline {
        path: path.to_owned(),
        source: Box::new(source),
    }
}

fn coordination_error_is_retryable(error: &CoordinationError) -> bool {
    matches!(
        error,
        CoordinationError::ObjectStore {
            source: object_store::Error::Generic { .. },
            ..
        }
    )
}

fn coordination_retry_delay(path: &str, holder: &str, attempt: u32) -> Duration {
    let mut hasher = blake3::Hasher::new();
    hasher.update(path.as_bytes());
    hasher.update(b"\0");
    hasher.update(holder.as_bytes());
    hasher.update(b"\0");
    hasher.update(&attempt.to_le_bytes());
    let digest = hasher.finalize();
    let mut random = [0_u8; 8];
    random.copy_from_slice(&digest.as_bytes()[..8]);
    let multiplier = 1_u64.checked_shl(attempt.min(6)).unwrap_or(u64::MAX);
    let bound = COORDINATION_RETRY_BASE_MILLIS
        .saturating_mul(multiplier)
        .min(COORDINATION_RETRY_CAP_MILLIS);
    let delay = u64::from_le_bytes(random) % bound.saturating_add(1);
    Duration::from_millis(delay)
}

async fn release_if_holder_checked(
    store: &Arc<dyn ObjectStore>,
    path: &str,
    holder: &str,
) -> Result<bool> {
    let object_path = Path::from(path);
    for attempt in 0..COORDINATION_RETRY_MAX_ATTEMPTS {
        let (body, etag) = match get_with_version(store, &object_path).await {
            Ok(lock) => lock,
            Err(object_store::Error::NotFound { .. }) => return Ok(true),
            Err(source) => return Err(store_error(path, source)),
        };
        let payload = deserialize_payload(path, &body)?;
        if payload.holder != holder {
            return Ok(false);
        }
        if payload.is_released() {
            return Ok(true);
        }
        let previous_etag = etag.e_tag.clone();
        let body = serialize_payload(path, &PushLockPayload::released(holder))?;
        match update(store, &object_path, body, etag).await {
            Ok(_) | Err(object_store::Error::NotFound { .. }) => return Ok(true),
            Err(object_store::Error::AlreadyExists { .. })
            | Err(object_store::Error::Precondition { .. }) => {
                // A late renewal can advance the token without changing holders.
                // Re-read and recheck ownership before retrying; a lost CAS alone
                // does not prove that this claim was released or replaced.
                if attempt + 1 == COORDINATION_RETRY_MAX_ATTEMPTS {
                    return Err(CoordinationError::CasConflict {
                        path: path.to_owned(),
                        expected_etag: previous_etag,
                    });
                }
                tokio::time::sleep(coordination_retry_delay(path, holder, attempt)).await;
            }
            Err(source) => return Err(store_error(path, source)),
        }
    }
    unreachable!("coordination release has a nonzero attempt bound")
}

async fn expire_stale_lock_at(
    store: &Arc<dyn ObjectStore>,
    object_path: &Path,
    path: &str,
    now: i64,
) -> Result<bool> {
    let (body, etag, last_modified) = match get_with_version_and_modified(store, object_path).await
    {
        Ok(lock) => lock,
        Err(object_store::Error::NotFound { .. }) => return Ok(true),
        Err(source) => return Err(store_error(path, source)),
    };
    let payload = deserialize_payload(path, &body)?;
    if !lease_expired(&payload, last_modified, now) {
        return Ok(false);
    }
    let body = serialize_payload(path, &PushLockPayload::released(&payload.holder))?;
    match update(store, object_path, body, etag).await {
        Ok(_) | Err(object_store::Error::NotFound { .. }) => Ok(true),
        Err(object_store::Error::AlreadyExists { .. })
        | Err(object_store::Error::Precondition { .. }) => Ok(false),
        Err(source) => Err(store_error(path, source)),
    }
}

pub(crate) async fn create_strict(
    store: &Arc<dyn ObjectStore>,
    path: &Path,
    body: Bytes,
) -> object_store::Result<UpdateVersion> {
    store
        .put_opts(path, body.into(), PutOptions::from(PutMode::Create))
        .await
        .map(Into::into)
}

pub(crate) async fn get_with_version(
    store: &Arc<dyn ObjectStore>,
    path: &Path,
) -> object_store::Result<(Bytes, UpdateVersion)> {
    get_with_version_and_modified(store, path)
        .await
        .map(|(body, version, _)| (body, version))
}

pub(crate) async fn get_with_version_and_modified(
    store: &Arc<dyn ObjectStore>,
    path: &Path,
) -> object_store::Result<(Bytes, UpdateVersion, i64)> {
    let result = store.get(path).await?;
    let version = UpdateVersion {
        e_tag: result.meta.e_tag.clone(),
        version: result.meta.version.clone(),
    };
    let last_modified = result.meta.last_modified.timestamp();
    Ok((result.bytes().await?, version, last_modified))
}

pub(crate) async fn update(
    store: &Arc<dyn ObjectStore>,
    path: &Path,
    body: Bytes,
    version: UpdateVersion,
) -> object_store::Result<UpdateVersion> {
    store
        .put_opts(
            path,
            body.into(),
            PutOptions::from(PutMode::Update(version)),
        )
        .await
        .map(Into::into)
}

pub(crate) fn store_error(path: &str, source: object_store::Error) -> CoordinationError {
    CoordinationError::ObjectStore {
        path: path.to_owned(),
        source,
    }
}

pub(crate) fn serialize_payload(path: &str, payload: &PushLockPayload) -> Result<Bytes> {
    serde_json::to_vec(payload)
        .map(Bytes::from)
        .map_err(|source| CoordinationError::Serialize {
            key: path.to_owned(),
            context: "push lock payload",
            source,
        })
}

pub(crate) fn deserialize_payload(path: &str, body: &[u8]) -> Result<PushLockPayload> {
    serde_json::from_slice(body).map_err(|source| CoordinationError::MalformedPushLock {
        path: path.to_owned(),
        source,
    })
}

pub(crate) fn generate_holder_id() -> String {
    // PIDs and wall clocks can coincide across hosts and container namespaces.
    format!("pid-{}-{}", std::process::id(), uuid::Uuid::now_v7())
}

fn lease_expiry(ttl: Duration) -> Result<u64> {
    unix_now()
        .checked_add(ttl.as_secs())
        .ok_or_else(|| CoordinationError::Configuration {
            key: "lease duration exceeds the Unix expiry range".into(),
            origin: "push lock".into(),
        })
}

/// Returns the current Unix timestamp in seconds.
#[must_use]
pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs()
}

#[cfg(test)]
#[path = "push_lock_tests.rs"]
mod tests;
