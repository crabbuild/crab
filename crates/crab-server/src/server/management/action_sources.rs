use crate::{
    app::{self, Error, Result},
    cells::repository::actions::{
        Lookup,
        cache::Collect,
        captures::Unconfirmed,
        lines::{Removed, Unused},
        publication::{Deleted, Owned},
        push::{Pending, Policy, Resolve, Work},
        refresh::Approved,
        retention::{Expire, Source},
        skips::{self, Planning, Reason},
    },
    git::receive::{ActionSource, ReceiveError, confirm_push, fence::Fence},
    repository::Repository,
    server::Server,
};
use axum::{
    extract::{Path, State},
    http::StatusCode,
};
use futures_util::{StreamExt, stream};
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

pub(super) async fn expire(
    State(server): State<Arc<Server>>,
    Path((owner, name, id)): Path<(String, String, Uuid)>,
) -> Result<StatusCode> {
    let repo = server
        .repositories
        .get(&(owner, name))
        .ok_or(Error::NotFound)?;
    cleanup(server, repo, id).await
}

pub(crate) async fn run(
    server: Arc<Server>,
    mut work: tokio::sync::mpsc::Receiver<Work>,
) -> crate::Result<()> {
    let mut approval = server.actions_policy.as_ref().filter(|p| p.include_updates);
    let mut retry = tokio::time::interval(Duration::from_secs(30));
    loop {
        let item = tokio::select! {
            biased;
            _ = server.cancellation.cancelled() => return Ok(()),
            _ = retry.tick(), if approval.is_some() => {
                if let Some(policy) = approval {
                    match approve(&server, policy).await {
                        Ok(true) => approval = None,
                        Ok(false) => tracing::warn!(repository=%policy.repository, "another server still uses a different Actions approval"),
                        Err(error) => tracing::warn!(repository=%policy.repository, ?error, "Actions approval report pending"),
                    }
                }
                continue;
            }
            item = work.recv() => match item {
                Some(key) => key,
                None => return Ok(()),
            }
        };
        if let Some(id) = item.publishes_to()
            && server.repositories.by_id(id).is_none()
        {
            if let Err(error) = pause(&server, id).await {
                tracing::warn!(repository=%id, ?error, "Actions work of a missing repository pending");
            }
            continue;
        }
        // The alarm conveys a hint, never repository authority. Resolve the
        // current catalog and accept only its original UUID. A former owner
        // leaves refs, objects and queue slots that only its successor removes.
        let key = match item {
            Work::DeleteOutput(request) => {
                if let Err(error) = request.collect(&server).await {
                    tracing::warn!(?error, "Actions output expiration pending");
                }
                continue;
            }
            Work::DeleteCache(receipt) => {
                if let Err(error) = collect_cache(&server, receipt).await {
                    tracing::warn!(run=%receipt.source.run,?error,"Actions cache collection pending");
                }
                continue;
            }
            Work::Expire(key) => key,
            Work::RemoveRoot(unused) => {
                let line = unused.line;
                if let Err(error) = remove_root(&server, *unused).await {
                    tracing::warn!(%line,?error,"Actions branch root removal pending");
                }
                continue;
            }
            Work::Refresh(page) => {
                let event = page.sweep.id;
                if let Err(error) = super::action_pulls::refresh(&server, *page).await {
                    tracing::warn!(%event,?error,"Actions pull refresh pending");
                }
                continue;
            }
            Work::Pull(pending) => {
                let event = pending.binding.submission;
                let host = server.clone();
                let processed = server
                    .receives
                    .spawn(async move { super::action_pulls::process(&host, *pending).await })
                    .await
                    .map_err(|_| Error::CellUnavailable)
                    .and_then(|result| result);
                if let Err(error) = processed {
                    tracing::warn!(%event,?error,"Actions pull planning pending");
                }
                continue;
            }
            Work::Capture(pending) => {
                let submission = pending.binding.submission;
                let host = server.clone();
                let settled = server
                    .receives
                    .spawn(async move { settle_capture(&host, *pending).await })
                    .await
                    .map_err(|_| Error::CellUnavailable)
                    .and_then(|result| result);
                if let Err(error) = settled {
                    tracing::warn!(%submission,?error,"Actions request recovery pending");
                }
                continue;
            }
            Work::Plan(pending) => {
                let event = pending.push.binding.submission;
                if let Err(error) = process(&server, *pending).await {
                    tracing::warn!(%event,?error,"Actions push planning pending");
                }
                continue;
            }
        };
        if let Some(repo) = server.repositories.by_id(key.repository)
            && let Err(error) = cleanup(server.clone(), repo, key.run).await
        {
            tracing::warn!(run=%key.run, ?error, "Actions source expiration pending");
        }
    }
}

