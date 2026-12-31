use crate::{
    actions::{
        self,
        imports::{self, Reader},
        plan,
    },
    app::{self, Error, Result},
    cells::repository::actions::{
        cache::Collect,
        captures::Unconfirmed,
        lines::{Removed, Unused},
        publication::{Deleted, Owned},
        push::{Comparison, Names, Pending, Resolve, Work},
        refresh::Approved,
        skips::{self, Plans, Reason},
    },
    git::receive::{ActionSource, ReceiveError, confirm_push, fence::Fence},
    repository::Repository,
    server::Server,
};
use crab_remote_git::{OperationKind, RepositoryOptions};
use futures_util::{StreamExt, stream};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
    time::Duration,
};
use uuid::Uuid;

pub(crate) async fn run(
    server: Arc<Server>,
    mut work: tokio::sync::mpsc::Receiver<Work>,
) -> crate::Result<()> {
    // This loop has one event at a time, so events take no maintenance permit.
    // The indexing that follows their own push can hold every permit.
    loop {
        let item = tokio::select! {
            biased;
            _ = server.cancellation.cancelled() => return Ok(()),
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
        match item {
            Work::DeleteOutput(request) => {
                if let Err(error) = request.collect(&server).await {
                    tracing::warn!(?error, "Actions output expiration pending");
                }
            }
            Work::DeleteCache(receipt) => {
                if let Err(error) = collect_cache(&server, receipt).await {
                    tracing::warn!(run=%receipt.source.run,?error,"Actions cache collection pending");
                }
            }
            Work::RetireAgent(pin) => {
                let session = pin.key.session;
                let host = server.clone();
                let result = server
                    .receives
                    .spawn(async move { retire_agent(&host, pin).await })
                    .await;
                if !matches!(result, Ok(Ok(()))) {
                    tracing::warn!(%session, "Agent root retirement pending");
                }
            }
            Work::RemoveRoot(unused) => {
                let line = unused.line;
                if let Err(error) = remove_root(&server, *unused).await {
                    tracing::warn!(%line,?error,"Actions root removal pending");
                }
            }
            Work::Refresh(page) => {
                let event = page.sweep.id;
                if let Err(error) = super::action_pulls::refresh(&server, *page).await {
                    tracing::warn!(%event,?error,"Actions pull refresh pending");
                }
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
            }
            Work::Schedule(due) => {
                let event = due.binding.submission;
                if let Err(error) = crate::api::scheduled(server.clone(), *due).await {
                    tracing::warn!(%event, ?error, "Actions schedule pending");
                }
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
            }
            Work::Plan(pending) => {
                let event = pending.push.binding.submission;
                if let Err(error) = process(&server, *pending).await {
                    tracing::warn!(%event,?error,"Actions push planning pending");
                }
            }
        }
    }
}

/// Tells each repository its current approvals, at the start of the server and
/// after every change. An expiry is a change too.
pub(crate) async fn report(server: Arc<Server>) -> crate::Result<()> {
    let mut approvals = server.actions_approvals.clone();
    let mut reported = BTreeMap::new();
    let mut waiting = VecDeque::new();
    let reports = async {
        loop {
            let now = crate::cells::unix_now_ms()?;
            if waiting.is_empty() {
                let approvals = approvals.borrow_and_update();
                let policies = approvals.policies();
                let known = reported.keys();
                let mut current: BTreeMap<_, _> = known.map(|id| (*id, Names::default())).collect();
                current.extend(policies.map(|p| (p.repository, p.names(now))));
                // A deleted repository has no open pull request to test.
                current.retain(|id, names| {
                    reported.get(id) != Some(names) && server.repositories.by_id(*id).is_some()
                });
                waiting.extend(current);
            }
            // One failure waits for the next turn, so that a server with other
            // approvals costs a single request every 30 seconds.
            while let Some((repository, names)) = waiting.pop_front() {
                match approve(&server, repository, names.clone()).await {
                    Ok(true) => {
                        reported.insert(repository, names);
                        continue;
                    }
                    Ok(false) => {
                        tracing::warn!(%repository, "another server still uses other Actions approvals");
                    }
                    Err(error) => {
                        tracing::warn!(%repository, ?error, "Actions approval report pending");
                    }
                }
                break;
            }
            tokio::select! {
                Ok(()) = approvals.changed() => waiting.clear(),
                () = tokio::time::sleep(Duration::from_secs(30)) => {}
            }
        }
    };
    let stopped = server.cancellation.run_until_cancelled(reports).await;
    stopped.unwrap_or(Ok(()))
}

// Whether the owner of the Repository Cell uses the same approvals.
async fn approve(server: &Server, repository: Uuid, names: Names) -> Result<bool> {
    let repo = server.repositories.by_id(repository);
    let repo = repo.ok_or(Error::NotFound)?;
    let cell = app::repository_cell(server, &repo)?;
    let identity = app::mutation_identity()?;
    let reported = cell.client.command::<Approved>(repo.id, identity, names);
    app::command_output(reported.await)
}

// A deleted repository refuses every publication. Without this, its Cell would
// ask for the same work until a restore. A repository that is merely new to
// this host has no deletion and keeps its retry.
async fn pause(server: &Server, id: Uuid) -> Result<()> {
    let deleted = server.cleanup_repositories().deleted(id).await?;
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

async fn remove(
    server: &Server,
    repo: &Repository,
    removal: ActionSource,
) -> std::result::Result<(), ReceiveError> {
    if removal.receipt(repo).await?.is_some() {
        return Ok(());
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
                    .await?;
                Ok(())
            },
        )
        .await
}

async fn retire_agent(server: &Server, pin: crate::cells::repository::agents::Pin) -> Result<()> {
    use crate::cells::repository::{actions::lines::Root, agents::Retired};
    let repo = server
        .repositories
        .by_id(pin.key.repository)
        .ok_or(Error::NotFound)?;
    let failed = |error| Error::ActionSource(Box::new(error));
    let _permit = server
        .maintenance_admission
        .clone()
        .try_acquire_owned()
        .map_err(|_| Error::CellUnavailable)?;
    let capture = ActionSource::agent(pin.key, &pin.commit).map_err(failed)?;
    Fence::start(server, None, &repo, &server.cancellation)
        .await
        .map_err(failed)?;
    if let Some(transaction) = capture.receipt(&repo).await.map_err(failed)? {
        let root = Root {
            repository: repo.id,
            name: crate::git::agent_root(pin.key.session),
            commit: pin.commit.clone(),
        };
        let removal = ActionSource::removal(&root, &transaction).map_err(failed)?;
        remove(server, &repo, removal).await.map_err(failed)?;
    } else {
        // A missing receipt alone cannot rule out a publisher in flight.
        // The plan lease fences it. A later attempt must recheck the revoked permit.
        capture
            .with_leases(server, &repo, Default::default(), |_, _| async { Ok(()) })
            .await
            .map_err(failed)?;
    }
    let cell = app::repository_cell(server, &repo)?;
    app::command_output(
        cell.client
            .command::<Retired>(repo.id, app::mutation_identity()?, pin)
            .await,
    )
}

// Every event and run that needed the commit has ended. An unacknowledged
// deletion replays its own Git receipt.
async fn remove_root(server: &Arc<Server>, unused: Unused) -> Result<()> {
    let _permit = server
        .maintenance_admission
        .clone()
        .try_acquire_owned()
        .map_err(|_| Error::CellUnavailable)?;
    let Unused {
        line,
        root,
        transaction,
    } = unused;
    let repo = server
        .repositories
        .by_id(root.repository)
        .ok_or(Error::NotFound)?;
    let failed = |error| Error::ActionSource(Box::new(error));
    let removal = ActionSource::removal(&root, &transaction).map_err(failed)?;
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
    let binding = &pending.push.binding;
    let repo = server
        .repositories
        .by_id(binding.repository)
        .ok_or(Error::NotFound)?;
    if pending.logged {
        // The Cell committed the event with the refs. Its log can still be
        // ahead of storage after a handoff, and the wire receipt can expire.
        repo.push_log
            .published(server, &repo, &pending.push.reference)
            .await?;
    } else {
        confirm_push(&repo, &pending.push, &pending.transaction)
            .await
            .map_err(|e| Error::ActionSource(Box::new(e)))?;
    }
    // An event of a former owner never starts a run for the current one.
    let plans = if repo.ownership_epoch == binding.owner_epoch {
        plan_push(server, &repo, &pending).await?
    } else {
        Plans::new()
    };
    let cell = app::repository_cell(server, &repo)?;
    let resolve = Resolve {
        event: binding.submission,
        transaction: pending.transaction,
        plans,
    };
    let identity = app::mutation_identity()?;
    app::command_output(
        cell.client
            .command::<Resolve>(repo.id, identity, resolve)
            .await,
    )
}

async fn plan_push(server: &Server, repo: &Repository, pending: &Pending) -> Result<Plans> {
    let push = &pending.push;
    let refuse = |paths: Vec<String>, reason: Reason| -> Plans {
        let refused = paths.into_iter();
        refused
            .map(|path| (path, Err(Some(reason.clone()))))
            .collect()
    };
    let paths = push.workflows.iter().cloned();
    let (paths, missing) = paths.partition(|path| pending.workflows.contains_key(path));
    let mut plans = refuse(missing, Reason::Missing);
    if paths.is_empty() {
        return Ok(plans);
    }
    if crate::repository::settings::load_lifecycle(server, repo)
        .await?
        .archived
    {
        plans.extend(refuse(paths, Reason::Archived));
        return Ok(plans);
    }
    let parse = |oid: &str| gix_hash::ObjectId::from_hex(oid.as_bytes());
    let commit = parse(&push.commit).map_err(|_| Error::Conflict)?;
    // `None` has no base to compare with. Only a new root history has none
    // because it changes every file.
    let base = match &push.origin.comparison {
        Some(Comparison::Previous) => Some(push.origin.previous.as_ref()),
        Some(Comparison::Ancestor(oid)) => Some(Some(oid)),
        Some(Comparison::Empty) => Some(None),
        None => None,
    };
    let base = base
        .map(|oid| oid.map(|oid| parse(oid)).transpose())
        .transpose()
        .map_err(|_| Error::Conflict)?;
    let namespace = if push.tag_oid.is_some() {
        "refs/tags/"
    } else {
        "refs/heads/"
    };
    let name = push
        .reference
        .strip_prefix(namespace)
        .ok_or(Error::Conflict)?;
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
        let mut discovery = actions::discover(&snapshot, &operation).await?;
        discovery
            .load_actions(&paths, &snapshot, &operation)
            .await?;
        let revision = actions::RevisionInfo::from_commit(&snapshot.commit(&operation).await?);
        Ok((snapshot, discovery, revision))
    }
    .await;
    let (snapshot, mut discovery, revision) = operation
        .finish(outcome)
        .await
        .map_err(crate::Error::from)?;
    imports::load(&mut discovery, server, repo, Reader::Jobs, &cancel).await?;
    let changed = async {
        let Some(base) = base else {
            return Ok(None);
        };
        let limits = actions::changes::limits();
        let op = git
            .operation_with_limits(OperationKind::Compare, &cancel, limits)
            .await?;
        let names = actions::changes::paths(&git, &snapshot, base, &op).await;
        op.finish(names).await
    };
    let source = Definitions {
        discovery,
        revision,
        reference: push.reference.clone(),
        full_name: repo.full_name(),
    };
    let event = |changed_paths| match push.tag_oid {
        Some(_) => plan::Event::Tag {
            tag: name.to_owned(),
        },
        None => plan::Event::Push {
            branch: name.to_owned(),
            changed_paths,
        },
    };
    plans.extend(source.plan(paths, event, changed).await?);
    Ok(plans)
}

