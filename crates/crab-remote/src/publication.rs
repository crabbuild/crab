//! Owned publication leases and GC fences shared by remote writers.

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    future::Future,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use crab_coordination::{
    BATCH_RESOURCE, CoordinationError, GcFenceHeartbeat, GcFenceLease, PublicationPin, PushLock,
    PushLockAcquireContext, RenewingPushLock,
};
use crab_storage::{Store, StoreLayout};
use futures_util::{StreamExt, future::join_all, stream};
use rand::Rng;
use tokio_util::sync::CancellationToken;

const WAIT_BACKOFF_BASE: Duration = Duration::from_millis(250);
const WAIT_BACKOFF_CAP: Duration = Duration::from_secs(2);
const SUCCESSOR_POLL_CAP: Duration = Duration::from_millis(250);
// Ref lease claims or releases in flight; each one is an object-store round trip.
const REF_LEASE_CONCURRENCY: usize = 32;

/// Failure before publication lease admission completes.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("publication cancelled")]
    Cancelled,
    #[error("publication coordination failed")]
    Coordination(#[from] CoordinationError),
}

/// Ref-lock admission and renewal policy for one publication attempt.
#[derive(Debug, Clone, Copy)]
pub struct LeaseOptions {
    pub ttl: Duration,
    pub wait: Duration,
    /// `None` leaves ref leases unrenewed; callers must finish before `ttl`.
    pub renewal_interval: Option<Duration>,
}

impl LeaseOptions {
    /// Use renewing leases at one third of their lifetime.
    #[must_use]
    pub fn renewing(ttl: Duration) -> Self {
        Self {
            ttl,
            wait: Duration::ZERO,
            renewal_interval: Some((ttl / 3).max(Duration::from_secs(1))),
        }
    }
}

enum RefLease {
    Fixed(PushLock),
    Renewing(RenewingPushLock),
}

impl RefLease {
    async fn release(self) {
        match self {
            Self::Fixed(lock) => {
                if let Err(error) = lock.release().await {
                    tracing::warn!(%error, "publication ref lease release failed");
                }
            }
            Self::Renewing(lock) => lock.release().await,
        }
    }
}

struct RefLeaseEntry {
    path: String,
    holder: String,
    lease: RefLease,
}

/// Owned, sorted publication ref leases.
///
/// Retain this owner through the marker attempt and explicitly await [`Self::release`].
#[must_use = "publication leases must be retained through commitment and explicitly released"]
pub struct PublicationLeases {
    entries: Vec<RefLeaseEntry>,
    holders: BTreeMap<String, String>,
    fences: Vec<(GcFenceLease, GcFenceHeartbeat)>,
}

/// GC writer admission that a publication scope lends to its operation.
///
/// Managed uploads have an owner-epoch pin pair. Other operations borrow
/// renewable slots. Neither can authorize a decision after its scope closes.
#[derive(Clone)]
pub struct GcWriters {
    leases: Vec<GcFenceLease>,
    upload: Option<Arc<Upload>>,
    borrower: Weak<()>,
    rooted: Arc<AtomicBool>,
}

impl GcWriters {
    /// Persist recovery protection in both GC domains before committing a decision.
    pub async fn pin_publication(
        &self,
        pin: crab_coordination::PublicationPin,
    ) -> Result<(), Error> {
        Self::pin_group(&[self], pin).await
    }

    /// Protect one decision and verify all its original GC claims.
    pub async fn pin_group(
        attempts: &[&Self],
        pin: crab_coordination::PublicationPin,
    ) -> Result<(), Error> {
        if let Some(upload) = attempts.first().and_then(|writers| writers.upload.as_ref()) {
            let layout = &upload.layout;
            for writers in attempts {
                let Some(other) = &writers.upload else {
                    return Err(Error::Cancelled);
                };
                if other.pin.repository != pin.repository
                    || other.pin.epoch != pin.epoch
                    || other.pin.attempt == pin.attempt
                    || !other.matches(layout)
                    || other.closed.load(Ordering::Acquire)
                {
                    return Err(Error::Cancelled);
                }
            }
            // Discovery must be durable before the upload pair can drain.
            // Only a displaced epoch can lose that pair to the owner sweep.
            pin.protect(
                layout.store().inner(),
                layout.global_prefix(),
                layout.repo_prefix(),
            )
            .await?;
            if attempts.iter().any(|writers| {
                writers
                    .upload
                    .as_ref()
                    .is_none_or(|claim| claim.closed.load(Ordering::Acquire))
            }) {
                return Err(Error::Cancelled);
            }
            return Ok(());
        }
        let mut pairs = Vec::with_capacity(attempts.len());
        for writers in attempts {
            let [global, repo] = writers.leases.as_slice() else {
                return Err(CoordinationError::Configuration {
                    key: pin.attempt.to_string(),
                    origin: "publication recovery requires GC writer admission".into(),
                }
                .into());
            };
            pairs.push([global, repo]);
        }
        GcFenceLease::pin_publications(&pairs, pin).await?;
        Ok(())
    }