// Whether the Repository Cell knows this approval. A restored repository has a
// new owner epoch, so the approval of a deleted one has nothing to report.
async fn approve(server: &Server, policy: &Policy) -> Result<bool> {
    let Some(repo) = server.repositories.by_id(policy.repository) else {
        return Ok(true);
    };
    let cell = app::repository_cell(server, &repo)?;
    let identity = app::mutation_identity()?;
    let approval = policy.enrollment.clone();
    let reported = cell.client.command::<Approved>(repo.id, identity, approval);
    app::command_output(reported.await)
}

// A deleted repository refuses every publication. Without this, its Cell would
// ask for the same work until a restore. A repository that is merely new to
// this host has no deletion and keeps its retry.
async fn pause(server: &Server, id: Uuid) -> Result<()> {
    let deleted = server.deleted_repository(id).await?;
    let epoch = deleted.ok_or(Error::NotFound)?.ownership_epoch;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let identity = app::mutation_identity()?;
    app::command_output(cells.command::<Deleted>(id, identity, epoch).await)
}

/// Tells these Repository Cells their ownership epoch after a transfer or a
/// restore. The catalog has changed already and can name many private forks,
/// so neither a request nor a shutdown waits for this. A Cell that misses it
/// learns the same epoch from its next Git publication or approved event.
pub(crate) fn claim(server: &Server, owned: Vec<(Uuid, u32)>) {
    let Some(cells) = server.cells() else {
        return;
    };
    let claims = async move {
        let cells = &cells;
        stream::iter(owned)
            .for_each_concurrent(8, |(id, epoch)| async move {
                let claimed = async {
                    let identity = app::mutation_identity()?;
                    app::command_output(cells.command::<Owned>(id, identity, epoch).await)
                };
                if let Err(error) = claimed.await {
                    tracing::warn!(repository=%id, ?error, "Actions does not know the repository owner yet");
                }
            })
            .await;
    };
    let stop = server.cancellation.clone();
    server
        .receives
        .spawn(stop.run_until_cancelled_owned(claims));
}

async fn settle_capture(server: &Server, pending: Unconfirmed) -> Result<()> {
    let _permit = server
        .maintenance_admission
        .clone()
        .try_acquire_owned()
        .map_err(|_| Error::CellUnavailable)?;
    let repo = server
        .repositories
        .by_id(pending.binding.repository)
        .ok_or(Error::NotFound)?;
    crate::api::settle_action_capture(server, &repo, pending).await
}

async fn collect_cache(server: &Arc<Server>, receipt: Collect) -> Result<()> {
    use crate::cells::action_output::{Target, remove};
    let source = receipt.source;
    remove(server, source, Target::Artifact(receipt.id))
        .await
        .map_err(Error::Cell)?;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let identity = app::mutation_identity()?;
    let output = cells.command::<Collect>(source.repository, identity, receipt);
    app::command_output(output.await)
}

