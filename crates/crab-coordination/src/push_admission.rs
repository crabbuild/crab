//! Bounded object-store admission for repository push pipelines.

use std::sync::Arc;
use std::time::Duration;

use object_store::path::Path;
use object_store::{ObjectStore, UpdateVersion};
use tracing::warn;

use crate::error::{CoordinationError, Result};
use crate::gc_fence::GcFenceLease;
use crate::push_lock::{
    BackendClock, PushLockPayload, create_strict, deserialize_payload,
    get_with_version_and_modified, push_locks_prefix, serialize_payload, store_error, unix_now,
    update,
};

/// Contender that reserves one or more fixed push-admission slots.
pub struct PushAdmissionTicket {
    store: Arc<dyn ObjectStore>,
    prefix: String,
    holder: String,
    capacity: usize,
    required_slots: usize,
    lease_ttl: Duration,
    attempt: usize,
    occupied_slots: usize,
    backend_clock: BackendClock,
    leases: Vec<(String, Option<UpdateVersion>)>,
    acquire_gc_fences: bool,
    global_domain: Option<String>,
    global_fence: Option<GcFenceLease>,
    repo_fence: Option<GcFenceLease>,
    released: bool,
}

impl PushAdmissionTicket {
    /// Creates a contender for one repository's bounded admission slots.
    pub fn new(
        store: &Arc<dyn ObjectStore>,
        prefix: &str,
        capacity: usize,
        lease_ttl: Duration,
    ) -> Result<Self> {
        Self::new_weighted(store, prefix, capacity, 1, lease_ttl)
    }

    /// Creates a contender that must reserve `required_slots` together.
    ///
    /// # Errors
    ///
    /// Returns a configuration error for an invalid capacity, reservation
    /// width, repository prefix, or lease lifetime.
    pub fn new_weighted(
        store: &Arc<dyn ObjectStore>,
        prefix: &str,
        capacity: usize,
        required_slots: usize,
        lease_ttl: Duration,
    ) -> Result<Self> {
        Self::new_weighted_with_global(store, prefix, None, capacity, required_slots, lease_ttl)
    }

    /// Creates a weighted admission contender that also protects a global
    /// content domain. The global domain is acquired before the repository
    /// domain and released after it, preventing bucket-sweep races.
    pub fn new_weighted_with_global(
        store: &Arc<dyn ObjectStore>,
        prefix: &str,
        global_domain: Option<&str>,
        capacity: usize,
        required_slots: usize,
        lease_ttl: Duration,
    ) -> Result<Self> {
        Self::new_weighted_inner(
            store,
            prefix,
            global_domain,
            capacity,
            required_slots,
            lease_ttl,
            true,
        )
    }

    /// Creates a weighted capacity contender beneath caller-owned GC fences.
    ///
    /// The caller must retain both repository and global writer fences until
    /// this ticket is released. This avoids duplicating those claims when
    /// publication admission already owns them.
    pub fn new_weighted_with_existing_fences(
        store: &Arc<dyn ObjectStore>,
        prefix: &str,
        capacity: usize,
        required_slots: usize,
        lease_ttl: Duration,
    ) -> Result<Self> {
        Self::new_weighted_inner(
            store,
            prefix,
            None,
            capacity,
            required_slots,
            lease_ttl,
            false,
        )
    }

    fn new_weighted_inner(
        store: &Arc<dyn ObjectStore>,
        prefix: &str,
        global_domain: Option<&str>,
        capacity: usize,
        required_slots: usize,
        lease_ttl: Duration,
        acquire_gc_fences: bool,
    ) -> Result<Self> {
        if capacity == 0 {
            return Err(CoordinationError::Configuration {
                key: capacity.to_string(),
                origin: "push admission capacity must be positive".to_owned(),
            });
        }
        if required_slots == 0 || required_slots > capacity {
            return Err(CoordinationError::Configuration {
                key: required_slots.to_string(),
                origin: format!("push admission required slots must be between 1 and {capacity}"),
            });
        }
        validate_ttl(lease_ttl)?;

        Ok(Self {
            store: Arc::clone(store),
            prefix: push_admission_prefix(prefix)?,
            holder: crate::push_lock::generate_holder_id(),
            capacity,
            required_slots,
            lease_ttl,
            attempt: 0,
            occupied_slots: 0,
            backend_clock: BackendClock::default(),
            leases: Vec::with_capacity(required_slots),
            acquire_gc_fences,
            global_domain: global_domain.map(str::to_owned),
            global_fence: None,
            repo_fence: None,
            released: false,
        })
    }