    /// Certify that every upload by this borrower is now durably rooted.
    /// Only call after successful publication, never on an uncertain outcome.
    pub fn mark_committed(&self) {
        self.rooted.store(true, Ordering::Release);
    }
}

impl PublicationLeases {
    /// Return the GC writer admission held by this owner.
    #[must_use]
    pub fn gc_writers(&self) -> GcWriters {
        GcWriters {
            upload: None,
            borrower: Weak::new(),
            leases: self.fences.iter().map(|(lease, _)| lease.clone()).collect(),
            rooted: Arc::default(),
        }
    }

    /// Return the number of owned ref or batch leases.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Return whether no lease was acquired.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Return lock holders keyed by canonical ref name.
    #[must_use]
    pub fn holders(&self) -> &BTreeMap<String, String> {
        &self.holders
    }

    /// Return acquired lock paths and holders for journal attribution.
    pub fn lock_identities(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries
            .iter()
            .map(|entry| (entry.path.as_str(), entry.holder.as_str()))
    }

    /// Return the number of ref leases with active renewal workers.
    #[must_use]
    pub fn renewing_ref_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| matches!(entry.lease, RefLease::Renewing(_)))
            .count()
    }

    /// Stop renewal workers, then release independent fences and ref leases concurrently.
    pub async fn release(self) {
        self.release_inner(false).await;
    }

    /// Releases leases after every uploaded object has become durably rooted.
    ///
    /// This is valid only after the authoritative publication boundary. It
    /// retains holder-checked CAS cleanup while avoiding backend-clock probes
    /// needed to quarantine an abandoned writer.
    pub async fn release_after_commit(self) {
        self.release_inner(true).await;
    }

    /// Adds global and repository GC fences to already-held ref leases.
    ///
    /// This split admission lets callers perform lease-bound ref reads while
    /// the independent fences are acquired. Any fence or cancellation failure
    /// releases the ref leases before returning.
    pub async fn with_gc_fences(
        mut self,
        store: &Store,
        layout: &StoreLayout<Store>,
        options: LeaseOptions,
        cancel: &CancellationToken,
    ) -> Result<Self, Error> {
        if cancel.is_cancelled() {
            self.release().await;
            return Err(Error::Cancelled);
        }
        // Admission is all-or-none: a failed domain releases the other's slot.
        let fences = match GcFenceLease::acquire_writers(
            store.inner(),
            [layout.global_prefix(), layout.repo_prefix()],
            options.ttl,
        )
        .await
        {
            Ok(fences) => fences,
            Err(error) => {
                self.release().await;
                return Err(error.into());
            }
        };
        if cancel.is_cancelled() {
            for result in join_all(fences.iter().map(GcFenceLease::release)).await {
                if let Err(error) = result {
                    tracing::warn!(%error, "cancelled publication GC fence release failed");
                }
            }
            self.release().await;
            return Err(Error::Cancelled);
        }
        let interval = options
            .renewal_interval
            .unwrap_or((options.ttl / 3).max(Duration::from_secs(1)));
        for lease in fences {
            let heartbeat = GcFenceHeartbeat::spawn(&lease, cancel.clone(), interval);
            self.fences.push((lease, heartbeat));
        }
        Ok(self)
    }

    async fn release_inner(mut self, committed: bool) {
        let fences = std::mem::take(&mut self.fences);
        let entries = std::mem::take(&mut self.entries);
        let release_fences =
            async {
                let fences = join_all(fences.into_iter().rev().map(
                    |(lease, heartbeat)| async move {
                        heartbeat.stop().await;
                        lease
                    },
                ))
                .await;
                let releases = fences.iter().map(|lease| async move {
                    if committed {
                        lease.release_committed_writer().await
                    } else {
                        lease.release().await
                    }
                });
                for result in join_all(releases).await {
                    if let Err(error) = result {
                        tracing::warn!(%error, "publication GC fence release failed");
                    }
                }
            };
        // Ref publication is already durable. Releasing independent GC fences
        // and ref leases concurrently removes a request round trip without
        // changing either holder-checked cleanup contract.
        tokio::join!(release_fences, release_entries(entries));
    }
}

