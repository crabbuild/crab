//! Catalog refresh and bounded, fair projection scheduling.

use super::{Server, security_audit};
use crate::{
    Result, app,
    auth::ReconcileProgress,
    cells::{
        Address,
        directory::notifications::{FilingSweep, SweepFiling},
    },
    git::receive::fence,
    repository::{MaintenanceSchedule, MaintenanceTrigger},
};
use futures_util::StreamExt;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};
use uuid::Uuid;

pub(super) const CATALOG_INTERVAL: Duration = Duration::from_secs(5);
const PROJECTION_SWEEP_INTERVAL: Duration = Duration::from_secs(5);
/// Longest a swept repository's verified snapshot is reused while it stays idle.
const PROJECTION_PROBE_MAX: Duration = Duration::from_secs(60);
const PROJECTION_SWEEP_BATCH: usize = 16;
const PROJECTION_RETRY_BASE: Duration = Duration::from_secs(10);
const PROJECTION_RETRY_MAX: Duration = Duration::from_secs(5 * 60);
/// How long a sweep takes for granted that another node owns a repository with a pin.
///
/// A push log keeps its pin for minutes, and otherwise every other node would ask for
/// its owner at each sweep.
const OWNED_ELSEWHERE: Duration = Duration::from_secs(60);
const AUDIT_INTERVAL: Duration = Duration::from_secs(1);
const AUDIT_IDLE_MAX: Duration = Duration::from_secs(10);

pub(super) async fn sweep_git_publications(server: Arc<Server>) -> Result<()> {
    let Some(catalog) = server.catalog() else {
        return Ok(());
    };
    let root = catalog.root();
    let global = root.path(".crab").to_string();
    let mut elsewhere = HashMap::<Uuid, Instant>::new();
    loop {
        tokio::select! {
            () = server.cancellation.cancelled() => return Ok(()),
            () = tokio::time::sleep(Duration::from_secs(10)) => {}
        }
        elsewhere.retain(|_, asked| asked.elapsed() < OWNED_ELSEWHERE);
        let pins = crab_coordination::PublicationPin::repositories(root.store.inner(), &global)?;
        let mut batches = pins.chunks(16);
        loop {
            let batch = tokio::select! {
                () = server.cancellation.cancelled() => return Ok(()),
                batch = batches.next() => batch,
            };
            let Some(batch) = batch else { break };
            let mut seen = HashSet::new();
            for repository in batch {
                let id = match repository {
                    Ok(id) if seen.insert(id) => id,
                    Ok(_) => continue,
                    Err(error) => {
                        tracing::warn!(%error, "Git publication recovery listing failed");
                        continue;
                    }
                };
                // An active local leader still holds the plan leases. Leave its
                // pins to that turn or the next sweep after an interrupted commit.
                // An open push log has already recovered both and holds a pin.
                let Some(repo) = server.repositories.by_id(id) else {
                    continue;
                };
                if repo.push_log.is_open()
                    || repo.git_publication.try_lock().is_err()
                    || elsewhere.contains_key(&id)
                {
                    continue;
                }
                match fence::recover_on_owner(&server, &repo, &server.cancellation).await {
                    Ok(true) => {}
                    Ok(false) => {
                        elsewhere.insert(id, Instant::now());
                    }
                    Err(error) => {
                        tracing::debug!(repository = %id, %error, "Git publication recovery deferred");
                    }
                }
            }
        }
    }
}

pub(super) async fn sweep_notification_filing(server: Arc<Server>) -> Result<()> {
    let Some(cells) = server.cells() else {
        return Ok(());
    };
    let mut before = None;
    let mut delay = Duration::from_secs(60);
    loop {
        tokio::select! {
            () = server.cancellation.cancelled() => return Ok(()),
            () = tokio::time::sleep(delay) => {}
        }
        let sweep = async {
            app::command_output(
                cells
                    .command::<SweepFiling>(
                        Address::Directory,
                        app::mutation_identity()?,
                        FilingSweep {
                            before: before.clone(),
                        },
                    )
                    .await,
            )
        };
        tokio::select! {
            () = server.cancellation.cancelled() => return Ok(()),
            result = sweep => match result {
                Ok(progress) => {
                    before = progress.next;
                    delay = if before.is_some() { Duration::from_secs(1) } else { Duration::from_secs(60) };
                }
                Err(error) => {
                    tracing::warn!(%error, "notification filing sweep will be retried");
                    delay = Duration::from_secs(60);
                }
            }
        }
    }
}