    /// Attempts to acquire the required slots without listing repository objects.
    /// Partial reservations are released before returning `false` or an error.
    pub async fn try_admit(&mut self) -> Result<bool> {
        if self.leases.len() == self.required_slots {
            return Ok(true);
        }
        if !self.leases.is_empty() {
            return Err(CoordinationError::Configuration {
                key: self.prefix.clone(),
                origin: "push admission contender retained a partial reservation".to_owned(),
            });
        }

        let body = serialize_payload(
            &self.prefix,
            &PushLockPayload::new(
                &self.holder,
                unix_now().saturating_add(self.lease_ttl.as_secs()),
                self.lease_ttl.as_secs(),
            ),
        )?;
        let offset = slot_offset(&self.holder, self.attempt, self.capacity);
        self.attempt = self.attempt.saturating_add(1);
        let mut live = Vec::with_capacity(self.capacity);

        for step in 0..self.capacity {
            let path = Path::from(push_admission_slot_path(
                &self.prefix,
                (offset + step) % self.capacity,
            ));
            let (existing_body, version, last_modified) =
                match get_with_version_and_modified(&self.store, &path).await {
                    Ok(existing) => existing,
                    Err(object_store::Error::NotFound { .. }) => {
                        match create_strict(&self.store, &path, body.clone()).await {
                            Ok(etag) => {
                                self.admit(path, etag);
                                if self.is_admitted() {
                                    return self.finish_admission().await;
                                }
                            }
                            Err(error) if is_cas_conflict(&error) => continue,
                            Err(source) => {
                                return self
                                    .abort_partial(store_error(path.as_ref(), source))
                                    .await;
                            }
                        }
                        continue;
                    }
                    Err(source) => {
                        return self.abort_partial(store_error(path.as_ref(), source)).await;
                    }
                };
            let payload = match deserialize_payload(path.as_ref(), &existing_body) {
                Ok(payload) => payload,
                Err(error) => return self.abort_partial(error).await,
            };
            if payload.is_released() {
                match update(&self.store, &path, body.clone(), version).await {
                    Ok(etag) => {
                        self.admit(path, etag);
                        if self.is_admitted() {
                            return self.finish_admission().await;
                        }
                    }
                    Err(error) if is_cas_conflict(&error) => continue,
                    Err(source) => {
                        return self.abort_partial(store_error(path.as_ref(), source)).await;
                    }
                }
                continue;
            }
            live.push((path, payload, version, last_modified));
        }

        self.occupied_slots = live.len().saturating_add(self.leases.len());
        if live.is_empty() {
            self.release_acquired().await?;
            return Ok(false);
        }
        let now = match self.backend_now().await {
            Ok(now) => now,
            Err(error) => return self.abort_partial(error).await,
        };
        for (path, payload, version, last_modified) in live {
            if !lease_expired(&payload, last_modified, now) {
                continue;
            }
            match update(&self.store, &path, body.clone(), version).await {
                Ok(etag) => {
                    self.admit(path, etag);
                    if self.is_admitted() {
                        return self.finish_admission().await;
                    }
                }
                Err(error) if is_cas_conflict(&error) => {}
                Err(source) => {
                    return self.abort_partial(store_error(path.as_ref(), source)).await;
                }
            }
        }
        self.release_acquired().await?;
        Ok(false)
    }

    /// Extends an active permit's lease.
    pub async fn renew(&mut self) -> Result<()> {
        if !self.is_admitted() {
            return Err(CoordinationError::Configuration {
                key: self.prefix.clone(),
                origin: "cannot renew an unadmitted push contender".to_owned(),
            });
        }
        self.update_lease_duration(self.lease_ttl).await?;
        if let Some(fence) = &self.global_fence {
            fence.renew().await?;
        }
        if let Some(fence) = &self.repo_fence {
            fence.renew().await?;
        }
        Ok(())
    }

