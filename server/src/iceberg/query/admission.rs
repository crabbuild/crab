//! Bound the coordinator queue before contenders acquire Git read capacity.
use super::{CatalogError, Duration, Server, busy, read_admission};
use crate::cells::{
    directory::sql_quota::{ACCOUNT_LIMIT, ORG_LIMIT},
    runtime::SERVING_LEASE,
};
use std::sync::{Arc, Mutex};
use tokio::sync::OwnedSemaphorePermit;
use uuid::Uuid;

#[derive(Default)]
pub(in crate::iceberg) struct Queue(Mutex<Vec<Entry>>);

struct Entry {
    user: blake3::Hash,
    org: Option<Uuid>,
    id: Uuid,
    opening: Option<Uuid>,
}

pub(super) struct Ticket(Arc<Queue>, Uuid);

impl Queue {
    pub(super) fn enter(
        self: &Arc<Self>,
        user: blake3::Hash,
        org: Option<Uuid>,
    ) -> Result<Ticket, CatalogError> {
        let mut queue = self.0.lock().map_err(|_| busy())?;
        // Include waiters. One account cannot occupy every slot on a four-slot replica.
        if queue.len() >= 8 {
            return Err(busy());
        }
        if queue.iter().filter(|item| item.user == user).count() >= ACCOUNT_LIMIT
            || org.is_some() && queue.iter().filter(|item| item.org == org).count() >= ORG_LIMIT
        {
            return Err(CatalogError::QuotaExceeded);
        }
        let ticket = Uuid::now_v7();
        queue.push(Entry {
            user,
            org,
            id: ticket,
            opening: None,
        });
        Ok(Ticket(self.clone(), ticket))
    }
}

impl Ticket {
    pub(super) async fn acquire(
        &self,
        server: &Server,
        background: bool,
    ) -> Result<
        (
            OwnedSemaphorePermit,
            read_admission::Admission,
            Option<OwnedSemaphorePermit>,
        ),
        CatalogError,
    > {
        let pressure = &server.iceberg.pressure;
        let queue = async {
            loop {
                if !server.accepts_query_work() || !pressure.ready(background).await {
                    return Err(busy());
                }
                // Wait for the class quota first. A queued background query
                // must never hold the interactive slot or a Git read permit.
                let class = if background {
                    Some(
                        server
                            .iceberg
                            .background
                            .clone()
                            .acquire_owned()
                            .await
                            .map_err(|_| busy())?,
                    )
                } else {
                    None
                };
                let worker = server
                    .iceberg
                    .queries
                    .clone()
                    .acquire_owned()
                    .await
                    .map_err(|_| busy())?;
                let bulk = read_admission::acquire_query(server).await.map_err(|_| {
                    CatalogError::Unavailable("SQL read capacity is busy. Retry shortly.".into())
                })?;
                if !server.accepts_query_work() {
                    return Err(busy());
                }
                // Pressure can change while awaiting a slot. Release both
                // permits before sleeping so existing work can finish.
                if !(pressure.stalled() || background && pressure.local_only()) {
                    return Ok((worker, bulk, class));
                }
            }
        };
        tokio::select! {
            biased;
            _ = server.cancellation.cancelled() => Err(busy()),
            result = tokio::time::timeout(SERVING_LEASE + Duration::from_secs(2), queue) => {
                result.map_err(|_| {
                    tracing::warn!(stalled=pressure.stalled(), local_only=pressure.local_only(),
                        slots=server.iceberg.queries.available_permits(), "Iceberg admission timed out");
                    CatalogError::Unavailable("SQL admission timed out. Retry shortly.".into())
                })?
            }
        }
    }

    // Count only coordinators opening this repository. Slot waiters,
    // executing queries and peer workers cannot join the pending claim.
    pub(super) fn opening(&self, repo: Uuid) -> Result<(), CatalogError> {
        let mut queue = self.0.0.lock().map_err(|_| busy())?;
        queue
            .iter_mut()
            .find(|e| e.id == self.1)
            .ok_or_else(busy)?
            .opening = Some(repo);
        Ok(())
    }

