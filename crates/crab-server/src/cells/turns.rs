//! Shares the sandboxes of a server between its repositories, first come, first
//! served. Each Repository Cell grants as many jobs as the server has sandboxes
//! and knows nothing of the other repositories.
use super::actions::Key;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

/// A run that waits for a sandbox asks again after this time, even if the
/// server that would wake it has restarted.
pub(super) const WAIT_MS: i64 = 60_000;
// A run that stopped asking has ended or moved to another server.
const FORGET: Duration = Duration::from_secs(150);

struct Place {
    run: Key,
    job: usize,
    /// The job uses a sandbox or can start one now.
    turn: bool,
    asked: Instant,
}

pub(crate) struct Turns {
    slots: usize,
    places: Mutex<Vec<Place>>,
}

impl Turns {
    pub(super) fn new(slots: u8) -> Self {
        Self {
            slots: slots.into(),
            places: Mutex::default(),
        }
    }

    /// Takes every job of a run that needs a sandbox, and whether it has claimed
    /// one. Returns the jobs whose turn it is and keeps the places of the others.
    pub(super) fn ask(
        &self,
        run: Key,
        jobs: &BTreeMap<usize, bool>,
        now: Instant,
    ) -> BTreeSet<usize> {
        let mut places = self.places();
        places.retain(|p| {
            if p.run == run {
                jobs.contains_key(&p.job)
            } else {
                now.duration_since(p.asked) < FORGET
            }
        });
        for (&job, &claimed) in jobs {
            match places.iter_mut().find(|p| p.run == run && p.job == job) {
                Some(place) => {
                    place.asked = now;
                    place.turn |= claimed;
                }
                None => places.push(Place {
                    run,
                    job,
                    turn: claimed,
                    asked: now,
                }),
            }
        }
        let free = self.free(&places);
        for place in places.iter_mut().filter(|p| !p.turn).take(free) {
            place.turn = place.run == run;
        }
        let turns = places.iter().filter(|p| p.run == run && p.turn);
        turns.map(|p| p.job).collect()
    }

    /// Gives up the places of these jobs, or of the whole run, once their
    /// sandboxes are gone. Returns the other runs that are next.
    pub(super) fn leave(&self, run: Key, jobs: Option<&BTreeSet<usize>>) -> Vec<Key> {
        let mut places = self.places();
        let before = places.len();
        places.retain(|p| p.run != run || jobs.is_some_and(|jobs| !jobs.contains(&p.job)));
        if places.len() == before {
            return Vec::new();
        }
        let next = places.iter().filter(|p| !p.turn).take(self.free(&places));
        let mut runs: Vec<_> = next.map(|p| p.run).filter(|next| *next != run).collect();
        runs.dedup();
        runs
    }

    fn free(&self, places: &[Place]) -> usize {
        let taken = places.iter().filter(|p| p.turn).count();
        self.slots.saturating_sub(taken)
    }

    fn places(&self) -> MutexGuard<'_, Vec<Place>> {
        self.places.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn runs<const N: usize>() -> [Key; N] {
        std::array::from_fn(|_| Key {
            repository: Uuid::now_v7(),
            run: Uuid::now_v7(),
            attempt: 1,
        })
    }

    fn asks(turns: &Turns, run: Key, jobs: &[(usize, bool)], now: Instant) -> Vec<usize> {
        let jobs = jobs.iter().copied().collect();
        turns.ask(run, &jobs, now).into_iter().collect()
    }

    #[test]
    fn runs_use_the_sandboxes_of_a_server_in_the_order_of_their_requests() {
        let (turns, now) = (Turns::new(1), Instant::now());
        let [a, b, c] = runs();
        assert_eq!(asks(&turns, a, &[(0, false)], now), [0]);
        assert!(asks(&turns, b, &[(0, false)], now).is_empty());
        assert!(asks(&turns, c, &[(0, false)], now).is_empty());
        assert_eq!(asks(&turns, a, &[(0, true)], now), [0]);
        assert_eq!(turns.leave(a, None), [b]);
        // Neither the next job of the same run nor a later run comes first.
        assert!(asks(&turns, a, &[(1, false)], now).is_empty());
        assert!(asks(&turns, c, &[(0, false)], now).is_empty());
        assert_eq!(asks(&turns, b, &[(0, false)], now), [0]);
        assert_eq!(turns.leave(b, None), [c]);
    }

    #[test]
    fn a_job_leaves_without_the_other_job_of_its_run() {
        let (turns, now) = (Turns::new(2), Instant::now());
        let [a, b] = runs();
        assert_eq!(asks(&turns, a, &[(0, false), (3, false)], now), [0, 3]);
        assert!(asks(&turns, b, &[(1, false)], now).is_empty());
        assert_eq!(turns.leave(a, Some(&BTreeSet::from([0]))), [b]);
        assert_eq!(asks(&turns, a, &[(3, true)], now), [3]);
        assert_eq!(asks(&turns, b, &[(1, false)], now), [1]);
        // Nothing to give up means that nobody has to wake.
        assert!(turns.leave(a, Some(&BTreeSet::from([0]))).is_empty());
    }

    #[test]
    fn a_cancelled_job_gives_up_its_place_in_the_queue() {
        let (turns, now) = (Turns::new(1), Instant::now());
        let [a, b, c] = runs();
        assert_eq!(asks(&turns, a, &[(0, false)], now), [0]);
        assert!(asks(&turns, b, &[(0, false)], now).is_empty());
        assert!(asks(&turns, c, &[(0, false)], now).is_empty());
        assert!(turns.leave(b, None).is_empty());
        assert_eq!(turns.leave(a, None), [c]);
    }

    #[test]
    fn a_claimed_sandbox_counts_after_the_places_are_lost() {
        let (turns, now) = (Turns::new(1), Instant::now());
        let [a, b] = runs();
        assert_eq!(asks(&turns, a, &[(0, true)], now), [0]);
        assert!(asks(&turns, b, &[(0, false)], now).is_empty());
    }

    #[test]
    fn a_run_that_stopped_asking_blocks_nobody() {
        let (turns, now) = (Turns::new(1), Instant::now());
        let [a, b] = runs();
        assert_eq!(asks(&turns, a, &[(0, true)], now), [0]);
        assert!(asks(&turns, b, &[(0, false)], now).is_empty());
        let later = now + FORGET;
        assert_eq!(asks(&turns, b, &[(0, false)], later), [0]);
    }
}
