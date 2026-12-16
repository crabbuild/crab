//! Wall time in the tracked coordinator task. Parallel branches must mark
//! the end of their join once, never add overlapping child durations.
use std::{cell::Cell, fmt::Write as _, time::Duration};

use tokio::time::Instant;

tokio::task_local! {
    static CLOCK: Clock;
}

struct Clock {
    last: Cell<Instant>,
    elapsed: [Cell<Duration>; NAMES.len()],
}

pub(in crate::iceberg) enum Phase {
    Admit,
    View,
    Retain,
    ClaimQueue,
    ClaimDispatch,
    ClaimCell,
    ClaimHandoff,
    Bind,
    Plan,
    Manifests,
    Read,
    Execute,
    Finish,
    ReleaseQueue,
    ReleaseDispatch,
    ReleaseCell,
    ReleaseHandoff,
    Authorize,
}

const NAMES: [&str; 18] = [
    "admit",
    "view",
    "retain",
    "claim_queue",
    "claim_dispatch",
    "claim_cell",
    "claim_handoff",
    "bind",
    "plan",
    "manifests",
    "read",
    "execute",
    "finish",
    "release_queue",
    "release_dispatch",
    "release_cell",
    "release_handoff",
    "authorize",
];

pub(super) async fn scope<T>(started: Instant, work: impl Future<Output = T>) -> T {
    let clock = Clock {
        last: Cell::new(started),
        elapsed: Default::default(),
    };
    CLOCK.scope(clock, work).await
}

pub(super) enum Batch {
    Claim,
    Release,
}

impl Batch {
    pub(super) fn end(
        self,
        submitted: Instant,
        collected: Option<Instant>,
        command: std::ops::Range<Instant>,
    ) {
        use Phase::*;
        let (queue, dispatch, cell, handoff) = match self {
            Self::Claim => (ClaimQueue, ClaimDispatch, ClaimCell, ClaimHandoff),
            Self::Release => (ReleaseQueue, ReleaseDispatch, ReleaseCell, ReleaseHandoff),
        };
        // The dispatcher runs outside CLOCK. Each caller owns only the
        // portion of collection after arrival. A queued second wave waits
        // entirely in dispatch while the previous command finishes.
        let _ = CLOCK.try_with(|clock| {
            let now = Instant::now();
            let previous = clock.last.replace(now);
            let queued = collected.map_or(Duration::ZERO, |end| {
                end.saturating_duration_since(submitted)
            });
            clock.elapsed[queue as usize].set(queued);
            clock.elapsed[dispatch as usize]
                .set((command.start - submitted).saturating_sub(queued));
            clock.elapsed[cell as usize].set(command.end - command.start);
            clock.elapsed[handoff as usize].set((submitted - previous) + (now - command.end));
        });
    }
}

impl Phase {
    pub(in crate::iceberg) fn end(self) {
        // Recovery, previews and peer RPCs share helpers but do not produce
        // this response. Each HTTP submission installs its own clock.
        let _ = CLOCK.try_with(|clock| {
            let now = Instant::now();
            let elapsed = now.duration_since(clock.last.replace(now));
            let total = &clock.elapsed[self as usize];
            total.set(total.get() + elapsed);
        });
    }
}

pub(super) fn finished() -> std::time::Instant {
    CLOCK.with(|clock| clock.last.get().into_std())
}

pub(super) fn header() -> String {
    CLOCK.with(|clock| {
        let mut header = String::new();
        for (name, duration) in NAMES.into_iter().zip(&clock.elapsed) {
            if !header.is_empty() {
                header.push_str(", ");
            }
            let ms = duration.get().as_secs_f64() * 1000.0;
            let _ = write!(header, "{name};dur={ms:.3}");
        }
        header
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn releases_behind_a_previous_command_charge_dispatch_and_wakeup_separately() {
        let start = Instant::now();
        scope(start, async {
            let at = |ms| start + Duration::from_millis(ms);
            tokio::time::advance(Duration::from_millis(11)).await;
            Batch::Release.end(at(1), None, at(5)..at(9));
            assert!(header().contains("release_queue;dur=0.000, release_dispatch;dur=4.000, release_cell;dur=4.000, release_handoff;dur=3.000"));
            assert_eq!(finished(), at(11).into_std());
        }).await;
    }

    #[tokio::test(start_paused = true)]
    async fn interleaved_requests_accumulate_only_their_own_intervals() {
        let started = Instant::now();
        let a = scope(started, async {
            tokio::time::sleep(Duration::from_millis(2)).await;
            Phase::Read.end();
            tokio::time::sleep(Duration::from_millis(4)).await;
            Phase::Execute.end();
            tokio::time::sleep(Duration::from_millis(3)).await;
            Phase::Read.end();
            header()
        });
        let b = scope(started, async {
            tokio::time::sleep(Duration::from_millis(5)).await;
            Batch::Claim.end(
                started,
                Some(started + Duration::from_millis(1)),
                started + Duration::from_millis(2)..Instant::now(),
            );
            header()
        });
        let (a, b) = tokio::join!(a, b);
        assert!(a.contains("read;dur=5.000, execute;dur=4.000"));
        assert!(a.contains("claim_cell;dur=0.000"));
        assert!(
            b.contains("claim_queue;dur=1.000, claim_dispatch;dur=1.000, claim_cell;dur=3.000")
        );
        assert!(b.contains("read;dur=0.000, execute;dur=0.000"));
    }
}
