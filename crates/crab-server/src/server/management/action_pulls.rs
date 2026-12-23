//! Prepare a private, receipt-bound test merge. Revalidate both tips under
//! the publication leases and the pull route in the Repository transaction.
use crate::{
    actions::{self, plan},
    app::{self, Error, Result},
    cells::repository::actions::{
        gate::Parents,
        pull::{Activity, Pending, Resolve, Step},
        refresh::{Advance, Page},
        skips::{self, Planning, Reason},
    },
    git::receive::{ActionSource, ReceiveError, fence::Fence},
    repository::Repository,
    server::Server,
};
use crab_read::capsule_protocol::CapsuleRefView;
use crab_remote_git::{OperationKind, RepositoryOptions};
use std::collections::BTreeSet;
use uuid::Uuid;

async fn resolve(server: &Server, repo: &Repository, event: Uuid, step: Step) -> Result<bool> {
    let cell = app::repository_cell(server, repo)?;
    app::command_output(
        cell.client
            .command::<Resolve>(repo.id, app::mutation_identity()?, Resolve { event, step })
            .await,
    )
}

fn source_error(error: ReceiveError) -> Error {
    Error::ActionSource(Box::new(error))
}

pub(super) async fn refresh(server: &Server, page: Page) -> Result<()> {
    let _permit = server
        .maintenance_admission
        .clone()
        .try_acquire_owned()
        .map_err(|_| Error::CellUnavailable)?;
    let sweep = &page.sweep;
    let repo = server
        .repositories
        .by_id(sweep.repository)
        .ok_or(Error::NotFound)?;
    let cell = app::repository_cell(server, &repo)?;
    let mut names = BTreeSet::from([sweep.reference.clone()]);
    names.extend(page.heads.iter().map(|(_, name)| name.clone()));
    let live = repo.ref_view_for_refs(&names).await?;
    let current = repo.ownership_epoch == sweep.epoch
        && live.head() == sweep.reference
        && live.refs().get(&sweep.reference) == Some(&sweep.base)
        && sweep
            .transaction
            .as_ref()
            .is_none_or(|tx| live.visible_ref_transactions().get(&sweep.reference) == Some(tx));
    let input = page.resolve(current.then(|| live.refs()));
    app::command_output(
        cell.client
            .command::<Advance>(repo.id, app::mutation_identity()?, input)
            .await,
    )
}

