//! Bounded retry bindings and one active SQL attempt per repository.
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{CLASS, Mutation, MutationResult, Transaction};
use crate::cells::Result;

const RETRY_MS: i64 = 15 * 60_000;
const LEASE_MS: i64 = 90_000;
const CAPACITY: usize = 128;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Attempt {
    pub request: Uuid,
    pub lease: Uuid,
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Action {
    Claim {
        digest: String,
        commit: Option<String>,
    },
    Release,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Input {
    pub attempt: Attempt,
    pub action: Action,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) enum Outcome {
    Claimed(Option<String>),
    Accepted,
    Conflict,
    Expired,
    Busy,
}

#[derive(Serialize, Deserialize)]
struct Binding {
    request: Uuid,
    digest: String,
    commit: Option<String>,
    expires: i64,
}

#[derive(Default, Serialize, Deserialize)]
struct Ledger {
    bindings: Vec<Binding>,
    active: Option<(Attempt, i64)>,
}

impl Ledger {
    fn apply(&mut self, now: i64, attempt: Attempt, action: Action) -> Outcome {
        let live = self.active.filter(|(_, until)| *until > now);
        let request = attempt.request;
        if let Action::Claim { digest, commit } = action {
            // Time-bound IDs let us drop old bindings without letting a late
            // replay resolve the same branch again as a fresh request.
            let Some(timestamp) = request
                .get_timestamp()
                .filter(|_| request.get_version_num() == 7)
            else {
                return Outcome::Expired;
            };
            let (seconds, nanos) = timestamp.to_unix();
            let issued = seconds as i64 * 1000 + i64::from(nanos / 1_000_000);
            if issued > now + 30_000 || issued + RETRY_MS <= now {
                return Outcome::Expired;
            }
            if live.is_some() {
                return Outcome::Busy;
            }
            self.bindings.retain(|b| b.expires > now);
            let commit =
                if let Some(binding) = self.bindings.iter_mut().find(|b| b.request == request) {
                    if binding.digest != digest {
                        return Outcome::Conflict;
                    }
                    // A retry may observe a moved or missing branch. The first
                    // successful resolution always wins, even after lease loss.
                    if binding.commit.is_none() {
                        binding.commit = commit;
                    }
                    binding.commit.clone()
                } else {
                    if self.bindings.len() >= CAPACITY {
                        return Outcome::Busy;
                    }
                    self.bindings.push(Binding {
                        request,
                        digest,
                        commit: commit.clone(),
                        expires: issued + RETRY_MS,
                    });
                    commit
                };
            self.active = Some((attempt, now + LEASE_MS));
            return Outcome::Claimed(commit);
        }
        if live.map(|(owner, _)| owner) != Some(attempt) {
            return Outcome::Expired;
        }
        self.active = None;
        Outcome::Accepted
    }
}

pub(crate) struct Change;

impl Mutation for Change {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 523;
    type Input = Input;
    type Output = Outcome;

    fn execute(cx: &mut Transaction<'_>, input: Input) -> Result<MutationResult<Outcome>> {
        // A new placement must still see old request IDs. The request digest
        // covers ownership and placement so moving a repository fences replays.
        const KEY: &str = "iceberg-query";
        let mut ledger: Ledger = cx.document(KEY)?.unwrap_or_default();
        let outcome = ledger.apply(cx.now_ms(), input.attempt, input.action);
        if matches!(outcome, Outcome::Claimed(_) | Outcome::Accepted) {
            cx.put_document(KEY, &ledger)?;
            Ok(MutationResult::Success(outcome))
        } else {
            Ok(MutationResult::Rejected(outcome))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takeover_preserves_commit_and_fences_displaced_attempts() {
        let first = Attempt {
            request: Uuid::now_v7(),
            lease: Uuid::now_v7(),
        };
        let next = Attempt {
            lease: Uuid::now_v7(),
            ..first
        };
        let now = (first.request.as_u128() >> 80) as i64;
        let mut state = Ledger::default();
        let claim = |commit: &str| Action::Claim {
            digest: "same".into(),
            commit: Some(commit.into()),
        };
        assert_eq!(
            state.apply(now, first, claim("a")),
            Outcome::Claimed(Some("a".into()))
        );
        assert_eq!(state.apply(now, next, claim("b")), Outcome::Busy);
        let later = now + LEASE_MS;
        assert_eq!(
            state.apply(later, next, claim("b")),
            Outcome::Claimed(Some("a".into()))
        );
        assert_eq!(state.apply(later, first, Action::Release), Outcome::Expired);
        assert_eq!(state.apply(later, next, Action::Release), Outcome::Accepted);
        assert_eq!(
            state.apply(
                later,
                first,
                Action::Claim {
                    digest: "changed".into(),
                    commit: None
                }
            ),
            Outcome::Conflict
        );
        assert_eq!(
            state.apply(
                later,
                first,
                Action::Claim {
                    digest: "same".into(),
                    commit: None
                }
            ),
            Outcome::Claimed(Some("a".into()))
        );
        assert_eq!(
            state.apply(now + RETRY_MS, first, claim("a")),
            Outcome::Expired
        );
    }
}