/// The workflow files at the commit of an event.
pub(super) struct Definitions {
    pub discovery: actions::Discovery,
    pub revision: actions::RevisionInfo,
    pub reference: String,
    pub full_name: String,
}

impl Definitions {
    /// Plans these workflows for an event. `changed` lists the paths that it
    /// changes, or nothing if they are unknown or too many.
    pub(super) async fn plan(
        self,
        paths: Vec<String>,
        event: impl Fn(Option<Vec<String>>) -> plan::Event,
        changed: impl Future<Output = crab_remote_git::Result<Option<Vec<String>>>>,
    ) -> Result<Plans> {
        let discovery = Arc::new(self.discovery);
        let preview = async |paths: Vec<String>, event: plan::Event| {
            let (discovery, reference) = (discovery.clone(), self.reference.clone());
            let plans = move || {
                let plan = |path: String| {
                    let plan = plan::preview(&discovery, &path, event.clone(), &reference);
                    (path, plan)
                };
                paths.into_iter().map(plan).collect::<BTreeMap<_, _>>()
            };
            tokio::task::spawn_blocking(plans)
                .await
                .map_err(crate::Error::from)
        };
        // Resolve trigger and branch filters before spending a second Git read
        // budget. One comparison then serves the path filters of every
        // workflow. No client-supplied paths participate in this decision.
        let mut previews = preview(paths, event(None)).await?;
        let mut plans = Plans::new();
        let filtered = previews.iter().filter(|(_, plan)| {
            let issue = plan.as_ref().err();
            issue.is_some_and(plan::Diagnostic::needs_comparison)
        });
        let filtered: Vec<_> = filtered.map(|(path, _)| path.clone()).collect();
        if !filtered.is_empty() {
            match changed.await {
                Ok(Some(names)) => previews.extend(preview(filtered, event(Some(names))).await?),
                Ok(None) | Err(crab_remote_git::Error::LimitExceeded { .. }) => {
                    for path in filtered {
                        previews.remove(&path);
                        plans.insert(path, Err(Some(Reason::Comparison)));
                    }
                }
                Err(error) => return Err(crate::Error::from(error).into()),
            }
        }
        for (path, plan) in previews {
            let plan = skips::planned(plan, self.revision.clone(), self.full_name.clone());
            plans.insert(path, plan);
        }
        Ok(plans)
    }
}
