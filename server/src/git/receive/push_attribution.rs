use crab_git::receive_plan::RefUpdate;
use crab_read::capsule_protocol::CapsuleRepositoryView;
use crab_remote::prepare::CapsuleArtifacts;

use crate::{
    app,
    auth::Principal,
    cells::repository::{
        GetMergeMethods, git_log,
        push_attribution::{self, Attribution, Authority, Record, RefVersion},
    },
    repository::Repository,
    server::Server,
};

use super::{Result, validate};

pub(super) fn tracks(server: &Server, principal: &Principal, updates: &[RefUpdate]) -> bool {
    server.cells().is_some()
        && principal.import_grant().is_none()
        && updates.iter().any(branch_update)
}

fn branch_update(update: &RefUpdate) -> bool {
    update.name.starts_with("refs/heads/") && update.new.is_some() && update.new != update.old
}

/// Describe the branch updates of one publication, still without its authority.
pub(super) fn prepare(
    server: &Server,
    principal: &Principal,
    artifacts: &mut CapsuleArtifacts,
    plan: &str,
    previous: &CapsuleRepositoryView,
    updates: &[RefUpdate],
) -> Result<Option<Attribution>> {
    if !tracks(server, principal, updates) {
        return Ok(None);
    }
    let Some(actor) = principal.identity() else {
        return Ok(None);
    };
    let predecessors = updates
        .iter()
        .filter(|update| branch_update(update))
        .map(|update| {
            let before = previous
                .visible_ref_transactions()
                .get(&update.name)
                .filter(|_| {
                    update.old.is_some_and(|old| {
                        previous.refs().get(&update.name) == Some(&old.to_string())
                    })
                })
                .cloned();
            (update.name.clone(), before)
        })
        .collect();
    // This attempt has its own identity. A failure before Git saves the plan
    // intent cannot leave evidence that authorizes a later retry by the actor.
    let transaction = artifacts
        .bind_plan_attempt(plan)
        .map_err(validate::map_error)?;
    Ok(Some(Attribution {
        publication: RefVersion {
            epoch: previous.root().root().ref_epoch().to_owned(),
            transaction: transaction.id()?,
        },
        authority: None,
        actor: push_attribution::actor(&actor.issuer, &actor.subject),
        predecessors,
    }))
}

/// Record whether a writer makes this push. Automatic merges stop after any other.
///
/// A logged push passes the setting that its session knows, and may rely on the
/// record for the returned time. Without an answer, the push has no authority.
pub(super) async fn authorize(
    server: &Server,
    source: &Repository,
    principal: &Principal,
    attribution: &mut Attribution,
    auto_merge: Option<bool>,
) -> git_log::Authority {
    let started = git_log::Authority::begin();
    attribution.authority = None;
    let continues = attribution.predecessors.values().any(Option::is_some);
    let personal =
        principal.is_user() || (principal.is_git() && principal.automation_credential().is_none());
    let Some(actor) = principal.identity().filter(|_| continues && personal) else {
        return started;
    };
    match writer_authority(server, source, actor, auto_merge).await {
        Ok(Some((authority, until))) => {
            attribution.authority = Some(authority);
            until
        }
        Ok(None) => started,
        Err(error) => {
            tracing::warn!(repository = %source.id, ?error, "Git push has no authority for automatic merges");
            started
        }
    }
}

pub(super) async fn record(
    server: &Server,
    source: &Repository,
    attribution: Attribution,
) -> Result<()> {
    let cell = app::repository_cell(server, source)?;
    app::command_output(
        cell.client
            .command::<Record>(&cell.target, app::mutation_identity()?, attribution)
            .await,
    )?;
    Ok(())
}

async fn writer_authority(
    server: &Server,
    source: &Repository,
    actor: crate::auth::Identity,
    auto_merge: Option<bool>,
) -> Result<Option<(Authority, git_log::Authority)>> {
    let upstream = source.fork_source(server);
    let target = upstream.as_deref().unwrap_or(source);
    let enabled = match auto_merge {
        Some(enabled) => enabled,
        None => {
            let cell = app::repository_cell(server, target)?;
            let settings = cell.client.query::<GetMergeMethods>(&cell.target, None, ());
            app::query_output(settings.await)?.auto_merge
        }
    };
    if !enabled {
        return Ok(None);
    }
    // A private fork shares the upstream organization policy lease. Use the
    // account's durable upstream grant, independent of the fork Git token.
    let writer = Principal::auto_merge(target.id, actor);
    let grant = if auto_merge.is_some() {
        app::push_membership(server, &writer, target).await
    } else {
        let until = git_log::Authority::begin();
        let grant = app::membership(server, &writer, target).await;
        grant.map(|grant| (grant, until))
    };
    match grant {
        Ok((grant, until)) if grant.principal.can_write(target.id) => {
            let authority = Authority {
                repository: target.id,
                ownership_epoch: target.ownership_epoch,
            };
            Ok(Some((authority, until)))
        }
        Ok(_) | Err(app::Error::NotFound) => Ok(None),
        Err(error) => Err(error.into()),
    }
}