pub(super) async fn refresh_catalog(
    server: Arc<Server>,
    updates: tokio::sync::watch::Sender<security_audit::Refresh>,
) {
    let Some(catalog) = server.catalog() else {
        return;
    };
    loop {
        tokio::select! {
            () = server.cancellation.cancelled() => return,
            () = tokio::time::sleep(CATALOG_INTERVAL) => {}
        }
        let active_version = server.repositories.version();
        let started = Instant::now();
        let (document, _) = match catalog.load_snapshot().await {
            Ok(value) => value,
            Err(error) => {
                server.catalog_healthy.store(false, Ordering::Release);
                server.metrics.record_catalog_refresh_failure();
                tracing::warn!(error = ?error, "repository catalog refresh failed");
                continue;
            }
        };
        // A later event stays in the durable outbox until its writer or the
        // next refresh flushes it. Only re-read for a pending event's CAS.
        if document.pending_membership_audit.is_some()
            && let Err(error) = catalog.flush_membership_audit().await
        {
            tracing::warn!(error = ?error, "membership audit flush failed");
        }
        for &organization in document.pending_membership_changes.keys() {
            if let Err(error) = super::organization_membership::recover(&server, organization).await
            {
                tracing::warn!(%organization, %error, "Organization membership recovery will retry");
            }
        }
        if document.version < active_version {
            server.catalog_healthy.store(false, Ordering::Release);
            server.metrics.record_catalog_refresh_failure();
            tracing::warn!(
                catalog_version = document.version,
                active_version,
                "repository catalog version moved backwards"
            );
            continue;
        }
        if document.version > active_version
            && let Err(error) = server.install_catalog((*document).clone()).await
        {
            server.catalog_healthy.store(false, Ordering::Release);
            server.metrics.record_catalog_refresh_failure();
            tracing::warn!(error = ?error, "repository catalog installation failed");
            continue;
        }
        server.catalog_healthy.store(true, Ordering::Release);
        // Publish only after installation succeeds. Discovery never holds a
        // watch borrow over I/O, so refresh can finish during an audit sweep.
        updates.send_replace(Some((started, document)));
    }
}

pub(super) async fn sweep_provisioning(server: Arc<Server>) -> Result<()> {
    let mut delay = Duration::from_secs(1);
    loop {
        tokio::select! {
            () = server.cancellation.cancelled() => return Ok(()),
            () = tokio::time::sleep(delay) => {}
        }
        delay = crate::auth::scim::reconcile_pending(&server).await;
    }
}

#[derive(Default)]
struct AuditSchedule {
    idle_delay: Duration,
    busy: bool,
}

impl AuditSchedule {
    fn next_delay(&mut self, result: app::Result<ReconcileProgress>) -> Duration {
        let progress = match result {
            Ok(progress) => progress,
            Err(error) => {
                tracing::warn!(error = ?error, "account security audit sweep will retry");
                self.busy = true;
                return AUDIT_INTERVAL;
            }
        };
        // Visits include records with empty outboxes. Only back off after
        // every source has finished a sweep without delivery or failure.
        self.busy |= progress.acknowledged != 0 || progress.failed != 0;
        if !progress.sweep_complete {
            return AUDIT_INTERVAL;
        }
        self.idle_delay = if std::mem::take(&mut self.busy) {
            AUDIT_INTERVAL
        } else {
            (self.idle_delay.max(AUDIT_INTERVAL) * 2).min(AUDIT_IDLE_MAX)
        };
        self.idle_delay
    }
}

pub(super) async fn sweep_account_audit(
    server: Arc<Server>,
    mut updates: tokio::sync::watch::Receiver<security_audit::Refresh>,
) -> Result<()> {
    let mut schedule = AuditSchedule::default();
    let mut delay = AUDIT_INTERVAL;
    loop {
        tokio::select! {
            () = server.cancellation.cancelled() => return Ok(()),
            () = tokio::time::sleep(delay) => {}
        }
        // Audit delivery must progress even while an unrelated provisioning
        // target is unavailable. Its own provider stream advances after failures.
        tokio::select! {
            () = server.cancellation.cancelled() => return Ok(()),
            result = security_audit::reconcile(&server, security_audit::Trigger::Background(&mut updates)) => {
                delay = schedule.next_delay(result);
            }
        }
    }
}

struct ProjectionSweepState {
    source_token: String,
    changed_at: Instant,
    next_attempt: Instant,
    retry_delay: Duration,
}

