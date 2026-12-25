use futures_util::{StreamExt, TryStreamExt, stream::BoxStream};
use object_store::ObjectStoreExt;
use uuid::Uuid;

use super::*;

/// Each poll lists the pins of one domain.
const PIN_POLL: Duration = Duration::from_secs(1);

/// Durable GC protection for a publisher's unacknowledged decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PublicationPin {
    pub repository: Uuid,
    pub epoch: u64,
    pub attempt: Uuid,
}

fn prefix(domain: &str) -> Result<String> {
    Ok(format!(
        "{}/internal/publication-pins",
        push_locks_prefix(domain)?
    ))
}

impl PublicationPin {
    fn path(self, domain: &str) -> Result<Path> {
        Ok(Path::from(format!(
            "{}/{}/{}/{}",
            prefix(domain)?,
            self.repository,
            self.epoch,
            self.attempt
        )))
    }

    /// Stream the bounded key identities a recovery worker must consider.
    pub fn repositories<'a>(
        store: &'a Arc<dyn ObjectStore>,
        domain: &str,
    ) -> Result<BoxStream<'a, Result<Uuid>>> {
        let key = prefix(domain)?;
        let path = Path::from(key.clone());
        Ok(store
            .list(Some(&path))
            .map(move |entry| {
                let entry = entry.map_err(|source| store_error(&key, source))?;
                let repository = entry
                    .location
                    .as_ref()
                    .strip_prefix(&key)
                    .and_then(|value| value.strip_prefix('/'))
                    .and_then(|value| value.split('/').next())
                    .and_then(|value| Uuid::parse_str(value).ok())
                    .ok_or_else(|| malformed(&key, "invalid publication pin repository"))?;
                Ok(repository)
            })
            .boxed())
    }

    /// List a bounded batch of pins from displaced epochs for one repository.
    pub async fn displaced(
        store: &Arc<dyn ObjectStore>,
        domain: &str,
        repository: Uuid,
        epoch: u64,
    ) -> Result<Vec<Self>> {
        let key = format!("{}/{repository}", prefix(domain)?);
        let path = Path::from(key.clone());
        let mut entries = store.list(Some(&path));
        let mut result = Vec::new();
        for _ in 0..64 {
            let Some(entry) = entries
                .try_next()
                .await
                .map_err(|source| store_error(&key, source))?
            else {
                break;
            };
            let Some(relative) = entry
                .location
                .as_ref()
                .strip_prefix(&key)
                .and_then(|value| value.strip_prefix('/'))
            else {
                return Err(malformed(&key, "publication pin escaped its repository"));
            };
            let (owner, attempt) = relative
                .split_once('/')
                .ok_or_else(|| malformed(&key, "invalid publication pin key"))?;
            let owner: u64 = owner
                .parse()
                .map_err(|_| malformed(&key, "invalid publication pin epoch"))?;
            let attempt = Uuid::parse_str(attempt)
                .map_err(|_| malformed(&key, "invalid publication pin identity"))?;
            if owner < epoch {
                result.push(Self {
                    repository,
                    epoch: owner,
                    attempt,
                });
            }
        }
        Ok(result)
    }

    /// Create discovery first so owner replacement can find even a partial pair.
    /// The caller must drain both writes and retire on definite rejection.
    pub async fn protect(
        self,
        store: &Arc<dyn ObjectStore>,
        global: &str,
        repo: &str,
    ) -> Result<()> {
        for domain in [global, repo] {
            let path = self.path(domain)?;
            create_strict(store, &path, Bytes::new())
                .await
                .map_err(|source| store_error(path.as_ref(), source))?;
        }
        Ok(())
    }

    /// Protect uploads before reading either gate. A closed gate must see our
    /// pins or have finished before we capture any state. Only a Cell decision
    /// that checks this owner epoch may publish under this admission.
    pub async fn admit_upload(
        self,
        store: &Arc<dyn ObjectStore>,
        global: &str,
        repo: &str,
    ) -> Result<()> {
        if self.repository.is_nil() || self.attempt.is_nil() || repo == global {
            return Err(malformed(repo, "invalid publication admission"));
        }
        self.protect(store, global, repo).await?;
        let check = |domain, publisher| async move {
            let path = gc_fence_path(domain)?;
            for _ in 0..GC_FENCE_MAX_CAS_ATTEMPTS {
                let (control, version) = ready_control(store, &path).await?;
                if control.sweep.is_some() {
                    sweep::open_for_writer(store, &path, domain).await?;
                    continue;
                }
                if let Some(global) = publisher
                    && let Some(root) = &control.publication
                {
                    root.require(global)?;
                }
                if record_admission(store, &path, control, version, None, &mut false).await? {
                    return Ok(());
                }
            }
            Err(conflict(&path))
        };
        // Drain both CAS attempts before the caller can retire a partial pair.
        let (shared, local) = tokio::join!(check(global, None), check(repo, Some(global)));
        shared?;
        local?;
        Ok(())
    }

    /// Report a sweep or handoff that cannot finish while publication pins remain.
    ///
    /// An owner that keeps one pin across many publications must poll this, stop
    /// admitting work and retire the pin. The pin itself keeps deletion excluded.
    pub async fn blocks_gate(
        store: &Arc<dyn ObjectStore>,
        global: &str,
        repo: &str,
    ) -> Result<bool> {
        let closed = |domain| async move {
            let (control, _) = load_control(store, &gc_fence_path(domain)?).await?;
            Ok::<_, CoordinationError>(control.sweep.is_some())
        };
        let (shared, local) = tokio::try_join!(closed(global), closed(repo))?;
        Ok(shared || local)
    }

    /// Delete discovery last. Retry both deletes if the local result is uncertain.
    pub async fn retire_pair(
        self,
        store: &Arc<dyn ObjectStore>,
        global: &str,
        repo: &str,
    ) -> Result<()> {
        self.retire(store, repo).await?;
        self.retire(store, global).await
    }

    /// Release only a completed or durably fenced publication's exact pin.
    pub async fn retire(self, store: &Arc<dyn ObjectStore>, domain: &str) -> Result<()> {
        let path = self.path(domain)?;
        match store.delete(&path).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(source) => Err(store_error(path.as_ref(), source)),
        }
    }
}

