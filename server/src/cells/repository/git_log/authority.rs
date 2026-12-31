use std::{
    sync::LazyLock,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

/// How long a push may rely on the access and organization policy that it read.
///
/// Every host must use the same limit, because a change to either waits for it.
const AUTHORITY_TTL: Duration = Duration::from_millis(500);
/// Time that a group of pushes needs from the check of its first one to its commit.
pub(super) const GROUP_TIME: Duration = Duration::from_millis(100);

/// Moment until which a push may commit, on the clocks of its owner's process.
///
/// Access and organization policy live in other Cells, so an append cannot prove
/// them itself. It proves instead that they were read a moment ago.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Authority {
    /// Milliseconds since the process started. This clock can stand still while the
    /// host is suspended.
    steady: u64,
    /// Milliseconds since 1970. This clock can be set back.
    wall: u64,
    // Raft can elect a different process without changing the routing epoch.
    // Its monotonic clock cannot interpret this process's deadline.
    issuer: [u8; 16],
}

impl Authority {
    pub(super) fn after(time: Duration) -> Self {
        static ISSUER: LazyLock<[u8; 16]> = LazyLock::new(rand::random);
        static START: LazyLock<Instant> = LazyLock::new(Instant::now);
        let wall = SystemTime::now().duration_since(UNIX_EPOCH);
        let end = |clock: Duration| (clock + time).as_millis() as u64;
        Self {
            issuer: *ISSUER,
            steady: end(START.elapsed()),
            wall: end(wall.unwrap_or_default()),
        }
    }

    /// Take this before the first read that authorizes the push.
    pub(crate) fn begin() -> Self {
        Self::after(AUTHORITY_TTL)
    }

    pub(crate) fn is_current(self) -> bool {
        self.lasts(Duration::ZERO)
    }

    /// Whether the Cell has enough time left to start committing this push.
    pub(crate) fn can_append(self) -> bool {
        self.lasts(GROUP_TIME)
    }

    /// Whether another push that relies on the same reads can still commit in time.
    pub(crate) fn is_shareable(self) -> bool {
        self.lasts(AUTHORITY_TTL / 2)
    }

    /// Whether to read again now, so that later pushes need not wait for it.
    pub(crate) fn is_aging(self) -> bool {
        !self.lasts(AUTHORITY_TTL * 3 / 4)
    }

    fn lasts(self, time: Duration) -> bool {
        let end = Self::after(time);
        end.issuer == self.issuer && end.steady < self.steady && end.wall < self.wall
    }

    /// Wait until no push can commit with access or policy that it read earlier.
    ///
    /// Call this once a change that can refuse a push is durable, and before
    /// reporting it. Release any lease first, so that other work does not wait.
    pub(crate) async fn settled() {
        // The margin covers clocks that run at slightly different rates.
        tokio::time::sleep(AUTHORITY_TTL + AUTHORITY_TTL / 10).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_authority_ends_on_either_clock() {
        let current = Authority::begin();
        let suspended = Authority { wall: 0, ..current };
        let set_back = Authority {
            steady: 0,
            ..current
        };
        let is_current = [current, suspended, set_back].map(Authority::is_current);
        assert_eq!(is_current, [true, false, false]);
    }

    #[test]
    fn a_different_process_cannot_spend_an_unexpired_grant() {
        let mut foreign = Authority::after(Duration::from_secs(60));
        foreign.issuer[0] ^= 1;
        assert!(!foreign.is_current());
        assert!(!foreign.can_append());
        assert!(!foreign.is_shareable());
        assert!(foreign.is_aging());
    }
}
