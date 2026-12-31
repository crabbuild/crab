//! Wall time in the tracked coordinator task. Parallel branches must mark
//! the end of their join once, never add overlapping child durations.
use super::batch::Command;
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
    ClaimIngress,
    ClaimTransaction,
    ClaimGate,
    ClaimTransport,
    ClaimHandoff,
    Bind,
    Plan,
    Manifests,
    Read,
    Execute,
    Finish,
    ReleaseQueue,
    ReleaseDispatch,
    ReleaseIngress,
    ReleaseTransaction,
    ReleaseGate,
    ReleaseTransport,
    ReleaseHandoff,
    Authorize,
}

const NAMES: [&str; 24] = [
    "admit",
    "view",
    "retain",
    "claim_queue",
    "claim_dispatch",
    "claim_ingress",
    "claim_transaction",
    "claim_gate",
    "claim_transport",
    "claim_handoff",
    "bind",
    "plan",
    "manifests",
    "read",
    "execute",
    "finish",
    "release_queue",
    "release_dispatch",
    "release_ingress",
    "release_transaction",
    "release_gate",
    "release_transport",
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
    pub(super) fn end(self, submitted: Instant, collected: Option<Instant>, command: Command) {
        use Phase::*;
        let (queue, dispatch, ingress, transaction, gate, transport, handoff) = match self {
            Self::Claim => (
                ClaimQueue,
                ClaimDispatch,
                ClaimIngress,
                ClaimTransaction,
                ClaimGate,
                ClaimTransport,
                ClaimHandoff,
            ),
            Self::Release => (
                ReleaseQueue,
                ReleaseDispatch,
                ReleaseIngress,
                ReleaseTransaction,
                ReleaseGate,
                ReleaseTransport,
                ReleaseHandoff,
            ),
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
            let timing = command.timing;
            clock.elapsed[ingress as usize].set(timing.ingress);
            clock.elapsed[transaction as usize].set(timing.transaction);
            clock.elapsed[gate as usize].set(timing.gate);
            // Include serialization and retry work. Remote owners do not
            // share this clock, so their entire round trip stays here.
            let measured = timing.ingress + timing.transaction + timing.gate;
            clock.elapsed[transport as usize]
                .set((command.end - command.start).saturating_sub(measured));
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
            let timing = crate::cells::CommandTiming {
                ingress: Duration::from_millis(1),
                transaction: Duration::from_millis(1),
                gate: Duration::from_millis(2),
            };
            Batch::Release.end(at(1), None, Command { start: at(5), end: at(9), timing });
            assert!(header().contains("release_queue;dur=0.000, release_dispatch;dur=4.000, release_ingress;dur=1.000, release_transaction;dur=1.000, release_gate;dur=2.000, release_transport;dur=0.000, release_handoff;dur=3.000"));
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
                Command {
                    start: started + Duration::from_millis(2),
                    end: Instant::now(),
                    timing: Default::default(),
                },
            );
            header()
        });
        let (a, b) = tokio::join!(a, b);
        assert!(a.contains("read;dur=5.000, execute;dur=4.000"));
        assert!(a.contains("claim_transport;dur=0.000"));
        assert!(
            b.contains("claim_queue;dur=1.000, claim_dispatch;dur=1.000, claim_ingress;dur=0.000, claim_transaction;dur=0.000, claim_gate;dur=0.000, claim_transport;dur=3.000")
        );
        assert!(b.contains("read;dur=0.000, execute;dur=0.000"));
    }
}