async fn release_entries(entries: Vec<RefLeaseEntry>) {
    // Each release is an independent holder-checked write, so order carries no
    // meaning. The bound keeps a many-ref release from bursting the store.
    stream::iter(entries)
        .for_each_concurrent(REF_LEASE_CONCURRENCY, |entry| entry.lease.release())
        .await;
}

async fn release_lock_committed_by_visible_transaction(
    store: &Store,
    layout: &StoreLayout<Store>,
    ref_name: &str,
    holder: &str,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    let head = crab_metadata::ref_journal::read_ref_head(store, layout, ref_name).await?;
    let Some(transaction_id) = head.visible_transaction else {
        return Ok(false);
    };
    let transaction =
        crab_metadata::ref_journal::read_transaction(store, layout, &transaction_id).await?;
    if !transaction
        .edits
        .iter()
        .any(|edit| edit.ref_name == ref_name && edit.lock_holder.as_deref() == Some(holder))
    {
        return Ok(false);
    }
    PushLock::release_ref_if_holder(store.inner(), layout.repo_prefix(), ref_name, holder)
        .await
        .map_err(Into::into)
}

fn wait_delay(attempt: u32, remaining: Duration, cap: Duration) -> Duration {
    let shift = 1_u32.checked_shl(attempt).unwrap_or(u32::MAX);
    let bound = WAIT_BACKOFF_BASE
        .saturating_mul(shift)
        .min(cap)
        .min(remaining);
    let nanos = u64::try_from(bound.as_nanos()).unwrap_or(u64::MAX);
    if nanos == 0 {
        return Duration::ZERO;
    }
    Duration::from_nanos(rand::rng().random_range(1..=nanos))
}