impl GcFenceLease {
    /// Keep unpublished dependencies reachable for recovery after writer expiry.
    pub async fn pin_publication(&self, pin: PublicationPin) -> Result<()> {
        self.create_pin(pin).await?;
        self.renew().await
    }

    /// Pin global then repository content under two heartbeat-maintained writer leases.
    ///
    /// The caller must retire both pins on failure before abandoning the attempt.
    /// This checks live ownership after both PUTs without extending either lease.
    pub async fn pin_publication_pair(&self, repo: &Self, pin: PublicationPin) -> Result<()> {
        Self::pin_publications(&[[self, repo]], pin).await
    }

    /// Protect one ordered decision under every member's original GC leases.
    ///
    /// Both pins block a whole domain. All members must use the same physical
    /// repository and global root, and retain their own leases through dispatch.
    pub async fn pin_publications(pairs: &[[&Self; 2]], pin: PublicationPin) -> Result<()> {
        let Some(&[global, repo]) = pairs.first() else {
            return Err(malformed("publication-pins", "empty publication decision"));
        };
        let mut writers = Vec::new();
        for &[first, second] in pairs {
            if first.holder() == second.holder()
                || first.domain() != global.domain()
                || second.domain() != repo.domain()
            {
                return Err(malformed(
                    &first.inner.path,
                    "expected matching paired GC domains",
                ));
            }
            for writer in [first, second] {
                if !Arc::ptr_eq(&global.inner.store, &writer.inner.store)
                    || !matches!(writer.inner.claim, Claim::Writer { .. })
                {
                    return Err(malformed(
                        &writer.inner.path,
                        "expected writers on one backend",
                    ));
                }
                writers.push(writer);
            }
        }
        // Recovery discovers the repository pin through its global copy.
        // Leave heartbeats free to run during both potentially slow writes.
        global.create_pin(pin).await?;
        repo.create_pin(pin).await?;

        // Serialize with release and heartbeats in the same order for every
        // group, even if attempts share claims or arrive in reverse order.
        writers.sort_unstable_by_key(|writer| writer.holder());
        writers.dedup_by(|a, b| Arc::ptr_eq(&a.inner, &b.inner));
        let mut guards = Vec::with_capacity(writers.len());
        for writer in &writers {
            guards.push(writer.inner.operation.lock().await);
        }
        // A sweep may have entered during the PUTs. Prove the earliest
        // expiry is still live after reading every distinct writer slot.
        let checks = writers.iter().map(|writer| writer.writer_expiry());
        let expiries = futures_util::future::try_join_all(checks).await?;
        let (writer, expiry) = writers
            .iter()
            .zip(expiries)
            .min_by_key(|(_, expiry)| *expiry)
            .ok_or_else(|| global.inner.lost())?;
        writer.inner.validate_expiry(expiry).await
    }

