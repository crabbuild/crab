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
    Claim,
    Bind,
    Plan,
    Manifests,
    Read,
    Execute,
    Finish,
    Release,
    Authorize,
}

const NAMES: [&str; 12] = [
    "admit",
    "view",
    "retain",
    "claim",
    "bind",
    "plan",
    "manifests",
    "read",
    "execute",
    "finish",
    "release",
    "authorize",
];

pub(super) async fn scope<T>(started: Instant, work: impl Future<Output = T>) -> T {
    let clock = Clock {
        last: Cell::new(started),
        elapsed: Default::default(),
    };
    CLOCK.scope(clock, work).await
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
            Phase::Claim.end();
            header()
        });
        let (a, b) = tokio::join!(a, b);
        assert!(a.contains("read;dur=5.000, execute;dur=4.000"));
        assert!(a.contains("claim;dur=0.000"));
        assert!(b.contains("claim;dur=5.000"));
        assert!(b.contains("read;dur=0.000, execute;dur=0.000"));
    }
}
