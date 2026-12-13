//! Renewal and draining ownership for captured reads.

use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};

use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tokio_util::task::{TaskTracker, task_tracker::TaskTrackerToken};

use crate::read_retention::{READ_RETENTION_TTL, ReadRetentionLease};
use crate::{CoordinationError, Result};

/// Owns conditional renewal and release of one acknowledged captured-read claim.
pub trait RetentionOwner: Send + 'static {
    fn path(&self) -> &str;

    /// Return the renewal time and the conservative read deadline.
    fn schedule(&self) -> Result<(Instant, Instant)>;

    fn renew<'life0, 'async_trait>(
        &'life0 mut self,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait;

    /// Release only the last acknowledged claim after all read pins drain.
    fn release<'async_trait>(
        self,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'async_trait>>
    where
        Self: 'async_trait;
}

#[async_trait::async_trait]
impl RetentionOwner for ReadRetentionLease {
    fn path(&self) -> &str {
        self.path().as_ref()
    }

    fn schedule(&self) -> Result<(Instant, Instant)> {
        let deadline = self.deadline()?;
        Ok((deadline - READ_RETENTION_TTL / 3, deadline))
    }

    async fn renew(&mut self) -> Result<()> {
        self.renew().await
    }

    async fn release(self) -> Result<()> {
        self.release().await
    }
}

/// Owns capture admission and all renewal/release tasks for one read session.
///
/// Call shutdown after backend requests stop. Drop requests shutdown, but the
/// Tokio runtime must remain alive until admitted captures and reads drain.
pub struct ReadRetentionSession(Arc<Session>);

struct Session {
    accepting: Mutex<bool>,
    stop: CancellationToken,
    tasks: TaskTracker,
    failure: Mutex<Option<Arc<CoordinationError>>>,
}

impl Default for ReadRetentionSession {
    fn default() -> Self {
        let tasks = TaskTracker::new();
        tasks.close();
        Self(Arc::new(Session {
            accepting: Mutex::new(true),
            stop: CancellationToken::new(),
            tasks,
            failure: Mutex::new(None),
        }))
    }
}

impl ReadRetentionSession {
    /// Admit a capture before its first asynchronous storage operation.
    pub fn capture(&self) -> Result<ReadRetentionCapture> {
        let accepting = self
            .0
            .accepting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !*accepting {
            return Err(CoordinationError::Configuration {
                key: "captured-read admission is closed".into(),
                origin: "read retention session".into(),
            });
        }
        Ok(ReadRetentionCapture {
            session: Arc::clone(&self.0),
            _admission: self.0.tasks.token(),
        })
    }

    /// Close admission, cancel reads, and await every admitted capture and release.
    /// Return the first unobserved failure after cleanup. Cancelling this wait
    /// does not interrupt cleanup or consume the failure.
    pub async fn shutdown(&self) -> Result<()> {
        self.close();
        self.0.tasks.wait().await;
        match self
            .0
            .failure
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            Some(error) => Err(CoordinationError::ReadRetentionFailed(error)),
            None => Ok(()),
        }
    }

    fn close(&self) {
        let mut accepting = self
            .0
            .accepting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *accepting = false;
        self.0.stop.cancel();
    }
}

impl Drop for ReadRetentionSession {
    fn drop(&mut self) {
        self.close();
    }
}

/// Keeps shutdown pending while a capture can still register a claim worker.
pub struct ReadRetentionCapture {
    session: Arc<Session>,
    _admission: TaskTrackerToken,
}

impl ReadRetentionCapture {
    /// Register a created claim before admitting any reads of its captured view.
    /// The capture caller still owns verification of the view before returning it.
    pub fn retain(self, lease: impl RetentionOwner) -> Result<RetainedRead> {
        let deadline = lease
            .schedule()
            .map_or_else(|_| Instant::now(), |(_, end)| end);
        let reads = TaskTracker::new();
        reads.close();
        let health = Arc::new(Health {
            path: lease.path().to_string(),
            state: Mutex::new(State {
                deadline,
                closed: false,
                failure: None,
            }),
            stop: self.session.stop.child_token(),
            reads,
        });
        let owner = RetainedRead(Arc::new(Owner {
            health: Arc::clone(&health),
            dropped: CancellationToken::new(),
        }));
        let dropped = owner.0.dropped.clone();
        let session = Arc::clone(&self.session);
        // The capture token keeps the closed tracker nonempty until the worker
        // is registered, including when shutdown raced with claim creation.
        self.session.tasks.spawn(async move {
            let outcome = renew_and_release(lease, &health, &dropped).await;
            if let Err(error) = outcome {
                let error = Arc::new(error);
                health.fail(Arc::clone(&error));
                session
                    .failure
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get_or_insert(error);
            }
        });
        owner.0.health.check()?;
        Ok(owner)
    }
}