async fn cleanup(server: Arc<Server>, repo: Arc<Repository>, id: Uuid) -> Result<StatusCode> {
    let permit = server
        .maintenance_admission
        .clone()
        .try_acquire_owned()
        .map_err(|_| Error::CellUnavailable)?;
    let cell = app::repository_cell(&server, &repo)?;
    let row = app::query_output(cell.client.query::<Lookup>(repo.id, None, id).await)?
        .filter(|row| row.run.key.repository == repo.id)
        .ok_or(Error::NotFound)?;
    if matches!(row.source, Source::Expired { .. }) {
        return Ok(StatusCode::NO_CONTENT);
    }
    let run = row.run;
    // Publication must drain leases even if the operator disconnects.
    let tracker = server.receives.clone();
    tracker
        .spawn(async move {
            let _permit = permit;
            let change = async |transaction| {
                let input = Expire {
                    run: run.clone(),
                    transaction,
                };
                let output = cell
                    .client
                    .command::<Expire>(repo.id, app::mutation_identity()?, input)
                    .await;
                if !app::command_output(output)? {
                    return Err(Error::Conflict);
                }
                Ok(())
            };
            change(None).await?;
            // Other events can share what keeps the commit of a push run.
            if run.push.is_some() {
                return Ok(StatusCode::NO_CONTENT);
            }
            let removal = ActionSource::removal(&repo, &run)
                .await
                .map_err(|error| Error::ActionSource(Box::new(error)))?;
            let transaction = remove(&server, &repo, removal)
                .await
                .map_err(|error| Error::ActionSource(Box::new(error)))?;
            change(Some(transaction)).await?;
            Ok(StatusCode::NO_CONTENT)
        })
        .await
        .map_err(|_| Error::CellUnavailable)?
}

pub(super) async fn remove(
    server: &Server,
    repo: &Repository,
    removal: ActionSource,
) -> std::result::Result<String, ReceiveError> {
    if let Some(transaction) = removal.receipt(repo).await? {
        return Ok(transaction);
    }
    let fence = Fence::start(server, None, repo, &server.cancellation).await?;
    let removal = &removal;
    removal
        .with_leases(
            server,
            repo,
            Default::default(),
            |writers, cancel| async move {
                let current = server
                    .repositories
                    .by_id(repo.id)
                    .ok_or(ReceiveError::NotFound)?;
                if current.identity != repo.identity
                    || current.ownership_epoch != repo.ownership_epoch
                {
                    return Err(ReceiveError::BranchChanged);
                }
                removal
                    .publish(server, repo, fence.as_ref(), &writers, &cancel, Vec::new())
                    .await
            },
        )
        .await
}

// The events of a rewritten or deleted branch have all ended. An unacknowledged
// deletion replays its own Git receipt.
async fn remove_root(server: &Arc<Server>, unused: Unused) -> Result<()> {
    let _permit = server
        .maintenance_admission
        .clone()
        .try_acquire_owned()
        .map_err(|_| Error::CellUnavailable)?;
    let Unused {
        line,
        tip,
        transaction,
    } = unused;
    let repo = server
        .repositories
        .by_id(tip.repository)
        .ok_or(Error::NotFound)?;
    let failed = |error| Error::ActionSource(Box::new(error));
    let removal = ActionSource::tip_removal(&repo, &tip, &transaction).map_err(failed)?;
    // Drain the ref leases with ordinary receives if shutdown interrupts
    // this worker.
    let target = repo.clone();
    let host = server.clone();
    server
        .receives
        .spawn(async move { remove(&host, &target, removal).await })
        .await
        .map_err(|_| Error::CellUnavailable)?
        .map_err(failed)?;
    let cell = app::repository_cell(server, &repo)?;
    let identity = app::mutation_identity()?;
    app::command_output(
        cell.client
            .command::<Removed>(repo.id, identity, line)
            .await,
    )
}

