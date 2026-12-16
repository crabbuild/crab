//! Bound the coordinator queue before contenders acquire Git read capacity.
use super::{CatalogError, busy};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

#[derive(Default)]
pub(in crate::iceberg) struct Queue(Mutex<Vec<(blake3::Hash, Option<Uuid>, Uuid)>>);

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
            || queue.iter().filter(|item| item.0 == user).count() >= 2
            || org.is_some() && queue.iter().filter(|item| item.1 == org).count() >= 3
        {
            return Err(CatalogError::Unavailable(
                "SQL concurrency limit reached. Wait for another query to finish.".into(),
            ));
        }
        let ticket = Uuid::now_v7();
        queue.push((user, org, ticket));
        Ok(Ticket(self.clone(), ticket))
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        if let Ok(mut queue) = self.0.0.lock() {
            queue.retain(|item| item.2 != self.1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
