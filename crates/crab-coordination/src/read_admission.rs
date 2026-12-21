//! Object-store admission for concurrent repository readers.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use object_store::ObjectStore;

use crate::error::{CoordinationError, Result};
use crate::push_lock::{PushLock, PushLockAcquireContext, internal_lock_path};

/// Default number of concurrent upload-pack sessions admitted per repository.
pub const DEFAULT_READ_ADMISSION_CAPACITY: usize = 16;

/// Default lease lifetime for one upload-pack admission slot.
pub const DEFAULT_READ_ADMISSION_TTL: Duration = Duration::from_secs(300);

const READ_ADMISSION_RESOURCE_PREFIX: &str = "git-read-admission";

/// One crash-reclaimable slot from a named, fixed-capacity admission class.
pub struct FixedSlotAdmissionTicket {
    prefix: String,
    resource_prefix: String,
    capacity: usize,
    lease_ttl: Duration,
    holder: String,
    attempt: usize,
    acquire_context: PushLockAcquireContext,
    lock: Option<PushLock>,
}

impl FixedSlotAdmissionTicket {
    /// Creates a contender for one named set of fixed admission slots.
    ///
    /// The storage prefix and resource prefix together define the shared
    /// admission domain. Every participant must use the same capacity and TTL.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinationError::Configuration`] when the capacity, lease
    /// lifetime, storage prefix, or resource prefix cannot define a valid slot.
    pub fn new(
        store: &Arc<dyn ObjectStore>,
        prefix: &str,
        resource_prefix: &str,
        capacity: usize,
        lease_ttl: Duration,
    ) -> Result<Self> {
        if capacity == 0 {
            return Err(CoordinationError::Configuration {
                key: capacity.to_string(),
                origin: "fixed-slot admission capacity must be positive".to_owned(),
            });
        }
        if lease_ttl.as_secs() == 0 {
            return Err(CoordinationError::Configuration {
                key: lease_ttl.as_secs().to_string(),
                origin: "fixed-slot admission TTL must be at least one second".to_owned(),
            });
        }
        internal_lock_path(prefix, &format!("{resource_prefix}-0"))?;

        Ok(Self {
            prefix: prefix.to_owned(),
            resource_prefix: resource_prefix.to_owned(),
            capacity,
            lease_ttl,
            holder: admission_holder(resource_prefix),
            attempt: 0,
            acquire_context: PushLockAcquireContext::new(Arc::clone(store)),
            lock: None,
        })
    }

    /// Tries one rotated slot without waiting behind an active holder.
    pub async fn try_admit(&mut self) -> Result<bool> {
        if self.lock.is_some() {
            return Ok(true);
        }

        let slot = slot_offset(&self.holder, self.attempt, self.capacity);
        self.attempt = self.attempt.saturating_add(1);
        self.try_admit_slot(slot).await
    }

    /// Attempt a caller-selected slot in this ticket's fixed inventory.
    /// The store still arbitrates every claim across competing replicas.
    pub async fn try_admit_slot(&mut self, slot: usize) -> Result<bool> {
        if slot >= self.capacity {
            return Err(CoordinationError::Configuration {
                key: slot.to_string(),
                origin: "admission slot outside fixed capacity".to_owned(),
            });
        }
        let resource = format!("{}-{slot}", self.resource_prefix);
        if let Some(lock) = &self.lock {
            return Ok(lock.path() == internal_lock_path(&self.prefix, &resource)?);
        }
        match self
            .acquire_context
            .try_acquire_internal(&self.prefix, &resource, self.lease_ttl)
            .await
        {
            Ok(lock) => {
                self.lock = Some(lock);
                Ok(true)
            }
            Err(CoordinationError::PushLockHeld { .. }) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Extends the active slot lease.
    pub async fn renew(&mut self) -> Result<()> {
        self.lock
            .as_mut()
            .ok_or_else(|| CoordinationError::Configuration {
                key: self.prefix.clone(),
                origin: "cannot renew an unadmitted fixed-slot contender".to_owned(),
            })?
            .renew()
            .await
    }

    /// Releases the active slot with a holder-checked CAS tombstone.
    pub async fn release(mut self) -> Result<()> {
        match self.lock.take() {
            Some(lock) => lock.release().await,
            None => Ok(()),
        }
    }

    /// Returns the active lease lifetime used by the renewal loop.
    #[must_use]
    pub const fn ttl(&self) -> Duration {
        self.lease_ttl
    }
}

/// A crash-reclaimable slot that bounds concurrent repository readers across
/// independent Crab processes and hosts.
pub struct ReadAdmissionTicket(FixedSlotAdmissionTicket);

impl ReadAdmissionTicket {
    /// Check default upload-pack slots for contention before optional background work.
    ///
    /// This is a scheduling hint only. Clocks can differ and readers can arrive
    /// between probes. Never use it to authorize publication or deletion.
    pub async fn readers_active(store: &Arc<dyn ObjectStore>, prefix: &str) -> Result<bool> {
        for slot in 0..DEFAULT_READ_ADMISSION_CAPACITY {
            let resource = format!("{READ_ADMISSION_RESOURCE_PREFIX}-{slot}");
            if PushLock::internal_lease_is_active(store, prefix, &resource).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Creates a reader for one repository's fixed admission slots.
    pub fn new(
        store: &Arc<dyn ObjectStore>,
        prefix: &str,
        capacity: usize,
        lease_ttl: Duration,
    ) -> Result<Self> {
        FixedSlotAdmissionTicket::new(
            store,
            prefix,
            READ_ADMISSION_RESOURCE_PREFIX,
            capacity,
            lease_ttl,
        )
        .map(Self)
    }

    /// Tries one rotated slot without waiting behind an active reader.
    pub async fn try_admit(&mut self) -> Result<bool> {
        self.0.try_admit().await
    }

    /// Extends the active slot lease.
    pub async fn renew(&mut self) -> Result<()> {
        self.0.renew().await
    }

    /// Releases the active slot with a holder-checked CAS tombstone.
    pub async fn release(self) -> Result<()> {
        self.0.release().await
    }

    /// Returns the active lease lifetime used by the renewal loop.
    #[must_use]
    pub const fn ttl(&self) -> Duration {
        self.0.ttl()
    }
}

fn admission_holder(resource_prefix: &str) -> String {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    format!(
        "{resource_prefix}-{}-{}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    )
}

fn slot_offset(holder: &str, attempt: usize, capacity: usize) -> usize {
    let digest = blake3::hash(holder.as_bytes());
    let mut bytes = [0_u8; std::mem::size_of::<u64>()];
    bytes.copy_from_slice(&digest.as_bytes()[..std::mem::size_of::<u64>()]);
    (u64::from_le_bytes(bytes) as usize + attempt) % capacity
}

#[cfg(test)]
#[path = "read_admission_tests.rs"]
mod tests;