async fn process(server: &Arc<Server>, pending: Pending) -> Result<()> {
    let _permit = server
        .maintenance_admission
        .clone()
        .try_acquire_owned()
        .map_err(|_| Error::CellUnavailable)?;
    let binding = &pending.push.binding;
    let repo = server
        .repositories
        .by_id(binding.repository)
        .ok_or(Error::NotFound)?;
    confirm_push(&repo, &pending.push, &pending.transaction)
        .await
        .map_err(|e| Error::ActionSource(Box::new(e)))?;
    // An event of a former owner never starts a run for the current one.
    let plan = if repo.ownership_epoch != binding.owner_epoch {
        Err(None)
    } else if pending.workflow.is_none() {
        Err(Some(Reason::Missing))
    } else if crate::repository::settings::load_lifecycle(server, &repo)
        .await?
        .archived
    {
        Err(Some(Reason::Archived))
    } else {
        plan_push(server, &repo, &pending.push).await?
    };
    let cell = app::repository_cell(server, &repo)?;
    let resolve = Resolve {
        event: binding.submission,
        transaction: pending.transaction,
        plan,
    };
    let identity = app::mutation_identity()?;
    app::command_output(
        cell.client
            .command::<Resolve>(repo.id, identity, resolve)
            .await,
    )
}

async fn plan_push(
    server: &Server,
    repo: &Repository,
    push: &crate::cells::repository::actions::push::Push,
) -> Result<Planning> {
    use crate::actions::{changes, discover, plan};
    use crate::cells::repository::actions::push::Comparison;
    use crab_remote_git::{OperationKind, RepositoryOptions};
    let commit =
        gix_hash::ObjectId::from_hex(push.commit.as_bytes()).map_err(|_| Error::Conflict)?;
    let branch = push
        .reference
        .strip_prefix("refs/heads/")
        .ok_or(Error::Conflict)?
        .to_owned();
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let (_, git) = repo
        .open_capsule_repository(server, RepositoryOptions::default(), &cancel)
        .await?;
    let operation = git
        .operation(OperationKind::Tree, &cancel)
        .await
        .map_err(crate::Error::from)?;
    // Read the retained revision even if another publication has already
    // replaced or deleted this branch. Never substitute the current tip.
    let outcome = async {
        let snapshot = git.snapshot_retained(commit, &operation).await?;
        let discovery = discover(&snapshot, &operation).await?;
        let revision =
            crate::actions::RevisionInfo::from_commit(&snapshot.commit(&operation).await?);
        Ok((snapshot, discovery, revision))
    }
    .await;
    let (snapshot, discovery, revision) = operation
        .finish(outcome)
        .await
        .map_err(crate::Error::from)?;
    let discovery = Arc::new(discovery);
    let preview = async |changed_paths| {
        let discovery = discovery.clone();
        let reference = push.reference.clone();
        let path = push.path.clone();
        let event = plan::Event::Push {
            branch: branch.clone(),
            changed_paths,
        };
        tokio::task::spawn_blocking(move || plan::preview(&discovery, &path, event, &reference))
            .await
            .map_err(crate::Error::from)
    };
    // Resolve trigger and branch filters before spending a second Git read
    // budget. No client-supplied paths participate in this decision.
    let mut result = preview(None).await?;
    if result.as_ref().is_err_and(|issue| issue.needs_comparison()) {
        let base = match &push.origin.comparison {
            Some(Comparison::Previous) => {
                Some(push.origin.previous.as_deref().ok_or(Error::Conflict)?)
            }
            Some(Comparison::Ancestor(oid)) => Some(oid.as_str()),
            Some(Comparison::Empty) => None,
            None => return Ok(Err(Some(Reason::Comparison))),
        };
        let base = base
            .map(|oid| gix_hash::ObjectId::from_hex(oid.as_bytes()))
            .transpose()
            .map_err(|_| Error::Conflict)?;
        let limits = changes::limits();
        let op = git
            .operation_with_limits(OperationKind::Compare, &cancel, limits)
            .await
            .map_err(crate::Error::from)?;
        let paths = changes::paths(&git, &snapshot, base, &op).await;
        match op.finish(paths).await {
            Ok(Some(paths)) => result = preview(Some(paths)).await?,
            Ok(None) | Err(crab_remote_git::Error::LimitExceeded { .. }) => {
                return Ok(Err(Some(Reason::Comparison)));
            }
            Err(error) => return Err(crate::Error::from(error).into()),
        }
    }
    Ok(skips::planned(result, revision, repo.full_name()))
}