/// Acquire sorted publication ref leases, including durable-holder recovery.
///
/// An empty ref set acquires the batch resource. Claims overlap in bounded
/// windows, and the first failure in ref order decides each attempt. On
/// contention this announces a successor and may release the holder only when a
/// visible transaction binds that exact ref and holder. Partial admission is
/// always released before retry.
pub async fn acquire_ref_leases(
    store: &Store,
    layout: &StoreLayout<Store>,
    names: impl IntoIterator<Item = String>,
    options: LeaseOptions,
    cancel: &CancellationToken,
) -> Result<PublicationLeases, Error> {
    let names = names.into_iter().collect::<BTreeSet<_>>();
    let deadline = (!options.wait.is_zero()).then(|| Instant::now() + options.wait);
    let mut attempt = 0;
    let mut checked_holders = HashSet::new();
    let mut announced_successor = false;
    // One context per overlapping claim keeps its lock path and backend clock
    // sample across retries. Owned names keep a spawned publisher's future Send.
    let mut targets = names
        .iter()
        .cloned()
        .map(Some)
        .chain(names.is_empty().then_some(None))
        .map(|name| (name, PushLockAcquireContext::new(store.inner().clone())))
        .collect::<Vec<_>>();

    loop {
        // Overlap cannot deadlock: each attempt drains and releases every claim
        // before it probes, backs off or returns. A claim in flight past the first
        // failure can make an overlapping fail-fast writer lose its race as well.
        let (entries, failure, complete) = {
            let stopped = CancellationToken::new();
            let mut claims = stream::iter(std::mem::take(&mut targets))
                .map(|(name, mut context)| {
                    let stopped = &stopped;
                    async move {
                        if cancel.is_cancelled() || stopped.is_cancelled() {
                            return (name, context, Ok(None));
                        }
                        let claimed = match &name {
                            Some(name) => {
                                crate::branch_lease::drain(store, layout, name).await;
                                context
                                    .acquire_ref(layout.repo_prefix(), name, options.ttl)
                                    .await
                            }
                            None => {
                                context
                                    .acquire_internal(
                                        layout.repo_prefix(),
                                        BATCH_RESOURCE,
                                        options.ttl,
                                    )
                                    .await
                            }
                        };
                        if claimed.is_err() {
                            stopped.cancel();
                        }
                        (name, context, claimed.map(Some))
                    }
                })
                .buffered(REF_LEASE_CONCURRENCY);
            let mut entries = Vec::with_capacity(names.len().max(1));
            let mut failure = None;
            let mut complete = true;
            // Results arrive in ref order, so the first failure is the one a
            // serial claim loop would have met.
            while let Some((name, context, claimed)) = claims.next().await {
                match claimed {
                    Ok(Some(lock)) => {
                        let path = lock.path().to_owned();
                        let holder = lock.holder().to_owned();
                        let lease = match options.renewal_interval {
                            Some(interval) => RefLease::Renewing(
                                RenewingPushLock::start_with_interval(lock, cancel, interval),
                            ),
                            None => RefLease::Fixed(lock),
                        };
                        entries.push(RefLeaseEntry {
                            path,
                            holder,
                            lease,
                        });
                    }
                    Ok(None) => complete = false,
                    Err(error) => {
                        failure.get_or_insert((name.clone(), error));
                    }
                }
                targets.push((name, context));
            }
            (entries, failure, complete)
        };
        if complete && failure.is_none() {
            let holders = names
                .iter()
                .zip(entries.iter())
                .map(|(name, entry)| (name.clone(), entry.holder.clone()))
                .collect();
            return Ok(PublicationLeases {
                entries,
                holders,
                fences: Vec::new(),
            });
        }
        release_entries(entries).await;
        // Without a failed claim, only cancellation leaves claims unstarted.
        let Some((name, error)) = failure else {
            return Err(Error::Cancelled);
        };
        if let (Some(name), CoordinationError::PushLockHeld { holder, .. }) = (&name, &error)
            && checked_holders.insert((name.clone(), holder.clone()))
        {
            if !holder.is_empty()
                && PushLock::announce_ref_successor(
                    store.inner(),
                    layout.repo_prefix(),
                    name,
                    holder,
                )
                .await
                .is_ok()
            {
                announced_successor = true;
            }
            match release_lock_committed_by_visible_transaction(store, layout, name, holder).await {
                Ok(true) => {
                    tracing::info!(%name, %holder, "reclaimed ref lease after visible commit");
                    continue;
                }
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(%name, %holder, %error, "could not verify committed ref lease holder")
                }
            }
        }
        let (Some(deadline), CoordinationError::PushLockHeld { .. }) = (deadline, &error) else {
            return Err(error.into());
        };
        let now = Instant::now();
        if now >= deadline {
            return Err(error.into());
        }
        let cap = if announced_successor {
            SUCCESSOR_POLL_CAP
        } else {
            WAIT_BACKOFF_CAP
        };
        let delay = wait_delay(attempt, deadline.saturating_duration_since(now), cap);
        attempt = attempt.saturating_add(1);
        tokio::select! {
            () = tokio::time::sleep(delay) => {}
            () = cancel.cancelled() => return Err(Error::Cancelled),
        }
    }
}

/// Acquire sorted ref leases followed by global and repository GC fences.
///
/// Failure at any later admission boundary releases every earlier resource.
/// Renewal loss cancels the supplied operation token; explicit release drains
/// fence and ref workers before deleting their leases.
pub async fn acquire_leases(
    store: &Store,
    layout: &StoreLayout<Store>,
    names: impl IntoIterator<Item = String>,
    options: LeaseOptions,
    cancel: &CancellationToken,
) -> Result<PublicationLeases, Error> {
    acquire_ref_leases(store, layout, names, options, cancel)
        .await?
        .with_gc_fences(store, layout, options, cancel)
        .await
}

/// Proven or unresolved result after attempting a journal visibility marker.
#[derive(Debug)]
#[must_use]
pub enum CommitOutcome {
    Committed(crab_metadata::ref_journal::RefJournalCommitResult),
    Indeterminate {
        transaction_id: String,
        source: Box<crab_write::WriteError>,
    },
}

/// Classify journal commitment without treating an uncertain marker as rejection.
///
/// Other errors occurred before a marker attempt. Preserve the uncertainty's
/// source and transaction identity for backend-specific recovery; matching
/// current refs are not proof of this attempt's historical outcome.
pub fn journal_outcome(
    result: crab_write::Result<crab_metadata::ref_journal::RefJournalCommitResult>,
) -> Result<CommitOutcome, crab_write::WriteError> {
    match result {
        Ok(committed) => Ok(CommitOutcome::Committed(committed)),
        Err(error) => {
            if let crab_write::WriteError::Metadata(
                crab_metadata::error::MetadataError::RefJournalCommitUncertain {
                    transaction_id,
                    ..
                },
            ) = &error
            {
                return Ok(CommitOutcome::Indeterminate {
                    transaction_id: transaction_id.clone(),
                    source: Box::new(error),
                });
            }
            Err(error)
        }
    }
}