    /// Releases this writer's slots for other pushes.
    pub async fn release(mut self) -> Result<()> {
        let result = self.release_acquired().await;
        self.released = result.is_ok();
        result
    }

    /// Leaves the acquired slots unavailable for a bounded backend cooldown.
    ///
    /// # Errors
    ///
    /// Returns an error when the ticket is not admitted, the cooldown is less
    /// than one second, ownership changed, or a slot update fails.
    pub async fn cool_down(mut self, cooldown: Duration) -> Result<()> {
        if !self.is_admitted() {
            return Err(CoordinationError::Configuration {
                key: self.prefix.clone(),
                origin: "cannot cool down an unadmitted push contender".to_owned(),
            });
        }
        validate_ttl(cooldown)?;
        self.release_fences().await?;
        self.update_lease_duration(cooldown).await?;
        self.released = true;
        Ok(())
    }

    /// Returns the permit lifetime used for active renewal.
    #[must_use]
    pub fn ttl(&self) -> Duration {
        self.lease_ttl
    }

    /// Returns the number of live slots observed in the last attempt.
    #[must_use]
    pub fn occupied_slots(&self) -> usize {
        self.occupied_slots
    }

    fn admit(&mut self, path: Path, etag: UpdateVersion) {
        self.leases.push((path.as_ref().to_owned(), Some(etag)));
        self.occupied_slots = self.capacity;
    }

    fn is_admitted(&self) -> bool {
        self.leases.len() == self.required_slots
    }

    async fn release_acquired(&mut self) -> Result<()> {
        let mut failed = Vec::new();
        let mut first_error = None;
        for (path, etag) in std::mem::take(&mut self.leases) {
            if let Err(error) = crate::push_lock::release_with_known_etag(
                &self.store,
                &path,
                &self.holder,
                etag.clone(),
            )
            .await
            {
                failed.push((path, etag));
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
        self.leases = failed;
        let fence_result = self.release_fences().await;
        match (first_error, fence_result) {
            (Some(error), _) => Err(error),
            (None, Err(error)) => Err(error),
            (None, Ok(())) => Ok(()),
        }
    }

    async fn finish_admission(&mut self) -> Result<bool> {
        if !self.acquire_gc_fences {
            return Ok(true);
        }
        match self.acquire_fences().await {
            Ok(()) => Ok(true),
            Err(CoordinationError::GcFenceHeld { .. }) => {
                self.release_acquired().await?;
                Ok(false)
            }
            Err(error) => {
                self.release_acquired().await?;
                Err(error)
            }
        }
    }

    async fn acquire_fences(&mut self) -> Result<()> {
        if self.repo_fence.is_some() {
            return Ok(());
        }
        let repo_domain = self.repo_domain();
        let global_domain = self.global_domain.clone();
        let store = Arc::clone(&self.store);
        let lease_ttl = self.lease_ttl;
        // The bucket and repository fences protect disjoint GC domains; keep
        // both safety claims while allowing their object-store CAS to overlap.
        let (global_result, repo_result) = tokio::join!(
            async {
                match global_domain.as_deref() {
                    Some(domain) => GcFenceLease::acquire_writer(&store, domain, lease_ttl)
                        .await
                        .map(Some),
                    None => Ok(None),
                }
            },
            GcFenceLease::acquire_writer(&store, &repo_domain, lease_ttl),
        );

        match (global_result, repo_result) {
            (Ok(global_fence), Ok(repo_fence)) => {
                self.global_fence = global_fence;
                self.repo_fence = Some(repo_fence);
                Ok(())
            }
            (Ok(global_fence), Err(error)) => {
                if let Some(fence) = global_fence {
                    fence.release().await?;
                }
                Err(error)
            }
            (Err(error), Ok(repo_fence)) => {
                repo_fence.release().await?;
                Err(error)
            }
            (Err(error), Err(_repo_error)) => Err(error),
        }
    }

    async fn release_fences(&mut self) -> Result<()> {
        let repo_result = match self.repo_fence.take() {
            Some(fence) => fence.release().await,
            None => Ok(()),
        };
        let global_result = match self.global_fence.take() {
            Some(fence) => fence.release().await,
            None => Ok(()),
        };
        match repo_result {
            Err(error) => Err(error),
            Ok(()) => global_result,
        }
    }

    fn repo_domain(&self) -> String {
        self.prefix
            // GC fences are keyed by the repository root, not the nested
            // admission-slot object prefix.
            .strip_suffix("/locks/internal/push-admission/slots")
            .unwrap_or(&self.prefix)
            .to_owned()
    }

    async fn abort_partial<T>(&mut self, error: CoordinationError) -> Result<T> {
        self.release_acquired().await?;
        Err(error)
    }

    async fn update_lease_duration(&mut self, duration: Duration) -> Result<()> {
        for (path, etag) in &mut self.leases {
            let object_path = Path::from(path.as_str());
            let (body, version, _) = get_with_version_and_modified(&self.store, &object_path)
                .await
                .map_err(|source| store_error(path, source))?;
            let payload = deserialize_payload(path, &body)?;
            if payload.holder != self.holder || payload.is_released() {
                return Err(expired_ticket(path));
            }
            let body = serialize_payload(
                path,
                &PushLockPayload::new(
                    &self.holder,
                    unix_now().saturating_add(duration.as_secs()),
                    duration.as_secs(),
                ),
            )?;
            *etag = Some(
                update(&self.store, &object_path, body, version)
                    .await
                    .map_err(|source| store_error(path, source))?,
            );
        }
        Ok(())
    }

    async fn backend_now(&mut self) -> Result<i64> {
        self.backend_clock
            .now(&self.store, &Path::from(self.prefix.as_str()))
            .await
    }
}

impl Drop for PushAdmissionTicket {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        if self.leases.is_empty() {
            return;
        }
        let store = Arc::clone(&self.store);
        let holder = self.holder.clone();
        let leases = std::mem::take(&mut self.leases);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                for (path, etag) in leases {
                    if let Err(error) =
                        crate::push_lock::release_with_known_etag(&store, &path, &holder, etag)
                            .await
                    {
                        warn!(path, %error, "failed to release push admission slot on drop");
                    }
                }
            });
        }
        self.global_fence.take();
        self.repo_fence.take();
    }
}

