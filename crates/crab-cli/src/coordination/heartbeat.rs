//! Background task that periodically extends a push lock's TTL.
//!
//! While an operation is in progress, [`LockHeartbeat`] delegates renewal
//! to the shared lock owner. Lost or released ownership and exhausted
//! bounded retries cancel the operation via a [`CancellationToken`].
//!
use std::time::Duration;

use crab_coordination::PushLock;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{debug, error};

use crate::storage::store::Store;

/// Minimum heartbeat interval (seconds).
const MIN_INTERVAL_SECS: u64 = 10;

/// Background task that periodically extends a push lock's TTL.
///
/// Spawn via [`LockHeartbeat::spawn`]; stop via [`LockHeartbeat::stop`].
/// Lost or released ownership and exhausted bounded retries cancel the
/// associated operation through `push_cancel`.
pub struct LockHeartbeat {
    cancel: CancellationToken,
    handle: Option<JoinHandle<()>>,
}

impl LockHeartbeat {
    /// Spawn a heartbeat task for the given lock.
    ///
    /// `interval` is clamped to `[10, ttl - 10]` seconds. The heartbeat
    /// runs until explicitly stopped or until it detects the lock has
    /// been stolen, deleted, or released, or renewal fails.
    pub fn spawn(
        store: Store,
        lock_path: String,
        holder: String,
        ttl: Duration,
        interval: Duration,
        push_cancel: CancellationToken,
    ) -> Self {
        Self::spawn_with_stop(
            store,
            lock_path,
            holder,
            ttl,
            interval,
            push_cancel.clone(),
            push_cancel,
        )
    }

    /// Spawn a heartbeat whose lifetime is independent from operation
    /// cancellation.
    ///
    /// `push_cancel` is still cancelled when the lock is stolen or lost, but
    /// cancelling it does not stop the heartbeat. The separate `stop_cancel`
    /// token is used by maintenance owners that must keep renewing while a
    /// cancelled blocking operation unwinds and releases its lock.
    pub fn spawn_with_stop(
        store: Store,
        lock_path: String,
        holder: String,
        ttl: Duration,
        interval: Duration,
        push_cancel: CancellationToken,
        stop_cancel: CancellationToken,
    ) -> Self {
        let interval = clamp_interval(interval, ttl);
        let cancel = CancellationToken::new();
        let cancel_clone = cancel.clone();
        let push_cancel_clone = push_cancel.clone();
        let stop_cancel_clone = stop_cancel.clone();

        let handle = tokio::spawn(async move {
            heartbeat_loop(
                store,
                lock_path,
                holder,
                ttl,
                interval,
                push_cancel_clone,
                stop_cancel_clone,
                cancel_clone,
            )
            .await;
        });

        Self {
            cancel,
            handle: Some(handle),
        }
    }

    /// Stop the heartbeat task and wait for it to exit.
    pub async fn stop(mut self) {
        self.cancel.cancel();
        // Join the current bounded renewal before the caller releases its
        // lock; dropping an in-flight request leaves its result uncertain.
        if let Some(handle) = self.handle.take() {
            let _ = handle.await;
        }
    }

    /// Fire the cancellation token without awaiting the task.
    ///
    /// Safe to call from a synchronous `Drop` impl to stop the heartbeat
    /// from extending the lock during unwind. The background task will
    /// notice the cancellation at its next poll and exit.
    pub fn cancel(&self) {
        self.cancel.cancel();
    }
}

impl Drop for LockHeartbeat {
    fn drop(&mut self) {
        // Ensure the background task stops extending the lock when the
        // pipeline is torn down, including on panic. If `stop()` was
        // already called, the handle is already taken and this is a
        // no-op beyond the idempotent cancel.
        self.cancel.cancel();
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

/// Clamp the heartbeat interval to `[10, ttl - 10]` seconds.
///
/// If `ttl` is too small for a meaningful range (≤ 20s), the interval
/// is set to `MIN_INTERVAL_SECS`.
fn clamp_interval(interval: Duration, ttl: Duration) -> Duration {
    let ttl_secs = ttl.as_secs();
    let max_secs = ttl_secs.saturating_sub(MIN_INTERVAL_SECS);
    let clamped = interval
        .as_secs()
        .max(MIN_INTERVAL_SECS)
        .min(max_secs.max(MIN_INTERVAL_SECS));
    Duration::from_secs(clamped)
}

/// Core heartbeat loop. Runs until cancelled or until the lock is lost.
async fn heartbeat_loop(
    store: Store,
    lock_path: String,
    holder: String,
    ttl: Duration,
    interval: Duration,
    push_cancel: CancellationToken,
    stop_cancel: CancellationToken,
    self_cancel: CancellationToken,
) {
    loop {
        // Sleep for the heartbeat interval, but wake early if either
        // the push or the heartbeat itself is cancelled.
        tokio::select! {
            () = tokio::time::sleep(interval) => {}
            () = self_cancel.cancelled() => {
                debug!(lock_path = %lock_path, "heartbeat stopped");
                return;
            }
            () = stop_cancel.cancelled() => {
                debug!(lock_path = %lock_path, "heartbeat stop requested");
                return;
            }
        }

        // After waking, check cancellation before doing any I/O.
        if self_cancel.is_cancelled() || stop_cancel.is_cancelled() {
            return;
        }

        match PushLock::renew_if_holder(store.inner(), &lock_path, &holder, ttl).await {
            Ok(()) => {
                debug!(lock_path = %lock_path, "heartbeat extended lock TTL");
            }
            Err(error) => {
                error!(
                    lock_path = %lock_path,
                    %error,
                    "push lock renewal failed, cancelling operation"
                );
                push_cancel.cancel();
                return;
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#[path = "heartbeat_tests.rs"]
mod tests;