/// Read visibility after an accepted publication.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum Readiness<Generation> {
    Ready { generation: Generation },
    Pending,
}

/// Finish read-generation work without rejecting an already accepted publication.
///
/// Call only after acknowledged commitment or a validated no-op, under the
/// required writer fences. The work must honor the operation's cancellation;
/// await completion so its resources drain. A failure is handled here as pending
/// readiness, with its original error recorded for authorized maintenance.
pub async fn finish_committed<Generation, E>(
    work: impl Future<Output = Result<Generation, E>>,
) -> Readiness<Generation>
where
    E: std::error::Error,
{
    match work.await {
        Ok(generation) => Readiness::Ready { generation },
        Err(error) => {
            tracing::warn!(?error, "committed publication read readiness pending");
            Readiness::Pending
        }
    }
}

/// Run an operation under a renewing internal-resource lease.
///
/// Acquire operation-identity leases before ref leases, and manifest leases
/// after ref/GC admission. The callback must check its token before committing
/// and preserve any known outcome. Await completion even after cancellation;
/// cleanup cannot replace the callback's result.
pub async fn with_internal_lease<T, E, F, Fut>(
    store: &Store,
    layout: &StoreLayout<Store>,
    resource: &str,
    ttl: Duration,
    cancel: &CancellationToken,
    operation: F,
) -> Result<T, E>
where
    E: From<Error>,
    F: FnOnce(CancellationToken) -> Fut,
    Fut: Future<Output = Result<T, E>>,
{
    let cancel = cancel.child_token();
    if cancel.is_cancelled() {
        return Err(E::from(Error::Cancelled));
    }
    let lock = PushLock::acquire_internal(store.inner(), layout.repo_prefix(), resource, ttl)
        .await
        .map_err(Error::from)?;
    let lease = RenewingPushLock::start(lock, &cancel);
    let result = operation(cancel).await;
    lease.release().await;
    result
}

/// Admit an unattempted direct publication plan under its renewing operation lease.
///
/// Authorize first and acquire ref leases inside the callback. Any durable
/// attempt blocks execution, including an intent whose outcome is unresolved.
/// The callback must persist its intent before attempting commitment and drain
/// after cancellation; managed authority remains outside this entry point.
pub async fn with_plan<T, E, F, Fut>(
    store: &Store,
    layout: &StoreLayout<Store>,
    plan_id: &str,
    ttl: Duration,
    cancel: &CancellationToken,
    operation: F,
) -> Result<T, E>
where
    E: From<Error> + From<crab_metadata::error::MetadataError>,
    F: FnOnce(CancellationToken) -> Fut,
    Fut: Future<Output = Result<T, E>>,
{
    let resource = format!("publication-plan-{plan_id}");
    with_internal_lease(store, layout, &resource, ttl, cancel, |cancel| async move {
        // Admission and execution share one lease: receipt absence cannot authorize
        // replay. This read owns no sessions; cancellation stops it while the
        // enclosing owner still releases the operation lease.
        tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(E::from(Error::Cancelled)),
            result = crab_metadata::plan_receipt::ensure_plan_unattempted(store, layout, plan_id) => result?,
        }
        operation(cancel).await
    })
    .await
}

/// Admit an unattempted capsule publication plan under its operation lease.
pub async fn with_capsule_plan<T, E, F, Fut>(
    store: &Store,
    layout: &StoreLayout<Store>,
    plan_id: &str,
    ttl: Duration,
    cancel: &CancellationToken,
    operation: F,
) -> Result<T, E>
where
    E: From<Error> + From<crab_metadata::error::MetadataError>,
    F: FnOnce(CancellationToken) -> Fut,
    Fut: Future<Output = Result<T, E>>,
{
    let resource = format!("publication-plan-{plan_id}");
    with_internal_lease(store, layout, &resource, ttl, cancel, |cancel| async move {
        tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(E::from(Error::Cancelled)),
            result = crab_metadata::capsule_protocol::ensure_capsule_plan_unattempted(
                store,
                layout,
                plan_id,
            ) => result?,
        }
        operation(cancel).await
    })
    .await
}

/// Share GC protection only across overlapping publishers on one Cell owner.
#[derive(Default)]
pub struct OwnerAdmission {
    identity: Arc<()>,
    active: tokio::sync::Mutex<Option<Window>>,
}