pub(super) async fn process(server: &Server, pending: Pending) -> Result<()> {
    let _permit = server
        .maintenance_admission
        .clone()
        .try_acquire_owned()
        .map_err(|_| Error::CellUnavailable)?;
    let binding = &pending.binding;
    let event = binding.submission;
    let repo = server
        .repositories
        .by_id(binding.repository)
        .ok_or(Error::NotFound)?;
    let repo = repo.as_ref();
    let origin = &pending.origin;
    // An event of a former owner only has to give back what it holds.
    let owned = repo.ownership_epoch == binding.owner_epoch;
    if !owned && pending.commit.is_none() {
        let step = Step::Absent {
            commit: None,
            reason: None,
            moved: None,
        };
        resolve(server, repo, event, step).await?;
        return Ok(());
    }
    let fence = Fence::start(server, None, repo, &server.cancellation)
        .await
        .map_err(source_error)?;
    let mut names = BTreeSet::from([origin.base_ref.clone(), origin.head_ref.clone()]);
    if origin.group().is_some() {
        names.insert(origin.reference());
    }
    let tips = |live: &CapsuleRefView| {
        let tip = |name: &String| live.refs().get(name).cloned();
        (live.head() == origin.base_ref)
            .then(|| tip(&origin.base_ref).zip(tip(&origin.head_ref)))
            .flatten()
    };
    // A recovery with a prepared SHA looks for a receipt before doing
    // another merge. Its parents may no longer have public branch names.
    let mut built = None;
    let commit = if let Some(oid) = &pending.commit {
        oid.clone()
    } else {
        use crab_remote_git::Error::LimitExceeded;
        let merge = match Box::pin(crate::api::action_merge(server, repo, origin)).await {
            Err(Error::MergeConflict) => Err(Some(Reason::Conflict)),
            // Every retry would read as much again and keep its queue slot.
            Err(Error::Repository(crate::Error::Remote(LimitExceeded { .. }))) => {
                Err(Some(Reason::MergeLimit))
            }
            result => result?.ok_or(None),
        };
        let merge = match merge {
            Ok(merge) => merge,
            Err(reason) => {
                let moved = match reason {
                    None => tips(&repo.ref_view_for_refs(&names).await?),
                    Some(_) => None,
                };
                let step = Step::Absent {
                    commit: None,
                    reason,
                    moved,
                };
                resolve(server, repo, event, step).await?;
                return Ok(());
            }
        };
        let oid = merge.oid.to_string();
        built = Some(merge);
        oid
    };
    let source = ActionSource::capture(repo, event, &commit).map_err(source_error)?;
    let deletion = {
        let source = &source;
        let pending = &pending;
        let receipt = source.receipt(repo).await.map_err(source_error)?;
        let recovering = receipt.is_some();
        let refs = names.clone();
        let capture = |writers, cancel: tokio_util::sync::CancellationToken| async move {
            let current = server
                .repositories
                .by_id(repo.id)
                .ok_or(ReceiveError::NotFound)?;
            if current.identity != repo.identity || current.ownership_epoch != repo.ownership_epoch
            {
                return Err(ReceiveError::BranchChanged);
            }
            let live = repo.ref_view_for_refs(&names).await?;
            // A later ref update can restore the same OID. Bind each Git
            // event to its visible transaction as well as the two tips.
            let changed = if origin.activity == Activity::BaseRefresh {
                &origin.base_ref
            } else {
                &origin.head_ref
            };
            let matches = owned
                && origin
                    .transaction
                    .as_ref()
                    .is_none_or(|tx| live.visible_ref_transactions().get(changed) == Some(tx))
                && origin.group().is_none_or(|g| {
                    let name = origin.reference();
                    g.publication.commit == commit
                        && live.refs().get(&name) == Some(&commit)
                        && live.visible_ref_transactions().get(&name)
                            == Some(&g.publication.transaction)
                        && Parents::capture(&live, &origin.base_ref, &origin.head_ref)
                            == origin.parents
                })
                && live.head() == origin.base_ref
                && live.refs().get(&origin.base_ref) == Some(&origin.base_oid)
                && live.refs().get(&origin.head_ref) == Some(&origin.head_oid);
            let allowed =
                matches && resolve(server, repo, event, Step::Prepare(commit.clone())).await?;
            let transaction = if let Some(transaction) = receipt {
                transaction
            } else if !allowed {
                let (commit, moved) = if matches {
                    (Some(commit), None)
                } else {
                    (pending.commit.clone(), tips(&live))
                };
                let step = Step::Absent {
                    commit,
                    reason: None,
                    moved,
                };
                resolve(server, repo, event, step).await?;
                return Ok(None);
            } else {
                let objects = if origin.group().is_some() {
                    // Retain the queue's already published commit even when
                    // the candidate ref is later replaced or removed.
                    Vec::new()
                } else {
                    let merge = match built {
                        Some(m) => m,
                        None => Box::pin(crate::api::action_merge(server, repo, origin))
                            .await?
                            .ok_or(ReceiveError::BranchChanged)?,
                    };
                    if merge.oid.to_string() != commit {
                        return Err(ReceiveError::BranchChanged);
                    }
                    merge.objects
                };
                Box::pin(source.publish(server, repo, fence.as_ref(), &writers, &cancel, objects))
                    .await?
            };
            #[cfg(test)]
            if pending.interrupt_after_capture {
                return Ok(None);
            }
            let plan = if allowed {
                Box::pin(plan_merge(server, repo, pending, &commit, &cancel)).await?
            } else {
                Err(None)
            };
            if cancel.is_cancelled() {
                return Err(ReceiveError::Cancelled);
            }
            let parents = Parents::capture(&live, &origin.base_ref, &origin.head_ref);
            let step = Step::Published {
                parents,
                commit,
                transaction: transaction.clone(),
                plan,
            };
            Ok(resolve(server, repo, event, step)
                .await?
                .then_some(transaction))
        };
        if recovering {
            source
                .with_ref_leases(server, repo, refs, server.cancellation.clone(), capture)
                .await
        } else {
            source.with_leases(server, repo, refs, capture).await
        }
        .map_err(source_error)?
    };
    if let Some(transaction) = deletion {
        let deletion = source.deletion(&transaction);
        let removal = super::action_sources::remove(server, repo, deletion)
            .await
            .map_err(source_error)?;
        resolve(
            server,
            repo,
            event,
            Step::Removed {
                transaction,
                removal,
            },
        )
        .await?;
    }
    Ok(())
}