impl ProjectionSweepState {
    /// Reuse a verified snapshot for as long as the repository has stayed idle,
    /// within the sweep bounds. Each probe costs ref-head LISTs; pushes through
    /// this node invalidate the snapshot, so they are probed immediately.
    fn probe_window(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.changed_at)
            .clamp(PROJECTION_SWEEP_INTERVAL, PROJECTION_PROBE_MAX)
    }

    fn record_schedule(&mut self, now: Instant, schedule: MaintenanceSchedule) {
        if schedule == MaintenanceSchedule::Deferred {
            self.next_attempt = now + PROJECTION_SWEEP_INTERVAL;
            return;
        }
        self.next_attempt = now + self.retry_delay;
        self.retry_delay = (self.retry_delay * 2).min(PROJECTION_RETRY_MAX);
    }
}

fn next_projection_sweep_cursor(start: usize, count: usize, repository_count: usize) -> usize {
    let advance = if count == repository_count { 1 } else { count };
    start.saturating_add(advance) % repository_count
}

pub(super) async fn sweep_projections(server: Arc<Server>) -> Result<()> {
    let mut cursor = 0_usize;
    let mut states = HashMap::<Uuid, ProjectionSweepState>::new();
    loop {
        tokio::select! {
            () = server.cancellation.cancelled() => return Ok(()),
            () = tokio::time::sleep(PROJECTION_SWEEP_INTERVAL) => {}
        }
        let repositories = server.repositories.values();
        if repositories.is_empty() {
            continue;
        }
        let start = cursor % repositories.len();
        let count = repositories.len().min(PROJECTION_SWEEP_BATCH);
        for offset in 0..count {
            let repository = &repositories[(start + offset) % repositories.len()];
            poll_projection(&server, repository, &mut states).await;
        }
        cursor = next_projection_sweep_cursor(start, count, repositories.len());
        states.retain(|repository_id, _| server.repositories.by_id(*repository_id).is_some());
    }
}

