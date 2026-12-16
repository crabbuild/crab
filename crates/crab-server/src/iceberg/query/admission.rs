//! Bound the coordinator queue before contenders acquire Git read capacity.
use super::{CatalogError, busy};
use std::sync::{Arc, Mutex};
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
        if queue.len() >= 8
            || queue.iter().filter(|item| item.user == user).count() >= 2
            || org.is_some() && queue.iter().filter(|item| item.org == org).count() >= 3
        {
            return Err(CatalogError::Unavailable(
                "SQL concurrency limit reached. Wait for another query to finish.".into(),
            ));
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