/// One server-derived request identity bound to exactly one existing branch.
/// The owner must drain the tracker on shutdown. Never use for caller-supplied plans.
pub struct NativeBranch<'a> {
    pub name: &'a str,
    pub plan: &'a str,
    pub ttl: Duration,
    pub shutdown: &'a CancellationToken,
    pub workers: &'a tokio_util::task::TaskTracker,
}

struct Window {
    until: Instant,
    borrowers: Weak<()>,
    upload: Arc<Upload>,
}

struct Upload {
    layout: StoreLayout<Store>,
    pin: PublicationPin,
    closed: AtomicBool,
}

impl Upload {
    async fn admit(layout: &StoreLayout<Store>, pin: PublicationPin) -> Result<Arc<Self>, Error> {
        let upload = Arc::new(Self {
            layout: layout.clone(),
            pin,
            closed: AtomicBool::new(false),
        });
        if let Err(error) = pin
            .admit_upload(
                layout.store().inner(),
                layout.global_prefix(),
                layout.repo_prefix(),
            )
            .await
        {
            upload.release().await;
            return Err(error.into());
        }
        Ok(upload)
    }

    fn matches(&self, layout: &StoreLayout<Store>) -> bool {
        self.layout.repo_prefix() == layout.repo_prefix()
            && self.layout.global_prefix() == layout.global_prefix()
            && Arc::ptr_eq(self.layout.store().inner(), layout.store().inner())
    }

    async fn release(&self) {
        // A sealed pair belongs to the Cell decision, including when its
        // response is lost. The final borrower must leave it for recovery.
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Err(error) = self
            .pin
            .retire_pair(
                self.layout.store().inner(),
                self.layout.global_prefix(),
                self.layout.repo_prefix(),
            )
            .await
        {
            tracing::warn!(%error, "Managed Git upload pins need owner cleanup");
        }
    }
}

/// GC protection for publications that a Cell owner accepted in its durable log.
///
/// One pin pair covers every entry the owner has not installed at the origin. It
/// also lets a later owner epoch discover that log. Drain [`Self::acquire`] and
/// [`Self::release`]: a dropped future can leave pins that only a new epoch reaps.
#[derive(Clone)]
pub struct LogPin(Arc<Upload>);

impl LogPin {
    /// Pin both GC domains, then prove that neither gate was closed.
    /// Capture the root and refs that entries build on only after this returns.
    pub async fn acquire(layout: &StoreLayout<Store>, pin: PublicationPin) -> Result<Self, Error> {
        Upload::admit(layout, pin).await.map(Self)
    }

    /// Lend the admission to a publication whose decision is a log entry.
    #[must_use]
    pub fn writers(&self) -> GcWriters {
        GcWriters {
            leases: Vec::new(),
            upload: Some(Arc::clone(&self.0)),
            borrower: Weak::new(),
            rooted: Arc::default(),
        }
    }

    /// Report a sweep or handoff that waits for this pin.
    pub async fn blocks_gate(&self) -> Result<bool, Error> {
        let layout = &self.0.layout;
        let store = layout.store().inner();
        Ok(
            PublicationPin::blocks_gate(store, layout.global_prefix(), layout.repo_prefix())
                .await?,
        )
    }

    /// Retire the pins after the last accepted entry is installed and recorded.
    pub async fn release(&self) {
        self.0.release().await;
    }
}

impl OwnerAdmission {
    async fn join(
        &self,
        layout: &StoreLayout<Store>,
        pin: PublicationPin,
        cancel: &CancellationToken,
    ) -> Result<(Arc<()>, Arc<Upload>), Error> {
        let mut window = self.active.lock().await;
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let started = Instant::now();
        // Check identity before upgrading. Each strong borrower must participate
        // in into_inner or a racing final release could leak the pair.
        if let Some(active) = window.as_ref()
            && started < active.until
            && active.upload.pin.repository == pin.repository
            && active.upload.pin.epoch == pin.epoch
            && active.upload.matches(layout)
            && let Some(borrower) = active.borrowers.upgrade()
        {
            return Ok((borrower, Arc::clone(&active.upload)));
        }
        let upload = Upload::admit(layout, pin).await?;
        let borrower = Arc::new(());
        *window = Some(Window {
            borrowers: Arc::downgrade(&borrower),
            until: started + Duration::from_secs(10),
            upload: Arc::clone(&upload),
        });
        Ok((borrower, upload))
    }

