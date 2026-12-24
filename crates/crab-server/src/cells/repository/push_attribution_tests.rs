use super::*;
use crate::{
    cells::{MutationIdentity, RepositoryCell},
    server::Server,
    tests::server as fixtures,
};

const MAIN: &str = "refs/heads/main";
const EPOCH: &str = "epoch";
/// Enough pushes that only the newest stay attributable.
const MANY: u64 = MAX_TRANSITIONS + 3;

fn version(push: u64) -> RefVersion {
    RefVersion {
        epoch: EPOCH.to_owned(),
        transaction: format!("{push:064x}"),
    }
}

/// Everybody pushes once, so that an answer names its push.
fn pusher(push: u64) -> Actor {
    actor("https://accounts.example", &push.to_string())
}

struct Pushes {
    _server: std::sync::Arc<Server>,
    cell: RepositoryCell,
    merges: Authority,
}

impl Pushes {
    async fn start() -> Self {
        let server = fixtures::fixture().await;
        let repository = server.repositories.values()[0].id;
        let cell = server.cells().unwrap().repository(repository).unwrap();
        let merges = Authority {
            repository,
            ownership_epoch: 1,
        };
        Self {
            _server: server,
            cell,
            merges,
        }
    }

    async fn record(&self, push: u64, previous: Option<u64>, authority: Option<Authority>) {
        let now = crate::cells::unix_now_ms().unwrap();
        let identity = MutationIdentity {
            request_id: Uuid::now_v7(),
            issued_at_ms: now,
            expires_at_ms: now + 60_000,
        };
        let previous = previous.map(|push| version(push).transaction);
        let push = Attribution {
            publication: version(push),
            authority,
            actor: pusher(push),
            predecessors: BTreeMap::from([(MAIN.to_owned(), previous)]),
        };
        let recorded = self
            .cell
            .client
            .command::<Record>(self.cell.target, identity, push);
        recorded.await.unwrap();
    }

    async fn latest(&self, visible: RefVersion) -> Option<Actor> {
        let input = LatestInput {
            reference: MAIN.to_owned(),
            visible,
        };
        let latest = self
            .cell
            .client
            .query::<Latest>(self.cell.target, None, input);
        latest.await.unwrap().output
    }

    async fn follows(&self, previous: RefVersion, visible: RefVersion) -> bool {
        let input = VerifyInput {
            reference: MAIN.to_owned(),
            authority: self.merges,
            previous,
            visible,
        };
        let verified = self
            .cell
            .client
            .query::<Verify>(self.cell.target, None, input);
        verified.await.unwrap().output
    }
}

#[tokio::test]
async fn a_ref_keeps_its_latest_pushes_attributable() {
    let pushes = Pushes::start().await;
    for push in 1..=MANY {
        pushes.record(push, push.checked_sub(1), None).await;
    }
    for (push, known) in [
        (MANY, true),
        (MANY + 1 - MAX_TRANSITIONS, true),
        (MANY - MAX_TRANSITIONS, false),
    ] {
        let pusher = known.then(|| pusher(push));
        assert_eq!(pushes.latest(version(push)).await, pusher, "push {push}");
    }
    let other_epoch = RefVersion {
        epoch: "other".to_owned(),
        ..version(MANY)
    };
    assert_eq!(pushes.latest(other_epoch).await, None);
}

#[tokio::test]
async fn failed_attempts_do_not_evict_the_visible_push() {
    let pushes = Pushes::start().await;
    pushes.record(1, None, None).await;
    for attempt in 2..=MANY {
        pushes.record(attempt, Some(1), None).await;
    }
    assert_eq!(pushes.latest(version(1)).await, Some(pusher(1)));
    assert_eq!(pushes.latest(version(2)).await, None);
}

#[tokio::test]
async fn automatic_merges_follow_only_pushes_that_their_writers_made() {
    let pushes = Pushes::start().await;
    let merges = Some(pushes.merges);
    // Attempt 4 failed: push 5 replaced push 3. Push 6 had no such writer.
    for (push, previous, authority) in [
        (1, None, merges),
        (2, Some(1), merges),
        (3, Some(2), merges),
        (4, Some(3), merges),
        (5, Some(3), merges),
        (6, Some(5), None),
        (7, Some(6), merges),
    ] {
        pushes.record(push, previous, authority).await;
    }
    for (previous, visible, follows) in [
        (1, 2, true),
        (1, 5, true),
        (4, 5, false),
        (5, 1, false),
        (5, 6, false),
        (5, 7, false),
        (6, 7, true),
        (1, 9, false),
    ] {
        assert_eq!(
            pushes.follows(version(previous), version(visible)).await,
            follows,
            "from {previous} to {visible}"
        );
    }
    let other_epoch = RefVersion {
        epoch: "other".to_owned(),
        ..version(1)
    };
    assert!(!pushes.follows(other_epoch, version(2)).await);
}