async fn poll_projection(
    server: &Server,
    repository: &Arc<crate::repository::Repository>,
    states: &mut HashMap<Uuid, ProjectionSweepState>,
) {
    // A confirmed peer can skip the durable queues as well as origin. Keep
    // recovery independent of a failed lookup, and let each operation retain
    // its own authority checks if the owner changes during this pass.
    let local = server.local_repository_owner(repository).await;
    if matches!(local, Ok(false)) {
        states.remove(&repository.id);
        return;
    }
    if server.cells().is_some() {
        if let Err(error) = crate::repository::commit_closures::recover(server, repository).await {
            tracing::warn!(repository = %repository.id, %error, "issue closure recovery will retry");
        }
        if let Err(error) =
            crate::repository::development_branches::recover(server, repository).await
        {
            tracing::warn!(repository = %repository.id, %error, "development branch creation recovery will retry");
        }
        if let Err(error) =
            crate::repository::development_branches::promotion::recover(server, repository).await
        {
            tracing::warn!(repository = %repository.id, %error, "cross-repository development branch recovery will retry");
        }
        if let Err(error) =
            crate::repository::development_references::recover(server, repository).await
        {
            tracing::warn!(repository = %repository.id, %error, "qualified issue reference recovery will retry");
        }
    }
    if let Err(error) = local {
        tracing::warn!(repository_id = %repository.id, %error, "Projection owner lookup will retry");
        return;
    }
    // A queued or running build opens its own source and invalidates probes
    // on exit. Keep outbox recovery above independent of that build.
    if repository.maintenance_running().await {
        return;
    }
    let now = Instant::now();
    let probe_started = now;
    let window = states
        .get(&repository.id)
        .map_or(PROJECTION_SWEEP_INTERVAL, |state| state.probe_window(now));
    let source = match crate::repository::projection::current_source_within(
        repository,
        server,
        window,
        &server.cancellation,
    )
    .await
    {
        Ok(source) => source,
        Err(error) => {
            server.metrics.record_projection_probe(
                crate::metrics::ProjectionProbeResult::Error,
                probe_started.elapsed(),
            );
            tracing::warn!(
                repository_id = %repository.id,
                error = %error,
                "Git projection source probe failed"
            );
            if let Err(schedule_error) = repository
                .schedule_maintenance(server, MaintenanceTrigger::Repair)
                .await
            {
                tracing::warn!(
                    repository_id = %repository.id,
                    error = ?schedule_error,
                    "Git projection repair could not be scheduled"
                );
            }
            return;
        }
    };
    let state = states
        .entry(repository.id)
        .or_insert_with(|| ProjectionSweepState {
            source_token: String::new(),
            changed_at: now,
            next_attempt: now,
            retry_delay: PROJECTION_RETRY_BASE,
        });
    if state.source_token != source.source_token {
        server.metrics.record_projection_probe(
            crate::metrics::ProjectionProbeResult::Changed,
            probe_started.elapsed(),
        );
        state.source_token = source.source_token.clone();
        state.changed_at = now;
        state.next_attempt = now;
        state.retry_delay = PROJECTION_RETRY_BASE;
    } else {
        server.metrics.record_projection_probe(
            crate::metrics::ProjectionProbeResult::Ready,
            probe_started.elapsed(),
        );
    }
    if now < state.next_attempt {
        return;
    }
    match repository
        .schedule_maintenance(server, MaintenanceTrigger::Poll(&source))
        .await
    {
        Ok(schedule) => state.record_schedule(now, schedule),
        Err(error) => {
            tracing::warn!(
                repository_id = %repository.id,
                error = ?error,
                "Git projection maintenance scheduling failed"
            );
            state.next_attempt = now + state.retry_delay;
            state.retry_delay = (state.retry_delay * 2).min(PROJECTION_RETRY_MAX);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn projection_poll_follows_the_owner_without_opening_on_peers() {
        let mut server = crate::tests::server::fixture().await;
        let repo = server
            .repositories
            .get(&("team".into(), "repo".into()))
            .unwrap();
        let owner = server
            .cells()
            .unwrap()
            .repository_owner(repo.id)
            .await
            .unwrap()
            .node;
        let mut peer = owner.clone();
        peer.generation.push_str("-other");
        let mut states = HashMap::new();

        Arc::get_mut(&mut server)
            .unwrap()
            .route_test_repository_owners(peer.clone());
        poll_projection(&server, &repo, &mut states).await;
        assert!(states.is_empty());
        assert!(repo.observed_source().await.is_none());

        Arc::get_mut(&mut server)
            .unwrap()
            .route_test_repository_owners(owner);
        poll_projection(&server, &repo, &mut states).await;
        assert!(states.contains_key(&repo.id));
        Arc::get_mut(&mut server)
            .unwrap()
            .route_test_repository_owners(peer);
        poll_projection(&server, &repo, &mut states).await;
        assert!(states.is_empty());
        crate::tests::server::close(&server).await;
    }

    fn quiet_frame(complete: bool) -> app::Result<ReconcileProgress> {
        Ok(ReconcileProgress {
            attempted: 3,
            sweep_complete: complete,
            ..Default::default()
        })
    }

    #[test]
    fn idle_backoff_only_delays_the_start_of_a_new_sweep() {
        let mut schedule = AuditSchedule::default();
        let delays = [false, true, false, true, true, true, true, false]
            .map(|complete| schedule.next_delay(quiet_frame(complete)).as_secs());
        assert_eq!(delays, [1, 2, 1, 4, 8, 10, 10, 1]);
    }

    #[test]
    fn delivery_or_failure_anywhere_in_a_sweep_resets_backoff() {
        for result in [
            Ok(ReconcileProgress {
                attempted: 1,
                acknowledged: 1,
                ..Default::default()
            }),
            Ok(ReconcileProgress {
                attempted: 1,
                failed: 1,
                ..Default::default()
            }),
            Err(app::Error::CellUnavailable),
        ] {
            let mut schedule = AuditSchedule::default();
            let delays = [
                quiet_frame(true),
                result,
                quiet_frame(true),
                quiet_frame(true),
            ]
            .map(|frame| schedule.next_delay(frame).as_secs());
            assert_eq!(delays, [2, 1, 1, 2]);
        }
    }

    #[test]
    fn projection_sweep_rotates_when_one_batch_covers_every_repository() {
        assert_eq!(next_projection_sweep_cursor(0, 12, 12), 1);
        assert_eq!(next_projection_sweep_cursor(1, 12, 12), 2);
    }

    #[test]
    fn projection_sweep_retries_capacity_deferral_without_growing_backoff() {
        let now = Instant::now();
        let retry_delay = Duration::from_secs(40);
        let mut state = ProjectionSweepState {
            source_token: "source".into(),
            changed_at: now,
            next_attempt: now,
            retry_delay,
        };

        state.record_schedule(now, MaintenanceSchedule::Deferred);

        assert_eq!(state.next_attempt, now + PROJECTION_SWEEP_INTERVAL);
        assert_eq!(state.retry_delay, retry_delay);
    }

    #[test]
    fn projection_probe_window_grows_with_idle_time_within_bounds() {
        let changed_at = Instant::now();
        let state = ProjectionSweepState {
            source_token: "source".into(),
            changed_at,
            next_attempt: changed_at,
            retry_delay: PROJECTION_RETRY_BASE,
        };

        let windows =
            [0, 20, 3600].map(|idle| state.probe_window(changed_at + Duration::from_secs(idle)));

        assert_eq!(
            windows,
            [
                PROJECTION_SWEEP_INTERVAL,
                Duration::from_secs(20),
                PROJECTION_PROBE_MAX
            ]
        );
    }
}