    /// Transfer a whole live upload cohort to one decision without another
    /// pair of writes. Use the returned pin as its first attempt, retiring
    /// it only on definite rejection or after durable completion.
    pub fn take_group_pin(
        &self,
        attempts: &[&GcWriters],
        decision: PublicationPin,
    ) -> Option<PublicationPin> {
        // Exclude new borrowers through the count, liveness check and seal.
        // A busy or superseded window can still use separate decision pins.
        let mut window = self.active.try_lock().ok()?;
        let active = window.as_ref()?;
        let upload = &active.upload;
        if attempts.is_empty()
            || upload.pin.repository != decision.repository
            || upload.pin.epoch != decision.epoch
            || active.borrowers.strong_count() != attempts.len()
        {
            return None;
        }
        for (index, claim) in attempts.iter().enumerate() {
            if !Arc::ptr_eq(claim.upload.as_ref()?, upload)
                || claim.borrower.strong_count() == 0
                || attempts[..index]
                    .iter()
                    .any(|other| claim.borrower.ptr_eq(&other.borrower))
            {
                return None;
            }
        }
        if upload.closed.swap(true, Ordering::AcqRel) {
            return None;
        }
        window.take().map(|active| active.upload.pin)
    }

    /// Run a Cell-fenced publication with a fresh upload ID distinct from its
    /// decision. Drain the operation even after cancellation. The Cell must
    /// reject a displaced owner before any ref CAS can start.
    pub async fn run<T, E, F, Fut>(
        &self,
        layout: &StoreLayout<Store>,
        pin: PublicationPin,
        names: impl IntoIterator<Item = String>,
        ttl: Duration,
        cancel: &CancellationToken,
        operation: F,
    ) -> Result<T, E>
    where
        E: From<Error>,
        F: FnOnce(GcWriters, CancellationToken) -> Fut,
        Fut: Future<Output = Result<T, E>>,
    {
        let scope = cancel.child_token();
        let options = LeaseOptions::renewing(ttl);
        let refs = acquire_ref_leases(layout.store(), layout, names, options, &scope).await?;
        self.run_admitted(
            layout,
            pin,
            scope,
            Arc::default(),
            operation,
            refs.release(),
        )
        .await
    }

    /// Serialize a native plan by its unique branch under a single storage grant.
    /// The plan digest binds the complete wire edit. Check replay only after
    /// winning the grant, including on handoff from a prior committed push.
    pub async fn run_branch<T, E, F, Fut>(
        &self,
        layout: &StoreLayout<Store>,
        pin: PublicationPin,
        branch: NativeBranch<'_>,
        cancel: &CancellationToken,
        operation: F,
    ) -> Result<T, E>
    where
        E: From<Error> + From<crab_metadata::error::MetadataError>,
        F: FnOnce(GcWriters, CancellationToken) -> Fut,
        Fut: Future<Output = Result<T, E>>,
    {
        if cancel.is_cancelled() || !branch.name.starts_with("refs/heads/") {
            return Err(Error::Cancelled.into());
        }
        let grant = crate::branch_lease::Grant::acquire(
            layout,
            branch.name,
            &self.identity,
            pin,
            branch.ttl,
            branch.shutdown,
        )
        .await?;
        let rooted = Arc::new(AtomicBool::new(false));
        let scope = cancel.child_token();
        let work = async {
            crab_metadata::capsule_protocol::ensure_capsule_plan_unattempted(
                layout.store(),
                layout,
                branch.plan,
            )
            .await?;
            self.run_admitted(
                layout,
                pin,
                scope.clone(),
                rooted.clone(),
                operation,
                std::future::ready(()),
            )
            .await
        };
        tokio::pin!(work);
        // The renewing worker spans requests. Loss cancels only this operation
        // and the granted scope must drain before any release or handoff.
        let result = tokio::select! {
            biased;
            () = grant.lost.cancelled() => {
                scope.cancel();
                work.await
            }
            result = &mut work => result,
        };
        let committed = result.is_ok() && !scope.is_cancelled() && rooted.load(Ordering::Acquire);
        grant
            .finish(
                layout,
                branch.name,
                &self.identity,
                pin,
                branch.workers,
                committed,
            )
            .await;
        result
    }

