//! Opt-in SQL can outlive its submitter. Persist the exact reader and input
//! before touching worker capacity. Alarm delivery repeats until admission.
use super::*;
use crate::cells::repository::iceberg_history::Submission;
use crate::cells::repository::{iceberg_compute, iceberg_queue::Share};
use tokio::sync::oneshot;

pub(super) async fn submit(
    catalog: Catalog,
    attempt: Attempt,
    account: [u8; 32],
    mut submission: Submission,
    digest: String,
) -> Result<Response, CatalogError> {
    let server = &catalog.server;
    let repo = &catalog.repository;
    let ticket = server.iceberg.admit()?;
    // Resolve retries before creating a second provider capture. The enqueue
    // transaction repeats both checks against concurrent submitters.
    let prior = read::<crate::cells::repository::iceberg_query::Admission>(
        server,
        repo,
        (attempt.request, digest.clone(), account),
    )
    .await?;
    if let Outcome::Existing(id) = accepted(prior)? {
        return Ok(acknowledgement(id));
    }
    let actor = app::actor(&catalog.principal).map_err(super::super::app_failure)?;
    let grants =
        read::<iceberg_compute::Get>(server, repo, access::scope(repo, &actor.issuer)).await?;
    let share = Share {
        weight: grants.weights.get(&actor.subject).copied().unwrap_or(1),
        inputs: submission.statement.as_ref().ok_or_else(busy)?.inputs.len() as u8,
        submitted: crate::cells::unix_now_ms().map_err(|_| busy())?,
    };
    let bulk = read_admission::acquire_query(server)
        .await
        .map_err(|_| busy())?;
    let pin = Pinned::acquire(
        &catalog,
        &catalog.reference,
        true,
        submission.restart.as_mut(),
    )
    .await?;
    let pending = submission
        .restart
        .as_ref()
        .and_then(|s| s.reader.clone())
        .ok_or_else(busy)?;
    let command = Action::Enqueue {
        share,
        account,
        digest,
        commit: pin.commit(),
        submission,
    };
    let result = change(server, repo, attempt, command).await;
    pin.finish(Ok(())).await?;
    drop(bulk);
    drop(ticket);
    match result {
        Ok(Outcome::Claimed(_)) => {}
        Ok(Outcome::Existing(id)) => {
            retention::release(repo, pending).await;
            return Ok(acknowledgement(id));
        }
        Err(
            error @ (CatalogError::CommitFailed(_)
            | CatalogError::BadRequest(_)
            | CatalogError::QuotaExceeded),
        ) => {
            retention::release(repo, pending).await;
            return Err(error);
        }
        // A lost reply can still have committed the capture. Its TTL covers
        // ambiguity without releasing the accepted job's only durable pin.
        Err(error) => return Err(error),
        _ => return Err(busy()),
    }
    let (tx, rx) = oneshot::channel();
    let host = server.clone();
    let repository = repo.clone();
    server.receives.spawn(async move {
        start(&host, &repository, attempt, account, share, Some(tx)).await;
    });
    // Give an immediately available slot a chance to publish running status.
    // Waiting on the fleet quota must not delay acknowledgement indefinitely.
    let _ = tokio::time::timeout(Duration::from_secs(2), rx).await;
    Ok(acknowledgement(attempt.lease))
}

pub(super) async fn start(
    server: &Arc<Server>,
    repo: &Arc<Repository>,
    attempt: Attempt,
    account: [u8; 32],
    share: Share,
    ack: Option<oneshot::Sender<()>>,
) {
    if !server.accepts_query_work()
        || server.cancellation.is_cancelled()
        || server.iceberg.pressure.stalled()
        || server.iceberg.pressure.local_only()
    {
        return;
    }
    let state = &server.iceberg;
    if ack.is_some() && state.background.available_permits() == 0 {
        return;
    }
    let Some(mut turn) = state
        .fair
        .acquire(
            &state.background,
            repo.organization,
            account,
            attempt.lease,
            share,
        )
        .await
    else {
        return;
    };
    if !server.accepts_query_work() || state.pressure.stalled() || state.pressure.local_only() {
        return;
    }
    let Ok(_slot) = server.iceberg.queries.clone().try_acquire_owned() else {
        return;
    };
    let Ok(_bulk) = read_admission::acquire_bulk(server) else {
        return;
    };
    // Each delivery must own its own quota claim. Losing the Cell race must
    // never release the winning coordinator's reservation.
    let ticket = Reservation {
        account,
        organization: repo.organization,
        attempt: Uuid::now_v7(),
    };
    let _ = quota::run(server, ticket, async {
        let outcome = change(server, repo, attempt, Action::Admit).await?;
        turn.started();
        let cancel = server.cancellation.child_token();
        let _guard = server.iceberg.jobs.track(attempt.lease, &cancel);
        if let Some(tx) = ack {
            let _ = tx.send(());
        }
        #[cfg(test)]
        if server
            .iceberg
            .stop_after_sql_acceptance
            .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            return Ok(());
        }
        execute_attempt(server, repo, attempt, outcome, cancel, true).await;
        Ok(())
    })
    .await;
}
