use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};

use bytes::Bytes;
use crab_cache_store::XorbReadMode;
use crab_xet::hash::MerkleHash;
use tokio::sync::OnceCell;
use xet_client::cas_types::ChunkRange;

type Term = (Bytes, Vec<u32>);
type TermKey = (MerkleHash, Vec<ChunkRange>, XorbReadMode);
type Flights = HashMap<TermKey, (usize, Arc<OnceCell<Term>>)>;

/// Term fetches in progress, shared by the store clients of one hydrator.
#[derive(Default)]
pub(crate) struct TermFlights(Mutex<Flights>);

impl TermFlights {
    /// Join the fetch of one term; the first caller to fetch it serves the rest.
    pub(super) fn join(
        &self,
        xorb: MerkleHash,
        ranges: &[ChunkRange],
        mode: XorbReadMode,
    ) -> TermFlight<'_> {
        let key = (xorb, ranges.to_vec(), mode);
        let mut flights = self.lock();
        let (callers, cell) = flights.entry(key.clone()).or_default();
        *callers += 1;
        let cell = Arc::clone(cell);
        TermFlight {
            flights: self,
            key,
            cell,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Flights> {
        // Each update is a single step, so a poisoned map is still consistent.
        match self.0.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

/// One caller's share of a term fetch. The last caller to leave drops the term.
pub(super) struct TermFlight<'a> {
    flights: &'a TermFlights,
    key: TermKey,
    cell: Arc<OnceCell<Term>>,
}

impl TermFlight<'_> {
    /// Return the term, running `fetch` unless another caller already is.
    ///
    /// A failed or cancelled fetch passes to the next waiting caller, which
    /// runs its own `fetch`, so no caller receives another caller's error.
    pub(super) async fn term<E, Fut>(&self, fetch: impl FnOnce() -> Fut) -> Result<Term, E>
    where
        Fut: Future<Output = Result<Term, E>>,
    {
        self.cell.get_or_try_init(fetch).await.cloned()
    }
}

impl Drop for TermFlight<'_> {
    fn drop(&mut self) {
        let mut flights = self.flights.lock();
        if let Some((callers, _)) = flights.get_mut(&self.key) {
            *callers = callers.saturating_sub(1);
            if *callers == 0 {
                flights.remove(&self.key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(byte: u8) -> Term {
        (Bytes::from(vec![byte; 4]), vec![0, 4])
    }

    fn join(flights: &TermFlights) -> TermFlight<'_> {
        flights.join(
            MerkleHash::from([1, 2, 3, 4]),
            &[ChunkRange::new(0, 1)],
            XorbReadMode::Whole,
        )
    }

    #[tokio::test]
    async fn a_waiting_caller_fetches_after_the_running_fetch_fails() {
        let flights = TermFlights::default();
        let (first, second) = (join(&flights), join(&flights));
        let (gate, opened) = tokio::sync::oneshot::channel::<()>();

        // Biased polling starts the first fetch before the second caller waits.
        let (failed, fetched, _) = tokio::join!(
            biased;
            first.term(|| async {
                let _ = opened.await;
                Err::<Term, &str>("origin failed")
            }),
            second.term(|| async { Ok::<_, &str>(term(2)) }),
            async move { gate.send(()) },
        );

        assert_eq!((failed, fetched), (Err("origin failed"), Ok(term(2))));
    }

    #[test]
    fn the_last_caller_to_leave_releases_the_term() {
        let flights = TermFlights::default();
        let first = join(&flights);
        let second = join(&flights);
        drop(first);
        assert_eq!(flights.lock().len(), 1);

        drop(second);
        assert!(flights.lock().is_empty());
    }
}
