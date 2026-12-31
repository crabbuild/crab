//! Private monotonic marks for local Repository Cell commands. These never
//! enter the mutation digest, durable receipt or public HTTP response.
use std::{
    sync::LazyLock,
    time::{Duration, Instant},
};
use uuid::Uuid;

const HEADER: &str = "x-crab-cell-timing";
static CLOCK: LazyLock<(Uuid, Instant)> = LazyLock::new(|| (Uuid::now_v7(), Instant::now()));

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CommandTiming {
    pub ingress: Duration,
    pub transaction: Duration,
    pub gate: Duration,
}

pub(super) fn mark() -> u128 {
    CLOCK.1.elapsed().as_nanos()
}

pub(super) fn stamp(headers: &mut Vec<(String, String)>, start: u128, end: u128) {
    headers.push((
        HEADER.into(),
        format!("{} {start} {end} {}", CLOCK.0, mark()),
    ));
}

// Namespace fetch resolves after Cellar has gated the owner's answer.
// Measure here, before the stateless worker returns through SDK ingress.
pub(super) fn gated(headers: &mut [(String, String)]) {
    if let Some((_, value)) = headers.iter_mut().find(|(key, _)| key == HEADER) {
        use std::fmt::Write;
        let _ = write!(value, " {}", mark());
    }
}

impl CommandTiming {
    pub(super) fn read(start: u128, headers: &axum::http::HeaderMap) -> Option<Self> {
        let mut fields = headers.get(HEADER)?.to_str().ok()?.split_ascii_whitespace();
        // A routed peer has a different monotonic clock. Never subtract
        // its timestamps or charge an earlier failed attempt to its gate.
        if fields.next()?.parse::<Uuid>().ok()? != CLOCK.0 {
            return None;
        }
        let mut next = || fields.next()?.parse::<u128>().ok();
        let (begin, end, ready, gated) = (next()?, next()?, next()?, next()?);
        if !(start <= begin && begin <= end && end <= ready && ready <= gated && gated <= mark()) {
            return None;
        }
        let duration = |ns| u64::try_from(ns).ok().map(Duration::from_nanos);
        Some(Self {
            ingress: duration(begin - start)?,
            transaction: duration(end - begin)?,
            gate: duration(gated - ready)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_successful_local_attempt_can_contribute_intervals() {
        let mut headers = axum::http::HeaderMap::new();
        let begin = mark();
        let end = mark();
        let mut pair = Vec::new();
        stamp(&mut pair, begin, end);
        gated(&mut pair);
        headers.insert(HEADER, pair[0].1.parse().unwrap());
        let observed = CommandTiming::read(begin, &headers).unwrap();
        assert_eq!(observed.transaction.as_nanos(), end - begin);
        assert!(CommandTiming::read(begin + 1, &headers).is_none());
        headers.insert(
            HEADER,
            format!("{} 1 2 3 4", Uuid::now_v7()).parse().unwrap(),
        );
        assert!(CommandTiming::read(0, &headers).is_none());
    }
}