    async fn writer_expiry(&self) -> Result<i64> {
        let inner = &self.inner;
        let Claim::Writer {
            path,
            offset,
            admitted,
            ..
        } = &inner.claim
        else {
            return Err(inner.lost());
        };
        let (control, _) = inner.control().await?;
        if inner.released.load(Ordering::Acquire)
            || control.schema_version != admitted.schema_version
        {
            return Err(inner.lost());
        }
        let (ledger, _) = load_ledger(&inner.store, path, &control).await?;
        let slot = &ledger.slots[*offset];
        slot.writer
            .as_ref()
            .filter(|writer| slot.epoch == admitted.epoch && writer.holder == inner.holder)
            .map(|writer| writer.expires_at_backend)
            .ok_or_else(|| inner.lost())
    }

    async fn create_pin(&self, pin: PublicationPin) -> Result<()> {
        if !matches!(self.inner.claim, Claim::Writer { .. }) {
            return Err(malformed(
                &self.inner.path,
                "publication pins require a writer lease",
            ));
        }
        let path = pin.path(&self.inner.domain)?;
        match create_strict(&self.inner.store, &path, Bytes::new()).await {
            Ok(_) => {}
            Err(source) if conditional_conflict(&source) => {}
            Err(source) => return Err(store_error(path.as_ref(), source)),
        }
        Ok(())
    }
}

// Keep transient claims under the existing barrier. Already deployed sweep
// and handoff readers must also refuse admission while a direct push is live.
const DIRECT: &str = "git-";

/// Private claim for one short, repository-only ref update.
#[must_use]
pub struct DirectGitPin {
    store: Arc<dyn ObjectStore>,
    key: Path,
    started: std::time::Instant,
    wall: std::time::SystemTime,
}

pub(super) fn eligible(name: &str) -> bool {
    name.starts_with("refs/heads/")
        && name.len() <= 256
        && crab_metadata::capsule_protocol::capsule_ref_name_from_key(
            &crab_metadata::capsule_protocol::capsule_ref_name_key(name),
        )
        .is_ok()
}

impl DirectGitPin {
    /// Publish before checking control. A closed gate either sees the pin
    /// in its post-close LIST or prevents this writer from entering.
    /// Uninitialized domains and occupied gates use normal ledger admission.
    pub async fn acquire(
        store: &Arc<dyn ObjectStore>,
        repo: &str,
        global: &str,
    ) -> Result<Option<Self>> {
        Ok(Self::acquire_registered(store, repo, global, None)
            .await?
            .map(|(pin, _)| pin))
    }

    /// Register a branch for revocation under the same CAS that admits its installer.
    pub async fn acquire_registered(
        store: &Arc<dyn ObjectStore>,
        repo: &str,
        global: &str,
        branch: Option<&str>,
    ) -> Result<Option<(Self, bool)>> {
        let path = gc_fence_path(repo)?;
        let key = Path::from(format!("{}/{DIRECT}{}", prefix(repo)?, Uuid::now_v7()));
        let pin = Self {
            store: Arc::clone(store),
            key,
            started: std::time::Instant::now(),
            wall: std::time::SystemTime::now(),
        };
        create_strict(store, &pin.key, Bytes::new())
            .await
            .map_err(|source| store_error(pin.key.as_ref(), source))?;
        let mut registered = false;
        let admission = pin
            .admit(
                &path,
                global,
                branch.filter(|name| eligible(name)),
                &mut registered,
            )
            .await;
        if matches!(admission, Ok(true)) {
            return Ok(Some((pin, registered)));
        }
        pin.release().await?;
        admission.map(|_| None)
    }

    async fn admit(
        &self,
        path: &str,
        global: &str,
        branch: Option<&str>,
        registered: &mut bool,
    ) -> Result<bool> {
        for _ in 0..GC_FENCE_MAX_CAS_ATTEMPTS {
            let (control, version) = match load_control(&self.store, path).await {
                Ok(pair) => pair,
                Err(CoordinationError::ObjectStore {
                    source: object_store::Error::NotFound { .. },
                    ..
                }) => return Ok(false),
                Err(error) => return Err(error),
            };
            if !control.ready || control.sweep.is_some() {
                return Ok(false);
            }
            if let Some(root) = &control.publication {
                root.require(global)?;
            }
            if record_admission(&self.store, path, control, version, branch, registered).await? {
                return Ok(self.live());
            }
        }
        Err(conflict(path))
    }