/// Retains a captured view through clones, open files and generation replacement.
#[derive(Clone)]
pub struct RetainedRead(Arc<Owner>);

struct Owner {
    health: Arc<Health>,
    dropped: CancellationToken,
}

impl Drop for Owner {
    fn drop(&mut self) {
        self.dropped.cancel();
    }
}

impl RetainedRead {
    /// Admit a read that must remain pinned through all asynchronous workers.
    pub fn pin(&self) -> Result<Arc<ReadRetentionPin>> {
        let health = &self.0.health;
        let state = health
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        health.check_state(&state)?;
        Ok(Arc::new(ReadRetentionPin {
            health: Arc::clone(health),
            _admission: health.reads.token(),
        }))
    }
}

/// Prevents release while admitted reconstruction or its child workers remain.
pub struct ReadRetentionPin {
    health: Arc<Health>,
    _admission: TaskTrackerToken,
}

impl ReadRetentionPin {
    /// Reject closed, expired or failed retention before exposing read output.
    pub fn ensure_valid(&self) -> Result<()> {
        self.health.check()
    }

    /// Signals shutdown or lease loss to admitted read operations.
    #[must_use]
    pub fn cancellation(&self) -> &CancellationToken {
        &self.health.stop
    }
}

struct Health {
    path: String,
    state: Mutex<State>,
    stop: CancellationToken,
    reads: TaskTracker,
}

struct State {
    deadline: Instant,
    closed: bool,
    failure: Option<Arc<CoordinationError>>,
}

impl Health {
    fn check(&self) -> Result<()> {
        self.check_state(
            &self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    fn check_state(&self, state: &State) -> Result<()> {
        if let Some(error) = &state.failure {
            return Err(CoordinationError::ReadRetentionFailed(Arc::clone(error)));
        }
        if state.closed || self.stop.is_cancelled() || Instant::now() >= state.deadline {
            self.stop.cancel();
            return Err(self.lost());
        }
        Ok(())
    }

    fn lost(&self) -> CoordinationError {
        CoordinationError::ReadRetentionLost {
            path: self.path.clone(),
        }
    }

    fn close(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .closed = true;
        self.stop.cancel();
    }

    fn fail(&self, error: Arc<CoordinationError>) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .failure
            .get_or_insert(error);
        self.close();
    }
}

async fn renew_and_release(
    mut lease: impl RetentionOwner,
    health: &Health,
    dropped: &CancellationToken,
) -> Result<()> {
    let mut draining = false;
    let mut failure = None;
    loop {
        let (renew_at, deadline) = match lease.schedule() {
            Ok(schedule) => schedule,
            Err(error) => {
                let error = Arc::new(error);
                health.fail(Arc::clone(&error));
                failure = Some(error);
                health.reads.wait().await;
                break;
            }
        };
        tokio::select! {
            biased;
            () = health.reads.wait(), if draining => break,
            () = health.stop.cancelled(), if !draining => {
                health.close();
                draining = true;
            }
            () = dropped.cancelled(), if !draining => {
                health.close();
                draining = true;
            }
            () = tokio::time::sleep_until(renew_at) => {
                let renewed = renew_before(&mut lease, health, deadline).await;
                match renewed {
                    Ok(()) => {}
                    Err(error) => {
                        let error = Arc::new(error);
                        health.fail(Arc::clone(&error));
                        failure = Some(error);
                        health.reads.wait().await;
                        break;
                    }
                }
            }
        }
    }
    // A failed/uncertain renewal may have committed. Release only the last
    // acknowledged provider version; a conflict leaves conservative GC retention.
    let released = match tokio::time::timeout(READ_RETENTION_TTL / 2, lease.release()).await {
        Ok(result) => result,
        Err(_) => Err(health.lost()),
    };
    match failure {
        Some(error) => Err(CoordinationError::ReadRetentionFailed(error)),
        None => released,
    }
}

async fn renew_before(
    lease: &mut impl RetentionOwner,
    health: &Health,
    deadline: Instant,
) -> Result<()> {
    if Instant::now() >= deadline {
        return Err(health.lost());
    }
    tokio::time::timeout_at(deadline, lease.renew())
        .await
        .map_err(|_| health.lost())??;
    let (_, next) = lease.schedule()?;
    let mut state = health
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if Instant::now() >= deadline.min(next) {
        return Err(health.lost());
    }
    state.deadline = next;
    Ok(())
}

#[cfg(test)]
#[path = "read_retention_runtime_tests.rs"]
mod tests;
