//! Finds the actions that workflows take from other repositories of this server.
use super::{Discovery, MAX_ACTIONS, plan, small_text};
use crate::{
    app::{self, Error, Result},
    auth::Principal,
    billing,
    repository::Repository,
    server::Server,
};
use crab_remote_git::{
    Error as GitError, OperationKind, OperationLimits, RemoteGitRepository, Revision,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// Decides which repositories of this server a plan can read.
#[derive(Clone, Copy)]
pub(crate) enum Reader<'a> {
    /// The jobs of a repository. Its signed approvals name what they can read
    /// besides public repositories.
    Jobs,
    /// Somebody who looks at a plan.
    Person(&'a Principal),
}

/// Reads the shared actions that these workflows use, also through each other.
/// Planning names those that are missing or cannot be read.
pub(crate) async fn load(
    discovery: &mut Discovery,
    server: &Server,
    repo: &Repository,
    reader: Reader<'_>,
    cancel: &CancellationToken,
) -> Result<()> {
    let mut opened = BTreeMap::new();
    let mut pending: Vec<_> = discovery.imports.keys().cloned().collect();
    let mut seen = BTreeSet::new();
    while let Some(uses) = pending.pop() {
        let Some(shared) = plan::Shared::parse(&uses) else {
            continue;
        };
        if !seen.insert(uses.clone()) {
            continue;
        }
        let found = if seen.len() > MAX_ACTIONS {
            Err("unavailable action file")
        } else {
            // The files of one plan see each repository at one moment.
            let name = (
                shared.owner.to_ascii_lowercase(),
                shared.name.to_ascii_lowercase(),
            );
            if !opened.contains_key(&name) {
                let git = open(server, repo, reader, &name, cancel).await?;
                opened.insert(name.clone(), git);
            }
            match &opened[&name] {
                Some((id, git)) => import(*id, git, &shared, cancel)
                    .await
                    .map_err(crate::Error::from)?,
                None => Err("unavailable action repository"),
            }
        };
        if let Ok(import) = &found {
            pending.extend(plan::uses(&import.source).1);
        }
        discovery.imports.insert(uses, found);
    }
    Ok(())
}

// A private repository looks like a missing one to everybody who cannot read it.
async fn open(
    server: &Server,
    repo: &Repository,
    reader: Reader<'_>,
    (owner, name): &(String, String),
    cancel: &CancellationToken,
) -> Result<Option<(Uuid, RemoteGitRepository)>> {
    let Some(shared) = server.repositories.named(owner, name) else {
        return Ok(None);
    };
    let readable = shared.id == repo.id
        || is_public(server, &shared).await?
        || match reader {
            Reader::Jobs => {
                let approvals = server.actions_approvals.borrow();
                approvals.shares(repo.id, shared.id)
            }
            Reader::Person(person) => match person.related_read(repo.id, shared.id) {
                Some(person) => can_read(server, &person, &shared).await?,
                None => false,
            },
        };
    if !readable {
        return Ok(None);
    }
    // A tag means what it means now, also if another server has just moved it.
    if shared.id != repo.id {
        server.catch_up(&shared).await?;
    }
    let git = shared.revalidate(server, cancel).await?.git;
    Ok(Some((shared.id, git)))
}

/// Lists the shared actions of a plan for the person who approves it.
pub(crate) async fn describe(server: &Server, plan: &plan::Plan) -> Result<Vec<Value>> {
    let mut found = Vec::new();
    for (uses, import) in &plan.imports {
        let repo = server.repositories.by_id(import.repository);
        let repo = repo.ok_or(Error::NotFound)?;
        let public = is_public(server, &repo).await?;
        found.push(json!({
            "uses":uses, "repository":import.repository, "commit":import.commit,
            "private":!public
        }));
    }
    Ok(found)
}

/// Whether every visitor of this server can read a repository.
pub(crate) async fn is_public(server: &Server, repo: &Repository) -> Result<bool> {
    let mut visitor = match server.auth {
        Some(_) => Principal::anonymous(),
        None => Principal::local(),
    };
    visitor.allow_public_reads();
    can_read(server, &visitor, repo).await
}

async fn can_read(server: &Server, reader: &Principal, repo: &Repository) -> Result<bool> {
    match app::membership(server, reader, repo).await {
        Ok(found) => Ok(found.principal.can_read(repo.id)),
        Err(Error::NotFound) => Ok(false),
        // An error repeats the planning of an event. A closed account of
        // another organization would hold up this repository for good.
        Err(Error::RepositoryBilling(error)) if matches!(*error, billing::Error::ExportExpired) => {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

async fn import(
    repository: Uuid,
    git: &RemoteGitRepository,
    shared: &plan::Shared<'_>,
    cancel: &CancellationToken,
) -> crab_remote_git::Result<plan::Imported> {
    // A definition takes a few reads. The rest can prove that a commit is part
    // of a history. Other events wait meanwhile, and one plan can do this for
    // `MAX_ACTIONS` actions.
    let limits = OperationLimits {
        max_storage_requests: 256,
        ..Default::default()
    };
    let operation = git
        .operation_with_limits(OperationKind::Tree, cancel, limits)
        .await?;
    let found = async {
        let revision = match Revision::parse(shared.revision)? {
            Revision::Reference(name) => {
                // As on GitHub, a tag goes before a branch with its name.
                let names = ["tags", "heads"].map(|kind| format!("refs/{kind}/{name}"));
                let known = names
                    .into_iter()
                    .find(|name| git.refs().find(name).is_some());
                Revision::Reference(known.unwrap_or(name))
            }
            commit => commit,
        };
        let snapshot = git.snapshot(&revision, &operation).await?;
        for file in plan::action_files(&shared.folder) {
            if let Some(source) = small_text(&file, &snapshot, &operation).await? {
                return Ok(Ok(plan::Import {
                    repository,
                    commit: snapshot.commit_oid().to_string(),
                    file,
                    source,
                }));
            }
        }
        Ok(Err("unavailable action file"))
    }
    .await;
    let found = match found {
        // All reads of this server share this one, so it can fit later.
        Err(
            error @ GitError::LimitExceeded {
                limit: "resident read bytes",
                ..
            },
        ) => Err(error),
        Err(
            GitError::LimitExceeded { .. }
            | GitError::Revision { .. }
            | GitError::UnsupportedObjectFormat,
        ) => Ok(Err("unavailable action revision")),
        found => found,
    };
    operation.finish(found).await
}