/// Canonical object-key prefix for one repository's fixed admission slots.
pub fn push_admission_prefix(prefix: &str) -> Result<String> {
    Ok(format!(
        "{}/internal/push-admission/slots",
        push_locks_prefix(prefix)?
    ))
}

fn push_admission_slot_path(prefix: &str, slot: usize) -> String {
    format!("{prefix}/{slot}")
}

fn slot_offset(holder: &str, attempt: usize, capacity: usize) -> usize {
    let digest = blake3::hash(holder.as_bytes());
    let mut bytes = [0_u8; std::mem::size_of::<u64>()];
    bytes.copy_from_slice(&digest.as_bytes()[..std::mem::size_of::<u64>()]);
    (usize::try_from(u64::from_le_bytes(bytes)).unwrap_or(0) + attempt) % capacity
}

fn lease_expired(payload: &PushLockPayload, last_modified: i64, backend_now: i64) -> bool {
    if payload.lease_secs == 0 {
        return false;
    }
    let Ok(lease_secs) = i64::try_from(payload.lease_secs) else {
        return false;
    };
    last_modified.saturating_add(lease_secs) <= backend_now
}

fn validate_ttl(ttl: Duration) -> Result<()> {
    if ttl.as_secs() > 0 {
        return Ok(());
    }
    Err(CoordinationError::Configuration {
        key: ttl.as_secs().to_string(),
        origin: "push admission TTL must be at least one second".to_owned(),
    })
}

fn expired_ticket(path: &str) -> CoordinationError {
    CoordinationError::NotFound {
        path: path.to_owned(),
    }
}

fn is_cas_conflict(error: &object_store::Error) -> bool {
    matches!(
        error,
        object_store::Error::AlreadyExists { .. } | object_store::Error::Precondition { .. }
    )
}

#[cfg(test)]
#[path = "push_admission_tests.rs"]
mod tests;