async fn plan_merge(
    server: &Server,
    repo: &Repository,
    pending: &Pending,
    commit: &str,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<Planning> {
    let origin = &pending.origin;
    let parse = |s: &str| gix_hash::ObjectId::from_hex(s.as_bytes()).map_err(|_| Error::Conflict);
    let merge = parse(commit)?;
    let base = parse(&origin.base_oid)?;
    let head = parse(&origin.head_oid)?;
    let (_, git) = repo
        .open_capsule_repository(server, RepositoryOptions::default(), cancel)
        .await?;
    let op = git
        .operation(OperationKind::Tree, cancel)
        .await
        .map_err(crate::Error::from)?;
    let result = async {
        let merged = git.snapshot_retained(merge, &op).await?;
        let target = git.snapshot_retained(base, &op).await?;
        let discovery = actions::discover(&merged, &op).await?;
        let trusted = actions::discover(&target, &op).await?;
        let revision = actions::RevisionInfo::from_commit(&merged.commit(&op).await?);
        Ok((discovery, trusted, revision))
    }
    .await;
    let (discovery, trusted, revision) = op.finish(result).await.map_err(crate::Error::from)?;
    let discovery = std::sync::Arc::new(discovery);
    let preview = async |changed_paths| {
        let discovery = discovery.clone();
        let path = pending.path.clone();
        let reference = origin.base_ref.clone();
        let base = reference.trim_start_matches("refs/heads/").into();
        let event = if origin.group().is_some() {
            plan::Event::MergeGroup { base }
        } else {
            plan::Event::PullRequest {
                activity: origin.activity.name().into(),
                base,
                changed_paths,
            }
        };
        tokio::task::spawn_blocking(move || plan::preview(&discovery, &path, event, &reference))
            .await
            .map_err(crate::Error::from)
    };
    let mut result = preview(None).await?;
    if result.as_ref().is_err_and(|e| e.needs_comparison()) {
        // Filters use only the PR's changes since divergence. A target-only
        // edit is present in the test merge but must not trigger this run.
        let op = git
            .operation_with_limits(OperationKind::Compare, cancel, actions::changes::limits())
            .await
            .map_err(crate::Error::from)?;
        let paths = async {
            let target = git.snapshot_retained(base, &op).await?;
            let proposed = git.snapshot_retained(head, &op).await?;
            let ancestors = target
                .merge_bases_across_captures(&proposed, &op, &op)
                .await?;
            let [ancestor] = ancestors.as_slice() else {
                return Ok(None);
            };
            actions::changes::paths(&git, &proposed, Some(*ancestor), &op).await
        }
        .await;
        match op.finish(paths).await {
            Ok(Some(paths)) => result = preview(Some(paths)).await?,
            Ok(None) | Err(crab_remote_git::Error::LimitExceeded { .. }) => {
                return Ok(Err(Some(Reason::Comparison)));
            }
            Err(error) => return Err(crate::Error::from(error).into()),
        }
    }
    if let Ok(plan) = &result
        && !plan.jobs.is_empty()
        && !plan.matches_definitions(&trusted)
    {
        return Ok(Err(Some(Reason::Definition)));
    }
    Ok(skips::planned(result, revision, repo.full_name()))
}
