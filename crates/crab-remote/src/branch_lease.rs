//! Exclusive handoff of a managed branch's still-renewing storage lease.
use std::{
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};

use crab_coordination::PublicationPin;
use crab_storage::{Store, StoreLayout};
use tokio::sync::Notify;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::publication::{Error, LeaseOptions, PublicationLeases, acquire_ref_leases};

// Bound both the time an idle branch can delay another process and the
// total handoff window under continuous local traffic.
const IDLE: Duration = Duration::from_millis(250);
const WINDOW: Duration = Duration::from_secs(5);
const MAX_IDLE: usize = 256;

pub(crate) struct Grant {
    refs: PublicationLeases,
    pub(crate) lost: CancellationToken,
    until: Instant,
}

struct Parked {
    layout: StoreLayout<Store>,
    name: String,
    pin: PublicationPin,
    owner: Arc<()>,
    expires: Instant,
    grant: tokio::sync::Mutex<Option<Grant>>,
    taken: Notify,
}

// Other local publishers, including repair and policy changes, must be
// able to drain an idle lease before taking their own lock. The server's
// tracked timer owns the grant, never the process-wide directory.
static IDLE_BRANCHES: Mutex<Vec<Weak<Parked>>> = Mutex::new(Vec::new());

fn find(store: &Store, layout: &StoreLayout<Store>, name: &str) -> Option<Arc<Parked>> {
    let mut idle = IDLE_BRANCHES.lock().ok()?;
    idle.retain(|item| item.strong_count() != 0);
    idle.iter().rev().filter_map(Weak::upgrade).find(|item| {
        item.name == name
            && item.layout.repo_prefix() == layout.repo_prefix()
            && Arc::ptr_eq(item.layout.store().inner(), store.inner())
    })
}

pub(crate) async fn drain(store: &Store, layout: &StoreLayout<Store>, name: &str) {
    if let Some(item) = find(store, layout, name) {
        item.release().await;
    }
}

impl Parked {
    async fn release(&self) {
        // An acquisition racing expiry must wait for the release CAS to
        // finish, even if another contender has already started cleanup.
        let mut slot = self.grant.lock().await;
        if let Some(grant) = slot.take() {
            self.taken.notify_one();
            grant.refs.release().await;
        }
    }
}

impl Grant {
    pub(crate) async fn acquire(
        layout: &StoreLayout<Store>,
        name: &str,
        owner: &Arc<()>,
        pin: PublicationPin,
        ttl: Duration,
        shutdown: &CancellationToken,
    ) -> Result<Self, Error> {
        let store = layout.store();
        if let Some(item) = find(store, layout, name)
            && Arc::ptr_eq(owner, &item.owner)
            && item.pin.repository == pin.repository
            && item.pin.epoch == pin.epoch
            && item.layout.global_prefix() == layout.global_prefix()
            && let Some(grant) = item.grant.lock().await.take()
        {
            item.taken.notify_one();
            if Instant::now() < item.expires && !grant.lost.is_cancelled() {
                return Ok(grant);
            }
            grant.refs.release().await;
        }
        let lost = shutdown.child_token();
        let until = Instant::now() + WINDOW.min(ttl / 3);
        let refs = acquire_ref_leases(
            store,
            layout,
            [name.to_owned()],
            LeaseOptions::renewing(ttl),
            &lost,
        )
        .await?;
        Ok(Self { refs, lost, until })
    }

    pub(crate) async fn finish(
        self,
        layout: &StoreLayout<Store>,
        name: &str,
        owner: &Arc<()>,
        pin: PublicationPin,
        workers: &TaskTracker,
        committed: bool,
    ) {
        let now = Instant::now();
        if !committed || self.lost.is_cancelled() || self.until <= now {
            self.refs.release().await;
            return;
        }
        let expires = (now + IDLE).min(self.until);
        let lost = self.lost.clone();
        let item = Arc::new(Parked {
            layout: layout.clone(),
            name: name.to_owned(),
            pin,
            owner: owner.clone(),
            expires,
            grant: tokio::sync::Mutex::new(Some(self)),
            taken: Notify::new(),
        });
        if let Ok(mut idle) = IDLE_BRANCHES.lock()
            && idle.len() < MAX_IDLE
        {
            idle.push(Arc::downgrade(&item));
            workers.spawn(async move {
                tokio::select! {
                    () = item.taken.notified() => return,
                    () = lost.cancelled() => {},
                    () = tokio::time::sleep_until(expires.into()) => {},
                }
                item.release().await;
            });
            return;
        }
        item.release().await;
    }
}