    async fn run_admitted<T, E, F, Fut>(
        &self,
        layout: &StoreLayout<Store>,
        pin: PublicationPin,
        scope: CancellationToken,
        rooted: Arc<AtomicBool>,
        operation: F,
        release_refs: impl Future<Output = ()>,
    ) -> Result<T, E>
    where
        E: From<Error>,
        F: FnOnce(GcWriters, CancellationToken) -> Fut,
        Fut: Future<Output = Result<T, E>>,
    {
        let (borrower, upload) = match self.join(layout, pin, &scope).await {
            Ok(active) => active,
            Err(error) => {
                release_refs.await;
                return Err(error.into());
            }
        };
        // Clones of the claim neither prolong this operation nor count as
        // separate borrowers when transferring the pair to a decision.
        let live = Arc::new(());
        let writers = GcWriters {
            borrower: Arc::downgrade(&live),
            leases: Vec::new(),
            upload: Some(Arc::clone(&upload)),
            rooted,
        };
        let result = if scope.is_cancelled() {
            Err(Error::Cancelled.into())
        } else {
            operation(writers, scope).await
        };
        drop(live);
        let release = async move {
            if Arc::into_inner(borrower).is_some() {
                upload.release().await;
            }
        };
        tokio::join!(release, release_refs);
        result
    }
}

/// Run publication under sorted ref leases and global then repository GC fences.
///
/// Authorize before entering; hold any operation-identity lease outside this
/// scope. The operation receives the scope's GC writers: publication decisions
/// pin through them instead of taking a second claim. The callback must preserve
/// marker-attempt outcomes and check its token before publication. Await this
/// future to completion even after cancellation; dropping it does not drain the
/// operation or release its leases.
pub async fn with_leases<T, E, F, Fut>(
    store: &Store,
    layout: &StoreLayout<Store>,
    names: impl IntoIterator<Item = String>,
    ttl: Duration,
    cancel: &CancellationToken,
    operation: F,
) -> Result<T, E>
where
    E: From<Error>,
    F: FnOnce(GcWriters, CancellationToken) -> Fut,
    Fut: Future<Output = Result<T, E>>,
{
    let cancel = cancel.child_token();
    let leases = acquire_leases(store, layout, names, LeaseOptions::renewing(ttl), &cancel)
        .await
        .map_err(E::from)?;
    let writers = leases.gc_writers();
    let rooted = Arc::clone(&writers.rooted);
    let result = operation(writers, cancel.clone()).await;
    // The operation may have crossed its visibility boundary. Drain every
    // acquired resource without converting that recorded outcome to rejection.
    if result.is_ok() && rooted.load(Ordering::Acquire) && !cancel.is_cancelled() {
        leases.release_after_commit().await;
    } else {
        leases.release().await;
    }
    result
}

#[cfg(test)]
#[path = "publication_lease_tests.rs"]
mod lease_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(prefix: &str) -> (Store, StoreLayout<Store>, LeaseOptions) {
        let store = Store::new(std::sync::Arc::new(object_store::memory::InMemory::new()));
        let layout = StoreLayout::new(store.clone(), prefix.to_owned());
        let options = LeaseOptions {
            ttl: Duration::from_secs(30),
            wait: Duration::ZERO,
            renewal_interval: None,
        };
        (store, layout, options)
    }

    #[test]
    fn announced_successor_poll_stays_inside_handoff_window() {
        let delay = wait_delay(32, Duration::from_secs(30), SUCCESSOR_POLL_CAP);

        assert!(delay <= SUCCESSOR_POLL_CAP);
    }

    #[tokio::test]
    async fn committed_release_clears_ref_and_gc_admission() {
        let (store, layout, options) = fixture("committed-release");
        let cancel = CancellationToken::new();
        let leases = acquire_leases(
            &store,
            &layout,
            ["refs/heads/main".to_owned()],
            options,
            &cancel,
        )
        .await
        .unwrap();

        leases.release_after_commit().await;

        let reacquired = acquire_leases(
            &store,
            &layout,
            ["refs/heads/main".to_owned()],
            options,
            &cancel,
        )
        .await
        .unwrap();
        reacquired.release().await;
    }

    #[tokio::test]
    async fn cancelled_fence_upgrade_releases_ref_admission() {
        let (store, layout, options) = fixture("cancelled-fence-upgrade");
        let cancel = CancellationToken::new();
        let leases = acquire_ref_leases(
            &store,
            &layout,
            ["refs/heads/main".to_owned()],
            options,
            &cancel,
        )
        .await
        .unwrap();
        cancel.cancel();

        assert!(matches!(
            leases
                .with_gc_fences(&store, &layout, options, &cancel)
                .await,
            Err(Error::Cancelled)
        ));

        let fresh_cancel = CancellationToken::new();
        let reacquired = acquire_ref_leases(
            &store,
            &layout,
            ["refs/heads/main".to_owned()],
            options,
            &fresh_cancel,
        )
        .await
        .unwrap();
        reacquired.release().await;
    }
}