    /// Bound admission from before creation, including a delayed PUT response.
    /// A suspended or cancelled publisher must not start a late ref CAS.
    pub fn live(&self) -> bool {
        self.started.elapsed() < DEFAULT_GC_FENCE_TTL
            && self
                .wall
                .elapsed()
                .is_ok_and(|age| age < DEFAULT_GC_FENCE_TTL)
    }

    /// Retire only this attempt, after all started writes have drained.
    pub async fn release(self) -> Result<()> {
        match self.store.delete(&self.key).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(source) => Err(store_error(self.key.as_ref(), source)),
        }
    }
}

// Pin-based writers leave the same history evidence in both GC domains.
async fn record_admission(
    store: &Arc<dyn ObjectStore>,
    path: &str,
    mut control: Control,
    version: UpdateVersion,
    branch: Option<&str>,
    registered: &mut bool,
) -> Result<bool> {
    if control.epoch == u64::MAX || control.slot_limit() < 2 {
        return Err(malformed(path, "fence history exhausted"));
    }
    let before = control.direct_refs.len();
    *registered = branch.is_some_and(|name| {
        control.direct_refs.contains(name)
            || (before < GC_FENCE_MAX_WRITERS && control.direct_refs.insert(name.to_owned()))
    });
    if control.direct_epoch == control.epoch && before == control.direct_refs.len() {
        return Ok(true);
    }
    // Pin removal must not hide a push from a paused GC journal.
    // One CAS invalidates every plan sealed before this open interval.
    // A competing gate or writer requires a fresh authority check.
    control.direct_epoch = control.epoch;
    match update(store, &Path::from(path), encode(path, &control)?, version).await {
        Ok(_) => Ok(true),
        Err(error) if conditional_conflict(&error) => Ok(false),
        Err(source) => Err(store_error(path, source)),
    }
}

/// Wait up to `drain` for publications that a closed gate caught to retire their pins.
///
/// A repository owner can keep one pin while pushes arrive. It only learns from the
/// closed gate that it has to stop, so failing at once would starve every sweep.
pub(super) async fn drained(
    store: &Arc<dyn ObjectStore>,
    domain: &str,
    epoch: u64,
    backend_now: i64,
    drain: Duration,
) -> Result<()> {
    let started = std::time::Instant::now();
    loop {
        match ensure_empty(store, domain, epoch, backend_now).await {
            Err(CoordinationError::Configuration { .. }) if started.elapsed() < drain => {
                tokio::time::sleep(PIN_POLL).await;
            }
            result => return result,
        }
    }
}

async fn ensure_empty(
    store: &Arc<dyn ObjectStore>,
    domain: &str,
    epoch: u64,
    backend_now: i64,
) -> Result<()> {
    let path = Path::from(prefix(domain)?);
    let direct = format!("{path}/{DIRECT}");
    let mut entries = store.list(Some(&path));
    while let Some(object) = entries
        .try_next()
        .await
        .map_err(|source| store_error(path.as_ref(), source))?
    {
        let key = object.location.as_ref();
        // Cellar decisions never expire. Only an empty, single-use direct
        // claim can be retired after its entire backend-clock quarantine.
        if object.size != 0
            || !key.strip_prefix(&direct).is_some_and(|id| {
                Uuid::try_parse(id)
                    .is_ok_and(|uuid| uuid.get_version_num() == 7 && uuid.to_string() == id)
            })
        {
            return Err(CoordinationError::Configuration {
                key: key.to_owned(),
                origin: "GC is blocked by an unresolved publication".into(),
            });
        }
        let writer = Holder::new(key, object.last_modified.timestamp(), DEFAULT_GC_FENCE_TTL)?;
        // A forward jump on just the backend must not let a sweeper evict
        // an active publisher. Local time can only delay cleanup.
        let modified = std::time::SystemTime::from(object.last_modified);
        if writer.blocks(backend_now)
            || !modified
                .elapsed()
                .is_ok_and(|age| age >= DEFAULT_GC_FENCE_TTL + DEFAULT_GC_FENCE_QUARANTINE)
        {
            return Err(held(domain, &writer, false, epoch));
        }
        match store.delete(&object.location).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => {}
            Err(source) => return Err(store_error(key, source)),
        }
    }
    Ok(())
}