    pub(super) fn submitting(&self) -> Result<usize, CatalogError> {
        let mut queue = self.0.0.lock().map_err(|_| busy())?;
        let repo = queue
            .iter_mut()
            .find(|e| e.id == self.1)
            .and_then(|e| e.opening.take())
            .ok_or_else(busy)?;
        Ok(queue.iter().filter(|e| e.opening == Some(repo)).count())
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        if let Ok(mut queue) = self.0.0.lock() {
            queue.retain(|item| item.id != self.1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn background_saturation_leaves_interactive_admission_open() {
        let server = crate::tests::server::fixture_without_cells().await;
        let quota = &server.iceberg.background;
        let full = quota
            .try_acquire_many(quota.available_permits() as u32)
            .unwrap();
        let ticket = |user| {
            server
                .iceberg
                .coordinators
                .enter(blake3::hash(user), None)
                .unwrap()
        };
        let queued = ticket(b"queued");
        let mut pending = std::pin::pin!(queued.acquire(&server, true));
        assert!(futures_util::poll!(&mut pending).is_pending());
        let foreground = ticket(b"interactive");
        let admitted = foreground.acquire(&server, false).await.unwrap();
        drop(admitted);
        drop(full);
        drop(pending.await.unwrap());
        server.shutdown_runtimes().await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn short_stalls_queue_without_occupying_worker_or_read_slots() {
        let server = crate::tests::server::fixture_without_cells().await;
        let pressure = &server.iceberg.pressure;
        let slots = &server.iceberg.queries;
        let workers = slots.available_permits();
        let bulk = server.bulk_reads.available_permits();
        let ticket = server
            .iceberg
            .coordinators
            .enter(blake3::hash(b"actor"), None)
            .unwrap();
        pressure
            .observe(tokio::time::sleep(Duration::from_secs(6)))
            .await;
        assert!(pressure.stalled());
        let mut pending = std::pin::pin!(ticket.acquire(&server, true));
        assert!(futures_util::poll!(&mut pending).is_pending());
        assert_eq!(
            (
                slots.available_permits(),
                server.bulk_reads.available_permits()
            ),
            (workers, bulk)
        );
        let admission = pending.await.unwrap();
        assert!(!pressure.local_only());
        drop(admission);
        server.shutdown_runtimes().await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn admission_honors_shutdown_and_bounds_worker_waits() {
        let server = crate::tests::server::fixture_without_cells().await;
        let slots = &server.iceberg.queries;
        let _full = slots
            .try_acquire_many(slots.available_permits() as u32)
            .unwrap();
        let ticket = server
            .iceberg
            .coordinators
            .enter(blake3::hash(b"actor"), None)
            .unwrap();
        let start = tokio::time::Instant::now();
        assert!(ticket.acquire(&server, false).await.is_err());
        assert_eq!(start.elapsed(), SERVING_LEASE + Duration::from_secs(2));
        server.cancellation.cancel();
        let start = tokio::time::Instant::now();
        assert!(ticket.acquire(&server, false).await.is_err());
        assert!(start.elapsed().is_zero());
        server.shutdown_runtimes().await.unwrap();
    }

    #[test]
    fn only_live_sibling_opens_can_delay_admission() {
        let queue = Arc::new(Queue::default());
        let ticket = |user| queue.enter(blake3::hash(&[user]), None).unwrap();
        let repo = Uuid::now_v7();
        let a = ticket(1);
        let b = ticket(2);
        let other = ticket(3);
        let cancelled = ticket(4);
        let _waiting = ticket(5);
        a.opening(repo).unwrap();
        b.opening(repo).unwrap();
        other.opening(Uuid::now_v7()).unwrap();
        cancelled.opening(repo).unwrap();
        drop(cancelled);
        assert_eq!(a.submitting().unwrap(), 1);
        assert_eq!(b.submitting().unwrap(), 0);
    }

    #[test]
    fn one_tenant_leaves_room_and_releases_tickets() {
        let queue = Arc::new(Queue::default());
        let org = Some(Uuid::now_v7());
        let reserve = |user, org| queue.enter(blake3::hash(&[user]), org);
        let a = reserve(1, org).unwrap();
        let _b = reserve(1, org).unwrap();
        assert!(reserve(1, None).is_err());
        let _c = reserve(2, org).unwrap();
        assert!(reserve(3, org).is_err());
        let _other = reserve(3, Some(Uuid::now_v7())).unwrap();
        drop(a);
        assert!(reserve(1, org).is_ok());
    }
}
